// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! A control surface's faders and meters (`MaPanelFaders` 1.2.2.0.9, `MaPanelMeters` 1.2.2.0.10, mxl-orchestrator
//! PROPOSAL-2026-12-13-EDGE-FUNCTIONS §3.3, from the FC8X motor-fader board): members under the device's `controls`
//! block ([`Ncp::controls_block`]), usually in one block per panel (`controls/panel/faders`, `controls/panel/meters`),
//! that an edge port of type `ControlSurface` names in its `controlsRole` ([`crate::EdgePort::set_controls_role`]).
//!
//! - Lease scope (§4): the port's lease token is the controls' write token. While the port is leased, a write without
//!   the current token is refused (409) naming the owner; while it is free, writes are open (setup by hand); while it
//!   is `Unknown` (bridge start) writes are refused until the router re-asserts (C-EDGE-4 extended to the controls). A
//!   member no port names is open: so is a member under a port not yet named (create the port and call
//!   [`crate::EdgePort::set_controls_role`] before serving IS-12), and again once that port is removed. An object added
//!   outside the `controls` tree is never lease-checked. A bank is leased only as a whole: the lease covers the whole
//!   member, all banks. The check covers MaPanelFaders and MaPanelMeters only for now: a MaMatrix's `SetPoints` and a
//!   plain property Set (1m2) under a controlsRole are not checked yet (a follow-up, proposal §4).
//! - Writes (`SetPositions`, `SetMotor`, `SetLevels`) are checked whole, then go to the application's
//!   [`PanelWriteFn`] (resolved: fractions for the faders, clamped dBFS for the meters). Only once it says ok does the
//!   model change: the faders' targets with a `PropertyChanged` on `faders` (a device that does not report its motor's
//!   moves would otherwise never show them), the motor flag likewise, the meters' levels WITHOUT one: at most one a
//!   second as a sampled summary ([`SUMMARY_EVERY`]; [`Ncp::edge_tick`] sends the last one when writes stop).
//! - The device's own moves come in through [`PanelFaders::moved`] / [`PanelFaders::touched`]: the strip's state with
//!   its `PropertyChanged`, and the `FaderMoved` / `Touched` event.
//! - The dB law ([`Law`]): linear in dB over `rangeDb` from the bottom stop (min) to the top (max); a position below
//!   the floor's point reads `floorDb`, only the bottom stop (0) reads null.
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::classes::derives_from;
use crate::device::{Change, Inner, MethodResult, Ncp, Object, ROOT_OID, status};
use crate::edge::{CLASS_EDGE_PORT, STATE_UNKNOWN};
use crate::monitor::Status;

pub const CLASS_PANEL_FADERS: &[i64] = &[1, 2, 2, 0, 9];
pub const CLASS_PANEL_METERS: &[i64] = &[1, 2, 2, 0, 10];
/// The root's block for an edge function's controls (EDGE-FUNCTIONS §3.2).
pub const CONTROLS_ROLE: &str = "controls";
/// A meters object's `meters` notifies at most this often (a sampled summary, never per `SetLevels`).
pub const SUMMARY_EVERY: Duration = Duration::from_secs(1);

const P_LAW: (i64, i64) = (4, 1);
const P_RANGE: (i64, i64) = (4, 2);
const P_FLOOR: (i64, i64) = (4, 3);
const P_REPORTS_MOTOR: (i64, i64) = (4, 4);
const P_FADERS: (i64, i64) = (4, 5);
const P_BANKS: (i64, i64) = (4, 6);
const E_FADER_MOVED: (i64, i64) = (4, 1);
const E_TOUCHED: (i64, i64) = (4, 2);
const P_METERS: (i64, i64) = (4, 1);
const P_SCALE: (i64, i64) = (4, 2);

/// A fader surface's law (`MaPanelFaderLaw` with `rangeDb` and `floorDb`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Law {
    /// The device reports a fraction only: `positionDb` is always null, a `positionDb` write is refused.
    Fraction,
    /// Linear in dB from `min` (the bottom stop) to `max` (the top); below `floor` a position reads `floor`.
    Db { min: f64, max: f64, floor: f64 },
}

impl Law {
    /// `positionDb` for a position: null on a fraction law and at the bottom stop (closed), `floor` from the bottom
    /// stop up to the floor's point, then the law.
    pub fn position_db(&self, position: f64) -> Option<f64> {
        match *self {
            Law::Fraction => None,
            Law::Db { .. } if position <= 0.0 => None,
            Law::Db { min, max, floor } => Some((min + position.min(1.0) * (max - min)).max(floor)),
        }
    }

    /// The position for a dB value, clamped to `floor..=max` (the device cannot show less than its last scale mark:
    /// a value below it goes to the floor's point; to close a fader write `position` 0). None on a fraction law.
    pub fn position_of_db(&self, db: f64) -> Option<f64> {
        match *self {
            Law::Fraction => None,
            Law::Db { min, max, floor } => Some((db.clamp(floor, max) - min) / (max - min)),
        }
    }

    fn check(&self) -> Result<(), String> {
        match *self {
            Law::Fraction => Ok(()),
            Law::Db { min, max, floor } if min.is_finite() && max.is_finite() && floor.is_finite() && min < max && (min..=max).contains(&floor) => Ok(()),
            Law::Db { min, max, floor } => Err(format!("fader law: rangeDb {min}..{max} with floorDb {floor} (want min < max, floor inside)")),
        }
    }
}

/// One strip (`MaPanelFader`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fader {
    pub index: u32,
    pub position: f64,
    pub position_db: Option<f64>,
    /// None: the motor cannot be switched.
    pub motor_on: Option<bool>,
    /// None: touch not reported.
    pub touched: Option<bool>,
}

/// `MaPanelFaderBanks`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Banks {
    pub size: u32,
    pub count: u32,
    /// None: the device switches banks itself and does not report which shows.
    pub current: Option<u32>,
}

/// `MaPanelFaderCause`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Cause {
    User = 0,
    Motor = 1,
    Unknown = 2,
}

/// What a fader surface is.
#[derive(Debug, Clone, PartialEq)]
pub struct FadersInfo {
    pub law: Law,
    /// True: the device also reports its motor's moves and cannot tell them from a user's.
    pub reports_motor_moves: bool,
    /// None: one bank of `strips`; Some: `strips` must be `size * count` (all banks' strips, by index).
    pub banks: Option<Banks>,
    pub strips: u32,
    /// The motor can be switched (motorOn true at start), else motorOn null and `SetMotor` refused.
    pub motor_switchable: bool,
    /// The device reports touch (touched false at start), else touched null.
    pub reports_touch: bool,
}

/// One meter (`MaPanelMeter`), dBFS.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Meter {
    pub index: u32,
    pub level: f64,
    /// None: the device has no separate peak indication.
    pub peak: Option<f64>,
}

/// `MaPanelMeterScale`.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeterScale {
    pub min_db: f64,
    pub max_db: f64,
    pub rate_hz: f64,
}

/// What a meter surface is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MetersInfo {
    pub count: u32,
    pub scale: MeterScale,
    /// The device shows a peak beside each level, else peak null.
    pub peaks: bool,
}

