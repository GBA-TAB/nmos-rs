//! An IS-12 device: its objects (the root block, the device and class managers, one monitor per
//! receiver / sender), the MS-05-02 methods on them, and the property-changed notifications its
//! sessions subscribe to.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::classes::{derives_from, registry};

pub const ROOT_OID: u64 = 1;
pub const DEVICE_MANAGER_OID: u64 = 2;
pub const CLASS_MANAGER_OID: u64 = 3;

pub const CLASS_BLOCK: &[i64] = &[1, 1];
pub const CLASS_DEVICE_MANAGER: &[i64] = &[1, 3, 1];
pub const CLASS_CLASS_MANAGER: &[i64] = &[1, 3, 2];
pub const CLASS_STATUS_MONITOR: &[i64] = &[1, 2, 2];
pub const CLASS_RECEIVER_MONITOR: &[i64] = &[1, 2, 2, 1];
pub const CLASS_SENDER_MONITOR: &[i64] = &[1, 2, 2, 2];
pub const CLASS_WORKER: &[i64] = &[1, 2];
/// Mordor Audio's crosspoint matrix (spec/vendor, matrix.rs).
pub const CLASS_MATRIX: &[i64] = &[1, 2, 0, 1];
/// Mordor Audio's monitors with per-channel audio presence and peaks (spec/vendor).
pub const CLASS_AUDIO_RECEIVER_MONITOR: &[i64] = &[1, 2, 2, 1, 0, 1];
pub const CLASS_AUDIO_SENDER_MONITOR: &[i64] = &[1, 2, 2, 2, 0, 1];
/// W-983 E4: a monitor for a stream that isn't audio, with foreignClock (5p7) only.
pub const CLASS_STREAM_RECEIVER_MONITOR: &[i64] = &[1, 2, 2, 1, 0, 2];
pub const CLASS_STREAM_SENDER_MONITOR: &[i64] = &[1, 2, 2, 2, 0, 2];

/// `NcMethodStatus`.
pub mod status {
    pub const OK: u16 = 200;
    pub const BAD_COMMAND_FORMAT: u16 = 400;
    pub const UNAUTHORIZED: u16 = 401;
    pub const BAD_OID: u16 = 404;
    pub const READONLY: u16 = 405;
    pub const INDEX_OUT_OF_BOUNDS: u16 = 414;
    pub const CONFLICT: u16 = 409;
    pub const PARAMETER_ERROR: u16 = 417;
    pub const LOCKED: u16 = 423;
    pub const DEVICE_ERROR: u16 = 500;
    pub const METHOD_NOT_IMPLEMENTED: u16 = 501;
    pub const PROPERTY_NOT_IMPLEMENTED: u16 = 502;
}

/// A method's result (`NcMethodResult` and its derivatives).
#[derive(Debug, Clone, PartialEq)]
pub struct MethodResult {
    pub status: u16,
    pub value: Option<Value>,
    pub error: Option<String>,
}

impl MethodResult {
    pub fn ok(value: Value) -> Self {
        MethodResult { status: status::OK, value: Some(value), error: None }
    }
    pub fn ok_empty() -> Self {
        MethodResult { status: status::OK, value: None, error: None }
    }
    pub fn err(status: u16, msg: impl Into<String>) -> Self {
        MethodResult { status, value: None, error: Some(msg.into()) }
    }
    pub fn to_json(&self) -> Value {
        let mut v = json!({ "status": self.status });
        if let Some(x) = &self.value {
            v["value"] = x.clone();
        }
        if let Some(e) = &self.error {
            v["errorMessage"] = json!(e);
        }
        v
    }
}

/// A property changed (`PropertyChanged`, event 1e1), or another event of the object (`event`
/// not 1e1: `value` is its whole eventData), for the sessions subscribed to its object.
#[derive(Debug, Clone)]
pub struct Change {
    pub oid: u64,
    pub property: (i64, i64),
    pub value: Value,
    pub event: (i64, i64),
    /// A `PropertyChanged` of one item of a sequence property (`SequenceItemChanged`, changeType 2): its
    /// index, and `value` is that item ([`crate::Worker::publish_item`]). None: the whole value (ValueChanged).
    pub sequence_item: Option<u64>,
}

pub const PROPERTY_CHANGED: (i64, i64) = (1, 1);

