//! Mordor Audio's `MaMatrix` (class `[1, 2, 0, 1]`, spec/vendor, Intercom `docs/xy-model.md`): an
//! XY matrix (crate `xy-matrix`) as an IS-12 object, so any NMOS controller sees and sets the
//! grids without the XY protocol.
//!
//! - The application publishes its matrix ([`MatrixObject::publish`]) whenever it changes: the
//!   properties (rows, columns, points, version, ...) follow, each with its `PropertyChanged`, and a
//!   `PointsChanged` event carries only the crosspoints that changed.
//! - `masters` (3p10) is null and `SetMasters` (3m5) not implemented: our matrices have no
//!   masters yet (the class allows them, Intercom docs/xy-model.md "Masters").
//! - `SetPoints` goes to the application's own `set` (the one its XY protocol uses), so locks,
//!   rights, rules and loops decide exactly as they do there. Without a `set` the matrix is
//!   read-only over IS-12. Who asks is the session's [`Caller`] (the application's authorizer,
//!   `ws::router_with_auth`, reads it from the WebSocket's upgrade request: a bearer token, a
//!   login); the application's `set` decides what that caller may change.
//! - Refusals map to `NcMethodStatus`: `unauthorized` 401, `locked` 423, `version` 409, any other 417 with the reason
//!   (`rule:<name>`, `fixed`, ...) in `errorMessage`. A loop warning is a result, not an error:
//!   nothing applied, `warning: "loop"`, its `path` and a `confirmToken` to send back.
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Value, json};
use xy_matrix::{Column, ColumnKind, Matrix, Mode, Point, PointRef, Reply, Row, Scope, Set, SetPoint};

use crate::device::{CLASS_MATRIX, Change, MethodResult, Ncp, Object, status};

/// Who an IS-12 session is, as the application's authorizer said when it connected: `None`
/// anonymous, else the application's own principal (`admin`, `user:<id>`, ...).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Caller {
    pub principal: Option<String>,
}

impl Caller {
    /// The principal of a read-only session: it may call the methods [`Ncp::is_read_method`]
    /// names reads (`Get*`, `Find*`) and subscribe; every other method (`Set`, a sequence's
    /// add/remove/set, `SetPoints`, `SetMasters`, `ResetCountersAndMessages`, an edge port's lease
    /// methods, one without a descriptor) is refused (401) before the application sees it.
    pub const READ_ONLY: &'static str = "read-only";

    /// A read-only session's caller.
    pub fn read_only() -> Self {
        Caller { principal: Some(Self::READ_ONLY.into()) }
    }

    pub fn is_read_only(&self) -> bool {
        self.principal.as_deref() == Some(Self::READ_ONLY)
    }
}

/// The application's `set`: the same one its XY protocol answers with, for this caller.
pub type SetFn = Arc<dyn Fn(Set, Caller) -> Pin<Box<dyn Future<Output = Reply> + Send>> + Send + Sync>;

/// A [`SetFn`] from an async closure.
pub fn set_fn<F, Fut>(f: F) -> SetFn
where
    F: Fn(Set, Caller) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Reply> + Send + 'static,
{
    Arc::new(move |s, c| Box::pin(f(s, c)))
}

/// What the device keeps for a matrix object.
pub(crate) struct Slot {
    pub set: Option<SetFn>,
    last: Option<Matrix>,
}

const P_ID: (i64, i64) = (3, 1);
const P_SCOPE: (i64, i64) = (3, 2);
const P_VERSION: (i64, i64) = (3, 3);
const P_ROWS: (i64, i64) = (3, 4);
const P_COLUMNS: (i64, i64) = (3, 5);
const P_POINTS: (i64, i64) = (3, 6);
const P_EDGES: (i64, i64) = (3, 7);
const P_RULES: (i64, i64) = (3, 8);
const P_ENDPOINT: (i64, i64) = (3, 9);
const P_MASTERS: (i64, i64) = (3, 10);
const E_POINTS_CHANGED: (i64, i64) = (3, 1);

/// A matrix in a device; cheap to clone, removed with [`MatrixObject::remove`].
#[derive(Clone)]
pub struct MatrixObject {
    ncp: Ncp,
    pub oid: u64,
}