/// A write for the application to show on the device, checked and resolved.
#[derive(Debug, Clone, PartialEq)]
pub enum PanelWrite {
    /// `SetPositions`: (strip, fraction 0..1), a `positionDb` already through the law.
    Positions { oid: u64, role_path: Vec<String>, positions: Vec<(u32, f64)> },
    /// `SetMotor`.
    Motor { oid: u64, role_path: Vec<String>, index: u32, on: bool },
    /// `SetLevels`, clamped to the scale (peak None where the device has none).
    Levels { oid: u64, role_path: Vec<String>, levels: Vec<Meter> },
}

/// The application's answer to a write: `MethodResult::ok_empty()` when the device takes it (the model then follows),
/// else an error status. Called inline on the IS-12 session's task, without the device's lock and WITHOUT a timeout:
/// a blocking call stalls that session, and on a `current_thread` runtime every IS-12 session of the app. Hand the
/// write off bounded and return at once: a `try_send` to a bounded channel that a driver task drains, and a refusal
/// (e.g. `MethodResult::err(status::DEVICE_ERROR, "busy")`) when the channel is full.
pub type PanelWriteFn = Arc<dyn Fn(&PanelWrite) -> MethodResult + Send + Sync>;

/// A [`PanelWriteFn`] from a closure.
pub fn panel_write_fn<F>(f: F) -> PanelWriteFn
where
    F: Fn(&PanelWrite) -> MethodResult + Send + Sync + 'static,
{
    Arc::new(f)
}

/// What the device keeps beside a panel object.
pub(crate) struct Slot {
    write: PanelWriteFn,
    law: Law,
    scale: Option<MeterScale>,
    peaks: bool,
    /// Meters: when `meters` last notified, and whether it changed since.
    summary_at: Instant,
    dirty: bool,
}

/// A fader object; cheap to clone, removed with [`PanelFaders::remove`] (or with its block).
#[derive(Clone)]
pub struct PanelFaders {
    ncp: Ncp,
    pub oid: u64,
}

/// A meter object; cheap to clone, removed with [`PanelMeters::remove`] (or with its block).
#[derive(Clone)]
pub struct PanelMeters {
    ncp: Ncp,
    pub oid: u64,
}

fn new_object(class_id: &[i64], role: &str, owner: u64, user_label: Option<&str>) -> Object {
    let mut o = Object {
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
    };
    o.props.insert((2, 1), json!(true)); // NcWorker.enabled
    o.props.insert((3, 1), json!(Status::Inactive as u8)); // overallStatus
    o.props.insert((3, 2), Value::Null); // overallStatusMessage
    o.props.insert((3, 3), json!(3)); // statusReportingDelay, s
    o
}

impl Ncp {
    /// The `controls` block under the root (an edge function's controls, EDGE-FUNCTIONS §3.2), added on first use.
    /// Put one block per panel in it ([`Ncp::add_block`]) and the panel's objects in that.
    pub fn controls_block(&self) -> u64 {
        if let Some(oid) = self.find_member(ROOT_OID, CONTROLS_ROLE) {
            return oid;
        }
        match self.add_block(ROOT_OID, CONTROLS_ROLE, Some("Controls")) {
            Ok(oid) => oid,
            // another thread added it in between
            Err(_) => self.find_member(ROOT_OID, CONTROLS_ROLE).unwrap_or(ROOT_OID),
        }
    }

    /// A fader surface under block `owner` (in the `controls` tree, so a port's lease covers it). Every strip starts
    /// at the bottom stop. `write`: how the device shows `SetPositions` / `SetMotor`.
    pub fn add_panel_faders(&self, owner: u64, role: &str, user_label: Option<&str>, info: &FadersInfo, write: PanelWriteFn) -> Result<PanelFaders, String> {
        info.law.check()?;
        if let Some(b) = info.banks {
            if b.size.checked_mul(b.count) != Some(info.strips) || b.current.is_some_and(|c| c >= b.count) {
                return Err(format!("fader banks {}x{} (current {:?}) don't fit {} strips", b.size, b.count, b.current, info.strips));
            }
        }
        let mut o = new_object(CLASS_PANEL_FADERS, role, owner, user_label);
        let (law, range, floor) = match info.law {
            Law::Fraction => (0, Value::Null, Value::Null),
            Law::Db { min, max, floor } => (1, json!({ "min": min, "max": max }), json!(floor)),
        };
        let faders: Vec<Fader> = (0..info.strips)
            .map(|index| Fader {
                index,
                position: 0.0,
                position_db: None,
                motor_on: info.motor_switchable.then_some(true),
                touched: info.reports_touch.then_some(false),
            })
            .collect();
        for (p, v) in [(P_LAW, json!(law)), (P_RANGE, range), (P_FLOOR, floor), (P_REPORTS_MOTOR, json!(info.reports_motor_moves)), (P_FADERS, json!(faders)), (P_BANKS, json!(info.banks))] {
            o.props.insert(p, v);
        }
        let oid = self.add_member(owner, o, None)?;
        let slot = Slot { write, law: info.law, scale: None, peaks: false, summary_at: Instant::now(), dirty: false };
        self.inner.lock().unwrap().panels.insert(oid, slot);
        Ok(PanelFaders { ncp: self.clone(), oid })
    }

    /// A meter surface under block `owner`; every meter starts at the scale's bottom. `write`: how the device shows
    /// `SetLevels`.
    pub fn add_panel_meters(&self, owner: u64, role: &str, user_label: Option<&str>, info: &MetersInfo, write: PanelWriteFn) -> Result<PanelMeters, String> {
        let s = info.scale;
        if !(s.min_db.is_finite() && s.max_db.is_finite() && s.min_db < s.max_db && s.rate_hz.is_finite() && s.rate_hz > 0.0) {
            return Err(format!("meter scale {}..{} dB at {} Hz", s.min_db, s.max_db, s.rate_hz));
        }
        let mut o = new_object(CLASS_PANEL_METERS, role, owner, user_label);
        let meters: Vec<Meter> = (0..info.count).map(|index| Meter { index, level: s.min_db, peak: info.peaks.then_some(s.min_db) }).collect();
        o.props.insert(P_METERS, json!(meters));
        o.props.insert(P_SCALE, json!(s));
        let oid = self.add_member(owner, o, None)?;
        let slot = Slot { write, law: Law::Fraction, scale: Some(s), peaks: info.peaks, summary_at: Instant::now(), dirty: false };
        self.inner.lock().unwrap().panels.insert(oid, slot);
        Ok(PanelMeters { ncp: self.clone(), oid })
    }

    /// Sends the sampled `meters` summary of every meter object written to since its last one, if that is
    /// [`SUMMARY_EVERY`] ago (from [`Ncp::edge_tick`]).
    pub(crate) fn panel_tick(&self) {
        let due: Vec<u64> = {
            let mut g = self.inner.lock().unwrap();
            let due: Vec<u64> = g.panels.iter().filter(|(_, s)| s.dirty && s.summary_at.elapsed() >= SUMMARY_EVERY).map(|(o, _)| *o).collect();
            for oid in &due {
                let s = g.panels.get_mut(oid).unwrap();
                s.dirty = false;
                s.summary_at = Instant::now();
            }
            due
        };
        for oid in due {
            self.changed(oid, P_METERS);
        }
    }
}

