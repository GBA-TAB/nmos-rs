// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! IS-12 `userLabel` and IS-13 annotations as one value (mxl-orchestrator
//! PROPOSAL-2026-12-08-IS13-ANNOTATION D9, §4.5).
//!
//! With a store linked ([`Ncp::set_annotations`]), an object's userLabel (NcObject 1p6) is:
//! - for an object with an NMOS touchpoint (`x-nmos`: resource type + id): the resource's IS-13 label
//!   from the store, unless the resource's label is owned (its owner's config name: the app's label);
//! - for any other object: its stored label by role path (`root/<role>/...`);
//! - otherwise the app's label ([`Object::user_label`], set when the object is added, or by
//!   `set_user_label`): the default, which a stored label always wins over, also after a re-add.
//!
//! A `SetUserLabel` (Set 1p6) writes the store; an IS-13 PATCH, or a reset, reaches the objects through
//! [`nmos_annotation::Store::changes`] and is notified as a `PropertyChanged` on 1p6. Without a store
//! nothing changes: the label lives in memory as before.
//!
//! A monitor shows its resource's IS-04 label before any annotation when the app passes that label as
//! the monitor's own (`Monitor::set_user_label`): nmos-ncp doesn't read IS-04.

use std::collections::BTreeMap;
use std::sync::Arc;

use nmos_annotation::{LabelOwner, Store};
use serde_json::{Value, json};

use crate::device::{Change, Inner, MethodResult, Ncp, Object, PROPERTY_CHANGED, ROOT_OID, status};

/// The store an [`Ncp`] reads its labels from, and what it last showed per object.
pub(crate) struct Annotations {
    pub store: Arc<Store>,
    pub owner: Option<Arc<dyn LabelOwner>>,
    /// The userLabel each object showed last, so a store change notifies only the objects it changed.
    pub shown: BTreeMap<u64, Option<String>>,
}

/// The object's first `x-nmos` touchpoint: (resource type, id).
pub(crate) fn nmos_touchpoint(o: &Object) -> Option<(String, String)> {
    o.touchpoints.as_array()?.iter().find_map(|t| {
        if t["contextNamespace"].as_str()? != "x-nmos" {
            return None;
        }
        Some((t["resource"]["resourceType"].as_str()?.to_string(), t["resource"]["id"].as_str()?.to_string()))
    })
}

/// The object's role path from the root, `/`-separated (`root/EdgePorts/pmod4-aes-1`): the store's key
/// for an object without a touchpoint.
pub(crate) fn role_path(g: &Inner, oid: u64) -> String {
    let mut roles = Vec::new();
    let mut at = Some(oid);
    while let Some(id) = at {
        let Some(o) = g.objects.get(&id) else { break };
        roles.push(o.role.as_str());
        at = if id == ROOT_OID { None } else { o.owner };
    }
    roles.reverse();
    roles.join("/")
}

/// The userLabel an object shows: the store's over the app's (module doc).
pub(crate) fn label_of(g: &Inner, oid: u64) -> Option<String> {
    let o = g.objects.get(&oid)?;
    let Some(a) = &g.annotations else { return o.user_label.clone() };
    let stored = match nmos_touchpoint(o) {
        Some((kind, id)) if a.owner.as_ref().is_some_and(|w| w.owns(&kind, &id)) => None,
        Some((_, id)) => a.store.get(&id).and_then(|e| e.label),
        None => a.store.object_label(&role_path(g, oid)),
    };
    stored.or_else(|| o.user_label.clone())
}

