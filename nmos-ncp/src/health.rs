//! The device's health in one object (`MaDeviceHealth`, 1.2.2.0.4, role `health`; mxl-orchestrator
//! PROPOSAL-2026-10-23-GLOBAL-CATEGORIES-CONTROLLERS, C-CAT-7): the worst `overallStatus` of the
//! receiver and sender monitors, counts per state, and the worst monitor. A controller subscribes
//! to it instead of every monitor (their presence and peaks change every second). Added with the
//! first monitor, and updated only when a monitor's `overallStatus` really changed.
use serde_json::{Value, json};

use crate::device::{CLASS_RECEIVER_MONITOR, CLASS_SENDER_MONITOR, Ncp, Object, ROOT_OID};
use crate::monitor::Status;

pub const CLASS_DEVICE_HEALTH: &[i64] = &[1, 2, 2, 0, 4];
pub const ROLE: &str = "health";

/// The first monitor in the worst state: (status, oid, role, its overallStatusMessage).
type Worst = (u64, u64, String, Option<String>);

fn is_monitor(class_id: &[i64]) -> bool {
    class_id.starts_with(CLASS_RECEIVER_MONITOR) || class_id.starts_with(CLASS_SENDER_MONITOR)
}

impl Ncp {
    /// The health object's oid, added on first use.
    pub(crate) fn health_oid(&self) -> u64 {
        // looked up and added under one lock: two first monitors never add two health objects
        let mut g = self.inner.lock().unwrap();
        if let Some(oid) = g.health {
            return oid;
        }
        let mut props = std::collections::BTreeMap::new();
        props.insert((2, 1), json!(true)); // NcWorker.enabled
        props.insert((3, 1), json!(Status::Inactive as u8));
        props.insert((3, 2), Value::Null);
        props.insert((3, 3), json!(3)); // statusReportingDelay, s
        for i in 1..=5 {
            props.insert((4, i), json!(0));
        }
        props.insert((4, 6), Value::Null);
        props.insert((4, 7), Value::Null);
        let o = Object {
            class_id: CLASS_DEVICE_HEALTH.to_vec(),
            role: ROLE.to_string(),
            owner: Some(ROOT_OID),
            user_label: None,
            touchpoints: json!([]),
            props,
            members: Vec::new(),
            counters: Default::default(),
            counter_totals: Default::default(),
            matrix: None,
        };
        let oid = g.next_oid;
        g.next_oid += 1;
        g.objects.insert(oid, o);
        g.objects.get_mut(&ROOT_OID).unwrap().members.push(oid);
        g.health = Some(oid);
        drop(g);
        self.changed(ROOT_OID, (2, 2));
        oid
    }

    /// The device's state from the function's status snapshot (C-HLTH-9: `mxl_device_state`,
    /// computed in one place): the health object's `overallStatus` follows it from here, with or
    /// without monitors (a device with no monitors is not Inactive by default). The counts and the
    /// worst monitor are still the monitors'. Adds the health object if there is none yet; a
    /// value that is already set changes nothing.
    pub fn set_device_state(&self, state: Status) {
        {
            let mut g = self.inner.lock().unwrap();
            if g.device_state == Some(state as u8) && g.health.is_some() {
                return;
            }
            g.device_state = Some(state as u8);
        }
        self.update_health();
    }

