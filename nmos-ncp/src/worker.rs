//! Application objects with settable properties, in nested blocks: a block under the root or under
//! another block ([`Ncp::add_block`]), and a worker of any class the registry knows
//! ([`Ncp::add_worker`]) whose property Set (NcObject 1m2) goes to the application's own
//! [`PropertySetFn`] instead of the generic store. Mordor Audio's `MaStrip`, `MaSubmixer` and
//! `MaListenOutput` (1.2.0.6-8, a mixer's strips) use it: a Set there moves a fader through the
//! mixer's own control path, so every other client of the mixer sees it, and the mixer's state
//! stays the truth ([`Worker::publish`] echoes what the mixer did).
//!
//! Before the application is asked, the library checks the Set against the property's descriptor:
//! - no such property: 502; read only (`isReadOnly`): 405;
//! - the value's type (`NcBoolean`, the number types, `NcString`; `null` only where `isNullable`, an
//!   array only where `isSequence`): else 417, also for a number that is not finite or not an
//!   integer where one is wanted;
//! - the number constraints, first found wins: the object's `runtimePropertyConstraints` (1p8) for
//!   that property ([`Worker::set_constraints`]), the property descriptor's `constraints`, the
//!   datatype's: outside `minimum`..`maximum`, 417 (`step` is a hint for controllers, not checked).
//!
//! The application then answers with its own status (`405` for a property the object does not
//! offer, `423` locked, `404` gone, ...). A worker made without a set function refuses every Set
//! (405): its properties are the application's to publish.
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::classes::{derives_from, registry};
use crate::device::{CLASS_BLOCK, MethodResult, Ncp, Object, ROOT_OID, status};
use crate::matrix::Caller;

/// One property Set for the application to decide.
#[derive(Debug, Clone, PartialEq)]
pub struct PropertySet {
    pub oid: u64,
    /// The object's role path from the root, without the root (`["m0", "strips", "ch-3"]`).
    pub role_path: Vec<String>,
    pub property: (i64, i64),
    /// The property's name in its class (`gainDb`).
    pub name: String,
    pub value: Value,
}

/// The application's answer to a property Set: `MethodResult::ok_empty()` when it applied it (and
/// published the result: [`Worker::publish`]), else an error status.
pub type PropertySetFn = Arc<dyn Fn(PropertySet, Caller) -> Pin<Box<dyn Future<Output = MethodResult> + Send>> + Send + Sync>;

/// A [`PropertySetFn`] from an async closure.
pub fn property_set_fn<F, Fut>(f: F) -> PropertySetFn
where
    F: Fn(PropertySet, Caller) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = MethodResult> + Send + 'static,
{
    Arc::new(move |s, c| Box::pin(f(s, c)))
}

/// A worker in a device; cheap to clone. Removed with [`Worker::remove`] (or with its block).
#[derive(Clone)]
pub struct Worker {
    ncp: Ncp,
    pub oid: u64,
}

fn new_object(class_id: &[i64], role: &str, owner: u64, user_label: Option<&str>) -> Object {
    Object {
        class_id: class_id.to_vec(),
        role: role.to_string(),
        owner: Some(owner),
        user_label: user_label.map(str::to_string),
        touchpoints: json!([]),
        props: Default::default(),
        members: Vec::new(),
        counters: Default::default(),
        counter_totals: Default::default(),
        matrix: None,
    }
}

impl Ncp {
    /// The member of block `owner` with this role, if any.
    pub fn find_member(&self, owner: u64, role: &str) -> Option<u64> {
        let g = self.inner.lock().unwrap();
        g.objects.get(&owner)?.members.iter().copied().find(|m| g.objects.get(m).is_some_and(|o| o.role == role))
    }

