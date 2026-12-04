//! The BCP-008 monitors an application feeds: one per IS-04 receiver (BCP-008-01) or sender
//! (BCP-008-02), linked to it by its touchpoint, with our per-channel audio presence and peaks
//! (spec/vendor). The application sets statuses; the monitor keeps the messages, the transition
//! counters and `overallStatus` (the worst domain status) as BCP-008 asks.
use serde_json::{Value, json};

use crate::device::{CLASS_AUDIO_RECEIVER_MONITOR, CLASS_AUDIO_SENDER_MONITOR, CLASS_RECEIVER_MONITOR, CLASS_SENDER_MONITOR, Ncp, Object};

/// `NcOverallStatus` / `NcStreamStatus` / `NcEssenceStatus` / `NcConnectionStatus` /
/// `NcTransmissionStatus` / `NcSynchronizationStatus` (NotUsed = Inactive): one scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Status {
    Inactive = 0,
    Healthy = 1,
    PartiallyHealthy = 2,
    Unhealthy = 3,
}

/// `NcLinkStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LinkStatus {
    AllUp = 1,
    SomeDown = 2,
    AllDown = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Receiver,
    Sender,
}

/// A domain of a monitor's status: (value, message, transition counter) property indices at level 4.
#[derive(Debug, Clone, Copy)]
pub enum Domain {
    Link,
    /// Receiver: connectionStatus; sender: transmissionStatus.
    Connection,
    Synchronization,
    /// Receiver: streamStatus; sender: essenceStatus.
    Stream,
}

impl Domain {
    fn props(self) -> (i64, i64, i64) {
        match self {
            Domain::Link => (1, 2, 3),
            Domain::Connection => (4, 5, 6),
            Domain::Synchronization => (7, 8, 9),
            Domain::Stream => (11, 12, 13),
        }
    }
}

/// A touchpoint outside NMOS (MS-05-02 `NcTouchpointResource`): `context_namespace` names the
/// application's namespace (e.g. `x-intercom-session`), `resource_type` and `id` the thing in it.
pub fn touchpoint(context_namespace: &str, resource_type: &str, id: &str) -> Value {
    json!({ "contextNamespace": context_namespace, "resource": { "resourceType": resource_type, "id": id } })
}

/// A counter (`NcCounter`).
#[derive(Debug, Clone)]
pub struct Counter {
    pub name: String,
    pub value: u64,
    pub description: String,
}

/// A monitor in a device; cheap to clone, removed with [`Monitor::remove`].
#[derive(Clone)]
pub struct Monitor {
    ncp: Ncp,
    pub oid: u64,
    pub kind: Kind,
    /// An audio monitor (MaAudio*Monitor, level 5: presence, peaks, clock); false for a plain
    /// NcReceiverMonitor / NcSenderMonitor, whose level-5 setters do nothing.
    audio: bool,
}

impl Ncp {
    /// A monitor for an IS-04 receiver (`kind` Receiver) or sender, `role` unique in the device
    /// (e.g. "s03-in"), carrying `channels` audio channels.
    pub fn add_monitor(&self, kind: Kind, role: &str, resource_id: &str, channels: usize) -> Monitor {
        self.add_monitor_of(kind, role, resource_id, Some(channels))
    }

    /// A plain BCP-008 monitor (NcReceiverMonitor 1.2.2.1 / NcSenderMonitor 1.2.2.2, no audio
    /// extension): for a stream that isn't audio (video, data). `set_channels` and
    /// `set_clock_detail` do nothing on it.
    pub fn add_plain_monitor(&self, kind: Kind, role: &str, resource_id: &str) -> Monitor {
        self.add_monitor_of(kind, role, resource_id, None)
    }