    /// Rolls the monitors up into the health object: after a monitor's overallStatus changed,
    /// or a monitor was added or removed.
    pub(crate) fn update_health(&self) {
        let oid = self.health_oid();
        let (mut counts, mut worst): ([u64; 4], Option<Worst>) = ([0; 4], None);
        {
            let g = self.inner.lock().unwrap();
            for (m, o) in g.objects.iter().filter(|(_, o)| is_monitor(&o.class_id)) {
                let s = o.props.get(&(3, 1)).and_then(Value::as_u64).unwrap_or(0).min(3);
                counts[s as usize] += 1;
                if s >= Status::PartiallyHealthy as u64 && worst.as_ref().is_none_or(|w| s > w.0) {
                    let message = o.props.get(&(3, 2)).and_then(Value::as_str).map(str::to_string);
                    worst = Some((s, *m, o.role.clone(), message));
                }
            }
        }
        let total: u64 = counts.iter().sum();
        let rolled = match &worst {
            Some((s, ..)) => *s,
            None if counts[1] > 0 => Status::Healthy as u64,
            None => Status::Inactive as u64,
        };
        let overall = self.inner.lock().unwrap().device_state.map_or(rolled, u64::from);
        // a stable message: it changes with the counts and the worst monitor, not with live values
        let message = worst.as_ref().map(|(s, _, role, m)| {
            let n = counts[*s as usize];
            let state = if *s == Status::Unhealthy as u64 { "unhealthy" } else { "partially healthy" };
            let why = m.as_deref().map(|m| format!(": {m}")).unwrap_or_default();
            format!("{n} of {total} monitors {state}, first {role}{why}")
        });
        for (i, c) in counts.iter().enumerate() {
            self.set_internal(oid, (4, i as i64 + 2), json!(c));
        }
        self.set_internal(oid, (4, 1), json!(total));
        self.set_internal(oid, (4, 6), worst.as_ref().map_or(Value::Null, |w| json!(w.2)));
        self.set_internal(oid, (4, 7), worst.as_ref().map_or(Value::Null, |w| json!(w.1)));
        self.set_internal(oid, (3, 2), message.map_or(Value::Null, |m| json!(m)));
        self.set_internal(oid, (3, 1), json!(overall));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DeviceInfo;
    use crate::monitor::{Domain, Kind};

    fn device() -> Ncp {
        Ncp::new(DeviceInfo {
            manufacturer: "t".into(), product: "t".into(), product_key: "t".into(), revision: "0".into(), serial: "t".into(), device_name: "t".into(),
        })
    }

    #[test]
    fn the_health_object_rolls_the_monitors_up() {
        let d = device();
        let get = |oid: u64, p: (i64, i64)| d.invoke(oid, (1, 1), &json!({ "id": { "level": p.0, "index": p.1 } })).value.unwrap();
        let a = d.add_monitor(Kind::Receiver, "s00-in", "a", 2);
        let b = d.add_monitor(Kind::Sender, "s00-out", "b", 2);
        let h = d.health_oid();
        // found the way a controller finds it: by class, in the root block
        let found = d.invoke(ROOT_OID, (2, 4), &json!({ "classId": [1, 2, 2, 0, 4], "includeDerived": false, "recurse": false })).value.unwrap();
        assert_eq!((found.as_array().unwrap().len(), found[0]["oid"].as_u64(), found[0]["role"].as_str()), (1, Some(h), Some("health")));
        assert_eq!((get(h, (3, 1)), get(h, (4, 1)), get(h, (4, 2))), (json!(0), json!(2), json!(2))); // all inactive
        for m in [&a, &b] {
            m.set_status(Domain::Connection, Status::Healthy, None);
            m.set_status(Domain::Stream, Status::Healthy, None);
        }
        assert_eq!((get(h, (3, 1)), get(h, (4, 3)), get(h, (4, 6))), (json!(1), json!(2), Value::Null));
        b.set_status(Domain::Stream, Status::Unhealthy, Some("its MXL flow is absent"));
        assert_eq!((get(h, (3, 1)), get(h, (4, 5)), get(h, (4, 6)), get(h, (4, 7))), (json!(3), json!(1), json!("s00-out"), json!(b.oid)));
        assert_eq!(get(h, (3, 2)), json!("1 of 2 monitors unhealthy, first s00-out"));
        b.remove();
        assert_eq!((get(h, (3, 1)), get(h, (4, 1))), (json!(1), json!(1)));
    }

    #[test]
    fn the_device_state_from_the_snapshot_wins_with_or_without_monitors() {
        let d = device();
        let get = |oid: u64, p: (i64, i64)| d.invoke(oid, (1, 1), &json!({ "id": { "level": p.0, "index": p.1 } })).value.unwrap();
        // no monitors: the verdict, not Inactive
        d.set_device_state(Status::Healthy);
        let h = d.health_oid();
        assert_eq!((get(h, (3, 1)), get(h, (4, 1))), (json!(1), json!(0)));
        // a monitor in a worse state: the counts are the monitors', the state the snapshot's
        let m = d.add_monitor(Kind::Receiver, "in-1", "a", 2);
        m.set_status(Domain::Connection, Status::PartiallyHealthy, Some("late"));
        assert_eq!((get(h, (3, 1)), get(h, (4, 4))), (json!(1), json!(1)));
        d.set_device_state(Status::PartiallyHealthy);
        assert_eq!(get(h, (3, 1)), json!(2));
    }

    #[test]
    fn a_status_write_that_changes_nothing_does_not_touch_the_health_object() {
        let d = device();
        let m = d.add_monitor(Kind::Receiver, "rx", "id", 2);
        m.set_status(Domain::Connection, Status::Healthy, None);
        m.set_status(Domain::Stream, Status::Healthy, None);
        let h = d.health_oid();
        let mut rx = d.subscribe_changes();
        for _ in 0..10 {
            m.set_status(Domain::Stream, Status::Healthy, None);
            m.set_channels(&[true, false], &[-12, -128]);
        }
        while let Ok(c) = rx.try_recv() {
            assert_ne!(c.oid, h, "the health object changed: {:?}", c.property);
        }
    }
}