/// The edge port whose `controlsRole` covers `oid` (its role path below `controls` is the port's or starts with it):
/// Ok when there is none or the write may go, else the refusal.
pub(crate) fn check_lease(g: &Inner, oid: u64, token: Option<&str>) -> Result<(), MethodResult> {
    let mut path = Vec::new();
    let mut at = Some(oid);
    while let Some(o) = at.filter(|a| *a != ROOT_OID).and_then(|a| g.objects.get(&a)) {
        path.push(o.role.as_str());
        at = o.owner;
    }
    path.reverse();
    if path.first() != Some(&CONTROLS_ROLE) {
        return Ok(());
    }
    let below = &path[1..];
    let port = g.objects.iter().find(|(_, o)| {
        derives_from(&o.class_id, CLASS_EDGE_PORT)
            && o.props.get(&(4, 17)).and_then(Value::as_str).is_some_and(|cr| {
                let cr: Vec<&str> = cr.split('/').collect();
                below.len() >= cr.len() && below[..cr.len()] == cr[..]
            })
    });
    let Some((port_oid, port)) = port else { return Ok(()) };
    if let Some(l) = g.edge.get(port_oid) {
        if token == Some(l.token.as_str()) {
            return Ok(());
        }
        let owner = port.props.get(&(4, 8)).and_then(Value::as_str).unwrap_or("?");
        return Err(MethodResult::err(status::CONFLICT, format!("leased by '{owner}' (edge port '{}')", port.role)));
    }
    if port.props.get(&(4, 7)).and_then(Value::as_u64) == Some(STATE_UNKNOWN as u64) {
        return Err(MethodResult::err(status::CONFLICT, format!("unknown: edge port '{}' waits for the router's re-assert", port.role)));
    }
    Ok(())
}

fn faders_of(g: &Inner, oid: u64) -> Vec<Fader> {
    g.objects.get(&oid).and_then(|o| o.props.get(&P_FADERS)).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
}

fn meters_of(g: &Inner, oid: u64) -> Vec<Meter> {
    g.objects.get(&oid).and_then(|o| o.props.get(&P_METERS)).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
}

fn role_path(g: &Inner, oid: u64) -> Vec<String> {
    let mut path = Vec::new();
    let mut at = Some(oid);
    while let Some(o) = at.filter(|a| *a != ROOT_OID).and_then(|a| g.objects.get(&a)) {
        path.push(o.role.clone());
        at = o.owner;
    }
    path.reverse();
    path
}

fn bad(msg: impl Into<String>) -> MethodResult {
    MethodResult::err(status::PARAMETER_ERROR, msg)
}

/// A finite number, or None; Err for anything else that isn't null/absent.
fn number(v: &Value, what: &str) -> Result<Option<f64>, MethodResult> {
    match v {
        Value::Null => Ok(None),
        v => v.as_f64().filter(|x| x.is_finite()).map(Some).ok_or_else(|| bad(format!("{what}: a finite number"))),
    }
}

/// A panel object's methods (level 4): faders 1 SetPositions, 2 SetMotor; meters 1 SetLevels.
pub(crate) fn invoke(ncp: &Ncp, oid: u64, class_id: &[i64], index: i64, args: &Value) -> MethodResult {
    let faders = derives_from(class_id, CLASS_PANEL_FADERS);
    let token = args.get("leaseToken").and_then(Value::as_str);
    // checked and resolved under the lock, the application asked without it
    let (write, request) = {
        let g = ncp.inner.lock().unwrap();
        let Some(slot) = g.panels.get(&oid) else { return MethodResult::err(status::DEVICE_ERROR, "the panel object isn't ready") };
        if let Err(r) = check_lease(&g, oid, token) {
            return r;
        }
        let role_path = role_path(&g, oid);
        let request = match (faders, index) {
            (true, 1) => {
                let strips = faders_of(&g, oid);
                let Some(list) = args.get("positions").and_then(Value::as_array) else { return bad("SetPositions: positions (a sequence) is required") };
                let mut positions: Vec<(u32, f64)> = Vec::new();
                for e in list {
                    let Some(i) = e.get("index").and_then(Value::as_u64).filter(|i| (*i as usize) < strips.len()) else {
                        return bad(format!("SetPositions: no strip {} (0..{})", e.get("index").unwrap_or(&Value::Null), strips.len()));
                    };
                    let i = i as u32;
                    if positions.iter().any(|(j, _)| *j == i) {
                        return bad(format!("SetPositions: strip {i} given twice"));
                    }
                    let p = match number(e.get("position").unwrap_or(&Value::Null), "position") {
                        Ok(p) => p,
                        Err(r) => return r,
                    };
                    let db = match number(e.get("positionDb").unwrap_or(&Value::Null), "positionDb") {
                        Ok(d) => d,
                        Err(r) => return r,
                    };
                    let p = match (p, db) {
                        (Some(p), None) if (0.0..=1.0).contains(&p) => p,
                        (Some(p), None) => return bad(format!("SetPositions: strip {i}: position {p} outside 0..1")),
                        (None, Some(d)) => match slot.law.position_of_db(d) {
                            Some(p) => p,
                            None => return bad(format!("SetPositions: strip {i}: positionDb on a fraction law (write position)")),
                        },
                        _ => return bad(format!("SetPositions: strip {i}: exactly one of position and positionDb")),
                    };
                    positions.push((i, p));
                }
                PanelWrite::Positions { oid, role_path, positions }
            }
            (true, 2) => {
                let strips = faders_of(&g, oid);
                let Some(i) = args.get("index").and_then(Value::as_u64).filter(|i| (*i as usize) < strips.len()) else {
                    return bad(format!("SetMotor: no strip {} (0..{})", args.get("index").unwrap_or(&Value::Null), strips.len()));
                };
                let Some(on) = args.get("on").and_then(Value::as_bool) else { return bad("SetMotor: on (a boolean) is required") };
                if strips[i as usize].motor_on.is_none() {
                    return MethodResult::err(status::METHOD_NOT_IMPLEMENTED, format!("SetMotor: strip {i}'s motor cannot be switched (not supported)"));
                }
                PanelWrite::Motor { oid, role_path, index: i as u32, on }
            }
            (false, 1) => {
                let scale = slot.scale.expect("a meters slot has its scale");
                let count = meters_of(&g, oid).len();
                let Some(list) = args.get("levels").and_then(Value::as_array) else { return bad("SetLevels: levels (a sequence) is required") };
                let mut levels: Vec<Meter> = Vec::new();
                for e in list {
                    let Some(i) = e.get("index").and_then(Value::as_u64).filter(|i| (*i as usize) < count) else {
                        return bad(format!("SetLevels: no meter {} (0..{count})", e.get("index").unwrap_or(&Value::Null)));
                    };
                    let level = match number(e.get("level").unwrap_or(&Value::Null), "level") {
                        Ok(Some(l)) => l,
                        Ok(None) => return bad(format!("SetLevels: meter {i}: level is required")),
                        Err(r) => return r,
                    };
                    let peak = match number(e.get("peak").unwrap_or(&Value::Null), "peak") {
                        Ok(p) => p,
                        Err(r) => return r,
                    };
                    levels.retain(|m| m.index != i as u32);
                    levels.push(clamp_meter(scale, slot.peaks, i as u32, level, peak));
                }
                PanelWrite::Levels { oid, role_path, levels }
            }
            _ => return MethodResult::err(status::METHOD_NOT_IMPLEMENTED, format!("no method 4m{index}")),
        };
        (slot.write.clone(), request)
    };
    let r = write(&request);
    if r.status != status::OK {
        return r;
    }
    // the device took it: the model follows (each a single read-modify-write)
    match request {
        PanelWrite::Positions { positions, .. } => {
            let _ = update_faders(ncp, oid, |law, strips| {
                for (i, p) in positions {
                    if let Some(f) = strips.get_mut(i as usize) {
                        f.position = p;
                        f.position_db = law.position_db(p);
                    }
                }
                Ok(None)
            });
        }
        PanelWrite::Motor { index, on, .. } => {
            let _ = update_faders(ncp, oid, |_, strips| {
                if let Some(f) = strips.get_mut(index as usize) {
                    f.motor_on = Some(on);
                }
                Ok(None)
            });
        }
        PanelWrite::Levels { levels, .. } => store_levels(ncp, oid, levels),
    }
    r
}

