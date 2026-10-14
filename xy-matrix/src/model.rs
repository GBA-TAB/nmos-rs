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
