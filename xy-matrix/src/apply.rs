// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! Changing a matrix: a `set` checked whole against rights, locks, the column kinds, the rules
//! and loops, then applied as one change with one new version; the delta that carries it to the
//! subscribers, and a subscriber applying it.

use serde::{Deserialize, Serialize};

use crate::graph::{Graph, qualify};
use crate::model::{Column, ColumnKind, LoopPolicy, Matrix, Mode, Phase, Placement, Point, PointRef, PointState, Row, Scope, matches};

/// Who is changing a matrix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Actor {
    /// What new points carry as their owner (`facility:router`, `pod:thomas`, `user:gba`, ...).
    pub owner: String,
    pub level: Scope,
    /// May go beyond the owner's gain range (decided 2026-10-14).
    pub admin: bool,
}

impl Actor {
    pub fn new(owner: &str, level: Scope) -> Actor {
        Actor { owner: owner.into(), level, admin: false }
    }
}

/// The level an owner works at; `role:`, `key:`, `auto` work at the matrix's own level.
pub fn owner_level(owner: &str, matrix_scope: Scope) -> Scope {
    match owner.split(':').next().unwrap_or_default() {
        "facility" => Scope::Facility,
        "pod" => Scope::Pod,
        "user" => Scope::Endpoint,
        _ => matrix_scope,
    }
}

/// One point of a `set`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetPoint {
    pub row: String,
    pub col: String,
    pub on: bool,
    #[serde(default, with = "crate::model::gain", skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<Vec<[u32; 2]>>,
    /// None: as it is (latch for a new point).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// None: as it is (unlocked for a new point).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
}

impl SetPoint {
    pub fn on(row: &str, col: &str) -> SetPoint {
        SetPoint { row: row.into(), col: col.into(), on: true, gain_db: None, channels: None, mode: None, locked: None, provenance: None }
    }

    pub fn off(row: &str, col: &str) -> SetPoint {
        SetPoint { on: false, ..SetPoint::on(row, col) }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Set {
    pub id: String,
    pub matrix: String,
    pub points: Vec<SetPoint>,
    /// Fails when the matrix is no longer at this version (someone else changed it first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_version: Option<u64>,
    /// The token of a loop warning: the same change, confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
}

/// A named set of points recalled as one change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Salvo {
    pub name: String,
    pub points: Vec<SetPoint>,
}

/// What the matrix sees beyond itself when it checks for loops.
#[derive(Debug, Clone, Copy, Default)]
pub struct Context<'a> {
    /// The rest of the facility's graph (the router's view), or none: this matrix alone.
    pub graph: Option<&'a Graph>,
    /// How this matrix's ids are qualified in that graph.
    pub ns: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Applied; the delta to publish (empty, with the version unchanged, when nothing changed).
    Applied(Delta),
    /// It would close a loop: the path, and the token that confirms this very change.
    Warn { path: Vec<String>, confirm_token: String },
    Refused(Refusal),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Refusal {
    /// `locked`, `loop`, `rule:<name>`, `fixed`, `level`, `version`, `unknown`, `channels`,
    /// `domain` (a post-RX map across MXL domains), `unavailable` (the pod is away: only the
    /// facility may stage changes), `gone` (the pod was deleted).
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<PointRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<Vec<String>>,
}

fn refuse(reason: &str, at: Option<PointRef>) -> Outcome {
    Outcome::Refused(Refusal { reason: reason.into(), at, path: None })
}

/// A change to a matrix, as its subscribers receive it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Delta {
    pub matrix: String,
    pub version: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<Row>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<Column>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<Point>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<PointRef>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed_rows: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed_columns: Vec<String>,
    /// The pod moved, stopped or came back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placement: Option<Box<Placement>>,
}

impl Delta {
    pub fn is_empty(&self) -> bool {
        self.placement.is_none()
            && self.rows.is_empty()
            && self.columns.is_empty()
            && self.points.is_empty()
            && self.removed.is_empty()
            && self.removed_rows.is_empty()
            && self.removed_columns.is_empty()
    }
}

/// What [`Matrix::follow`] found.
#[derive(Debug, Clone, PartialEq)]
pub enum Follow {
    Same,
    Delta(Delta),
    /// Rules, edges, the loop policy, the scope or the parent changed: send a new snapshot.
    Snapshot,
}