    /// Adds an object to block `owner`, its role unique there; notifies the block's members.
    /// `setter`: a worker's set function (Some(None): a worker without one), set under the same lock.
    fn add_member(&self, owner: u64, o: Object, setter: Option<Option<PropertySetFn>>) -> Result<u64, String> {
        let mut g = self.inner.lock().unwrap();
        let Some(block) = g.objects.get(&owner) else { return Err(format!("no block {owner}")) };
        if !derives_from(&block.class_id, CLASS_BLOCK) {
            return Err(format!("object {owner} is not a block"));
        }
        if block.members.iter().any(|m| g.objects.get(m).is_some_and(|x| x.role == o.role)) {
            return Err(format!("role '{}' is already in block {owner}", o.role));
        }
        let oid = g.alloc_oid();
        g.objects.insert(oid, o);
        g.objects.get_mut(&owner).unwrap().members.push(oid);
        if let Some(set) = setter {
            g.setters.insert(oid, set);
        }
        drop(g);
        self.changed(owner, (2, 2));
        Ok(oid)
    }

    /// A block (NcBlock) under `owner` (the root, [`ROOT_OID`], or another block): the nested tree MS-05-02
    /// allows, its members found with FindMembersByPath and GetMemberDescriptors(recurse).
    pub fn add_block(&self, owner: u64, role: &str, user_label: Option<&str>) -> Result<u64, String> {
        let mut o = new_object(CLASS_BLOCK, role, owner, user_label);
        o.props.insert((2, 1), json!(true)); // NcBlock.enabled
        self.add_member(owner, o, None)
    }

    /// A worker of `class_id` (a class the registry knows) under block `owner`, with its properties' first values
    /// (NcWorker.enabled true unless given). `set`: how a property Set applies (none: every Set refused, 405).
    pub fn add_worker(&self, owner: u64, class_id: &[i64], role: &str, user_label: Option<&str>, props: Vec<((i64, i64), Value)>, set: Option<PropertySetFn>) -> Result<Worker, String> {
        if registry().class(class_id).is_none() {
            return Err(format!("no class {class_id:?} in the registry"));
        }
        let mut o = new_object(class_id, role, owner, user_label);
        o.props.insert((2, 1), json!(true));
        for (p, v) in props {
            o.props.insert(p, v);
        }
        let oid = self.add_member(owner, o, Some(set))?;
        Ok(Worker { ncp: self.clone(), oid })
    }

    /// A block's (or any object's) userLabel from the application's side, notified only on a change (a submixer
    /// renamed: its block follows). False: no such object, or nothing changed.
    pub fn set_object_user_label(&self, oid: u64, label: Option<&str>) -> bool {
        self.set_user_label_internal(oid, label)
    }

    /// The role path of an object from the root (without the root's own role).
    pub(crate) fn role_path(&self, oid: u64) -> Vec<String> {
        let g = self.inner.lock().unwrap();
        let mut path = Vec::new();
        let mut at = Some(oid);
        while let Some(o) = at.and_then(|a| g.objects.get(&a)) {
            if at == Some(ROOT_OID) {
                break;
            }
            path.push(o.role.clone());
            at = o.owner;
        }
        path.reverse();
        path
    }

    /// A Set (1m2) on an object with the application's set function: checked against the descriptor, then the
    /// application's. None: the object has none (the generic store applies).
    pub(crate) async fn set_by_application(&self, oid: u64, args: &Value, caller: &Caller) -> Option<MethodResult> {
        let (set, class_id, runtime) = {
            let g = self.inner.lock().unwrap();
            let o = g.objects.get(&oid)?;
            // a worker of add_worker: its set function, or none (every Set refused)
            let set = g.setters.get(&oid)?.clone();
            (set, o.class_id.clone(), o.props.get(&(1, 8)).cloned().unwrap_or(Value::Null))
        };
        let id = |v: &Value| -> Option<(i64, i64)> { Some((v["level"].as_i64()?, v["index"].as_i64()?)) };
        let Some(p) = id(&args["id"]) else { return Some(MethodResult::err(status::PARAMETER_ERROR, "Set: no property id")) };
        let Some(desc) = registry().property(&class_id, p.0, p.1) else {
            return Some(MethodResult::err(status::PROPERTY_NOT_IMPLEMENTED, format!("no property {}p{}", p.0, p.1)));
        };
        let name = desc["name"].as_str().unwrap_or("?").to_string();
        if desc["isReadOnly"].as_bool().unwrap_or(true) {
            return Some(MethodResult::err(status::READONLY, format!("{name} is read only")));
        }
        let Some(set) = set else { return Some(MethodResult::err(status::READONLY, format!("{name} is not settable on this object"))) };
        let value = args["value"].clone();
        if let Err(e) = check_value(desc, &runtime, p, &value) {
            return Some(MethodResult::err(status::PARAMETER_ERROR, format!("{name}: {e}")));
        }
        let req = PropertySet { oid, role_path: self.role_path(oid), property: p, name, value };
        Some(set(req, caller.clone()).await)
    }
}