/// A controller's Set of 1p6 with a store linked: writes the store (the app's label stays the default).
pub(crate) fn set_label(g: &Inner, oid: u64, value: &Value) -> MethodResult {
    let (Some(a), Some(o)) = (&g.annotations, g.objects.get(&oid)) else {
        return MethodResult::err(status::BAD_OID, format!("no object {oid}"));
    };
    let label = match value {
        Value::Null => None,
        Value::String(s) => Some(s.as_str()),
        _ => return MethodResult::err(status::PARAMETER_ERROR, "userLabel is a string or null"),
    };
    match nmos_touchpoint(o) {
        Some((kind, id)) if a.owner.as_ref().is_some_and(|w| w.owns(&kind, &id)) => MethodResult::err(
            status::READONLY,
            format!("the label of {kind} {id} is its name in the application's configuration: rename it there"),
        ),
        Some((_, id)) => match nmos_annotation::set_label(&a.store, &id, label) {
            Ok(_) => MethodResult::ok_empty(),
            Err(r) => MethodResult::err(if r.status == 500 && label.is_some_and(|l| l.len() > nmos_annotation::MAX_LABEL) {
                status::PARAMETER_ERROR
            } else {
                status::DEVICE_ERROR
            }, r.error),
        },
        None => {
            if label.is_some_and(|l| l.len() > nmos_annotation::MAX_LABEL) {
                return MethodResult::err(status::PARAMETER_ERROR, format!("userLabel is over {} bytes", nmos_annotation::MAX_LABEL));
            }
            match a.store.set_object_label(&role_path(g, oid), label) {
                Ok(()) => MethodResult::ok_empty(),
                Err(e) => MethodResult::err(status::DEVICE_ERROR, format!("could not persist the label: {e}")),
            }
        }
    }
}

