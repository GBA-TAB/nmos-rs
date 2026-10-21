// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! The wire form of a matrix (Intercom `docs/xy-model.md`, "The data model"). Every field that is
//! empty or at its default is left out when serialized, so a small matrix stays small.

use serde::{Deserialize, Serialize};

/// The level a matrix lives on, and the level an actor works at. Ordered: a facility is above a
/// pod, a pod above an endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Endpoint,
    Pod,
    Facility,
}

/// What a click on a column does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColumnKind {
    /// Takes exactly one row: a new one replaces the previous (IS-05, a listener, a return device).
    Select,
    /// Adds any number of rows, each with its own gain (a mix, a bus, a send).
    Sum,
    /// One channel of a destination taking one channel of a source: a select on channels (IS-08,
    /// the mixer grids).
    Map,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Stays until changed.
    #[default]
    Latch,
    /// While held (a talk key).
    Momentary,
    /// Part of the definition (outputs): never changed over the protocol.
    Fixed,
    /// Follows another point (a reply, a salvo member).
    Follow,
}

/// Whether a closed loop is a warning to confirm (the default, decided 2026-10-14) or refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoopPolicy {
    #[default]
    Warn,
    Refuse,
}

/// A point's state as the grid shows it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(into = "String", from = "String")]
pub enum PointState {
    #[default]
    Ok,
    /// Sent, not confirmed (a frontend's optimistic state, or a request from below).
    Pending,
    Refused(String),
    /// Applied although it closes a loop: someone confirmed the warning.
    Loop,
    NoSignal,
}

impl From<PointState> for String {
    fn from(s: PointState) -> String {
        match s {
            PointState::Ok => "ok".into(),
            PointState::Pending => "pending".into(),
            PointState::Refused(r) => format!("refused:{r}"),
            PointState::Loop => "loop".into(),
            PointState::NoSignal => "no-signal".into(),
        }
    }
}

impl From<String> for PointState {
    fn from(s: String) -> PointState {
        match s.as_str() {
            "pending" => PointState::Pending,
            "loop" => PointState::Loop,
            "no-signal" => PointState::NoSignal,
            _ => match s.strip_prefix("refused:") {
                Some(r) => PointState::Refused(r.to_string()),
                None => PointState::Ok,
            },
        }
    }
}

impl PointState {
    pub fn is_ok(&self) -> bool {
        *self == PointState::Ok
    }
}

/// A source.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Row {
    /// Stable across restarts (a bundle id, a device UID, an NMOS id; never hard-coded).
    pub id: String,
    pub label: String,
    /// The second line ("except this one", ":9000").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// `sender`, `flow`, `channel`, `talker`, `app`, `device`, `virtual`, ...: the icon and the
    /// drill-down.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    #[serde(flatten)]
    pub common: Common,
}

/// A destination.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Column {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// What a click does (a column's `kind` is its column kind).
    pub kind: ColumnKind,
    /// What it is: `receiver`, `track`, `bus`, `mix`, `send`, `device`, ... (the icon).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(flatten)]
    pub common: Common,
}

/// The fields rows and columns share.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Common {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<u32>,
    /// `2.0`, `5.1`, an ADM reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    /// Rows or columns with the same group fold into one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Signal present now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    /// The matrix one level down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child: Option<String>,
    /// Whose signal it is (a panel, a guest, an endpoint): `rules.exclude_self` leaves out the
    /// points where a row and a column have the same owner (mix-minus, N-1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The MXL domain the signal lives in, when it is not the matrix's own (a flow another host's
    /// pod writes). A post-RX `map` reads only within one domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// The media function that produces the signal (a row) or consumes it (a column), when it is
    /// not this matrix's: what [`crate::affinity`] and [`crate::move_impact`] follow across pods.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    /// The NMOS resource and channels this row or column is, where it is one (Intercom
    /// `docs/xy-model.md`, "Channel identity"): the router's channel index joins the app matrix to
    /// the IS-05 / IS-08 graph through it. None: internal to the app (a track, a bus), walked
    /// through by the matrix's own `map` and `sum` points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nmos: Option<NmosRef>,
}

/// An NMOS sender's or receiver's channels, or an IS-08 output's: `channels` of them from
/// `channel` (0-based), so a stereo row maps both of its channels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NmosRef {
    pub kind: NmosKind,
    /// The sender's or receiver's id; an IS-08 output's own id (unique within its device).
    pub id: String,
    /// The IS-04 device of an `is08Output` (absent for a sender or receiver).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(default)]
    pub channel: u32,
    #[serde(default = "one")]
    pub channels: u32,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NmosKind {
    Sender,
    Receiver,
    /// A post-RX pool slot (the audiomixer's app input grid): the index joins it to the device's
    /// IS-08 map.
    #[serde(rename = "is08Output")]
    Is08Output,
}