/// A delta that does not follow the version a subscriber has: it asks for a new snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gap {
    pub have: u64,
    pub got: u64,
}

/// A part of a matrix, by position: `[from, to)` of the rows and of the columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct View {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<[usize; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cols: Option<[usize; 2]>,
}

impl Matrix {
    /// Whether `actor` may change or remove the point (a locked point: only its owner's level or a
    /// level above it).
    pub fn may_change(&self, actor: &Actor, p: &Point) -> bool {
        !p.locked || actor.level >= owner_level(&p.owner, self.scope)
    }

    fn fixed(&self, col: &str) -> bool {
        self.rules.fixed_columns.iter().any(|f| matches(f, col))
    }

    /// Applies a `set`, all of it or nothing. See [`Outcome`].
    pub fn apply(&mut self, set: &Set, actor: &Actor, ctx: Context) -> Outcome {
        if set.if_version.is_some_and(|v| v != self.version) {
            return refuse("version", None);
        }
        // a level never writes into a level above it: it asks (a request)
        if actor.level < self.scope {
            return refuse("level", None);
        }
        // a pod that is away: the facility stages its changes (pending until the pod is back,
        // the router holds them as desired state); nobody else changes what is not running
        let staged = match self.placement.as_ref().map(|p| p.phase) {
            None | Some(Phase::Running) => false,
            Some(Phase::Gone) => return refuse("gone", None),
            Some(_) if actor.level == Scope::Facility => true,
            Some(_) => return refuse("unavailable", None),
        };
        let mut pts = self.points.clone();
        let mut fresh: Vec<PointRef> = Vec::new();
        for sp in &set.points {
            let at = PointRef { row: sp.row.clone(), col: sp.col.clone() };
            let (Some(row), Some(col)) = (self.row(&sp.row), self.column(&sp.col)) else {
                return refuse("unknown", Some(at));
            };
            let existing = pts.iter().position(|p| p.row == sp.row && p.col == sp.col);
            if self.fixed(&sp.col) || sp.mode == Some(Mode::Fixed) || existing.is_some_and(|i| pts[i].mode == Mode::Fixed) {
                return refuse("fixed", Some(at));
            }
            if let Some(i) = existing {
                if !self.may_change(actor, &pts[i]) {
                    return refuse("locked", Some(at));
                }
            }
            let protected = self.rules.no_mute.iter().any(|r| matches(r, &sp.row));
            if !sp.on {
                if let Some(i) = existing {
                    if protected {
                        return refuse("rule:no_mute", Some(at));
                    }
                    pts.remove(i);
                }
                continue;
            }
            if self.rules.exclude_self && row.common.owner.is_some() && row.common.owner == col.common.owner {
                return refuse("rule:exclude_self", Some(at));
            }
            if let Some(g) = sp.gain_db {
                if protected && g == f64::NEG_INFINITY {
                    return refuse("rule:no_mute", Some(at));
                }
                if self.rules.min_gain_db.is_some_and(|min| g < min) {
                    return refuse("rule:min_gain_db", Some(at));
                }
                if let Some([lo, hi]) = self.rules.gain_range {
                    if !actor.admin && g != f64::NEG_INFINITY && !(lo..=hi).contains(&g) {
                        return refuse("rule:gain_range", Some(at));
                    }
                }
            }
            // a post-RX map reads shared memory: only within one MXL domain (across hosts the
            // router routes a network leg instead)
            if col.kind == ColumnKind::Map {
                if let (Some(a), Some(b)) = (self.domain_of(&row.common), self.domain_of(&col.common)) {
                    if a != b {
                        return refuse("domain", Some(at));
                    }
                }
            }
            if let Some(pairs) = &sp.channels {
                let fits = |c: u32, n: Option<u32>| n.is_none_or(|n| c < n);
                if pairs.iter().any(|[s, d]| !fits(*s, row.common.channels) || !fits(*d, col.common.channels)) {
                    return refuse("channels", Some(at));
                }
            }

            // what the new point displaces in its column
            let displaced = |p: &Point| -> bool {
                if p.col != sp.col || p.row == sp.row {
                    return false;
                }
                if col.kind != ColumnKind::Sum {
                    return true;
                }
                let excl = |id: &str| self.rules.exclusive_rows.iter().any(|r| matches(r, id));
                if excl(&sp.row) || excl(&p.row) {
                    return true;
                }
                self.rules.exclusive_in_column.iter().any(|pat| matches(pat, &sp.row) && matches(pat, &p.row))
            };
            for p in pts.iter().filter(|p| displaced(p)) {
                if !self.may_change(actor, p) {
                    return refuse("locked", Some(p.at()));
                }
                if p.mode == Mode::Fixed {
                    return refuse("fixed", Some(p.at()));
                }
                if self.rules.no_mute.iter().any(|r| matches(r, &p.row)) {
                    return refuse("rule:no_mute", Some(p.at()));
                }
            }
            pts.retain(|p| !displaced(p));

            let old = existing.and_then(|_| pts.iter().position(|p| p.row == sp.row && p.col == sp.col));
            let before = old.map(|i| pts[i].clone());
            let point = Point {
                row: sp.row.clone(),
                col: sp.col.clone(),
                on: true,
                gain_db: sp.gain_db.or(before.as_ref().and_then(|b| b.gain_db)),
                channels: sp.channels.clone().or(before.as_ref().and_then(|b| b.channels.clone())),
                mode: sp.mode.or(before.as_ref().map(|b| b.mode)).unwrap_or_default(),
                owner: actor.owner.clone(),
                locked: sp.locked.or(before.as_ref().map(|b| b.locked)).unwrap_or(false),
                provenance: sp.provenance.clone().unwrap_or_else(|| format!("set by {}", actor.owner)),
                state: if staged { PointState::Pending } else { PointState::Ok },
            };
            match old {
                Some(i) => pts[i] = point,
                None => pts.push(point),
            }
            if !before.as_ref().is_some_and(|b| b.on) {
                fresh.push(at.clone());
            }
            if let Some(max) = self.rules.max_points {
                if pts.iter().filter(|p| p.col == sp.col).count() > max as usize {
                    return refuse("rule:max_points", Some(at));
                }
            }
        }

        // the budget: what the pod was given (a change that lowers the cost always passes, so a
        // pod over a lowered budget can still be brought back under it)
        if let Some(b) = &self.rules.budget {
            let (now, after) = (self.cost_of(&self.points), self.cost_of(&pts));
            if after > b.capacity + 1e-9 && after > now {
                return refuse("rule:budget", None);
            }
        }

        // loops: the graph without the new points, then each new point in turn
        let mut g = ctx.graph.cloned().unwrap_or_default();
        let q = |id: &str| qualify(ctx.ns, id);
        for e in self.edges.iter().flatten().filter(|e| e.tapped) {
            g.link(&q(&e.from), &q(&e.to));
        }
        for p in pts.iter().filter(|p| p.on && !fresh.contains(&p.at())) {
            g.link(&q(&p.row), &q(&p.col));
        }
        let token = confirm_token(self, set);
        // a new point a later one in the same set displaced is not there any more
        fresh.retain(|at| pts.iter().any(|p| p.row == at.row && p.col == at.col));
        for at in &fresh {
            let (from, to) = (q(&at.row), q(&at.col));
            if let Some(path) = g.cycle_with(&from, &to) {
                if self.loop_policy == LoopPolicy::Refuse {
                    return Outcome::Refused(Refusal { reason: "loop".into(), at: Some(at.clone()), path: Some(path) });
                }
                if set.confirm.as_deref() != Some(token.as_str()) {
                    return Outcome::Warn { path, confirm_token: token };
                }
                if let Some(p) = pts.iter_mut().find(|p| p.row == at.row && p.col == at.col) {
                    p.state = PointState::Loop;
                }
            }
            g.link(&from, &to);
        }

        let mut delta = Delta { matrix: self.matrix.clone(), version: self.version, ..Delta::default() };
        delta.removed = self.points.iter().filter(|o| !pts.iter().any(|p| p.row == o.row && p.col == o.col)).map(Point::at).collect();
        delta.points = pts.iter().filter(|p| !self.points.contains(p)).cloned().collect();
        if !delta.is_empty() {
            self.points = pts;
            self.version += 1;
            delta.version = self.version;
        }
        Outcome::Applied(delta)
    }