impl Ncp {
    /// A matrix object, `role` unique in the device (e.g. "m0-patch"). `set`: how `SetPoints`
    /// applies (none: read-only); `xy_endpoint`: the device's XY protocol URL, if it has one.
    pub fn add_matrix(&self, role: &str, user_label: &str, set: Option<SetFn>, xy_endpoint: Option<&str>) -> MatrixObject {
        let mut o = Object {
            class_id: CLASS_MATRIX.to_vec(),
            role: role.to_string(),
            owner: None,
            user_label: Some(user_label.to_string()),
            touchpoints: json!([]),
            props: Default::default(),
            members: Vec::new(),
            counters: Default::default(),
            counter_totals: Default::default(),
            matrix: Some(Slot { set, last: None }),
        };
        // NcWorker.enabled
        o.props.insert((2, 1), json!(true));
        o.props.insert(P_ENDPOINT, json!(xy_endpoint));
        for (p, v) in [(P_ROWS, json!([])), (P_COLUMNS, json!([])), (P_POINTS, json!([])), (P_VERSION, json!(0)), (P_EDGES, Value::Null), (P_RULES, json!("{}")), (P_MASTERS, Value::Null)] {
            o.props.insert(p, v);
        }
        MatrixObject { ncp: self.clone(), oid: self.add_object(o) }
    }
}

impl MatrixObject {
    /// The matrix as it is now: every property that changed notifies, and the crosspoints that
    /// changed go out as one `PointsChanged`.
    pub fn publish(&self, m: &Matrix) {
        let changed = {
            let mut g = self.ncp.inner.lock().unwrap();
            let Some(slot) = g.objects.get_mut(&self.oid).and_then(|o| o.matrix.as_mut()) else { return };
            let changed = match &slot.last {
                Some(old) if old.matrix == m.matrix => points_changed(old, m),
                _ => None,
            };
            slot.last = Some(m.clone());
            changed
        };
        let n = &self.ncp;
        n.set_internal(self.oid, P_ID, json!(m.matrix));
        n.set_internal(self.oid, P_SCOPE, json!(scope(m.scope)));
        n.set_internal(self.oid, P_ROWS, json!(m.rows.iter().map(row_json).collect::<Vec<_>>()));
        n.set_internal(self.oid, P_COLUMNS, json!(m.columns.iter().map(column_json).collect::<Vec<_>>()));
        n.set_internal(self.oid, P_POINTS, json!(m.points.iter().map(point_json).collect::<Vec<_>>()));
        n.set_internal(self.oid, P_EDGES, m.edges.as_ref().map_or(Value::Null, |e| json!(e.iter().map(|e| json!({"from": e.from, "to": e.to, "tapped": e.tapped})).collect::<Vec<_>>())));
        n.set_internal(self.oid, P_RULES, json!(serde_json::to_string(&m.rules).unwrap_or_default()));
        n.set_internal(self.oid, P_VERSION, json!(m.version));
        if let Some((points, removed)) = changed {
            let data = json!({ "version": m.version, "points": points, "removed": removed });
            let _ = n.changes.send(Change { oid: self.oid, property: E_POINTS_CHANGED, value: data, event: E_POINTS_CHANGED, sequence_item: None });
        }
    }

    pub fn remove(self) {
        self.ncp.remove_object(self.oid);
    }
}

/// The crosspoints made or changed and those removed, or none when nothing changed.
fn points_changed(old: &Matrix, new: &Matrix) -> Option<(Vec<Value>, Vec<Value>)> {
    let points: Vec<Value> = new.points.iter().filter(|p| old.point(&p.row, &p.col) != Some(*p)).map(point_json).collect();
    let removed: Vec<Value> = old.points.iter().filter(|p| new.point(&p.row, &p.col).is_none()).map(|p| json!({"row": p.row, "column": p.col})).collect();
    (!points.is_empty() || !removed.is_empty()).then_some((points, removed))
}

fn scope(s: Scope) -> u8 {
    match s {
        Scope::Endpoint => 0,
        Scope::Pod => 1,
        Scope::Facility => 2,
    }
}

fn mode(m: Mode) -> u8 {
    match m {
        Mode::Latch => 0,
        Mode::Momentary => 1,
        Mode::Fixed => 2,
        Mode::Follow => 3,
    }
}

fn mode_from(v: &Value) -> Option<Mode> {
    Some(match v.as_u64()? {
        0 => Mode::Latch,
        1 => Mode::Momentary,
        2 => Mode::Fixed,
        3 => Mode::Follow,
        _ => return None,
    })
}