type FaderEvent = Option<((i64, i64), Value)>;

/// One read-modify-write of a faders object's `faders` under a single hold of the device's lock: `f` changes the
/// strips (Err: nothing changes) and may return an event (id, data). A change is stored and its `PropertyChanged`
/// sent, then the event, all inside the hold (a broadcast send does not block), so concurrent updates (the driver's
/// `moved`, a session's `SetPositions`) neither revert each other's strips nor reorder their notifications.
fn update_faders(ncp: &Ncp, oid: u64, f: impl FnOnce(Law, &mut Vec<Fader>) -> Result<FaderEvent, String>) -> Result<(), String> {
    let mut g = ncp.inner.lock().unwrap();
    let law = g.panels.get(&oid).map(|s| s.law).unwrap_or(Law::Fraction);
    let mut strips = faders_of(&g, oid);
    let event = f(law, &mut strips)?;
    let Some(o) = g.objects.get_mut(&oid) else { return Err(format!("no object {oid}")) };
    let v = json!(strips);
    if o.props.get(&P_FADERS) != Some(&v) {
        o.props.insert(P_FADERS, v.clone());
        let _ = ncp.changes.send(Change { oid, property: P_FADERS, value: v, event: crate::device::PROPERTY_CHANGED, sequence_item: None });
    }
    if let Some((id, data)) = event {
        let _ = ncp.changes.send(Change { oid, property: id, value: data, event: id, sequence_item: None });
    }
    Ok(())
}

/// A level and peak as the meters show them: clamped to the scale, peak None where the device has none.
fn clamp_meter(scale: MeterScale, peaks: bool, index: u32, level: f64, peak: Option<f64>) -> Meter {
    let clamp = |x: f64| x.clamp(scale.min_db, scale.max_db);
    Meter { index, level: clamp(level), peak: if peaks { Some(clamp(peak.unwrap_or(level))) } else { None } }
}

/// Stores levels (already clamped) under the sampled summary: no notification per call, at most one a second
/// ([`SUMMARY_EVERY`]), the last one sent by [`Ncp::edge_tick`]; nothing when nothing changed.
fn store_levels(ncp: &Ncp, oid: u64, levels: Vec<Meter>) {
    let mut g = ncp.inner.lock().unwrap();
    let mut all = meters_of(&g, oid);
    for m in levels {
        if let Some(x) = all.get_mut(m.index as usize) {
            *x = m;
        }
    }
    let Some(o) = g.objects.get_mut(&oid) else { return };
    let v = json!(all);
    if o.props.get(&P_METERS) != Some(&v) {
        o.props.insert(P_METERS, v);
        if let Some(s) = g.panels.get_mut(&oid) {
            s.dirty = true;
        }
    }
    let due = g.panels.get_mut(&oid).filter(|s| s.dirty && s.summary_at.elapsed() >= SUMMARY_EVERY).map(|s| {
        s.dirty = false;
        s.summary_at = Instant::now();
    });
    drop(g);
    if due.is_some() {
        ncp.changed(oid, P_METERS);
    }
}

impl PanelFaders {
    /// Every strip as the model has it.
    pub fn faders(&self) -> Vec<Fader> {
        faders_of(&self.ncp.inner.lock().unwrap(), self.oid)
    }

    /// The device moved a strip (`position` its fraction, clamped to 0..1): the strip's state with a `PropertyChanged`
    /// on `faders`, and a `FaderMoved` with `positionDb` from the law. Err for an unknown strip or a position that
    /// isn't a number.
    pub fn moved(&self, index: u32, position: f64, cause: Cause) -> Result<(), String> {
        if !position.is_finite() {
            return Err(format!("fader {index}: position {position}"));
        }
        let position = position.clamp(0.0, 1.0);
        update_faders(&self.ncp, self.oid, |law, strips| {
            let Some(f) = strips.get_mut(index as usize) else { return Err(format!("no fader {index}")) };
            f.position = position;
            f.position_db = law.position_db(position);
            let data = json!({ "index": index, "position": position, "positionDb": f.position_db, "cause": cause as u8 });
            Ok(Some((E_FADER_MOVED, data)))
        })
    }

    /// The positions the motors now have (strip, fraction 0..1), e.g. after the device carried out a SetPositions:
    /// `faders` with one `PropertyChanged` for the whole call, and no `FaderMoved` (the device's own report, not a
    /// move). Nothing changed: nothing sent. Err (and nothing changes) for an unknown strip or a position outside 0..1.
    pub fn shows(&self, positions: &[(u32, f64)]) -> Result<(), String> {
        update_faders(&self.ncp, self.oid, |law, strips| {
            for &(i, p) in positions {
                if !(0.0..=1.0).contains(&p) {
                    return Err(format!("fader {i}: position {p} outside 0..1"));
                }
                let Some(f) = strips.get_mut(i as usize) else { return Err(format!("no fader {i}")) };
                f.position = p;
                f.position_db = law.position_db(p);
            }
            Ok(None)
        })
    }

    /// The device reports a touch or a release: the strip's `touched` with a `PropertyChanged`, and a `Touched`
    /// event. Err for an unknown strip or on a surface that doesn't report touch (touched null).
    pub fn touched(&self, index: u32, touched: bool) -> Result<(), String> {
        update_faders(&self.ncp, self.oid, |_, strips| {
            let Some(f) = strips.get_mut(index as usize) else { return Err(format!("no fader {index}")) };
            if f.touched.is_none() {
                return Err(format!("fader {index}: the surface doesn't report touch"));
            }
            f.touched = Some(touched);
            Ok(Some((E_TOUCHED, json!({ "index": index, "touched": touched }))))
        })
    }

    /// The bank layout as the device reports it now (`current` when it says which bank shows).
    pub fn set_banks(&self, banks: Option<Banks>) {
        self.ncp.set_internal(self.oid, P_BANKS, json!(banks));
    }

    /// The surface's own status (its link: BCP-008 overallStatus and its message).
    pub fn set_status(&self, status: Status, message: Option<&str>) {
        self.ncp.set_internal(self.oid, (3, 1), json!(status as u8));
        self.ncp.set_internal(self.oid, (3, 2), json!(message));
    }

    pub fn remove(self) {
        self.ncp.remove_object(self.oid);
    }
}

impl PanelMeters {
    /// Every meter as shown (the clamped levels of the last writes).
    pub fn meters(&self) -> Vec<Meter> {
        meters_of(&self.ncp.inner.lock().unwrap(), self.oid)
    }