    fn add_monitor_of(&self, kind: Kind, role: &str, resource_id: &str, channels: Option<usize>) -> Monitor {
        let (class, resource_type) = match (kind, channels.is_some()) {
            (Kind::Receiver, true) => (CLASS_AUDIO_RECEIVER_MONITOR, "receiver"),
            (Kind::Sender, true) => (CLASS_AUDIO_SENDER_MONITOR, "sender"),
            (Kind::Receiver, false) => (CLASS_RECEIVER_MONITOR, "receiver"),
            (Kind::Sender, false) => (CLASS_SENDER_MONITOR, "sender"),
        };
        let mut props = std::collections::BTreeMap::new();
        props.insert((2, 1), json!(true)); // NcWorker.enabled
        props.insert((3, 1), json!(Status::Inactive as u8)); // overallStatus
        props.insert((3, 2), Value::Null);
        props.insert((3, 3), json!(3)); // statusReportingDelay, s
        for d in [Domain::Link, Domain::Connection, Domain::Synchronization, Domain::Stream] {
            let (v, m, c) = d.props();
            let initial = match d {
                Domain::Link => LinkStatus::AllUp as u8,
                _ => Status::Inactive as u8,
            };
            props.insert((4, v), json!(initial));
            props.insert((4, m), Value::Null);
            props.insert((4, c), json!(0));
        }
        props.insert((4, 10), Value::Null); // synchronizationSourceId
        props.insert((4, 14), json!(true)); // autoResetCountersAndMessages
        if let Some(channels) = channels {
            props.insert((5, 1), json!(vec![false; channels]));
            props.insert((5, 2), json!(vec![-128; channels]));
            props.insert((5, 3), json!(-60.0));
            props.insert((5, 4), json!(2000));
            props.insert((5, 5), json!(channels));
            props.insert((5, 6), Value::Null); // clock (MaClockStatus)
        }
        let o = Object {
            class_id: class.to_vec(),
            role: role.to_string(),
            owner: None,
            user_label: None,
            touchpoints: json!([{
                "contextNamespace": "x-nmos",
                "resource": { "resourceType": resource_type, "id": resource_id },
            }]),
            props,
            members: Vec::new(),
            counters: Default::default(),
            counter_totals: Default::default(),
            matrix: None,
        };
        let oid = self.add_object(o);
        self.update_health();
        Monitor { ncp: self.clone(), oid, kind, audio: channels.is_some() }
    }
}

impl Monitor {
    /// Sets a domain's status (and message); counts a transition into a lesser state than
    /// Healthy, and updates `overallStatus`.
    pub fn set_status(&self, domain: Domain, status: Status, message: Option<&str>) {
        let (v, m, c) = domain.props();
        let value = match domain {
            // NcLinkStatus has no Inactive: Inactive and Healthy are AllUp
            Domain::Link => json!(match status {
                Status::Inactive | Status::Healthy => LinkStatus::AllUp as u8,
                Status::PartiallyHealthy => LinkStatus::SomeDown as u8,
                Status::Unhealthy => LinkStatus::AllDown as u8,
            }),
            _ => json!(status as u8),
        };
        let before = self.ncp.get_internal(self.oid, (4, v));
        if self.ncp.set_internal(self.oid, (4, v), value.clone()) {
            let was_healthy = before.as_ref().and_then(Value::as_u64).is_none_or(|b| b <= 1);
            if was_healthy && status >= Status::PartiallyHealthy {
                let n = self.ncp.get_internal(self.oid, (4, c)).and_then(|x| x.as_u64()).unwrap_or(0);
                self.ncp.set_internal(self.oid, (4, c), json!(n + 1));
            }
        }
        self.ncp.set_internal(self.oid, (4, m), message.map_or(Value::Null, |s| json!(s)));
        self.update_overall();
    }

    pub fn set_sync_source(&self, source: Option<&str>) {
        self.ncp.set_internal(self.oid, (4, 10), source.map_or(Value::Null, |s| json!(s)));
    }

    /// The clock (mxl-stack `docs/PTP-HARDENING.md` 1.1, from `mxl_function::clock`): the source
    /// (4p10, the grandmaster while locked) first, then the status and message (4p7/4p8), so a
    /// controller notified of the status reads the matching source. A leg that doesn't use the
    /// clock passes `Status::Inactive` (NotUsed) and no source.
    pub fn set_clock(&self, status: Status, message: Option<&str>, source: Option<&str>) {
        self.set_sync_source(source);
        self.set_status(Domain::Synchronization, status, message);
    }