/// What a device says about itself (NcDeviceManager).
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub manufacturer: String,
    pub product: String,
    pub product_key: String,
    pub revision: String,
    pub serial: String,
    pub device_name: String,
}

pub(crate) struct Object {
    pub class_id: Vec<i64>,
    pub role: String,
    pub owner: Option<u64>,
    pub user_label: Option<String>,
    pub touchpoints: Value,
    pub props: BTreeMap<(i64, i64), Value>,
    /// A block's members, in order.
    pub members: Vec<u64>,
    /// A monitor's counter methods' current answers, by method id.
    pub counters: BTreeMap<(i64, i64), Vec<Value>>,
    /// Per counter (`<method level>.<index>:<name>`): the application's last running total and
    /// the total at the last ResetCountersAndMessages. The counters published are relative to it,
    /// so a reset zeroes them even though the application keeps passing its running totals.
    pub counter_totals: BTreeMap<String, (u64, u64)>,
    /// A matrix's control and its last published state (matrix.rs).
    pub matrix: Option<crate::matrix::Slot>,
}

pub(crate) struct Inner {
    pub objects: BTreeMap<u64, Object>,
    pub(crate) next_oid: u64,
    /// The device's health object (health.rs), once there is a monitor.
    pub health: Option<u64>,
    /// The function's own device state ([`Ncp::set_device_state`], C-HLTH-9): the health
    /// object's overallStatus once set, whatever the monitors say.
    pub device_state: Option<u8>,
    /// Edge ports' leases (edge.rs), by port oid: never in a property (the token is the caller's proof).
    pub(crate) edge: BTreeMap<u64, crate::edge::Lease>,
    /// Panel faders' and meters' write functions and summary clocks (panel.rs), by oid.
    pub(crate) panels: BTreeMap<u64, crate::panel::Slot>,
    /// The app's IS-13 store, once linked ([`Ncp::set_annotations`], annotation.rs).
    pub(crate) annotations: Option<crate::annotation::Annotations>,
    /// The workers of [`Ncp::add_worker`] (worker.rs), by oid: how a property Set applies (None: refused).
    pub(crate) setters: BTreeMap<u64, Option<crate::worker::PropertySetFn>>,
    /// The workers' own methods (worker.rs, [`crate::Worker::set_method_fn`]), by oid.
    pub(crate) methods: BTreeMap<u64, crate::worker::MethodFn>,
    /// The IS-12 sessions' counters (ws.rs, [`Ncp::session_stats`]).
    pub(crate) sessions: SessionStats,
}

/// The device's IS-12 sessions so far ([`Ncp::session_stats`]): a load test counts the sessions that fell
/// behind the changes and were closed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionStats {
    /// Sessions opened (each one's id in the log is its number here, from 1).
    pub opened: u64,
    /// Sessions closed because they lagged behind the notifications.
    pub lag_closes: u64,
    /// Sessions closed because a write to their socket took longer than [`crate::ws::WRITE_TIMEOUT`] (a
    /// controller that stopped reading). Counted apart from `lag_closes`.
    pub write_timeouts: u64,
}

impl Inner {
    /// The next free oid: skips oids an object took by number ([`Ncp::add_edge_port_at`]), so a fixed oid and the
    /// counter never collide.
    pub(crate) fn alloc_oid(&mut self) -> u64 {
        while self.objects.contains_key(&self.next_oid) {
            self.next_oid += 1;
        }
        let oid = self.next_oid;
        self.next_oid += 1;
        oid
    }
}

/// The device's model, shared by the application (which feeds its monitors) and the control
/// sessions (which read it). Cheap to clone.
#[derive(Clone)]
pub struct Ncp {
    pub(crate) inner: Arc<Mutex<Inner>>,
    pub(crate) changes: broadcast::Sender<Change>,
}

fn obj(class_id: &[i64], role: &str, owner: Option<u64>) -> Object {
    Object {
        class_id: class_id.to_vec(),
        role: role.to_string(),
        owner,
        user_label: None,
        touchpoints: json!([]),
        props: BTreeMap::new(),
        members: Vec::new(),
        counters: BTreeMap::new(),
        counter_totals: BTreeMap::new(),
        matrix: None,
    }
}

impl Ncp {
    /// The IS-12 sessions' counters so far (opened, closed for lagging, closed for a write timeout).
    pub fn session_stats(&self) -> SessionStats {
        self.inner.lock().unwrap().sessions
    }