    /// Recalls a salvo: its points as one `set`, each naming the salvo unless it says otherwise.
    pub fn recall(&mut self, salvo: &Salvo, actor: &Actor, ctx: Context, confirm: Option<String>) -> Outcome {
        let points = salvo
            .points
            .iter()
            .map(|p| SetPoint { provenance: p.provenance.clone().or_else(|| Some(format!("salvo {}", salvo.name))), ..p.clone() })
            .collect();
        let set = Set { id: format!("salvo:{}", salvo.name), matrix: self.matrix.clone(), points, if_version: None, confirm };
        self.apply(&set, actor, ctx)
    }

    /// A node whose truth is its engine's state (the audiomixer's patch, the intercom core's
    /// configuration) derives the matrix from that state and follows it: this copy becomes `now`,
    /// and what changed is one delta with one new version. A change a delta cannot carry (rules,
    /// edges, the loop policy, the scope or the parent) is [`Follow::Snapshot`]: send the whole
    /// matrix. Rows and columns keep `now`'s order here; a subscriber appends new ones.
    pub fn follow(&mut self, now: &Matrix) -> Follow {
        let same_shape = self.rules == now.rules
            && self.edges == now.edges
            && self.loop_policy == now.loop_policy
            && self.scope == now.scope
            && self.parent == now.parent
            && self.matrix == now.matrix;
        if !same_shape {
            let version = self.version + 1;
            *self = Matrix { version, ..now.clone() };
            return Follow::Snapshot;
        }
        let mut d = Delta { matrix: self.matrix.clone(), ..Delta::default() };
        d.rows = now.rows.iter().filter(|r| self.row(&r.id) != Some(r)).cloned().collect();
        d.columns = now.columns.iter().filter(|c| self.column(&c.id) != Some(c)).cloned().collect();
        d.removed_rows = self.rows.iter().filter(|r| now.row(&r.id).is_none()).map(|r| r.id.clone()).collect();
        d.removed_columns = self.columns.iter().filter(|c| now.column(&c.id).is_none()).map(|c| c.id.clone()).collect();
        d.points = now.points.iter().filter(|p| self.point(&p.row, &p.col) != Some(p)).cloned().collect();
        // points gone with their row or column need no entry of their own
        d.removed = self
            .points
            .iter()
            .filter(|p| now.point(&p.row, &p.col).is_none() && now.row(&p.row).is_some() && now.column(&p.col).is_some())
            .map(Point::at)
            .collect();
        if self.placement != now.placement {
            d.placement = now.placement.clone().map(Box::new);
        }
        if d.is_empty() {
            return Follow::Same;
        }
        let version = self.version + 1;
        *self = Matrix { version, ..now.clone() };
        d.version = version;
        Follow::Delta(d)
    }