    /// Replaces the monitor's touchpoints (1p7) with `touchpoints`, an array of MS-05-02
    /// `NcTouchpoint`s: for a leg that isn't an IS-04 resource (a SIP call, a WebRTC client in
    /// normal mode) a [`touchpoint`] in the application's own namespace instead of the
    /// `x-nmos` one `add_monitor` writes. Notified only when it changes.
    pub fn set_touchpoints(&self, touchpoints: Value) {
        let mut g = self.ncp.inner.lock().unwrap();
        let Some(o) = g.objects.get_mut(&self.oid) else { return };
        if o.touchpoints == touchpoints {
            return;
        }
        o.touchpoints = touchpoints;
        drop(g);
        self.ncp.changed(self.oid, (1, 7));
    }

    /// Another IS-04 resource this monitor covers (`NcTouchpointNmos`, 1p7): one monitor per leg
    /// may name both ids of a stream, e.g. a bridge's 2110 receiver and the MXL sender it feeds
    /// (the IS-12 profile's C-CTL-3). `resource_type` is "sender" or "receiver".
    pub fn add_touchpoint(&self, resource_type: &str, resource_id: &str) {
        let t = json!({ "contextNamespace": "x-nmos", "resource": { "resourceType": resource_type, "id": resource_id } });
        let mut g = self.ncp.inner.lock().unwrap();
        let Some(o) = g.objects.get_mut(&self.oid) else { return };
        let list = o.touchpoints.as_array_mut();
        let Some(list) = list else { return };
        if list.contains(&t) {
            return;
        }
        list.push(t);
        drop(g);
        self.ncp.changed(self.oid, (1, 7));
    }

    /// The clock's detail (`clock`, 5p6, an `MaClockStatus`; `mxl_function::clock::Poll::detail`),
    /// or null on a leg that doesn't use the clock.
    pub fn set_clock_detail(&self, detail: Option<&Value>) {
        if !self.audio {
            return;
        }
        self.ncp.set_internal(self.oid, (5, 6), detail.cloned().unwrap_or(Value::Null));
    }

    /// BCP-008: Inactive while the receiver is not connected / the sender not transmitting,
    /// else the worst of the domains (a link's AllUp counts as Healthy, NotUsed sync as nothing).
    fn update_overall(&self) {
        let get = |i| self.ncp.get_internal(self.oid, (4, i)).and_then(|x| x.as_u64()).unwrap_or(0);
        let connection = get(4);
        let overall = if connection == 0 {
            0
        } else {
            [get(1), connection, get(7), get(11)].into_iter().max().unwrap_or(0)
        };
        if self.ncp.set_internal(self.oid, (3, 1), json!(overall)) {
            self.ncp.update_health();
        }
    }

    /// The monitor's userLabel (NcObject 1p6), e.g. a per-slot name a controller shows; None clears
    /// it. A controller may set it too (it is writable); the last write wins. Notifies only a change.
    pub fn set_user_label(&self, label: Option<&str>) {
        self.ncp.set_user_label_internal(self.oid, label);
    }

    pub fn set_overall_message(&self, message: Option<&str>) {
        if self.ncp.set_internal(self.oid, (3, 2), message.map_or(Value::Null, |s| json!(s))) {
            self.ncp.update_health();
        }
    }

    /// The per-channel presence and peaks (our extension); notified only when they change.
    pub fn set_channels(&self, presence: &[bool], peak_db: &[i16]) {
        if !self.audio {
            return;
        }
        self.ncp.set_internal(self.oid, (5, 1), json!(presence));
        self.ncp.set_internal(self.oid, (5, 2), json!(peak_db));
        self.ncp.set_internal(self.oid, (5, 5), json!(presence.len()));
    }

    /// The presence floor (dBFS) and hold (ms) a controller may have set.
    pub fn presence_settings(&self) -> (f32, u32) {
        let floor = self.ncp.get_internal(self.oid, (5, 3)).and_then(|v| v.as_f64()).unwrap_or(-60.0) as f32;
        let hold = self.ncp.get_internal(self.oid, (5, 4)).and_then(|v| v.as_u64()).unwrap_or(2000) as u32;
        (floor, hold)
    }