/// A crosspoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub row: String,
    pub col: String,
    pub on: bool,
    /// For `sum` columns: `None` unity, `-inf` (`"-inf"` on the wire) muted but kept.
    #[serde(default, with = "gain", skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
    /// For `map` columns, when not one to one: `[source channel, destination channel]` pairs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<Vec<[u32; 2]>>,
    #[serde(default)]
    pub mode: Mode,
    /// `facility:<who>`, `pod:<operator>`, `user:<who>`, `role:<rule>`, `key:<panel>/<key>`,
    /// `auto`.
    pub owner: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
    /// One human sentence: why it exists.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provenance: String,
    #[serde(default, skip_serializing_if = "PointState::is_ok")]
    pub state: PointState,
}

impl Point {
    pub fn at(&self) -> PointRef {
        PointRef { row: self.row.clone(), col: self.col.clone() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PointRef {
    pub row: String,
    pub col: String,
}

/// A path inside a node that is not a crosspoint but carries audio (or, `tapped: false`, does
/// not: the Mac app's return that the tap never takes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
    #[serde(default = "yes", skip_serializing_if = "Clone::clone")]
    pub tapped: bool,
}

fn yes() -> bool {
    true
}

/// The matrix's own constraints, so every frontend applies them the same way. Row and column
/// patterns are ids, or a prefix ending in `*` (`device:*`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    /// Rows that exclude every other row of a column ("All apps" excludes the single apps).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclusive_rows: Vec<String>,
    /// At most one row matching each pattern per column.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclusive_in_column: Vec<String>,
    /// The most rows one column may take.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_points: Option<u32>,
    /// Columns that are the definition (outputs): never changed over the protocol.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fixed_columns: Vec<String>,
    /// The owner's gain range; an admin may go beyond it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gain_range: Option<[f64; 2]>,
    /// A role's floor: nobody goes below it (a protected level, keys-and-levels.md "Limits").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_gain_db: Option<f64>,
    /// Protected rows: never muted or switched off where they are on.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub no_mute: Vec<String>,
    /// Mix-minus: a row and a column with the same owner never meet.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub exclude_self: bool,
    /// What the pod may spend on its points (its CPU, from the pod definition).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<Budget>,
}

/// A pod's processing budget against its points: the cluster decides the pod's CPU (k8s: the
/// process per CPU load), the matrix keeps its points within it. Units are the pod's own
/// (`us/period` for the audiomixer); what each kind of point costs is the pod's measurement.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Budget {
    pub capacity: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Per point that is on, by column kind (a `map` point per channel pair).
    #[serde(skip_serializing_if = "is_zero")]
    pub select: f64,
    #[serde(skip_serializing_if = "is_zero")]
    pub sum: f64,
    #[serde(skip_serializing_if = "is_zero")]
    pub map: f64,
    /// Per row in use (reading an input costs once, however many columns take it).
    #[serde(skip_serializing_if = "is_zero")]
    pub row: f64,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

/// Where a pod's matrix runs. The media function is the identity: it survives a repod (kill and
/// spawn somewhere else in the cluster) with the same NMOS ids. Pod, node and domain are where it
/// is now; the phase is whether it can take changes.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Placement {
    /// The MediaFunction (`<namespace>/<name>`).
    pub function: String,
    /// Its MediaFunctionType.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod: Option<String>,
    /// The cluster node (host).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// The MXL domain (host-local shared memory): who can read whom without a network leg.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub phase: Phase,
}

/// A pod's lifecycle as the matrix sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// Takes changes and makes them live.
    #[default]
    Running,
    /// Scheduled, not started yet.
    Pending,
    /// Being repodded: the old pod is gone, the new one not ready.
    Moving,
    /// Suspended on purpose (`spec.suspend`).
    Suspended,
    /// Deleted: its points are history.
    Gone,
}

/// Where this matrix opens from, one level up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParentRef {
    pub matrix: String,
    pub point: PointRef,
}

/// One grid, owned by one node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Matrix {
    pub matrix: String,
    pub scope: Scope,
    pub owner_node: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<ParentRef>,
    /// A pod's matrix: where it runs (none for a facility or an endpoint matrix).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<Placement>,
    #[serde(default)]
    pub version: u64,
    #[serde(default, skip_serializing_if = "is_default")]
    pub loop_policy: LoopPolicy,
    #[serde(default)]
    pub rows: Vec<Row>,
    #[serde(default)]
    pub columns: Vec<Column>,
    /// The points that exist (on, or kept muted); a point switched off is removed.
    #[serde(default)]
    pub points: Vec<Point>,
    /// `None`: the node declares no internal paths, so everything inside may connect to
    /// everything (loops through it cannot be checked precisely). `Some([])`: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edges: Option<Vec<Edge>>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub rules: Rules,
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