    /// A session closed because a write timed out; the device's count of them now.
    pub(crate) fn session_write_timed_out(&self) -> u64 {
        let mut g = self.inner.lock().unwrap();
        g.sessions.write_timeouts += 1;
        g.sessions.write_timeouts
    }

    /// A new IS-12 session's id (1, 2, ...).
    pub(crate) fn session_opened(&self) -> u64 {
        let mut g = self.inner.lock().unwrap();
        g.sessions.opened += 1;
        g.sessions.opened
    }

    /// A session closed for lagging; the device's count of them now.
    pub(crate) fn session_lag_closed(&self) -> u64 {
        let mut g = self.inner.lock().unwrap();
        g.sessions.lag_closes += 1;
        g.sessions.lag_closes
    }

    pub fn new(info: DeviceInfo) -> Self {
        let mut objects = BTreeMap::new();
        let mut root = obj(CLASS_BLOCK, "root", None);
        root.members = vec![DEVICE_MANAGER_OID, CLASS_MANAGER_OID];
        objects.insert(ROOT_OID, root);
        let mut dm = obj(CLASS_DEVICE_MANAGER, "DeviceManager", Some(ROOT_OID));
        for (index, v) in [
            (1, json!("v1.0.0")),
            (2, json!({ "name": info.manufacturer, "organizationId": null, "website": null })),
            (
                3,
                json!({ "name": info.product, "key": info.product_key, "revisionLevel": info.revision,
                        "brandName": null, "uuid": null, "description": null }),
            ),
            (4, json!(info.serial)),
            (5, Value::Null),
            (6, json!(info.device_name)),
            (7, Value::Null),
            (8, json!({ "generic": 1, "deviceSpecificDetails": null })),
            (9, json!(0)),
            (10, Value::Null),
        ] {
            dm.props.insert((3, index), v);
        }
        objects.insert(DEVICE_MANAGER_OID, dm);
        objects.insert(CLASS_MANAGER_OID, obj(CLASS_CLASS_MANAGER, "ClassManager", Some(ROOT_OID)));
        let (changes, _) = broadcast::channel(1024);
        Ncp { inner: Arc::new(Mutex::new(Inner { objects, next_oid: 4, health: None, device_state: None, edge: BTreeMap::new(), panels: BTreeMap::new(), annotations: None, setters: BTreeMap::new(), methods: BTreeMap::new(), sessions: SessionStats::default() })), changes }
    }

    pub fn subscribe_changes(&self) -> broadcast::Receiver<Change> {
        self.changes.subscribe()
    }

    /// Adds an object to the root block; returns its oid.
    pub(crate) fn add_object(&self, mut o: Object) -> u64 {
        let mut g = self.inner.lock().unwrap();
        let oid = g.alloc_oid();
        o.owner = Some(ROOT_OID);
        g.objects.insert(oid, o);
        g.objects.get_mut(&ROOT_OID).unwrap().members.push(oid);
        drop(g);
        self.changed(ROOT_OID, (2, 2));
        oid
    }

    /// Removes an object from its block (the root or a nested one); a block goes with every member in it.
    pub fn remove_object(&self, oid: u64) {
        if oid <= CLASS_MANAGER_OID {
            return;
        }
        let mut g = self.inner.lock().unwrap();
        let Some(o) = g.objects.remove(&oid) else { return };
        let owner = o.owner.unwrap_or(ROOT_OID);
        if let Some(b) = g.objects.get_mut(&owner) {
            b.members.retain(|m| *m != oid);
        }
        g.setters.remove(&oid);
        g.methods.remove(&oid);
        g.panels.remove(&oid);
        let mut inside = o.members;
        while let Some(m) = inside.pop() {
            g.setters.remove(&m);
            g.methods.remove(&m);
            g.edge.remove(&m);
            g.panels.remove(&m);
            if let Some(x) = g.objects.remove(&m) {
                inside.extend(x.members);
            }
        }
        drop(g);
        self.changed(owner, (2, 2));
    }

    /// Notifies a property's current value to the sessions subscribed to its object.
    pub(crate) fn changed(&self, oid: u64, property: (i64, i64)) {
        let g = self.inner.lock().unwrap();
        let value = get_property(&g, oid, property).value.unwrap_or(Value::Null);
        drop(g);
        if property == (1, 6) {
            self.shown(oid, &value);
        }
        let _ = self.changes.send(Change { oid, property, value, event: PROPERTY_CHANGED, sequence_item: None });
    }

