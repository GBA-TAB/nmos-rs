// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! The XY model as code (Intercom `docs/xy-model.md`): one matrix schema for every place where
//! someone decides what goes where (the facility router, a pod's channel maps and mixes, the
//! intercom, a remote listener, a Mac at home).
//!
//! - [`Matrix`] and its parts are the wire form (JSON).
//! - [`Matrix::apply`] takes a [`Set`] whole or not at all: the actor's level ([`Actor`]), locks,
//!   the column kinds (`select` and `map` take one row, `sum` many), the [`Rules`], and loops in
//!   the [`Graph`] (a warning with a confirmation token, or a refusal under
//!   [`LoopPolicy::Refuse`]). Each applied change is one new version and one [`Delta`].
//! - [`Matrix::apply_delta`] is a subscriber's side; a missing version is a [`Gap`] (ask for a new
//!   snapshot).
//! - [`ClientMsg`], [`NodeMsg`] and [`Reply`] are the protocol's messages.
//! - A pod's matrix carries its [`Placement`] (media function, pod, node, MXL domain, [`Phase`]) and
//!   a [`Budget`]: a pod that is away takes only the facility's staged changes, a post-RX map stays
//!   within one domain, and points stay within the pod's CPU. [`affinity`] and [`move_impact`]
//!   answer the cluster's questions (what to co-locate, what a repod breaks).
//!
//! The crate keeps no state and does no I/O: a node holds its matrices, serves the protocol on its
//! own WebSocket, and makes an applied change live through its own engine.
//!
//! ```
//! use xy_matrix::*;
//! let mut m: Matrix = serde_json::from_str(r#"{"matrix": "caspar-listen/listeners",
//!   "scope": "facility", "owner_node": "caspar-listen",
//!   "rows": [{"id": "sender:pgm", "label": "Programme"}],
//!   "columns": [{"id": "listener:anna", "label": "Anna", "kind": "select"}]}"#).unwrap();
//! let set = Set { id: "1".into(), matrix: m.matrix.clone(),
//!   points: vec![SetPoint { locked: Some(true), ..SetPoint::on("sender:pgm", "listener:anna") }],
//!   if_version: None, confirm: None };
//! let out = m.apply(&set, &Actor::new("facility:router", Scope::Facility), Context::default());
//! assert!(matches!(out, Outcome::Applied(ref d) if d.version == 1));
//! ```

mod apply;
mod cluster;
mod graph;
mod model;
mod protocol;

pub use apply::{Actor, Context, Delta, Follow, Gap, Outcome, Refusal, Salvo, Set, SetPoint, View, owner_level, rows_on};
pub use cluster::{Affinity, MoveImpact, affinity, move_impact};
pub use graph::{Graph, qualify};
pub use model::{Budget, Column, ColumnKind, Common, Edge, LoopPolicy, Matrix, Mode, NmosKind, NmosRef, ParentRef, Phase, Placement, Point, PointRef, PointState, Row, Rules, Scope, matches};
pub use protocol::{ClientMsg, NodeMsg, Reply};

/// The `<xy-matrix>` web component (`web/xy-matrix.js`): the grid for pages without a framework.
/// A node serves it (e.g. at `xy/xy-matrix.js`) so a page gets the version that speaks its
/// protocol.
pub const WEB_COMPONENT: &str = include_str!("../web/xy-matrix.js");