    /// The cluster's side: the pod moved, stopped or came back (from the operator's MediaFunction
    /// status). Back to running, the staged points are made live by the pod and turn `ok`.
    pub fn set_placement(&mut self, placement: Placement) -> Delta {
        if self.placement.as_ref() == Some(&placement) {
            return Delta { matrix: self.matrix.clone(), version: self.version, ..Delta::default() };
        }
        let back = placement.phase == Phase::Running && self.placement.as_ref().is_some_and(|p| p.phase != Phase::Running);
        let mut points = Vec::new();
        if back {
            for p in self.points.iter_mut().filter(|p| p.state == PointState::Pending) {
                p.state = PointState::Ok;
                points.push(p.clone());
            }
        }
        self.placement = Some(placement.clone());
        self.bump(Delta { placement: Some(Box::new(placement)), points, ..Delta::default() })
    }

    /// The node adds or changes a row (its definition, not the protocol).
    pub fn upsert_row(&mut self, row: Row) -> Delta {
        match self.rows.iter_mut().find(|r| r.id == row.id) {
            Some(r) if *r == row => return Delta { matrix: self.matrix.clone(), version: self.version, ..Delta::default() },
            Some(r) => *r = row.clone(),
            None => self.rows.push(row.clone()),
        }
        self.bump(Delta { rows: vec![row], ..Delta::default() })
    }

    pub fn upsert_column(&mut self, col: Column) -> Delta {
        match self.columns.iter_mut().find(|c| c.id == col.id) {
            Some(c) if *c == col => return Delta { matrix: self.matrix.clone(), version: self.version, ..Delta::default() },
            Some(c) => *c = col.clone(),
            None => self.columns.push(col.clone()),
        }
        self.bump(Delta { columns: vec![col], ..Delta::default() })
    }