    /// Receiver: lost (`GetLostPacketCounters`, 4m1) or late (4m2) packet counters; sender:
    /// transmission errors (`GetTransmissionErrorCounters`, 4m1).
    /// A counter method's answer, from the application's running totals: each value is published
    /// relative to the total at the last ResetCountersAndMessages (a total that went down, e.g.
    /// after a pipeline restart, starts the count afresh).
    pub fn set_counters(&self, method_index: i64, counters: &[Counter]) {
        let mut g = self.ncp.inner.lock().unwrap();
        let Some(o) = g.objects.get_mut(&self.oid) else { return };
        let list: Vec<Value> = counters
            .iter()
            .map(|c| {
                let (last, base) = o.counter_totals.entry(format!("4.{method_index}:{}", c.name)).or_insert((c.value, 0));
                if c.value < *base {
                    *base = 0;
                }
                *last = c.value;
                json!({ "name": c.name, "value": c.value - *base, "description": c.description })
            })
            .collect();
        o.counters.insert((4, method_index), list);
    }

    pub fn remove(&self) {
        self.ncp.remove_object(self.oid);
        self.ncp.update_health();
    }
}

/// A monitor's channels on a reporting tick: presence each report, the peaks (the maximum since
/// they were last published) every `every`-th - presence flips rarely, levels change all the
/// time, and every change is a notification to each subscriber. Follows a change of the channel
/// count and the presence settings a controller sets on the monitor.
pub struct ChannelReporter {
    presence: crate::Presence,
    acc: Vec<i16>,
    shown: Vec<i16>,
    reports: u32,
    every: u32,
}

impl ChannelReporter {
    pub fn new(channels: usize, every: u32) -> Self {
        ChannelReporter { presence: crate::Presence::new(channels), acc: vec![-128; channels], shown: vec![-128; channels], reports: 0, every: every.max(1) }
    }

    /// `peaks`: each channel's linear peak since the last report. Returns the presence.
    pub fn report(&mut self, monitor: &Monitor, peaks: &[f32], now: std::time::Instant) -> Vec<bool> {
        let channels = peaks.len();
        if self.presence.channels() != channels {
            *self = ChannelReporter::new(channels, self.every);
        }
        let (floor, hold) = monitor.presence_settings();
        self.presence.set(floor, hold);
        self.presence.feed_peaks(peaks);
        let (present, db) = self.presence.report(now);
        for (a, p) in self.acc.iter_mut().zip(&db) {
            *a = (*a).max(*p);
        }
        self.reports += 1;
        if self.reports >= self.every {
            self.shown = std::mem::replace(&mut self.acc, vec![-128; channels]);
            self.reports = 0;
        }
        monitor.set_channels(&present, &self.shown);
        present
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{DeviceInfo, ROOT_OID};

    fn device() -> Ncp {
        Ncp::new(DeviceInfo {
            manufacturer: "GBA".into(),
            product: "test".into(),
            product_key: "test".into(),
            revision: "0".into(),
            serial: "1".into(),
            device_name: "dev".into(),
        })
    }

    #[test]
    fn a_plain_sender_monitor_is_the_standard_class_without_audio() {
        // a video sender (intercom-27's JPEG XS): NcSenderMonitor 1.2.2.2, no level 5
        let d = device();
        let m = d.add_plain_monitor(Kind::Sender, "v01-out", "5b2f0c7e-1a3d-5e4f-9a8b-7c6d5e4f3a2b");
        let found = d.invoke(ROOT_OID, (2, 4), &json!({ "classId": [1, 2, 2, 2], "includeDerived": false, "recurse": true }));
        let list = found.value.unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["classId"], json!([1, 2, 2, 2]));
        let get = |l, i| d.invoke(m.oid, (1, 1), &json!({ "id": { "level": l, "index": i } })).to_json();
        assert_eq!(get(3, 1)["value"], json!(0)); // overallStatus Inactive
        assert!(get(5, 1)["status"].as_u64().unwrap() >= 400, "no audio presence on a plain monitor");
        // the audio setters do nothing
        m.set_channels(&[true], &[-6]);
        m.set_clock_detail(Some(&json!({ "portState": "SLAVE" })));
        assert!(get(5, 1)["status"].as_u64().unwrap() >= 400);
        assert!(get(5, 6)["status"].as_u64().unwrap() >= 400);
        // BCP-008 status still works, and MaDeviceHealth counts it
        m.set_status(Domain::Connection, Status::Healthy, None);
        assert_eq!(get(3, 1)["value"], json!(1));
    }