/// The number constraints of a property: the object's runtime ones, the descriptor's, the datatype's.
fn number_constraints<'a>(desc: &'a Value, runtime: &'a Value, p: (i64, i64)) -> Option<(Option<f64>, Option<f64>)> {
    let pick = |c: &Value| -> Option<(Option<f64>, Option<f64>)> {
        let (min, max) = (c["minimum"].as_f64(), c["maximum"].as_f64());
        (min.is_some() || max.is_some()).then_some((min, max))
    };
    if let Some(r) = runtime.as_array().and_then(|a| a.iter().find(|c| c["propertyId"]["level"] == p.0 && c["propertyId"]["index"] == p.1)) {
        if let Some(x) = pick(r) {
            return Some(x);
        }
    }
    if let Some(x) = pick(&desc["constraints"]) {
        return Some(x);
    }
    let t = desc["typeName"].as_str()?;
    pick(&registry().datatype_descriptor(t, false)?["constraints"])
}

/// A Set's value against the property's type, nullability, sequence and number constraints.
fn check_value(desc: &Value, runtime: &Value, p: (i64, i64), value: &Value) -> Result<(), String> {
    if value.is_null() {
        return if desc["isNullable"].as_bool().unwrap_or(false) { Ok(()) } else { Err("may not be null".into()) };
    }
    let items: Vec<&Value> = if desc["isSequence"].as_bool().unwrap_or(false) {
        value.as_array().ok_or("a sequence")?.iter().collect()
    } else {
        vec![value]
    };
    let t = desc["typeName"].as_str().unwrap_or("");
    let range = number_constraints(desc, runtime, p);
    for v in items {
        match t {
            "NcBoolean" => {
                v.as_bool().ok_or("true or false")?;
            }
            "NcString" => {
                v.as_str().ok_or("a string")?;
            }
            "NcFloat32" | "NcFloat64" | "NcInt16" | "NcInt32" | "NcInt64" | "NcUint16" | "NcUint32" | "NcUint64" => {
                let x = v.as_f64().filter(|x| x.is_finite()).ok_or("a finite number")?;
                let integer = !t.starts_with("NcFloat");
                if integer && x.fract() != 0.0 {
                    return Err("an integer".into());
                }
                if t.starts_with("NcUint") && x < 0.0 {
                    return Err("not negative".into());
                }
                if let Some((min, max)) = range {
                    if min.is_some_and(|m| x < m) || max.is_some_and(|m| x > m) {
                        return Err(format!("{x} outside {}..{}", min.map_or("".into(), |m| m.to_string()), max.map_or("".into(), |m| m.to_string())));
                    }
                }
            }
            // a struct or an enum: the application's to check
            _ => {}
        }
    }
    Ok(())
}

impl Worker {
    /// Publishes a property's value from the application's side: stored and notified only when it really changed.
    /// True when it changed.
    pub fn publish(&self, property: (i64, i64), value: Value) -> bool {
        self.ncp.set_internal(self.oid, property, value)
    }

    /// A property's value as last published.
    pub fn get(&self, property: (i64, i64)) -> Option<Value> {
        self.ncp.get_internal(self.oid, property)
    }

    /// The object's userLabel (NcObject 1p6), notified only on a change.
    pub fn set_user_label(&self, label: Option<&str>) -> bool {
        self.ncp.set_user_label_internal(self.oid, label)
    }

    /// The object's `runtimePropertyConstraints` (NcObject 1p8): `NcPropertyConstraintsNumber` items
    /// (`{"propertyId": {"level", "index"}, "defaultValue", "minimum", "maximum", "step"}`); a Set is checked
    /// against them before the descriptor's.
    pub fn set_constraints(&self, constraints: Vec<Value>) -> bool {
        self.ncp.set_internal(self.oid, (1, 8), json!(constraints))
    }