    /// Records the userLabel an object was just notified with (annotation.rs: a store change notifies
    /// only what moved).
    fn shown(&self, oid: u64, value: &Value) {
        if let Some(a) = self.inner.lock().unwrap().annotations.as_mut() {
            a.shown.insert(oid, value.as_str().map(str::to_string));
        }
    }

    /// Sets an object's userLabel (NcObject 1p6) from the application's side; notifies only a real
    /// change. False when there is no such object or nothing changed.
    /// With an IS-13 store linked this is the default a stored label wins over: notified only when
    /// the label shown moves.
    pub(crate) fn set_user_label_internal(&self, oid: u64, label: Option<&str>) -> bool {
        let mut g = self.inner.lock().unwrap();
        let before = crate::annotation::label_of(&g, oid);
        let Some(o) = g.objects.get_mut(&oid) else { return false };
        if o.user_label.as_deref() == label {
            return false;
        }
        o.user_label = label.map(str::to_string);
        let now = crate::annotation::label_of(&g, oid);
        drop(g);
        if now != before {
            self.changed(oid, (1, 6));
        }
        true
    }

    /// Sets a property from the application's side; notifies only a real change.
    pub(crate) fn set_internal(&self, oid: u64, property: (i64, i64), value: Value) -> bool {
        let mut g = self.inner.lock().unwrap();
        let Some(o) = g.objects.get_mut(&oid) else { return false };
        if o.props.get(&property) == Some(&value) {
            return false;
        }
        o.props.insert(property, value.clone());
        drop(g);
        let _ = self.changes.send(Change { oid, property, value, event: PROPERTY_CHANGED, sequence_item: None });
        true
    }

    pub(crate) fn get_internal(&self, oid: u64, property: (i64, i64)) -> Option<Value> {
        self.inner.lock().unwrap().objects.get(&oid)?.props.get(&property).cloned()
    }

    /// Whether a method only reads (its class's descriptor names it `Get*` or `Find*`), so a session that may not
    /// write may still call it (C-CTL-6, [`crate::writers`]). An unknown object counts as a read (it gets its own
    /// 404); a method the registry has no descriptor for on a known object does not (fail closed: a non-writer gets 401).
    pub fn is_read_method(&self, oid: u64, method: (i64, i64)) -> bool {
        let class_id = { self.inner.lock().unwrap().objects.get(&oid).map(|o| o.class_id.clone()) };
        let Some(class_id) = class_id else { return true };
        match registry().method(&class_id, method.0, method.1).and_then(|m| m["name"].as_str()) {
            Some(name) => name.starts_with("Get") || name.starts_with("Find"),
            None => false,
        }
    }

    /// Invokes a method for a session's caller, waiting for the application where it decides (a
    /// matrix's `SetPoints`).
    pub async fn invoke_async(&self, oid: u64, method: (i64, i64), caller: &crate::matrix::Caller, args: &Value) -> MethodResult {
        if caller.is_read_only() && !self.is_read_method(oid, method) {
            return MethodResult::err(status::UNAUTHORIZED, format!("method {}m{}: this session is read only", method.0, method.1));
        }
        // a worker's property Set goes to the application (worker.rs)
        if method == (1, 2) {
            if let Some(r) = self.set_by_application(oid, args, caller).await {
                return r;
            }
        }
        // a worker's own methods (level 3 and up) go to the application (worker.rs)
        if method.0 >= 3 {
            if let Some(r) = self.call_application(oid, method, args, caller).await {
                return r;
            }
        }
        if method == (3, 2) {
            let set = {
                let g = self.inner.lock().unwrap();
                g.objects.get(&oid).filter(|o| derives_from(&o.class_id, CLASS_MATRIX)).map(|o| o.matrix.as_ref().and_then(|m| m.set.clone()))
            };
            if let Some(set) = set {
                return crate::matrix::set_points(self, oid, set, args, caller).await;
            }
        }
        self.invoke(oid, method, args)
    }