fn common(v: &mut Value, c: &xy_matrix::Common) {
    v["channels"] = json!(c.channels);
    v["layout"] = json!(c.layout);
    v["group"] = json!(c.group);
    v["active"] = json!(c.active);
    v["child"] = json!(c.child);
    v["owner"] = json!(c.owner);
    v["domain"] = json!(c.domain);
    v["function"] = json!(c.function);
}

pub fn row_json(r: &Row) -> Value {
    let mut v = json!({ "id": r.id, "label": r.label, "detail": r.detail, "kind": r.kind });
    common(&mut v, &r.common);
    v
}

pub fn column_json(c: &Column) -> Value {
    let kind = match c.kind {
        ColumnKind::Select => 0,
        ColumnKind::Sum => 1,
        ColumnKind::Map => 2,
    };
    let mut v = json!({ "id": c.id, "label": c.label, "detail": c.detail, "columnKind": kind, "resource": c.resource });
    common(&mut v, &c.common);
    v
}

fn channels_json(c: &Option<Vec<[u32; 2]>>) -> Value {
    c.as_ref().map_or(Value::Null, |c| json!(c.iter().map(|[s, d]| json!({"source": s, "destination": d})).collect::<Vec<_>>()))
}

pub fn point_json(p: &Point) -> Value {
    let silent = p.gain_db.is_some_and(|g| g == f64::NEG_INFINITY);
    json!({
        "row": p.row, "column": p.col, "on": p.on,
        "gainDb": p.gain_db.filter(|g| g.is_finite()), "silent": silent,
        "channels": channels_json(&p.channels), "mode": mode(p.mode), "owner": p.owner,
        "locked": p.locked, "provenance": p.provenance, "state": String::from(p.state.clone()),
    })
}

/// An `MaMatrixSetPoint` as the XY model's.
pub fn set_point_from(v: &Value) -> Result<SetPoint, String> {
    let (Some(row), Some(col), Some(on)) = (v["row"].as_str(), v["column"].as_str(), v["on"].as_bool()) else {
        return Err("a point needs row, column and on".into());
    };
    let gain_db = if v["silent"].as_bool() == Some(true) { Some(f64::NEG_INFINITY) } else { v["gainDb"].as_f64() };
    let channels = match &v["channels"] {
        Value::Null => None,
        Value::Array(a) => Some(
            a.iter()
                .map(|c| Some([c["source"].as_u64()? as u32, c["destination"].as_u64()? as u32]))
                .collect::<Option<Vec<_>>>()
                .ok_or("channels: [{source, destination}, ...]")?,
        ),
        _ => return Err("channels: a sequence or null".into()),
    };
    let mode = match &v["mode"] {
        Value::Null => None,
        m => Some(mode_from(m).ok_or("mode: 0 Latch, 1 Momentary, 2 Fixed, 3 Follow")?),
    };
    Ok(SetPoint { row: row.into(), col: col.into(), on, gain_db, channels, mode, locked: v["locked"].as_bool(), provenance: None })
}

/// `GetPoints`, `GetRows`, `GetColumns` (and `SetPoints` on a read-only matrix).
pub(crate) fn read(o: &Object, method: (i64, i64), args: &Value) -> MethodResult {
    let prop = |p| o.props.get(&p).cloned().unwrap_or(json!([]));
    match method {
        (3, 1) => {
            let only = |key: &str| -> Option<Vec<String>> { args[key].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()) };
            let (rows, cols) = (only("rows"), only("columns"));
            let pts: Vec<Value> = prop(P_POINTS)
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| rows.as_ref().is_none_or(|r| r.iter().any(|x| p["row"] == x.as_str())))
                .filter(|p| cols.as_ref().is_none_or(|c| c.iter().any(|x| p["column"] == x.as_str())))
                .cloned()
                .collect();
            MethodResult::ok(json!(pts))
        }
        (3, 2) => MethodResult::err(status::READONLY, "this matrix is read only over IS-12"),
        (3, 3) => MethodResult::ok(prop(P_ROWS)),
        (3, 4) => MethodResult::ok(prop(P_COLUMNS)),
        // masters (3p10) are null here: a device with masters (a KR260) serves its own MaMatrix
        (3, 5) => MethodResult::err(status::METHOD_NOT_IMPLEMENTED, "this matrix has no masters"),
        _ => MethodResult::err(status::METHOD_NOT_IMPLEMENTED, format!("method {}m{} is not implemented", method.0, method.1)),
    }
}