    /// Removes the worker from its block.
    pub fn remove(self) {
        self.ncp.remove_object(self.oid);
    }
}

/// A number constraint for [`Worker::set_constraints`].
pub fn number_constraint(property: (i64, i64), minimum: Option<f64>, maximum: Option<f64>, step: Option<f64>) -> Value {
    json!({
        "propertyId": { "level": property.0, "index": property.1 },
        "defaultValue": null, "minimum": minimum, "maximum": maximum, "step": step,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DeviceInfo;
    use std::sync::Mutex;

    const STRIP: &[i64] = &[1, 2, 0, 6];
    const GAIN: (i64, i64) = (3, 6);

    fn device() -> Ncp {
        Ncp::new(DeviceInfo {
            manufacturer: "Mordor Audio".into(),
            product: "test".into(),
            product_key: "test".into(),
            revision: "0".into(),
            serial: "1".into(),
            device_name: "dev".into(),
        })
    }

    fn set_args(p: (i64, i64), v: Value) -> Value {
        json!({ "id": { "level": p.0, "index": p.1 }, "value": v })
    }

    /// m0 / strips / ch-3, its Sets recorded and applied (published) by the "application".
    fn strip(ncp: &Ncp) -> (Worker, Arc<Mutex<Vec<PropertySet>>>) {
        let m0 = ncp.add_block(ROOT_OID, "m0", Some("Main")).unwrap();
        let strips = ncp.add_block(m0, "strips", None).unwrap();
        let seen: Arc<Mutex<Vec<PropertySet>>> = Arc::default();
        let slot: Arc<Mutex<Option<Worker>>> = Arc::default();
        let (s, w) = (seen.clone(), slot.clone());
        let set = property_set_fn(move |req: PropertySet, _c: Caller| {
            let (s, w) = (s.clone(), w.clone());
            async move {
                s.lock().unwrap().push(req.clone());
                if req.name == "cue" {
                    return MethodResult::err(status::LOCKED, "cue locked by facility");
                }
                if let Some(w) = w.lock().unwrap().as_ref() {
                    w.publish(req.property, req.value.clone());
                }
                MethodResult::ok_empty()
            }
        });
        let worker = ncp.add_worker(strips, STRIP, "ch-3", Some("HD"), vec![((3, 4), json!("HD")), (GAIN, json!(-6.0))], Some(set)).unwrap();
        *slot.lock().unwrap() = Some(worker.clone());
        (worker, seen)
    }

    #[tokio::test]
    async fn nested_blocks_list_and_find_their_members() {
        let ncp = device();
        let (w, _) = strip(&ncp);
        let all = ncp.invoke(ROOT_OID, (2, 1), &json!({ "recurse": true })).value.unwrap();
        let roles: Vec<&str> = all.as_array().unwrap().iter().map(|d| d["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["DeviceManager", "ClassManager", "m0", "strips", "ch-3"]);
        let found = ncp.invoke(ROOT_OID, (2, 2), &json!({ "path": ["m0", "strips", "ch-3"] })).value.unwrap();
        assert_eq!(found[0]["oid"], json!(w.oid));
        assert_eq!(found[0]["classId"], json!(STRIP));
        assert_eq!(ncp.role_path(w.oid), ["m0", "strips", "ch-3"]);
        let by_class = ncp.invoke(ROOT_OID, (2, 4), &json!({ "classId": STRIP, "recurse": true })).value.unwrap();
        assert_eq!(by_class.as_array().unwrap().len(), 1);
        let m0 = ncp.find_member(ROOT_OID, "m0").unwrap();
        assert!(ncp.set_object_user_label(m0, Some("Studio")));
        assert!(!ncp.set_object_user_label(m0, Some("Studio")), "no change, no notification");
        assert_eq!(ncp.invoke(m0, (1, 1), &json!({ "id": { "level": 1, "index": 6 } })).value, Some(json!("Studio")));
        // a role is unique in its block, not in the device
        assert!(ncp.add_block(m0, "strips", None).is_err());
        assert!(ncp.add_block(ROOT_OID, "strips", None).is_ok());
        assert!(ncp.add_worker(w.oid, STRIP, "x", None, vec![], None).is_err(), "a worker is not a block");
        assert!(ncp.add_worker(m0, &[1, 2, 0, 99], "x", None, vec![], None).is_err(), "unknown class");
    }

    #[tokio::test]
    async fn a_set_is_checked_then_the_applications() {
        let ncp = device();
        let (w, seen) = strip(&ncp);
        let who = Caller::default();
        let r = ncp.invoke_async(w.oid, (1, 2), &who, &set_args(GAIN, json!(-12.3))).await;
        assert_eq!(r.status, 200, "{r:?}");
        assert_eq!(w.get(GAIN), Some(json!(-12.3)));
        {
            let s = seen.lock().unwrap();
            assert_eq!(s.len(), 1);
            assert_eq!(s[0].role_path, ["m0", "strips", "ch-3"]);
            assert_eq!((s[0].name.as_str(), s[0].property), ("gainDb", GAIN));
        }
        // read only: the descriptor's
        assert_eq!(ncp.invoke_async(w.oid, (1, 2), &who, &set_args((3, 1), json!(1))).await.status, status::READONLY);
        assert_eq!(ncp.invoke_async(w.oid, (1, 2), &who, &set_args((3, 12), json!(0))).await.status, status::READONLY);
        // wrong type, not finite, out of the class range (-128..12)
        for bad in [json!("loud"), json!(true), json!(12.5), json!(-200)] {
            assert_eq!(ncp.invoke_async(w.oid, (1, 2), &who, &set_args(GAIN, bad.clone())).await.status, status::PARAMETER_ERROR, "{bad}");
        }
        assert_eq!(ncp.invoke_async(w.oid, (1, 2), &who, &set_args((3, 8), json!(1))).await.status, status::PARAMETER_ERROR, "mute is a boolean");
        assert_eq!(ncp.invoke_async(w.oid, (1, 2), &who, &set_args((9, 9), json!(1))).await.status, status::PROPERTY_NOT_IMPLEMENTED);
        assert_eq!(seen.lock().unwrap().len(), 1, "none of these reached the application");
        // the application's own refusal comes back as it is
        let r = ncp.invoke_async(w.oid, (1, 2), &who, &set_args((3, 9), json!(true))).await;
        assert_eq!((r.status, r.error.as_deref()), (status::LOCKED, Some("cue locked by facility")));
        // null where nullable reaches it (the application decides)
        assert_eq!(ncp.invoke_async(w.oid, (1, 2), &who, &set_args((3, 10), Value::Null)).await.status, 200);
        // never the generic store, also not through the sync invoke
        assert_eq!(ncp.invoke(w.oid, (1, 2), &set_args(GAIN, json!(0.0))).status, status::READONLY);
        assert_eq!(w.get(GAIN), Some(json!(-12.3)));
    }

    #[tokio::test]
    async fn runtime_constraints_come_first_and_are_read_back() {
        let ncp = device();
        let (w, _) = strip(&ncp);
        let who = Caller::default();
        assert_eq!(ncp.invoke(w.oid, (1, 1), &json!({ "id": { "level": 1, "index": 8 } })).value, Some(json!([])));
        w.set_constraints(vec![number_constraint(GAIN, Some(-60.0), Some(6.0), Some(0.5))]);
        let read = ncp.invoke(w.oid, (1, 1), &json!({ "id": { "level": 1, "index": 8 } })).value.unwrap();
        assert_eq!(read[0]["maximum"], json!(6.0));
        assert_eq!(ncp.invoke_async(w.oid, (1, 2), &who, &set_args(GAIN, json!(10.0))).await.status, status::PARAMETER_ERROR);
        assert_eq!(ncp.invoke_async(w.oid, (1, 2), &who, &set_args(GAIN, json!(6.0))).await.status, 200);
        // the class descriptor carries the default range
        let d = crate::classes::registry().property(STRIP, 3, 6).unwrap();
        assert_eq!((d["constraints"]["minimum"].as_f64(), d["constraints"]["maximum"].as_f64()), (Some(-128.0), Some(12.0)));
    }

    #[tokio::test]
    async fn a_worker_without_a_set_function_refuses_every_set() {
        let ncp = device();
        let m0 = ncp.add_block(ROOT_OID, "m0", None).unwrap();
        let w = ncp.add_worker(m0, STRIP, "bus-0", None, vec![], None).unwrap();
        let r = ncp.invoke_async(w.oid, (1, 2), &Caller::default(), &set_args(GAIN, json!(0.0))).await;
        assert_eq!(r.status, status::READONLY);
        // a property the class has but the application never published reads null
        assert_eq!(ncp.invoke(w.oid, (1, 1), &json!({ "id": { "level": 3, "index": 6 } })).value, Some(Value::Null));
        assert_eq!(ncp.invoke(w.oid, (1, 1), &json!({ "id": { "level": 2, "index": 1 } })).value, Some(json!(true)), "enabled");
    }

    #[tokio::test]
    async fn removing_a_block_removes_its_members_and_notifies_its_owner() {
        let ncp = device();
        let (w, _) = strip(&ncp);
        let m0 = ncp.find_member(ROOT_OID, "m0").unwrap();
        let strips = ncp.find_member(m0, "strips").unwrap();
        let mut rx = ncp.subscribe_changes();
        // one strip: its block's members change, nothing else
        let other = ncp.add_worker(strips, STRIP, "ch-4", None, vec![], None).unwrap();
        let c = rx.try_recv().unwrap();
        assert_eq!((c.oid, c.property), (strips, (2, 2)));
        other.remove();
        let c = rx.try_recv().unwrap();
        assert_eq!((c.oid, c.property), (strips, (2, 2)));
        assert!(rx.try_recv().is_err());
        assert_eq!(ncp.invoke(w.oid, (1, 1), &json!({ "id": { "level": 1, "index": 5 } })).value, Some(json!("ch-3")));
        // the whole submixer
        ncp.remove_object(m0);
        let c = rx.try_recv().unwrap();
        assert_eq!((c.oid, c.property), (ROOT_OID, (2, 2)));
        for oid in [m0, strips, w.oid] {
            assert_eq!(ncp.invoke(oid, (1, 1), &json!({ "id": { "level": 1, "index": 5 } })).status, status::BAD_OID);
        }
        assert!(ncp.inner.lock().unwrap().setters.is_empty());
        let r = ncp.invoke_async(w.oid, (1, 2), &Caller::default(), &set_args(GAIN, json!(0.0))).await;
        assert_eq!(r.status, status::BAD_OID);
        // the managers stay
        ncp.remove_object(crate::device::CLASS_MANAGER_OID);
        assert_eq!(ncp.invoke(crate::device::CLASS_MANAGER_OID, (1, 1), &json!({ "id": { "level": 1, "index": 5 } })).status, 200);
    }

    #[test]
    fn the_submixer_classes_name_only_known_types() {
        let r = crate::classes::registry();
        for (id, name) in [(vec![1, 2, 0, 6], "MaStrip"), (vec![1, 2, 0, 7], "MaSubmixer"), (vec![1, 2, 0, 8], "MaListenOutput")] {
            let d = r.class_descriptor(&id, true).unwrap();
            assert_eq!(d["name"], name);
            for p in d["properties"].as_array().unwrap() {
                let t = p["typeName"].as_str().unwrap_or("");
                assert!(t.is_empty() || r.datatype_descriptor(t, false).is_some(), "{name} {}: {t} unknown", p["name"]);
            }
            assert!(derives_from(&id, crate::device::CLASS_WORKER));
        }
        for t in ["MaStripSource", "MaCategoryTag", "MaSubmixerSection"] {
            for f in r.datatype_descriptor(t, true).unwrap()["fields"].as_array().unwrap() {
                assert!(r.datatype_descriptor(f["typeName"].as_str().unwrap(), false).is_some(), "{t}.{}", f["name"]);
            }
        }
        assert_eq!(r.datatype_descriptor("MaStripKind", false).unwrap()["items"][2]["name"], "Bus");
    }
}