impl Ncp {
    /// Links the device to the app's IS-13 store (its `MXL_STATE_DIR`): userLabels are read from it and
    /// written to it (module doc). `owner`: the app's [`LabelOwner`], whose resources' labels are its
    /// config names (read-only over IS-12); its `owns` is called with the device's lock held, so it must
    /// never call back into this [`Ncp`] (33's review). Inside a tokio runtime, a task notifies the labels an IS-13
    /// change moves; outside one, call [`Ncp::relabel`] after a store change.
    pub fn set_annotations(&self, store: Arc<Store>, owner: Option<Arc<dyn LabelOwner>>) {
        let mut changes = store.changes();
        {
            let mut g = self.inner.lock().unwrap();
            g.annotations = Some(Annotations { store, owner, shown: BTreeMap::new() });
        }
        // the first pass records what each object shows; later passes notify what a store change moved
        self.relabel();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let me = self.clone();
            rt.spawn(async move {
                while changes.changed().await.is_ok() {
                    me.relabel();
                }
            });
        }
    }

    /// Notifies (PropertyChanged 1p6) every object whose userLabel differs from what it showed last.
    pub fn relabel(&self) {
        let mut g = self.inner.lock().unwrap();
        if g.annotations.is_none() {
            return;
        }
        let now: Vec<(u64, Option<String>)> = g.objects.keys().map(|&oid| (oid, label_of(&g, oid))).collect();
        let a = g.annotations.as_mut().unwrap();
        // objects gone since: forgotten (a re-added one starts from what it shows then)
        a.shown.retain(|oid, _| now.iter().any(|(o, _)| o == oid));
        let mut moved = Vec::new();
        for (oid, label) in now {
            match a.shown.get(&oid) {
                Some(before) if *before == label => {}
                // never shown yet: no notification unless the store changed it from the app's
                None => {
                    a.shown.insert(oid, label);
                }
                Some(_) => {
                    a.shown.insert(oid, label.clone());
                    moved.push((oid, label));
                }
            }
        }
        drop(g);
        for (oid, label) in moved {
            let _ = self.changes.send(Change { oid, property: (1, 6), value: label.map_or(Value::Null, |s| json!(s)), event: PROPERTY_CHANGED, sequence_item: None });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeviceInfo, Kind};
    use std::future::Future;
    use std::pin::Pin;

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

    fn label(d: &Ncp, oid: u64) -> Value {
        d.invoke(oid, (1, 1), &json!({ "id": { "level": 1, "index": 6 } })).value.unwrap()
    }

    fn set(d: &Ncp, oid: u64, v: Value) -> u16 {
        d.invoke(oid, (1, 2), &json!({ "id": { "level": 1, "index": 6 }, "value": v })).status
    }

    #[test]
    fn a_touchpoint_object_shows_and_writes_its_resources_is13_label() {
        let d = device();
        let store = Arc::new(Store::in_memory());
        let m = d.add_plain_monitor(Kind::Receiver, "slot-3", "rx-1");
        m.set_user_label(Some("IS-04 label")); // the app passes the resource's IS-04 label as the default
        d.set_annotations(store.clone(), None);
        assert_eq!(label(&d, m.oid), json!("IS-04 label"));
        // IS-12 SetUserLabel writes the resource's IS-13 label
        assert_eq!(set(&d, m.oid, json!("Studio A in")), status::OK);
        assert_eq!(label(&d, m.oid), json!("Studio A in"));
        assert_eq!(store.get("rx-1").unwrap().label.as_deref(), Some("Studio A in"));
        let mut rx = d.subscribe_changes();
        // a new default from the app doesn't move what shows: no notification
        m.set_user_label(Some("IS-04 label 2"));
        assert!(rx.try_recv().is_err());
        // an IS-13 rename notifies PropertyChanged 1p6
        nmos_annotation::set_label(&store, "rx-1", Some("Renamed")).unwrap();
        d.relabel();
        let c = rx.try_recv().unwrap();
        assert_eq!((c.oid, c.property, c.value), (m.oid, (1, 6), json!("Renamed")));
        assert!(rx.try_recv().is_err(), "one notification");
        // a reset: the app's label again
        assert_eq!(set(&d, m.oid, Value::Null), status::OK);
        assert_eq!(label(&d, m.oid), json!("IS-04 label 2"));
        assert_eq!(set(&d, m.oid, json!(3)), status::PARAMETER_ERROR);
        assert_eq!(set(&d, m.oid, json!("x".repeat(nmos_annotation::MAX_LABEL + 1))), status::PARAMETER_ERROR);
    }

    #[test]
    fn an_object_without_touchpoint_keeps_its_label_by_role_path_across_a_re_add() {
        let dir = std::env::temp_dir().join(format!("nmos-ncp-ann-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d = device();
        let x = d.add_matrix("xy", "App name", None, None);
        d.set_annotations(Arc::new(Store::open(&dir).unwrap()), None);
        assert_eq!(label(&d, x.oid), json!("App name"));
        assert_eq!(set(&d, x.oid, json!("Operator name")), status::OK);
        // the app restarts: same role, its own label again, the stored one wins
        let d2 = device();
        let x2 = d2.add_matrix("xy", "App name", None, None);
        let store2 = Arc::new(Store::open(&dir).unwrap());
        assert_eq!(store2.object_label("root/xy").as_deref(), Some("Operator name"));
        d2.set_annotations(store2, None);
        assert_eq!(label(&d2, x2.oid), json!("Operator name"));
        let members = d2.invoke(ROOT_OID, (2, 1), &json!({ "recurse": false })).value.unwrap();
        assert!(members.as_array().unwrap().iter().any(|m| m["userLabel"] == "Operator name"), "the descriptor too");
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct Owns;
    impl LabelOwner for Owns {
        fn owns(&self, kind: &str, id: &str) -> bool {
            kind == "receiver" && id == "rx-2"
        }
        fn rename(&self, _: &str, _: &str, _: String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn an_owned_resources_label_is_the_apps_and_read_only() {
        let d = device();
        let store = Arc::new(Store::in_memory());
        nmos_annotation::set_label(&store, "rx-2", Some("stale")).unwrap();
        let m = d.add_plain_monitor(Kind::Receiver, "slot-4", "rx-2");
        m.set_user_label(Some("Config name"));
        d.set_annotations(store, Some(Arc::new(Owns)));
        assert_eq!(label(&d, m.oid), json!("Config name"));
        assert_eq!(set(&d, m.oid, json!("x")), status::READONLY);
    }

    #[test]
    fn without_a_store_the_label_lives_in_memory_as_before() {
        let d = device();
        let x = d.add_matrix("xy", "App name", None, None);
        assert_eq!(set(&d, x.oid, json!("Set")), status::OK);
        assert_eq!(label(&d, x.oid), json!("Set"));
    }
}