    #[test]
    fn the_application_sets_a_monitors_user_label_and_a_controller_reads_it() {
        let d = device();
        let m = d.add_plain_monitor(Kind::Receiver, "slot-3", "36e0bc11-0d67-58e1-8d7e-41f1a7b4f8ae");
        let label = || d.invoke(m.oid, (1, 1), &json!({ "id": { "level": 1, "index": 6 } })).value.unwrap();
        assert_eq!(label(), Value::Null);
        m.set_user_label(Some("Slot 3: R440 -> caspar"));
        assert_eq!(label(), json!("Slot 3: R440 -> caspar"));
        assert!(!d.set_user_label_internal(m.oid, Some("Slot 3: R440 -> caspar")), "the same label is no change");
        m.set_user_label(None);
        assert_eq!(label(), Value::Null);
        m.remove();
        assert!(!d.set_user_label_internal(m.oid, Some("gone")), "no object, no change");
    }

    #[test]
    fn a_monitor_is_found_by_class_and_linked_by_touchpoint() {
        let d = device();
        let m = d.add_monitor(Kind::Receiver, "s03-in", "36e0bc11-0d67-58e1-8d7e-41f1a7b4f8ae", 8);
        let found = d.invoke(ROOT_OID, (2, 4), &json!({ "classId": [1, 2, 2, 1], "includeDerived": true, "recurse": true }));
        let list = found.value.unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["oid"], m.oid);
        let tp = d.invoke(m.oid, (1, 1), &json!({ "id": { "level": 1, "index": 7 } })).value.unwrap();
        assert_eq!(tp[0]["contextNamespace"], "x-nmos");
        assert_eq!(tp[0]["resource"]["resourceType"], "receiver");
        assert_eq!(tp[0]["resource"]["id"], "36e0bc11-0d67-58e1-8d7e-41f1a7b4f8ae");
    }

    #[test]
    fn statuses_counters_and_overall_follow_bcp_008() {
        let d = device();
        let m = d.add_monitor(Kind::Receiver, "rx", "id", 2);
        let get = |p: (i64, i64)| d.invoke(m.oid, (1, 1), &json!({ "id": { "level": p.0, "index": p.1 } })).value.unwrap();
        assert_eq!(get((3, 1)), json!(0)); // not connected: Inactive
        m.set_status(Domain::Connection, Status::Healthy, None);
        m.set_status(Domain::Stream, Status::Healthy, None);
        assert_eq!(get((3, 1)), json!(1));
        m.set_status(Domain::Stream, Status::PartiallyHealthy, Some("channel 3 silent"));
        assert_eq!((get((3, 1)), get((4, 12)), get((4, 13))), (json!(2), json!("channel 3 silent"), json!(1)));
        m.set_status(Domain::Stream, Status::Unhealthy, None);
        assert_eq!(get((4, 13)), json!(1)); // worse again, but not from Healthy: no new transition
        m.set_status(Domain::Link, Status::PartiallyHealthy, Some("eth1 down"));
        assert_eq!(get((4, 1)), json!(2)); // SomeDown
        m.set_channels(&[true, false], &[-12, -128]);
        assert_eq!(get((5, 1)), json!([true, false]));
        m.set_counters(1, &[Counter { name: "lost".into(), value: 7, description: "sequence gaps".into() }]);
        assert_eq!(d.invoke(m.oid, (4, 1), &json!({})).value.unwrap()[0]["value"], 7);
        assert_eq!(d.invoke(m.oid, (4, 3), &json!({})).status, 200); // ResetCountersAndMessages
        assert_eq!(d.invoke(m.oid, (4, 1), &json!({})).value.unwrap(), json!([]));
        // the application keeps passing its running total: after the reset it counts from there
        m.set_counters(1, &[Counter { name: "lost".into(), value: 7, description: "sequence gaps".into() }]);
        assert_eq!(d.invoke(m.oid, (4, 1), &json!({})).value.unwrap()[0]["value"], 0);
        m.set_counters(1, &[Counter { name: "lost".into(), value: 10, description: "sequence gaps".into() }]);
        assert_eq!(d.invoke(m.oid, (4, 1), &json!({})).value.unwrap()[0]["value"], 3);
        // a controller sets the presence floor
        assert_eq!(d.invoke(m.oid, (1, 2), &json!({ "id": { "level": 5, "index": 3 }, "value": -50.0 })).status, 200);
        assert_eq!(m.presence_settings(), (-50.0, 2000));
    }

    #[test]
    fn a_monitor_can_point_outside_nmos() {
        let d = device();
        let m = d.add_monitor(Kind::Receiver, "sip-call-17", "placeholder", 1);
        m.set_touchpoints(json!([touchpoint("x-intercom-session", "sip-call", "17")]));
        let tp = d.invoke(m.oid, (1, 1), &json!({ "id": { "level": 1, "index": 7 } })).value.unwrap();
        assert_eq!(tp, json!([{ "contextNamespace": "x-intercom-session", "resource": { "resourceType": "sip-call", "id": "17" } }]));
    }

    #[test]
    fn a_monitor_names_both_legs_of_a_stream() {
        let d = device();
        let m = d.add_monitor(Kind::Receiver, "s00-in", "rx-2110", 2);
        m.add_touchpoint("sender", "tx-mxl");
        m.add_touchpoint("sender", "tx-mxl"); // once
        let tp = d.invoke(m.oid, (1, 1), &json!({ "id": { "level": 1, "index": 7 } })).value.unwrap();
        let ids: Vec<_> = tp.as_array().unwrap().iter().map(|t| (t["resource"]["resourceType"].as_str().unwrap(), t["resource"]["id"].as_str().unwrap())).collect();
        assert_eq!(ids, [("receiver", "rx-2110"), ("sender", "tx-mxl")]);
    }

    #[test]
    fn the_clock_sets_source_status_message_and_counts_a_grandmaster_change() {
        let d = device();
        let m = d.add_monitor(Kind::Sender, "tx", "id", 2);
        let get = |p: (i64, i64)| d.invoke(m.oid, (1, 1), &json!({ "id": { "level": p.0, "index": p.1 } })).value.unwrap();
        m.set_clock(Status::Healthy, Some("locked to d0-a4-b1-ff-fe-00-20-db, offset 12 ns"), Some("d0-a4-b1-ff-fe-00-20-db"));
        assert_eq!((get((4, 7)), get((4, 9)), get((4, 10))), (json!(1), json!(0), json!("d0-a4-b1-ff-fe-00-20-db")));
        m.set_clock(Status::PartiallyHealthy, Some("grandmaster changed"), Some("64-9d-99-ff-fe-35-84-68"));
        assert_eq!((get((4, 7)), get((4, 8)), get((4, 9)), get((4, 10))), (json!(2), json!("grandmaster changed"), json!(1), json!("64-9d-99-ff-fe-35-84-68")));
        m.set_clock(Status::PartiallyHealthy, Some("clock in holdover"), None);
        assert_eq!((get((4, 9)), get((4, 10))), (json!(1), Value::Null));
    }

    #[test]
    fn the_channel_reporter_publishes_presence_each_time_and_peaks_every_nth() {
        let d = device();
        let m = d.add_monitor(Kind::Sender, "tx", "id", 2);
        let get = |p: (i64, i64)| d.invoke(m.oid, (1, 1), &json!({ "id": { "level": p.0, "index": p.1 } })).value.unwrap();
        let mut r = ChannelReporter::new(2, 2);
        let t = std::time::Instant::now();
        r.report(&m, &[0.5, 0.0], t);
        assert_eq!(get((5, 1)), json!([true, false]));
        assert_eq!(get((5, 2)), json!([-128, -128])); // not yet
        r.report(&m, &[0.1, 0.0], t);
        assert_eq!(get((5, 2)), json!([-7, -128])); // the max of the two
        // a third channel appears
        r.report(&m, &[0.5, 0.5, 0.5], t);
        assert_eq!(get((5, 5)), json!(3));
    }
}