    /// A row goes, and its points with it.
    pub fn remove_row(&mut self, id: &str) -> Delta {
        if !self.rows.iter().any(|r| r.id == id) {
            return Delta { matrix: self.matrix.clone(), version: self.version, ..Delta::default() };
        }
        self.rows.retain(|r| r.id != id);
        self.points.retain(|p| p.row != id);
        self.bump(Delta { removed_rows: vec![id.into()], ..Delta::default() })
    }

    pub fn remove_column(&mut self, id: &str) -> Delta {
        if !self.columns.iter().any(|c| c.id == id) {
            return Delta { matrix: self.matrix.clone(), version: self.version, ..Delta::default() };
        }
        self.columns.retain(|c| c.id != id);
        self.points.retain(|p| p.col != id);
        self.bump(Delta { removed_columns: vec![id.into()], ..Delta::default() })
    }

    fn bump(&mut self, d: Delta) -> Delta {
        self.version += 1;
        Delta { matrix: self.matrix.clone(), version: self.version, ..d }
    }

    /// A subscriber's copy takes a delta, or asks for a new snapshot when one is missing.
    pub fn apply_delta(&mut self, d: &Delta) -> Result<(), Gap> {
        if d.is_empty() && d.version == self.version {
            return Ok(());
        }
        if d.version != self.version + 1 {
            return Err(Gap { have: self.version, got: d.version });
        }
        for r in &d.rows {
            match self.rows.iter_mut().find(|x| x.id == r.id) {
                Some(x) => *x = r.clone(),
                None => self.rows.push(r.clone()),
            }
        }
        for c in &d.columns {
            match self.columns.iter_mut().find(|x| x.id == c.id) {
                Some(x) => *x = c.clone(),
                None => self.columns.push(c.clone()),
            }
        }
        self.rows.retain(|r| !d.removed_rows.contains(&r.id));
        self.columns.retain(|c| !d.removed_columns.contains(&c.id));
        self.points.retain(|p| !d.removed_rows.contains(&p.row) && !d.removed_columns.contains(&p.col));
        self.points.retain(|p| !d.removed.iter().any(|r| r.row == p.row && r.col == p.col));
        for p in &d.points {
            match self.points.iter_mut().find(|x| x.row == p.row && x.col == p.col) {
                Some(x) => *x = p.clone(),
                None => self.points.push(p.clone()),
            }
        }
        if let Some(p) = &d.placement {
            self.placement = Some((**p).clone());
        }
        self.version = d.version;
        Ok(())
    }

    /// The part a subscriber shows: a 4096 x 4096 matrix never travels whole.
    pub fn window(&self, v: &View) -> Matrix {
        let cut = |n: usize, r: Option<[usize; 2]>| r.map_or(0..n, |[a, b]| a.min(n)..b.min(n).max(a.min(n)));
        let rows = self.rows[cut(self.rows.len(), v.rows)].to_vec();
        let columns = self.columns[cut(self.columns.len(), v.cols)].to_vec();
        let points = self.points.iter().filter(|p| rows.iter().any(|r| r.id == p.row) && columns.iter().any(|c| c.id == p.col)).cloned().collect();
        Matrix { rows, columns, points, ..self.clone() }
    }

    /// A delta cut to what a window shows (rows and columns by id, as the window has them).
    pub fn delta_for(&self, d: &Delta, window: &Matrix) -> Delta {
        let row = |id: &str| window.rows.iter().any(|r| r.id == id);
        let col = |id: &str| window.columns.iter().any(|c| c.id == id);
        Delta {
            points: d.points.iter().filter(|p| row(&p.row) && col(&p.col)).cloned().collect(),
            removed: d.removed.iter().filter(|p| row(&p.row) && col(&p.col)).cloned().collect(),
            ..d.clone()
        }
    }
}

/// The same change at the same version gives the same token: a confirmation is for what was
/// warned about, not for whatever comes next.
fn confirm_token(m: &Matrix, set: &Set) -> String {
    let body = serde_json::to_string(&set.points).unwrap_or_default();
    let mut h: u64 = 0xcbf29ce484222325;
    for b in m.matrix.bytes().chain(m.version.to_le_bytes()).chain(body.bytes()) {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    format!("{:016x}", h)
}

/// Ids of the points that are on in a column, in order (tests, frontends).
pub fn rows_on(m: &Matrix, col: &str) -> Vec<String> {
    m.in_column(col).filter(|p| p.on).map(|p| p.row.clone()).collect()
}

#[cfg(test)]
mod tests;