    /// Invokes a method (`oid`, `methodId`, `arguments`): the IS-12 command.
    pub fn invoke(&self, oid: u64, method: (i64, i64), args: &Value) -> MethodResult {
        let mut g = self.inner.lock().unwrap();
        let Some(class_id) = g.objects.get(&oid).map(|o| o.class_id.clone()) else {
            return MethodResult::err(status::BAD_OID, format!("no object {oid}"));
        };
        let r = registry();
        if r.method(&class_id, method.0, method.1).is_none() {
            return MethodResult::err(status::METHOD_NOT_IMPLEMENTED, format!("no method {}m{}", method.0, method.1));
        }
        let id = |v: &Value| -> Option<(i64, i64)> { Some((v["level"].as_i64()?, v["index"].as_i64()?)) };
        match method {
            // NcObject
            (1, 1) => match id(&args["id"]) {
                Some(p) => get_property(&g, oid, p),
                None => MethodResult::err(status::PARAMETER_ERROR, "Get: no property id"),
            },
            (1, 2) => {
                let Some(p) = id(&args["id"]) else { return MethodResult::err(status::PARAMETER_ERROR, "Set: no property id") };
                // a worker's Set is the application's (worker.rs): only through invoke_async, never the store
                if g.setters.contains_key(&oid) {
                    return MethodResult::err(status::READONLY, "this object's properties are set by the application (invoke_async)");
                }
                let res = set_property(&mut g, oid, p, args["value"].clone());
                drop(g);
                if res.status == status::OK {
                    self.changed(oid, p);
                }
                res
            }
            (1, 3) | (1, 7) => {
                let Some(p) = id(&args["id"]) else { return MethodResult::err(status::PARAMETER_ERROR, "no property id") };
                let v = get_property(&g, oid, p);
                if v.status != status::OK {
                    return v;
                }
                let Some(list) = v.value.as_ref().and_then(|x| x.as_array()) else {
                    return MethodResult::err(status::PARAMETER_ERROR, "not a sequence property");
                };
                if method == (1, 7) {
                    return MethodResult::ok(json!(list.len()));
                }
                match args["index"].as_u64().and_then(|i| list.get(i as usize)) {
                    Some(item) => MethodResult::ok(item.clone()),
                    None => MethodResult::err(status::INDEX_OUT_OF_BOUNDS, "no such index"),
                }
            }
            (1, 4) | (1, 5) | (1, 6) => MethodResult::err(status::READONLY, "this device's sequences are read only"),
            // NcBlock
            (2, 1) => MethodResult::ok(json!(members(&g, oid, args["recurse"].as_bool().unwrap_or(false)))),
            (2, 2) => {
                let path: Vec<String> = args["path"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
                let mut at = oid;
                for (i, role) in path.iter().enumerate() {
                    let found = g.objects.get(&at).and_then(|b| b.members.iter().find(|m| g.objects.get(m).is_some_and(|o| &o.role == role)).copied());
                    match found {
                        Some(m) if i + 1 == path.len() => return MethodResult::ok(json!([descriptor(&g, m)])),
                        Some(m) => at = m,
                        None => return MethodResult::ok(json!([])),
                    }
                }
                MethodResult::ok(json!([]))
            }
            (2, 3) => {
                let role = args["role"].as_str().unwrap_or("");
                let case = args["caseSensitive"].as_bool().unwrap_or(false);
                let whole = args["matchWholeString"].as_bool().unwrap_or(false);
                let recurse = args["recurse"].as_bool().unwrap_or(false);
                let matches = |r: &str| {
                    let (a, b) = if case { (r.to_string(), role.to_string()) } else { (r.to_lowercase(), role.to_lowercase()) };
                    if whole { a == b } else { a.contains(&b) }
                };
                let found: Vec<Value> = members(&g, oid, recurse).into_iter().filter(|d| d["role"].as_str().is_some_and(matches)).collect();
                MethodResult::ok(json!(found))
            }
            (2, 4) => {
                let Ok(cid) = serde_json::from_value::<Vec<i64>>(args["classId"].clone()) else {
                    return MethodResult::err(status::PARAMETER_ERROR, "FindMembersByClassId: no classId");
                };
                let derived = args["includeDerived"].as_bool().unwrap_or(false);
                let recurse = args["recurse"].as_bool().unwrap_or(false);
                let found: Vec<Value> = members(&g, oid, recurse)
                    .into_iter()
                    .filter(|d| {
                        let c: Vec<i64> = serde_json::from_value(d["classId"].clone()).unwrap_or_default();
                        if derived { derives_from(&c, &cid) } else { c == cid }
                    })
                    .collect();
                MethodResult::ok(json!(found))
            }
            // NcClassManager
            (3, 1) if oid == CLASS_MANAGER_OID => {
                let Ok(cid) = serde_json::from_value::<Vec<i64>>(args["classId"].clone()) else {
                    return MethodResult::err(status::PARAMETER_ERROR, "GetControlClass: no classId");
                };
                match r.class_descriptor(&cid, args["includeInherited"].as_bool().unwrap_or(false)) {
                    Some(d) => MethodResult::ok(d),
                    None => MethodResult::err(status::PARAMETER_ERROR, format!("no class {cid:?}")),
                }
            }
            (3, 2) if oid == CLASS_MANAGER_OID => {
                let name = args["name"].as_str().unwrap_or("");
                match r.datatype_descriptor(name, args["includeInherited"].as_bool().unwrap_or(false)) {
                    Some(d) => MethodResult::ok(d),
                    None => MethodResult::err(status::PARAMETER_ERROR, format!("no datatype {name}")),
                }
            }
            // a matrix's reads (matrix.rs); SetPoints goes through invoke_async
            (3, _) if derives_from(&class_id, CLASS_MATRIX) => {
                let o = &g.objects[&oid];
                crate::matrix::read(o, method, args)
            }
            // a panel's faders and meters (panel.rs, status monitors too): the write methods, under the port's lease
            (4, _) if derives_from(&class_id, crate::panel::CLASS_PANEL_FADERS) || derives_from(&class_id, crate::panel::CLASS_PANEL_METERS) => {
                drop(g);
                crate::panel::invoke(self, oid, &class_id, method.1, args)
            }
            // an edge port's lease methods (edge.rs, MaEdgePort derives from NcStatusMonitor, so ahead of the monitors'
            // counters): not in this version, nothing changes
            (4, _) if derives_from(&class_id, crate::edge::CLASS_EDGE_PORT) => {
                drop(g);
                crate::edge::invoke(self, oid, method.1, args)
            }
            // the monitors' counters and reset (methods at level 4)
            (4, _) if derives_from(&class_id, CLASS_STATUS_MONITOR) => {
                let name = r.method(&class_id, 4, method.1).and_then(|m| m["name"].as_str()).unwrap_or("").to_string();
                let o = g.objects.get_mut(&oid).unwrap();
                if name == "ResetCountersAndMessages" {
                    o.counters.clear();
                    // from now on, each counter counts from the total it had at this reset
                    for (last, base) in o.counter_totals.values_mut() {
                        *base = *last;
                    }
                    for idx in [2, 3, 5, 6, 8, 9, 12, 13] {
                        let p = (4, idx);
                        if o.props.contains_key(&p) {
                            let empty = if [3, 6, 9, 13].contains(&idx) { json!(0) } else { Value::Null };
                            o.props.insert(p, empty);
                        }
                    }
                    drop(g);
                    for idx in [2, 3, 5, 6, 8, 9, 12, 13] {
                        self.changed(oid, (4, idx));
                    }
                    MethodResult::ok_empty()
                } else {
                    MethodResult::ok(json!(o.counters.get(&method).cloned().unwrap_or_default()))
                }
            }
            _ => MethodResult::err(status::METHOD_NOT_IMPLEMENTED, format!("method {}m{} is not implemented", method.0, method.1)),
        }
    }
}

fn descriptor(g: &Inner, oid: u64) -> Value {
    let o = &g.objects[&oid];
    json!({
        "description": o.role, "role": o.role, "oid": oid, "constantOid": true,
        "classId": o.class_id, "userLabel": crate::annotation::label_of(g, oid), "owner": o.owner,
    })
}

fn members(g: &Inner, oid: u64, recurse: bool) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(b) = g.objects.get(&oid) {
        for m in &b.members {
            if !g.objects.contains_key(m) {
                continue;
            }
            out.push(descriptor(g, *m));
            if recurse && derives_from(&g.objects[m].class_id, CLASS_BLOCK) {
                out.extend(members(g, *m, true));
            }
        }
    }
    out
}