impl Matrix {
    pub fn new(id: &str, scope: Scope, owner_node: &str) -> Matrix {
        Matrix {
            matrix: id.into(),
            scope,
            owner_node: owner_node.into(),
            parent: None,
            placement: None,
            version: 0,
            loop_policy: LoopPolicy::Warn,
            rows: Vec::new(),
            columns: Vec::new(),
            points: Vec::new(),
            edges: None,
            rules: Rules::default(),
        }
    }

    pub fn row(&self, id: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.id == id)
    }

    pub fn column(&self, id: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.id == id)
    }

    pub fn point(&self, row: &str, col: &str) -> Option<&Point> {
        self.points.iter().find(|p| p.row == row && p.col == col)
    }

    /// How this matrix's ids are qualified in the facility's graph: its media function when it
    /// has one (stable across a repod), else its node. Never the pod name or the host.
    pub fn ns(&self) -> &str {
        self.placement.as_ref().map_or(self.owner_node.as_str(), |p| p.function.as_str())
    }

    /// The MXL domain of a row's or a column's signal: its own, else the matrix's.
    pub fn domain_of<'a>(&'a self, c: &'a Common) -> Option<&'a str> {
        c.domain.as_deref().or(self.placement.as_ref().and_then(|p| p.domain.as_deref()))
    }

    /// The points' cost under the budget's prices.
    pub fn cost_of(&self, points: &[Point]) -> f64 {
        let Some(b) = &self.rules.budget else { return 0.0 };
        let mut rows: Vec<&str> = Vec::new();
        let mut cost = 0.0;
        for p in points.iter().filter(|p| p.on) {
            let Some(c) = self.column(&p.col) else { continue };
            cost += match c.kind {
                ColumnKind::Select => b.select,
                ColumnKind::Sum => b.sum,
                ColumnKind::Map => b.map * p.channels.as_ref().map_or(1, |v| v.len().max(1)) as f64,
            };
            if !rows.contains(&p.row.as_str()) {
                rows.push(&p.row);
            }
        }
        cost + b.row * rows.len() as f64
    }

    /// What the points cost now against the budget: `(cost, capacity)`, none without a budget.
    pub fn load(&self) -> Option<(f64, f64)> {
        self.rules.budget.as_ref().map(|b| (self.cost_of(&self.points), b.capacity))
    }

    /// The points of one column.
    pub fn in_column<'a>(&'a self, col: &'a str) -> impl Iterator<Item = &'a Point> + 'a {
        self.points.iter().filter(move |p| p.col == col)
    }
}

/// An id against a pattern: equal, or a prefix ending in `*`.
pub fn matches(pattern: &str, id: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => id.starts_with(prefix),
        None => pattern == id,
    }
}

/// `gain_db` on the wire: a number, `null` (unity) or `"-inf"` (muted but kept), since JSON has
/// no infinity.
pub(crate) mod gain {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(v: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            None => s.serialize_none(),
            Some(g) if *g == f64::NEG_INFINITY => s.serialize_str("-inf"),
            Some(g) => s.serialize_f64(*g),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
        match serde_json::Value::deserialize(d)? {
            serde_json::Value::Null => Ok(None),
            serde_json::Value::Number(n) => Ok(n.as_f64()),
            serde_json::Value::String(s) if s == "-inf" => Ok(Some(f64::NEG_INFINITY)),
            other => Err(D::Error::custom(format!("gain_db: a number, null or \"-inf\", not {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_says_which_nmos_channels_it_is() {
        let r: Row = serde_json::from_str(
            r#"{"id":"input:in-a#0","label":"In A","nmos":{"kind":"receiver","id":"9b1c","channel":2,"channels":2}}"#,
        )
        .unwrap();
        assert_eq!(r.common.nmos, Some(NmosRef { kind: NmosKind::Receiver, id: "9b1c".into(), device: None, channel: 2, channels: 2 }));
        let o: Row = serde_json::from_str(r#"{"id":"app-input#3","label":"App input 4","nmos":{"kind":"is08Output","id":"app-input-grid","device":"d1","channel":3}}"#).unwrap();
        assert_eq!(o.common.nmos.as_ref().map(|n| (n.kind, n.device.as_deref())), Some((NmosKind::Is08Output, Some("d1"))));
        // one channel by default; absent when not set
        let r: Row = serde_json::from_str(r#"{"id":"x","label":"X","nmos":{"kind":"sender","id":"s"}}"#).unwrap();
        assert_eq!(r.common.nmos.as_ref().map(|n| (n.channel, n.channels)), Some((0, 1)));
        let plain = serde_json::to_value(Row { id: "t".into(), label: "T".into(), ..Row::default() }).unwrap();
        assert!(plain.get("nmos").is_none());
    }
}