    /// The levels the device shows now (dBFS), clamped as SetLevels clamps them (peak None where the device has none),
    /// under the same sampled summary: at most one `PropertyChanged` on `meters` a second, [`Ncp::edge_tick`] sends the
    /// last one; nothing changed: nothing sent. Err (and nothing changes) for an unknown meter or a level that isn't a
    /// number.
    pub fn shows(&self, levels: &[Meter]) -> Result<(), String> {
        let clamped = {
            let g = self.ncp.inner.lock().unwrap();
            let Some(slot) = g.panels.get(&self.oid) else { return Err("the panel object isn't ready".into()) };
            let scale = slot.scale.expect("a meters slot has its scale");
            let count = meters_of(&g, self.oid).len();
            let mut out: Vec<Meter> = Vec::new();
            for m in levels {
                if m.index as usize >= count {
                    return Err(format!("no meter {} (0..{count})", m.index));
                }
                if !m.level.is_finite() || m.peak.is_some_and(|p| !p.is_finite()) {
                    return Err(format!("meter {}: level {} peak {:?}", m.index, m.level, m.peak));
                }
                out.retain(|x| x.index != m.index);
                out.push(clamp_meter(scale, slot.peaks, m.index, m.level, m.peak));
            }
            out
        };
        store_levels(&self.ncp, self.oid, clamped);
        Ok(())
    }

    /// The surface's own status.
    pub fn set_status(&self, status: Status, message: Option<&str>) {
        self.ncp.set_internal(self.oid, (3, 1), json!(status as u8));
        self.ncp.set_internal(self.oid, (3, 2), json!(message));
    }