fn get_property(g: &Inner, oid: u64, p: (i64, i64)) -> MethodResult {
    let Some(o) = g.objects.get(&oid) else { return MethodResult::err(status::BAD_OID, format!("no object {oid}")) };
    let r = registry();
    let v = match p {
        (1, 1) => json!(o.class_id),
        (1, 2) => json!(oid),
        (1, 3) => json!(true),
        (1, 4) => json!(o.owner),
        (1, 5) => json!(o.role),
        (1, 6) => json!(crate::annotation::label_of(g, oid)),
        (1, 7) => o.touchpoints.clone(),
        // runtimePropertyConstraints: a worker's own (worker.rs), else none
        (1, 8) => o.props.get(&(1, 8)).cloned().unwrap_or(json!([])),
        (2, 1) if derives_from(&o.class_id, CLASS_BLOCK) => json!(true),
        (2, 2) if derives_from(&o.class_id, CLASS_BLOCK) => json!(members(g, oid, false)),
        (3, 1) if oid == CLASS_MANAGER_OID => json!(r.classes().cloned().collect::<Vec<_>>()),
        (3, 2) if oid == CLASS_MANAGER_OID => json!(r.datatypes().cloned().collect::<Vec<_>>()),
        _ => match o.props.get(&p) {
            Some(v) => v.clone(),
            None if r.property(&o.class_id, p.0, p.1).is_some() => Value::Null,
            None => return MethodResult::err(status::PROPERTY_NOT_IMPLEMENTED, format!("no property {}p{}", p.0, p.1)),
        },
    };
    MethodResult::ok(v)
}