/// `SetPoints`: through the application's `set`.
pub(crate) async fn set_points(ncp: &Ncp, oid: u64, set: Option<SetFn>, args: &Value, caller: &Caller) -> MethodResult {
    let Some(set) = set else { return MethodResult::err(status::READONLY, "this matrix is read only over IS-12") };
    let Some(list) = args["points"].as_array() else { return MethodResult::err(status::PARAMETER_ERROR, "SetPoints: points") };
    let points = match list.iter().map(set_point_from).collect::<Result<Vec<_>, _>>() {
        Ok(p) => p,
        Err(e) => return MethodResult::err(status::PARAMETER_ERROR, format!("SetPoints: {e}")),
    };
    let matrix = ncp.get_internal(oid, P_ID).and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
    let version = ncp.get_internal(oid, P_VERSION).unwrap_or(json!(0));
    let reply = set(Set { id: format!("is12-{oid}"), matrix, points, if_version: args["ifVersion"].as_u64(), confirm: args["confirmToken"].as_str().map(str::to_string) }, caller.clone()).await;
    if let Some(reason) = &reply.refused {
        let code = match reason.as_str() {
            "locked" => status::LOCKED,
            "unauthorized" => status::UNAUTHORIZED,
            "version" => status::CONFLICT,
            _ => status::PARAMETER_ERROR,
        };
        let at = reply.at.as_ref().map(|PointRef { row, col }| format!(" at {row} x {col}")).unwrap_or_default();
        return MethodResult::err(code, format!("{reason}{at}"));
    }
    if reply.warn.is_some() {
        return MethodResult::ok(json!({
            "version": version, "points": [], "removed": [],
            "warning": reply.warn, "path": reply.path, "confirmToken": reply.confirm_token,
        }));
    }
    MethodResult::ok(json!({
        "version": reply.version.map_or(version, |v| json!(v)),
        "points": reply.points.iter().map(point_json).collect::<Vec<_>>(),
        "removed": reply.removed.iter().map(|r| json!({"row": r.row, "column": r.col})).collect::<Vec<_>>(),
        "warning": null, "path": null, "confirmToken": null,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DeviceInfo;
    use std::sync::Mutex;
    use xy_matrix::{Actor, Common, Context, Outcome, PointState};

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

    fn grid() -> Matrix {
        let mut m = Matrix::new("lab/test/patch", Scope::Pod, "lab/test");
        for r in ["a", "b"] {
            m.rows.push(Row { id: r.into(), label: r.to_uppercase(), detail: None, kind: "channel".into(), common: Common::default() });
        }
        m.columns.push(Column { id: "out".into(), label: "Out".into(), detail: None, kind: ColumnKind::Select, resource: None, common: Common::default() });
        m.version = 1;
        m
    }

    #[tokio::test]
    async fn a_matrix_reads_sets_through_the_app_and_notifies_its_changes() {
        let ncp = device();
        let held = Arc::new(Mutex::new(grid()));
        let mx_slot: Arc<Mutex<Option<MatrixObject>>> = Arc::default();
        let (h, slot) = (held.clone(), mx_slot.clone());
        // the application's set: the crate's own apply, as its XY protocol would
        let set = set_fn(move |s: Set, _who: Caller| {
            let (h, slot) = (h.clone(), slot.clone());
            async move {
                let mut m = h.lock().unwrap();
                let out = m.apply(&s, &Actor::new("pod:is12", Scope::Pod), Context::default());
                if let Some(mx) = slot.lock().unwrap().as_ref() {
                    mx.publish(&m);
                }
                Reply::new(&s.id, &out)
            }
        });
        let mx = ncp.add_matrix("patch", "Patch", Some(set), Some("ws://127.0.0.1:1/api/v1/xy"));
        *mx_slot.lock().unwrap() = Some(mx.clone());
        mx.publish(&held.lock().unwrap());
        let mut changes = ncp.subscribe_changes();

        // the class and its datatypes are served
        let c = ncp.invoke(crate::device::CLASS_MANAGER_OID, (3, 1), &json!({ "classId": [1, 2, 0, 1], "includeInherited": true }));
        assert_eq!(c.value.as_ref().unwrap()["name"], "MaMatrix");
        assert!(ncp.invoke(crate::device::CLASS_MANAGER_OID, (3, 2), &json!({ "name": "MaMatrixPoint" })).status == 200);
        // masters: in the class, null here, SetMasters not implemented
        assert!(ncp.invoke(crate::device::CLASS_MANAGER_OID, (3, 2), &json!({ "name": "MaMatrixSetMaster" })).status == 200);
        assert_eq!(ncp.invoke(mx.oid, (1, 1), &json!({ "id": { "level": 3, "index": 10 } })).value, Some(Value::Null));
        assert_eq!(ncp.invoke(mx.oid, (3, 5), &json!({ "masters": [] })).status, status::METHOD_NOT_IMPLEMENTED);
        assert_eq!(ncp.invoke(mx.oid, (3, 3), &json!({})).value.unwrap().as_array().unwrap().len(), 2);
        assert_eq!(ncp.invoke(mx.oid, (1, 1), &json!({ "id": { "level": 2, "index": 1 } })).value, Some(json!(true)));

        // set: through the app, and a PointsChanged with only that point
        let r = ncp.invoke_async(mx.oid, (3, 2), &Caller::default(), &json!({ "points": [{ "row": "a", "column": "out", "on": true }] })).await;
        assert_eq!(r.status, 200, "{r:?}");
        assert_eq!(r.value.as_ref().unwrap()["points"][0]["row"], "a");
        let mut event = None;
        while let Ok(c) = changes.try_recv() {
            if c.event == (3, 1) {
                event = Some(c.value);
            }
        }
        let e = event.expect("PointsChanged");
        assert_eq!((e["points"].as_array().unwrap().len(), e["removed"].as_array().unwrap().len()), (1, 0));
        let pts = ncp.invoke(mx.oid, (3, 1), &json!({ "rows": ["a"] })).value.unwrap();
        assert_eq!(pts.as_array().unwrap().len(), 1);

        // a select column: b replaces a; the event says so
        let r = ncp.invoke_async(mx.oid, (3, 2), &Caller::default(), &json!({ "points": [{ "row": "b", "column": "out", "on": true }] })).await;
        assert_eq!(r.status, 200);
        let e = std::iter::from_fn(|| changes.try_recv().ok()).filter(|c| c.event == (3, 1)).last().unwrap().value;
        assert_eq!(e["removed"], json!([{ "row": "a", "column": "out" }]));

        // refusals: a stale version is a Conflict, an unknown row a ParameterError
        let r = ncp.invoke_async(mx.oid, (3, 2), &Caller::default(), &json!({ "points": [{ "row": "a", "column": "out", "on": true }], "ifVersion": 1 })).await;
        assert_eq!(r.status, status::CONFLICT, "{r:?}");
        let r = ncp.invoke_async(mx.oid, (3, 2), &Caller::default(), &json!({ "points": [{ "row": "zz", "column": "out", "on": true }] })).await;
        assert_eq!(r.status, status::PARAMETER_ERROR, "{r:?}");
        assert!(ncp.invoke_async(mx.oid, (3, 2), &Caller::default(), &json!({ "points": [{ "row": "a" }] })).await.status == status::PARAMETER_ERROR);
    }

    #[tokio::test]
    async fn without_a_set_it_is_read_only_and_a_lock_is_423() {
        let ncp = device();
        let mx = ncp.add_matrix("mix", "Mix", None, None);
        mx.publish(&grid());
        assert_eq!(ncp.invoke_async(mx.oid, (3, 2), &Caller::default(), &json!({ "points": [] })).await.status, status::READONLY);

        let set = set_fn(|s: Set, _who: Caller| async move { Reply::new(&s.id, &Outcome::Refused(xy_matrix::Refusal { reason: "locked".into(), at: Some(PointRef { row: "a".into(), col: "out".into() }), path: None })) });
        let mx = ncp.add_matrix("locked", "Locked", Some(set), None);
        mx.publish(&grid());
        let r = ncp.invoke_async(mx.oid, (3, 2), &Caller::default(), &json!({ "points": [{ "row": "a", "column": "out", "on": false }] })).await;
        assert_eq!((r.status, r.error.as_deref()), (status::LOCKED, Some("locked at a x out")));
    }

    #[tokio::test]
    async fn a_read_only_caller_reads_everything_and_writes_nothing() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ncp = device();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let set = set_fn(move |s: Set, _who: Caller| {
            seen.fetch_add(1, Ordering::SeqCst);
            async move { Reply { id: s.id, ok: true, version: Some(2), ..Reply::default() } }
        });
        let mx = ncp.add_matrix("m", "M", Some(set), None);
        mx.publish(&grid());
        let mon = ncp.add_plain_monitor(crate::monitor::Kind::Receiver, "slot-1", "36e0bc11-0d67-58e1-8d7e-41f1a7b4f8ae");
        let ro = Caller::read_only();
        assert!(ro.is_read_only() && !Caller::default().is_read_only());
        let label = json!({ "id": { "level": 1, "index": 6 } });
        let st = |r: MethodResult| r.status;
        // reads
        assert_eq!(st(ncp.invoke_async(mx.oid, (1, 1), &ro, &label).await), 200);
        assert_eq!(st(ncp.invoke_async(mx.oid, (3, 1), &ro, &json!({})).await), 200);
        assert_eq!(st(ncp.invoke_async(mx.oid, (3, 3), &ro, &json!({})).await), 200);
        assert_eq!(st(ncp.invoke_async(mx.oid, (3, 4), &ro, &json!({})).await), 200);
        assert_eq!(st(ncp.invoke_async(crate::device::ROOT_OID, (2, 1), &ro, &json!({ "recurse": true })).await), 200);
        assert_eq!(st(ncp.invoke_async(crate::device::CLASS_MANAGER_OID, (3, 2), &ro, &json!({ "name": "NcString" })).await), 200);
        assert_eq!(st(ncp.invoke_async(mon.oid, (4, 1), &ro, &json!({})).await), 200); // GetLostPacketCounters
        // writes: refused before the application sees them
        let points = json!({ "points": [{ "row": "a", "column": "out", "on": true }] });
        assert_eq!(st(ncp.invoke_async(mx.oid, (3, 2), &ro, &points).await), status::UNAUTHORIZED);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let relabel = json!({ "id": { "level": 1, "index": 6 }, "value": "x" });
        assert_eq!(st(ncp.invoke_async(mx.oid, (1, 2), &ro, &relabel).await), status::UNAUTHORIZED);
        assert_eq!(st(ncp.invoke_async(mon.oid, (1, 2), &ro, &relabel).await), status::UNAUTHORIZED);
        assert_eq!(st(ncp.invoke_async(mon.oid, (4, 3), &ro, &json!({})).await), status::UNAUTHORIZED); // ResetCountersAndMessages
        for seq in [(1, 4), (1, 5), (1, 6)] {
            assert_eq!(st(ncp.invoke_async(mx.oid, seq, &ro, &json!({})).await), status::UNAUTHORIZED);
        }
        assert_eq!(st(ncp.invoke_async(mx.oid, (3, 5), &ro, &json!({})).await), status::UNAUTHORIZED); // SetMasters
        assert_eq!(st(ncp.invoke_async(999, (1, 1), &ro, &label).await), status::BAD_OID);
        // another caller still writes
        assert_eq!(st(ncp.invoke_async(mx.oid, (3, 2), &Caller { principal: Some("admin".into()) }, &points).await), 200);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_caller_reaches_the_apps_set() {
        let ncp = device();
        let set = set_fn(|s: Set, who: Caller| async move {
            match who.principal.as_deref() {
                Some("admin") => Reply { id: s.id, ok: true, version: Some(2), ..Reply::default() },
                _ => Reply { id: s.id, refused: Some("unauthorized".into()), ..Reply::default() },
            }
        });
        let mx = ncp.add_matrix("m", "M", Some(set), None);
        mx.publish(&grid());
        let args = json!({ "points": [{ "row": "a", "column": "out", "on": true }] });
        assert_eq!(ncp.invoke_async(mx.oid, (3, 2), &Caller::default(), &args).await.status, status::UNAUTHORIZED);
        assert_eq!(ncp.invoke_async(mx.oid, (3, 2), &Caller { principal: Some("admin".into()) }, &args).await.status, 200);
    }

    #[test]
    fn points_carry_silence_channels_and_mode() {
        let p = Point {
            row: "a".into(),
            col: "m".into(),
            on: true,
            gain_db: Some(f64::NEG_INFINITY),
            channels: Some(vec![[1, 0]]),
            mode: Mode::Momentary,
            owner: "key:Dir/1".into(),
            locked: true,
            provenance: "key 1 on Dir".into(),
            state: PointState::Ok,
        };
        let v = point_json(&p);
        assert_eq!((v["gainDb"].clone(), v["silent"].clone(), v["mode"].clone()), (Value::Null, json!(true), json!(1)));
        assert_eq!(v["channels"], json!([{ "source": 1, "destination": 0 }]));
        let s = set_point_from(&json!({ "row": "a", "column": "m", "on": true, "silent": true, "mode": 1 })).unwrap();
        assert_eq!((s.gain_db, s.mode), (Some(f64::NEG_INFINITY), Some(Mode::Momentary)));
    }
}
