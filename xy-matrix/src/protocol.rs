// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! The protocol's messages (`docs/xy-model.md`, "The protocol"): JSON text frames tagged by
//! `type`, the same over every node's own WebSocket.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::apply::{Delta, Outcome, Set, SetPoint, View};
use crate::model::{Matrix, Point, PointRef};

/// From a client (a grid) to the node that owns the matrix.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Subscribe {
        matrix: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<View>,
        #[serde(default)]
        meters: bool,
    },
    Set(Set),
    /// Recall a stored salvo as one change.
    Salvo {
        id: String,
        matrix: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confirm: Option<String>,
    },
    /// Ask the level above for points this client does not own.
    Request { id: String, matrix: String, points: Vec<SetPoint> },
}

/// From the node to its subscribers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NodeMsg {
    /// The whole matrix, or the window of the subscriber's view.
    Snapshot(Box<Matrix>),
    Delta(Delta),
    Reply(Reply),
    /// Levels per row and column (dBFS), about 10 per second, apart from the points.
    Meters {
        matrix: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        rows: BTreeMap<String, f32>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        columns: BTreeMap<String, f32>,
    },
}

/// The answer to a `set`, a `salvo` or a `request`:
/// - applied: `{id, ok: true, version, points, removed}`;
/// - a loop to confirm: `{id, ok: false, warn: "loop", path, confirm_token}` (send it again with
///   `confirm`);
/// - refused: `{id, ok: false, refused: "locked" | "loop" | "rule:<name>" | ..., at?, path?}`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Reply {
    pub id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<Point>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<PointRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warn: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<PointRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<Vec<String>>,
}

impl Reply {
    pub fn new(id: &str, outcome: &Outcome) -> Reply {
        let id = id.to_string();
        match outcome {
            Outcome::Applied(d) => Reply { id, ok: true, version: Some(d.version), points: d.points.clone(), removed: d.removed.clone(), ..Reply::default() },
            Outcome::Warn { path, confirm_token } => Reply {
                id,
                warn: Some("loop".into()),
                path: Some(path.clone()),
                confirm_token: Some(confirm_token.clone()),
                ..Reply::default()
            },
            Outcome::Refused(r) => Reply { id, refused: Some(r.reason.clone()), at: r.at.clone(), path: r.path.clone(), ..Reply::default() },
        }
    }
}