fn set_property(g: &mut Inner, oid: u64, p: (i64, i64), value: Value) -> MethodResult {
    let Some(class_id) = g.objects.get(&oid).map(|o| o.class_id.clone()) else {
        return MethodResult::err(status::BAD_OID, format!("no object {oid}"));
    };
    let Some(desc) = registry().property(&class_id, p.0, p.1) else {
        return MethodResult::err(status::PROPERTY_NOT_IMPLEMENTED, format!("no property {}p{}", p.0, p.1));
    };
    if desc["isReadOnly"].as_bool().unwrap_or(true) {
        return MethodResult::err(status::READONLY, format!("{} is read only", desc["name"].as_str().unwrap_or("?")));
    }
    if p == (1, 6) && g.annotations.is_some() {
        return crate::annotation::set_label(g, oid, &value);
    }
    let o = g.objects.get_mut(&oid).unwrap();
    if p == (1, 6) {
        o.user_label = value.as_str().map(str::to_string);
    } else {
        o.props.insert(p, value);
    }
    MethodResult::ok_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn the_root_lists_the_managers_and_the_class_manager_answers() {
        let d = device();
        let m = d.invoke(ROOT_OID, (2, 1), &json!({ "recurse": true }));
        assert_eq!(m.status, 200);
        let roles: Vec<&str> = m.value.as_ref().unwrap().as_array().unwrap().iter().map(|x| x["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["DeviceManager", "ClassManager"]);
        let c = d.invoke(CLASS_MANAGER_OID, (3, 1), &json!({ "classId": [1, 2, 2, 1], "includeInherited": true }));
        assert_eq!(c.value.unwrap()["name"], "NcReceiverMonitor");
        assert_eq!(d.invoke(ROOT_OID, (1, 1), &json!({ "id": { "level": 1, "index": 1 } })).value, Some(json!([1, 1])));
        assert_eq!(d.invoke(DEVICE_MANAGER_OID, (1, 1), &json!({ "id": { "level": 3, "index": 6 } })).value, Some(json!("dev")));
    }

    #[test]
    fn errors_follow_ncmethodstatus() {
        let d = device();
        assert_eq!(d.invoke(99, (1, 1), &json!({})).status, status::BAD_OID);
        assert_eq!(d.invoke(ROOT_OID, (9, 9), &json!({})).status, status::METHOD_NOT_IMPLEMENTED);
        assert_eq!(d.invoke(ROOT_OID, (1, 1), &json!({ "id": { "level": 7, "index": 1 } })).status, status::PROPERTY_NOT_IMPLEMENTED);
        assert_eq!(d.invoke(ROOT_OID, (1, 2), &json!({ "id": { "level": 1, "index": 5 }, "value": "x" })).status, status::READONLY);
        assert_eq!(d.invoke(ROOT_OID, (1, 2), &json!({ "id": { "level": 1, "index": 6 }, "value": "My block" })).status, 200);
        assert_eq!(d.invoke(ROOT_OID, (1, 1), &json!({ "id": { "level": 1, "index": 6 } })).value, Some(json!("My block")));
    }
}