    pub fn remove(self) {
        self.ncp.remove_object(self.oid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{CLASS_MANAGER_OID, DeviceInfo};
    use crate::edge::{Direction, EdgePortInfo, PortType, STATE_FREE};
    use std::sync::Mutex;

    fn ncp() -> Ncp {
        Ncp::new(DeviceInfo {
            manufacturer: "t".into(),
            product: "fc8x".into(),
            product_key: "t".into(),
            revision: "0".into(),
            serial: "0".into(),
            device_name: "t".into(),
        })
    }

    const FC8X_LAW: Law = Law::Db { min: -72.0, max: 12.0, floor: -36.0 };

    fn fc8x_faders() -> FadersInfo {
        FadersInfo {
            law: FC8X_LAW,
            reports_motor_moves: false,
            banks: Some(Banks { size: 8, count: 2, current: None }),
            strips: 16,
            motor_switchable: false,
            reports_touch: false,
        }
    }

    fn surface_port() -> EdgePortInfo {
        EdgePortInfo { port_type: PortType::ControlSurface, direction: Direction::Both, channels_in: 0, channels_out: 0, label: "FC8X".into(), device_ids: vec![], profile: None }
    }

    type Log = Arc<Mutex<Vec<PanelWrite>>>;

    fn recorder() -> (PanelWriteFn, Log) {
        let log: Log = Default::default();
        let l = log.clone();
        (panel_write_fn(move |w| {
            l.lock().unwrap().push(w.clone());
            MethodResult::ok_empty()
        }), log)
    }

    /// controls/panel/{faders,meters} and a ControlSurface port naming "panel".
    fn panel(n: &Ncp) -> (crate::EdgePort, PanelFaders, PanelMeters, Log) {
        let block = n.add_block(n.controls_block(), "panel", Some("FC8X")).unwrap();
        let (w, log) = recorder();
        let f = n.add_panel_faders(block, "faders", None, &fc8x_faders(), w.clone()).unwrap();
        let info = MetersInfo { count: 16, scale: MeterScale { min_db: -60.0, max_db: 0.0, rate_hz: 10.0 }, peaks: false };
        let m = n.add_panel_meters(block, "meters", None, &info, w).unwrap();
        let p = n.add_edge_port("fc8x-1", &surface_port(), false).unwrap();
        p.set_controls_role(Some("panel")).unwrap();
        (p, f, m, log)
    }

    #[test]
    fn the_law_maps_bottom_stop_floor_and_top() {
        let l = FC8X_LAW;
        assert_eq!(l.position_db(0.0), None, "the bottom stop is closed");
        // just above the bottom stop, and up to the floor's point: the floor
        assert_eq!(l.position_db(1e-6), Some(-36.0));
        let floor_point = 36.0 / 84.0;
        assert_eq!(l.position_db(floor_point * 0.5), Some(-36.0));
        assert!((l.position_db(floor_point).unwrap() + 36.0).abs() < 1e-9);
        assert!((l.position_db(0.5).unwrap() + 30.0).abs() < 1e-9);
        assert_eq!(l.position_db(1.0), Some(12.0));
        // back: the floor's point, the top, clamped outside
        assert!((l.position_of_db(-36.0).unwrap() - floor_point).abs() < 1e-12);
        assert_eq!(l.position_of_db(12.0), Some(1.0));
        assert_eq!(l.position_of_db(20.0), Some(1.0));
        assert!((l.position_of_db(-50.0).unwrap() - floor_point).abs() < 1e-12, "below the floor: the floor's point");
        assert!((l.position_of_db(0.0).unwrap() - 72.0 / 84.0).abs() < 1e-12);
        // a fraction law has no dB
        assert_eq!(Law::Fraction.position_db(0.7), None);
        assert_eq!(Law::Fraction.position_of_db(-10.0), None);
        assert!(Law::Db { min: 0.0, max: -1.0, floor: 0.0 }.check().is_err());
        assert!(Law::Db { min: -72.0, max: 12.0, floor: -80.0 }.check().is_err());
    }

    #[test]
    fn the_classes_and_datatypes_are_served() {
        let n = ncp();
        let get = |cid: Value| n.invoke(CLASS_MANAGER_OID, (3, 1), &json!({ "classId": cid, "includeInherited": true })).value.unwrap();
        let f = get(json!([1, 2, 2, 0, 9]));
        assert_eq!(f["name"], "MaPanelFaders");
        let names = |d: &Value, k: &str| d[k].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        for p in ["law", "rangeDb", "floorDb", "reportsMotorMoves", "faders", "banks", "overallStatus"] {
            assert!(names(&f, "properties").contains(&p.to_string()), "{p}");
        }
        assert_eq!(names(&f, "methods")[..2], ["SetPositions", "SetMotor"]);
        assert_eq!(names(&f, "events")[..2], ["FaderMoved", "Touched"]);
        let m = get(json!([1, 2, 2, 0, 10]));
        assert_eq!(m["name"], "MaPanelMeters");
        assert_eq!(names(&m, "methods")[0], "SetLevels");
        // every type the classes name (properties, parameters, events) is known
        let r = crate::classes::registry();
        for d in [&f, &m] {
            let mut types: Vec<String> = Vec::new();
            for p in d["properties"].as_array().unwrap() {
                types.push(p["typeName"].as_str().unwrap_or("").into());
            }
            for x in d["methods"].as_array().unwrap() {
                types.push(x["resultDatatype"].as_str().unwrap_or("").into());
                for p in x["parameters"].as_array().unwrap() {
                    types.push(p["typeName"].as_str().unwrap_or("").into());
                }
            }
            for e in d["events"].as_array().unwrap() {
                types.push(e["eventDatatype"].as_str().unwrap().into());
            }
            for t in types.iter().filter(|t| !t.is_empty()) {
                let dt = r.datatype_descriptor(t, false).unwrap_or_else(|| panic!("{t} unknown"));
                for fl in dt["fields"].as_array().into_iter().flatten() {
                    let Some(ft) = fl["typeName"].as_str() else { continue };
                    assert!(r.datatype_descriptor(ft, false).is_some(), "{t}.{}: {ft} unknown", fl["name"]);
                }
            }
        }
        let dt = n.invoke(CLASS_MANAGER_OID, (3, 2), &json!({ "name": "MaPanelFader", "includeInherited": false })).value.unwrap();
        assert_eq!(dt["fields"].as_array().unwrap().len(), 5);
    }

    #[test]
    fn set_positions_follow_the_ports_lease() {
        let n = ncp();
        let (p, f, _m, log) = panel(&n);
        let set = |args: Value| n.invoke(f.oid, (4, 1), &args).to_json();
        let to = |token: Value| json!({ "positions": [{ "index": 3, "positionDb": 0.0 }], "leaseToken": token });
        // the port is Unknown (bridge start): the controls wait for the router's re-assert
        let r = set(to(Value::Null));
        assert_eq!(r["status"], 409);
        assert!(r["errorMessage"].as_str().unwrap().contains("re-assert"), "{r}");
        // free: open
        n.invoke(p.oid, (4, 2), &json!({ "token": null }));
        assert_eq!(p.lease().0, STATE_FREE);
        assert_eq!(set(to(Value::Null))["status"], 200);
        let faders = f.faders();
        assert!((faders[3].position - 72.0 / 84.0).abs() < 1e-12);
        assert!(faders[3].position_db.unwrap().abs() < 1e-9);
        // leased: no token or a wrong one is refused naming the owner, the right one passes
        let t = n.invoke(p.oid, (4, 1), &json!({ "owner": "intercom/fc8x-1", "token": null })).value.unwrap();
        for bad in [Value::Null, json!("nope")] {
            let r = set(json!({ "positions": [{ "index": 0, "position": 1.0 }], "leaseToken": bad }));
            assert_eq!(r["status"], 409);
            assert!(r["errorMessage"].as_str().unwrap().contains("intercom/fc8x-1"), "{r}");
        }
        let r = set(json!({ "positions": [{ "index": 0, "position": 1.0 }, { "index": 15, "position": 0.0 }] }));
        assert_eq!(r["status"], 409, "no leaseToken argument at all");
        let mut ev = n.subscribe_changes();
        // the whole surface (both banks) is the lease's: strip 15 is bank 2's
        assert_eq!(set(json!({ "positions": [{ "index": 0, "position": 1.0 }, { "index": 15, "position": 0.0 }], "leaseToken": t }))["status"], 200);
        let c = ev.try_recv().unwrap();
        assert_eq!((c.oid, c.property), (f.oid, P_FADERS));
        assert_eq!(c.value[0]["positionDb"], json!(12.0));
        assert_eq!(c.value[15]["positionDb"], Value::Null);
        // what the application got: resolved fractions
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert!(matches!(&log[1], PanelWrite::Positions { positions, role_path, .. } if positions == &vec![(0, 1.0), (15, 0.0)] && role_path == &["controls", "panel", "faders"]));
        drop(log);
        // released: open again
        n.invoke(p.oid, (4, 2), &json!({ "token": t }));
        assert_eq!(set(to(Value::Null))["status"], 200);
    }

    #[test]
    fn a_member_no_port_names_is_open_and_two_ports_cannot_share_one() {
        let n = ncp();
        let (p, _f, _m, _log) = panel(&n);
        let other = n.add_block(n.controls_block(), "deck", None).unwrap();
        let (w, _) = recorder();
        let g = n.add_panel_faders(other, "faders", None, &fc8x_faders(), w).unwrap();
        assert_eq!(n.invoke(g.oid, (4, 1), &json!({ "positions": [{ "index": 0, "position": 0.5 }] })).status, 200);
        // C-EDGE-9: one member per port
        let q = n.add_edge_port("fc8x-2", &surface_port(), false).unwrap();
        assert!(q.set_controls_role(Some("panel")).unwrap_err().contains("fc8x-1"));
        assert!(q.set_controls_role(Some("panel/faders")).is_err(), "inside another port's member");
        assert!(q.set_controls_role(Some("Deck")).is_err(), "not a slug");
        q.set_controls_role(Some("deck")).unwrap();
        // a port may name its own member again, and clear it
        p.set_controls_role(Some("panel")).unwrap();
        let get = |oid| n.invoke(oid, (1, 1), &json!({ "id": { "level": 4, "index": 17 } })).value.unwrap();
        assert_eq!(get(q.oid), json!("deck"));
        q.set_controls_role(None).unwrap();
        assert_eq!(get(q.oid), Value::Null);
    }

    #[test]
    fn set_positions_are_checked_whole() {
        let n = ncp();
        let (p, f, _m, log) = panel(&n);
        n.invoke(p.oid, (4, 2), &json!({ "token": null }));
        let st = |positions: Value| n.invoke(f.oid, (4, 1), &json!({ "positions": positions })).status;
        assert_eq!(st(json!([{ "index": 0, "position": 0.5, "positionDb": -10.0 }])), 417, "both");
        assert_eq!(st(json!([{ "index": 0 }])), 417, "neither");
        assert_eq!(st(json!([{ "index": 16, "position": 0.5 }])), 417, "no strip 16");
        assert_eq!(st(json!([{ "index": 0, "position": 1.5 }])), 417, "outside 0..1");
        assert_eq!(st(json!([{ "index": 1, "position": 0.5 }, { "index": 1, "position": 0.2 }])), 417, "twice");
        assert_eq!(st(json!([{ "index": 1, "position": 0.5 }, { "index": 2, "position": "x" }])), 417, "one bad entry");
        assert!(log.lock().unwrap().is_empty(), "nothing went to the device");
        assert_eq!(f.faders()[1].position, 0.0);
        // the application refuses: the model stays
        let block = n.find_member(n.controls_block(), "panel").unwrap();
        let fail = panel_write_fn(|_| MethodResult::err(status::DEVICE_ERROR, "board offline"));
        let info = MetersInfo { count: 2, scale: MeterScale { min_db: -60.0, max_db: 0.0, rate_hz: 10.0 }, peaks: true };
        let m = n.add_panel_meters(block, "meters-2", None, &info, fail).unwrap();
        let r = n.invoke(m.oid, (4, 1), &json!({ "levels": [{ "index": 0, "level": -6.0 }] }));
        assert_eq!((r.status, r.error.as_deref()), (500, Some("board offline")));
        assert_eq!(m.meters()[0].level, -60.0);
    }

    #[test]
    fn position_db_on_a_fraction_device_is_refused() {
        let n = ncp();
        let (w, log) = recorder();
        let info = FadersInfo { law: Law::Fraction, reports_motor_moves: true, banks: None, strips: 4, motor_switchable: true, reports_touch: true };
        let f = n.add_panel_faders(n.controls_block(), "faders", None, &info, w).unwrap();
        let r = n.invoke(f.oid, (4, 1), &json!({ "positions": [{ "index": 0, "positionDb": -10.0 }] }));
        assert_eq!(r.status, 417);
        assert!(r.error.unwrap().contains("fraction law"));
        assert!(log.lock().unwrap().is_empty());
        assert_eq!(n.invoke(f.oid, (4, 1), &json!({ "positions": [{ "index": 0, "position": 0.25 }] })).status, 200);
        assert_eq!(f.faders()[0], Fader { index: 0, position: 0.25, position_db: None, motor_on: Some(true), touched: Some(false) });
        let get = |i| n.invoke(f.oid, (1, 1), &json!({ "id": { "level": 4, "index": i } })).value.unwrap();
        assert_eq!((get(1), get(2), get(3), get(6)), (json!(0), Value::Null, Value::Null, Value::Null));
        // a switchable motor: SetMotor goes to the device and the model follows
        assert_eq!(n.invoke(f.oid, (4, 2), &json!({ "index": 2, "on": false })).status, 200);
        assert_eq!(f.faders()[2].motor_on, Some(false));
        assert!(matches!(log.lock().unwrap().last(), Some(PanelWrite::Motor { index: 2, on: false, .. })));
    }

    #[test]
    fn set_motor_is_refused_where_motor_on_is_null() {
        let n = ncp();
        let (p, f, _m, log) = panel(&n);
        n.invoke(p.oid, (4, 2), &json!({ "token": null }));
        assert_eq!(f.faders()[0].motor_on, None);
        let r = n.invoke(f.oid, (4, 2), &json!({ "index": 0, "on": false }));
        assert_eq!(r.status, status::METHOD_NOT_IMPLEMENTED);
        assert!(r.error.unwrap().contains("not supported"));
        assert!(log.lock().unwrap().is_empty());
    }

    #[test]
    fn set_levels_clamp_and_notify_only_a_sampled_summary() {
        let n = ncp();
        let (p, _f, m, log) = panel(&n);
        n.invoke(p.oid, (4, 2), &json!({ "token": null }));
        let mut ev = n.subscribe_changes();
        let set = |levels: Value| n.invoke(m.oid, (4, 1), &json!({ "levels": levels, "leaseToken": null })).status;
        for i in 0..20 {
            assert_eq!(set(json!([{ "index": 0, "level": -20.0 - i as f64 }, { "index": 1, "level": 6.0, "peak": 3.0 }, { "index": 2, "level": -90.0 }])), 200);
        }
        assert!(ev.try_recv().is_err(), "no PropertyChanged per SetLevels");
        // clamped to the scale, read back clamped; this device has no peak
        let shown = m.meters();
        assert_eq!(shown[0], Meter { index: 0, level: -39.0, peak: None });
        assert_eq!(shown[1], Meter { index: 1, level: 0.0, peak: None });
        assert_eq!(shown[2], Meter { index: 2, level: -60.0, peak: None });
        let got = n.invoke(m.oid, (1, 1), &json!({ "id": { "level": 4, "index": 1 } })).value.unwrap();
        assert_eq!(got[1]["level"], json!(0.0));
        assert!(matches!(&log.lock().unwrap()[0], PanelWrite::Levels { levels, .. } if levels[1].level == 0.0 && levels[2].level == -60.0));
        assert_eq!(set(json!([{ "index": 16, "level": -6.0 }])), 417);
        // a second on: the tick sends one summary, then nothing until the next write
        n.inner.lock().unwrap().panels.get_mut(&m.oid).unwrap().summary_at = Instant::now() - SUMMARY_EVERY;
        n.edge_tick();
        let c = ev.try_recv().unwrap();
        assert_eq!((c.oid, c.property), (m.oid, P_METERS));
        assert_eq!(c.value[0]["level"], json!(-39.0));
        n.edge_tick();
        assert!(ev.try_recv().is_err());
        // a write a second after the last summary carries it itself, once
        n.inner.lock().unwrap().panels.get_mut(&m.oid).unwrap().summary_at = Instant::now() - SUMMARY_EVERY;
        assert_eq!(set(json!([{ "index": 0, "level": -1.0 }])), 200);
        assert_eq!(ev.try_recv().unwrap().property, P_METERS);
        assert_eq!(set(json!([{ "index": 0, "level": -2.0 }])), 200);
        assert!(ev.try_recv().is_err());
    }

    #[test]
    fn concurrent_updates_on_different_strips_both_survive() {
        let n = ncp();
        let (p, f, _m, _log) = panel(&n);
        n.invoke(p.oid, (4, 2), &json!({ "token": null }));
        const N: usize = 2000;
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 0..N {
                    let x = if i + 1 == N { 0.25 } else { (i % 100) as f64 / 100.0 };
                    f.moved(1, x, Cause::User).unwrap();
                }
            });
            s.spawn(|| {
                for i in 0..N {
                    let x = if i + 1 == N { 0.75 } else { (i % 100) as f64 / 100.0 };
                    assert_eq!(n.invoke(f.oid, (4, 1), &json!({ "positions": [{ "index": 2, "position": x }] })).status, 200);
                }
            });
            s.spawn(|| {
                for i in 0..N {
                    let x = if i + 1 == N { 0.5 } else { (i % 100) as f64 / 100.0 };
                    f.shows(&[(3, x)]).unwrap();
                }
            });
        });
        let strips = f.faders();
        assert_eq!((strips[1].position, strips[2].position, strips[3].position), (0.25, 0.75, 0.5));
    }

    #[test]
    fn set_motor_and_set_levels_are_refused_while_leased() {
        let n = ncp();
        let block = n.add_block(n.controls_block(), "panel", None).unwrap();
        let (w, log) = recorder();
        let info = FadersInfo { motor_switchable: true, ..fc8x_faders() };
        let f = n.add_panel_faders(block, "faders", None, &info, w.clone()).unwrap();
        let mi = MetersInfo { count: 2, scale: MeterScale { min_db: -60.0, max_db: 0.0, rate_hz: 10.0 }, peaks: false };
        let m = n.add_panel_meters(block, "meters", None, &mi, w).unwrap();
        let p = n.add_edge_port("fc8x-1", &surface_port(), false).unwrap();
        p.set_controls_role(Some("panel")).unwrap();
        n.invoke(p.oid, (4, 2), &json!({ "token": null }));
        let t = n.invoke(p.oid, (4, 1), &json!({ "owner": "intercom/fc8x-1", "token": null })).value.unwrap();
        for bad in [Value::Null, json!("nope")] {
            let r = n.invoke(f.oid, (4, 2), &json!({ "index": 0, "on": false, "leaseToken": bad })).to_json();
            assert_eq!(r["status"], 409);
            assert!(r["errorMessage"].as_str().unwrap().contains("intercom/fc8x-1"), "{r}");
            let r = n.invoke(m.oid, (4, 1), &json!({ "levels": [{ "index": 0, "level": -6.0 }], "leaseToken": bad })).to_json();
            assert_eq!(r["status"], 409);
            assert!(r["errorMessage"].as_str().unwrap().contains("intercom/fc8x-1"), "{r}");
        }
        assert!(log.lock().unwrap().is_empty());
        assert_eq!(n.invoke(f.oid, (4, 2), &json!({ "index": 0, "on": false, "leaseToken": t })).status, 200);
        assert_eq!(n.invoke(m.oid, (4, 1), &json!({ "levels": [{ "index": 0, "level": -6.0 }], "leaseToken": t })).status, 200);
        assert_eq!(log.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_controls_role_covers_its_subtree_only() {
        let n = ncp();
        let block = n.add_block(n.controls_block(), "panel", None).unwrap();
        let (w, _) = recorder();
        let f = n.add_panel_faders(block, "faders", None, &fc8x_faders(), w.clone()).unwrap();
        let mi = MetersInfo { count: 2, scale: MeterScale { min_db: -60.0, max_db: 0.0, rate_hz: 10.0 }, peaks: false };
        let m = n.add_panel_meters(block, "meters", None, &mi, w.clone()).unwrap();
        let fb = n.add_panel_faders(block, "fader", None, &fc8x_faders(), w).unwrap();
        let p = n.add_edge_port("fc8x-1", &surface_port(), false).unwrap();
        // nested: "panel/faders" guards faders, not its sibling meters
        p.set_controls_role(Some("panel/faders")).unwrap();
        n.invoke(p.oid, (4, 2), &json!({ "token": null }));
        n.invoke(p.oid, (4, 1), &json!({ "owner": "intercom/fc8x-1", "token": null }));
        let pos = json!({ "positions": [{ "index": 0, "position": 0.5 }] });
        assert_eq!(n.invoke(f.oid, (4, 1), &pos).status, 409);
        assert_eq!(n.invoke(m.oid, (4, 1), &json!({ "levels": [{ "index": 0, "level": -6.0 }] })).status, 200);
        // "panel/fader" covers fader, not faders (whole segments, no string prefix)
        p.set_controls_role(Some("panel/fader")).unwrap();
        assert_eq!(n.invoke(fb.oid, (4, 1), &pos).status, 409);
        assert_eq!(n.invoke(f.oid, (4, 1), &pos).status, 200);
        // "panel" covers both members
        p.set_controls_role(Some("panel")).unwrap();
        assert_eq!(n.invoke(f.oid, (4, 1), &pos).status, 409);
        assert_eq!(n.invoke(m.oid, (4, 1), &json!({ "levels": [{ "index": 0, "level": -6.0 }] })).status, 409);
    }

    #[test]
    fn a_law_whose_floor_is_its_bottom() {
        let l = Law::Db { min: -60.0, max: 12.0, floor: -60.0 };
        assert!(l.check().is_ok());
        assert_eq!(l.position_db(0.0), None, "the bottom stop is closed");
        assert!((l.position_db(1e-9).unwrap() + 60.0).abs() < 1e-6, "just above it: -60");
        assert_eq!(l.position_db(1.0), Some(12.0));
        assert_eq!(l.position_of_db(-60.0), Some(0.0));
        assert_eq!(l.position_of_db(12.0), Some(1.0));
    }

    #[test]
    fn faders_shows_is_one_property_changed_and_no_fader_moved() {
        let n = ncp();
        let (_p, f, _m, _log) = panel(&n);
        let mut ev = n.subscribe_changes();
        f.shows(&[(0, 1.0), (3, 0.5), (15, 0.0)]).unwrap();
        let c = ev.try_recv().unwrap();
        assert_eq!((c.oid, c.property, c.event), (f.oid, P_FADERS, crate::device::PROPERTY_CHANGED));
        assert_eq!((c.value[0]["positionDb"].clone(), c.value[3]["positionDb"].clone(), c.value[15]["positionDb"].clone()), (json!(12.0), json!(-30.0), Value::Null));
        assert!(ev.try_recv().is_err(), "one notification, no FaderMoved");
        // the same again: nothing
        f.shows(&[(0, 1.0), (3, 0.5)]).unwrap();
        assert!(ev.try_recv().is_err());
        // a bad entry: an error, nothing changes (the good entry before it neither)
        assert!(f.shows(&[(1, 0.7), (16, 0.5)]).is_err());
        assert!(f.shows(&[(1, 0.7), (2, 1.5)]).is_err());
        assert_eq!(f.faders()[1].position, 0.0);
        assert!(ev.try_recv().is_err());
    }

    #[test]
    fn meters_shows_clamp_under_the_summary_rate() {
        let n = ncp();
        let (_p, _f, m, _log) = panel(&n);
        let mut ev = n.subscribe_changes();
        let lv = |index, level| Meter { index, level, peak: None };
        for i in 0..20 {
            m.shows(&[lv(0, -10.0 - i as f64), lv(1, 6.0), lv(2, -90.0)]).unwrap();
        }
        assert!(ev.try_recv().is_err(), "no PropertyChanged within the second");
        assert_eq!(m.meters()[..3], [lv(0, -29.0), lv(1, 0.0), lv(2, -60.0)]);
        assert!(m.shows(&[lv(0, -5.0), lv(16, -6.0)]).is_err());
        assert!(m.shows(&[lv(0, f64::NAN)]).is_err());
        assert_eq!(m.meters()[0].level, -29.0, "nothing changed");
        // a second on: the tick sends the one summary
        n.inner.lock().unwrap().panels.get_mut(&m.oid).unwrap().summary_at = Instant::now() - SUMMARY_EVERY;
        n.edge_tick();
        let c = ev.try_recv().unwrap();
        assert_eq!((c.oid, c.property), (m.oid, P_METERS));
        n.edge_tick();
        assert!(ev.try_recv().is_err());
        // a second later, an unchanged call sends nothing, a changed one carries the summary itself
        n.inner.lock().unwrap().panels.get_mut(&m.oid).unwrap().summary_at = Instant::now() - SUMMARY_EVERY;
        m.shows(&[lv(0, -29.0)]).unwrap();
        n.edge_tick();
        assert!(ev.try_recv().is_err(), "no change: nothing");
        m.shows(&[lv(0, -3.0)]).unwrap();
        assert_eq!(ev.try_recv().unwrap().property, P_METERS);
        assert!(ev.try_recv().is_err());
    }

    #[test]
    fn the_devices_moves_and_touches_are_events() {
        let n = ncp();
        let (_p, f, _m, _log) = panel(&n);
        let mut ev = n.subscribe_changes();
        f.moved(4, 0.5, Cause::User).unwrap();
        let c = ev.try_recv().unwrap();
        assert_eq!((c.property, c.event), (P_FADERS, crate::device::PROPERTY_CHANGED));
        let c = ev.try_recv().unwrap();
        assert_eq!(c.event, E_FADER_MOVED);
        assert_eq!(c.value, json!({ "index": 4, "position": 0.5, "positionDb": -30.0, "cause": 0 }));
        f.moved(4, 0.0, Cause::User).unwrap();
        assert_eq!(ev.try_recv().unwrap().value[4]["positionDb"], Value::Null);
        assert_eq!(ev.try_recv().unwrap().value["positionDb"], Value::Null);
        assert!(f.moved(16, 0.5, Cause::User).is_err());
        // the FC8X reports no touch
        assert!(f.touched(0, true).unwrap_err().contains("touch"));
        let (w, _) = recorder();
        let info = FadersInfo { law: Law::Fraction, reports_motor_moves: true, banks: None, strips: 2, motor_switchable: false, reports_touch: true };
        let t = n.add_panel_faders(n.controls_block(), "touchy", None, &info, w).unwrap();
        while ev.try_recv().is_ok() {}
        t.touched(1, true).unwrap();
        assert_eq!(ev.try_recv().unwrap().value[1]["touched"], json!(true));
        let c = ev.try_recv().unwrap();
        assert_eq!((c.event, c.value), (E_TOUCHED, json!({ "index": 1, "touched": true })));
        // banks that don't fit the strips are refused
        let (w, _) = recorder();
        let bad = FadersInfo { strips: 15, ..fc8x_faders() };
        assert!(n.add_panel_faders(n.controls_block(), "bad", None, &bad, w).is_err());
    }
}
