// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! An edge device's physical ports (`MaEdgePort`, 1.2.2.0.5, an `NcStatusMonitor`; mxl-orchestrator
//! proposal-models, Intercom EDGE-RESOURCES §3): one object per connector in an `NcBlock` with role `ports`, the
//! member's role a stable slug of the connector (`aes-3-4`). What the port is comes from the application
//! ([`EdgePort::set_info`]); its status is the object's own `overallStatus`. `state`, `owner` and `lockedPath` are
//! read-only and change only through the lease methods ([`invoke`]), with a token (the caller's proof; IS-12 has no
//! caller identity, so this makes accidents fail loudly, it isn't security):
//!
//! - `Lease(owner, token|null)` -> the token. A `Free` port: a new token (`token` null), or the given one. An
//!   `Unknown` port (after the bridge started; it never takes a lease from disk) is resolved by the router only
//!   (C-EDGE-4): a token = the router re-asserting its lease (accepted), null = 409 "unknown: waiting for the router's
//!   re-assert"; for a fresh lease the router first says Release(null). Leased with the same token: ok, `owner`
//!   updated. Leased with another token (or null): `Conflict` (409) naming the owner.
//! - `Release(token)`: the matching token frees the port (`Free`, no owner, lock off). Another token: 409. `null` on
//!   a port nobody leases: `Free` (the router saying "no lease here", which ends `Unknown`).
//! - `SetPathLock(token, locked)`: the matching token sets `lockedPath`. A path that WAS locked and is unlocked (the
//!   router's "clear, take, set" on a `path` lease) locks again by itself after [`RELOCK_AFTER`] unless it's locked
//!   again or the lease is released first, so a router dying between "clear" and "set" leaves no panel open; the
//!   application calls [`Ncp::edge_tick`] to run that. A lease whose path was never locked (a `control` lease: the
//!   owner drives the port itself) stays unlocked.
//! - `ReportPeer(source, model|null, link?)`: `peer` = model, `peerReportedBy` = source, `peerLink` = link (what the
//!   reporter sees wrong with the link to the peer; absent or null = nothing wrong or not known). No token: several
//!   reporters. The link note has no owner: any ReportPeer without a link clears it, so a port is meant to have one
//!   reporter (its panel driver, as on the PRODIGY); two reporters on one port would need peerLink kept per source
//!   (33's review, 2026-12-27).

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::device::{CLASS_BLOCK, MethodResult, Ncp, Object, ROOT_OID, status};
use crate::monitor::Status;

/// An unlocked path locks again after this, unless its lease is released (EDGE-RESOURCES §5, PRODIGY-EDGE-BRIDGE §5).
pub const RELOCK_AFTER: Duration = Duration::from_secs(10);

/// `MaEdgePortState`.
pub const STATE_UNKNOWN: u8 = 0;
pub const STATE_FREE: u8 = 1;
pub const STATE_LEASED: u8 = 2;

/// A port's lease, kept beside the object (never in a property).
#[derive(Debug, Clone)]
pub(crate) struct Lease {
    pub token: String,
    /// When the path was unlocked, for the re-lock.
    pub unlocked_at: Option<Instant>,
}

/// A new token: 128 bits as hex from std's per-process random hash keys and the time. NOT SECRET: it makes accidents
/// (a second app, a stray call) fail loudly; access control is the network, later IS-10.
fn new_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut out = String::new();
    for salt in 0..2u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(salt);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
        out += &format!("{:016x}", h.finish());
    }
    out
}

/// A port's lease methods (level 4: 1 Lease, 2 Release, 3 SetPathLock, 4 ReportPeer). See the module.
pub(crate) fn invoke(ncp: &Ncp, oid: u64, index: i64, args: &Value) -> MethodResult {
    let mut changed: Vec<(i64, i64)> = Vec::new();
    let r = {
        let mut g = ncp.inner.lock().unwrap();
        let owner_of = |g: &crate::device::Inner| -> String {
            g.objects[&oid].props.get(&(4, 8)).and_then(Value::as_str).unwrap_or("?").to_string()
        };
        let set = |g: &mut crate::device::Inner, idx: i64, v: Value, changed: &mut Vec<(i64, i64)>| {
            let o = g.objects.get_mut(&oid).unwrap();
            if o.props.get(&(4, idx)) != Some(&v) {
                o.props.insert((4, idx), v);
                changed.push((4, idx));
            }
        };
        let token = args.get("token").and_then(Value::as_str).map(str::to_string);
        let held = g.edge.get(&oid).map(|l| l.token.clone());
        match index {
            1 => {
                let Some(owner) = args.get("owner").and_then(Value::as_str).filter(|o| !o.is_empty()) else {
                    return MethodResult::err(status::PARAMETER_ERROR, "Lease: owner (a non-empty string) is required");
                };
                let unknown = g.objects[&oid].props.get(&(4, 7)).and_then(Value::as_u64) == Some(STATE_UNKNOWN as u64);
                let token = match (held, token) {
                    (None, None) if unknown => {
                        return MethodResult::err(status::CONFLICT, "unknown: waiting for the router's re-assert");
                    }
                    (None, t) => {
                        let t = t.unwrap_or_else(new_token);
                        g.edge.insert(oid, Lease { token: t.clone(), unlocked_at: None });
                        t
                    }
                    (Some(h), Some(t)) if h == t => t,
                    (Some(_), _) => {
                        return MethodResult::err(status::CONFLICT, format!("leased by '{}'", owner_of(&g)));
                    }
                };
                set(&mut g, 7, json!(STATE_LEASED), &mut changed);
                set(&mut g, 8, json!(owner), &mut changed);
                MethodResult::ok(json!(token))
            }
            2 => match (held, token) {
                (None, None) => {
                    set(&mut g, 7, json!(STATE_FREE), &mut changed);
                    MethodResult::ok_empty()
                }
                (None, Some(_)) => MethodResult::err(status::PARAMETER_ERROR, "Release: the port isn't leased"),
                (Some(h), Some(t)) if h == t => {
                    g.edge.remove(&oid);
                    set(&mut g, 7, json!(STATE_FREE), &mut changed);
                    set(&mut g, 8, Value::Null, &mut changed);
                    set(&mut g, 9, json!(false), &mut changed);
                    MethodResult::ok_empty()
                }
                (Some(_), _) => MethodResult::err(status::CONFLICT, format!("leased by '{}'", owner_of(&g))),
            },
            3 => {
                let Some(locked) = args.get("locked").and_then(Value::as_bool) else {
                    return MethodResult::err(status::PARAMETER_ERROR, "SetPathLock: locked (a boolean) is required");
                };
                match (held, token) {
                    (Some(h), Some(t)) if h == t => {
                        // the re-lock window opens only when a locked path is unlocked
                        let was_locked = g.objects[&oid].props.get(&(4, 9)).and_then(Value::as_bool) == Some(true);
                        if let Some(l) = g.edge.get_mut(&oid) {
                            // locked: no window; a locked path unlocked: the window opens; already unlocked (a retried
                            // "clear", or a never-locked control lease): whatever window runs keeps running (33)
                            match (locked, was_locked) {
                                (true, _) => l.unlocked_at = None,
                                (false, true) => l.unlocked_at = Some(Instant::now()),
                                (false, false) => {}
                            }
                        }
                        set(&mut g, 9, json!(locked), &mut changed);
                        MethodResult::ok_empty()
                    }
                    (None, _) => MethodResult::err(status::PARAMETER_ERROR, "SetPathLock: the port isn't leased"),
                    (Some(_), _) => MethodResult::err(status::CONFLICT, format!("leased by '{}'", owner_of(&g))),
                }
            }
            4 => {
                let Some(source) = args.get("source").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                    return MethodResult::err(status::PARAMETER_ERROR, "ReportPeer: source (a non-empty string) is required");
                };
                let model = args.get("model").cloned().filter(|m| m.is_string()).unwrap_or(Value::Null);
                set(&mut g, 10, model, &mut changed);
                set(&mut g, 11, json!(source), &mut changed);
                let link = args.get("link").cloned().filter(|l| l.is_string()).unwrap_or(Value::Null);
                set(&mut g, 16, link, &mut changed);
                MethodResult::ok_empty()
            }
            _ => MethodResult::err(status::METHOD_NOT_IMPLEMENTED, format!("no method 4m{index}")),
        }
    };
    for p in changed {
        ncp.changed(oid, p);
    }
    r
}

pub const CLASS_EDGE_PORT: &[i64] = &[1, 2, 2, 0, 5];
pub const PORTS_ROLE: &str = "ports";

/// `MaEdgePortType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PortType {
    AesPair = 0,
    Madi = 1,
    AnalogIn = 2,
    AnalogOut = 3,
    MicIn = 4,
    Dante = 5,
    RavStream = 6,
    Other = 7,
    /// A USB / host sound card on a thin host.
    UsbAudio = 8,
    /// Keys, encoders, faders, screens without audio; its controls are the member [`EdgePort::set_controls_role`] names.
    ControlSurface = 9,
    /// A video output fed from a plant video flow.
    DisplayOut = 10,
    /// A virtual port: one slot of a gateway's leg pool.
    GatewayLeg = 11,
}

/// `MaEdgePortDirection`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Direction {
    In = 0,
    Out = 1,
    Both = 2,
}

/// What the device says a port is (the read-only properties the bridge owns).
#[derive(Debug, Clone, PartialEq)]
pub struct EdgePortInfo {
    pub port_type: PortType,
    pub direction: Direction,
    pub channels_in: u32,
    pub channels_out: u32,
    /// The connector as printed / the cable label.
    pub label: String,
    /// The device's own channel ids.
    pub device_ids: Vec<u32>,
    /// The stream profile on its network side, if any.
    pub profile: Option<String>,
}

/// A port object; cheap to clone, removed with [`EdgePort::remove`].
#[derive(Clone)]
pub struct EdgePort {
    ncp: Ncp,
    pub oid: u64,
}

impl Ncp {
    /// Locks again every leased path unlocked for [`RELOCK_AFTER`], and sends the panel meters' sampled summaries
    /// ([`crate::panel::SUMMARY_EVERY`]) (call it every second or so).
    pub fn edge_tick(&self) {
        let due: Vec<u64> = {
            let mut g = self.inner.lock().unwrap();
            let due: Vec<u64> = g
                .edge
                .iter()
                .filter(|(_, l)| l.unlocked_at.is_some_and(|t| t.elapsed() >= RELOCK_AFTER))
                .map(|(o, _)| *o)
                .collect();
            for oid in &due {
                g.edge.get_mut(oid).unwrap().unlocked_at = None;
                if let Some(o) = g.objects.get_mut(oid) {
                    o.props.insert((4, 9), json!(true));
                }
            }
            due
        };
        for oid in due {
            tracing::info!(oid, "edge port: path locked again (no new lock within the re-lock time)");
            self.changed(oid, (4, 9));
        }
        self.panel_tick();
    }

    /// The `ports` block under the root, added on first use.
    fn ports_block(&self) -> u64 {
        let mut g = self.inner.lock().unwrap();
        let found = g.objects.iter().find(|(_, o)| o.role == PORTS_ROLE && o.owner == Some(ROOT_OID)).map(|(oid, _)| *oid);
        if let Some(oid) = found {
            return oid;
        }
        let mut props = std::collections::BTreeMap::new();
        props.insert((2, 1), json!(true)); // NcBlock.enabled
        let o = Object {
            class_id: CLASS_BLOCK.to_vec(),
            role: PORTS_ROLE.into(),
            owner: Some(ROOT_OID),
            user_label: Some("Edge ports".into()),
            touchpoints: json!([]),
            props,
            members: Vec::new(),
            counters: Default::default(),
            counter_totals: Default::default(),
            matrix: None,
        };
        let oid = g.alloc_oid();
        g.objects.insert(oid, o);
        g.objects.get_mut(&ROOT_OID).unwrap().members.push(oid);
        drop(g);
        self.changed(ROOT_OID, (2, 2));
        oid
    }

    /// A port in the `ports` block, `role` its connector slug, state `Unknown`, no owner. `locked`: its path's lock as
    /// the application restored it from its own IS-08 map (fail closed, C-EDGE-4: the lease never comes from disk, the
    /// lock does). Refused (C-EDGE-1) when the role isn't a slug (`[a-z0-9]+(-[a-z0-9]+)*`) or is already in the block.
    pub fn add_edge_port(&self, role: &str, info: &EdgePortInfo, locked: bool) -> Result<EdgePort, String> {
        self.add_edge_port_at(None, role, info, locked)
    }

    /// [`Ncp::add_edge_port`] at a fixed `oid` (None: the next free one). A device whose connectors come and go with
    /// its modules or its session gives each connector the same oid every time (one derived from its role), so a
    /// router that read the port list once still reaches the port after a reconnect or a restart. Fails if `oid` is
    /// taken or below 4 (the root block and the managers).
    pub fn add_edge_port_at(&self, oid: Option<u64>, role: &str, info: &EdgePortInfo, locked: bool) -> Result<EdgePort, String> {
        if !is_slug(role) {
            return Err(format!("edge port role '{role}' isn't a slug ([a-z0-9]+(-[a-z0-9]+)*)"));
        }
        let block = self.ports_block();
        {
            let g = self.inner.lock().unwrap();
            if g.objects[&block].members.iter().any(|m| g.objects.get(m).is_some_and(|o| o.role == role)) {
                return Err(format!("edge port role '{role}' is already in the ports block"));
            }
        }
        let mut props = std::collections::BTreeMap::new();
        props.insert((2, 1), json!(true)); // NcWorker.enabled
        props.insert((3, 1), json!(Status::Inactive as u8)); // overallStatus
        props.insert((3, 2), Value::Null); // overallStatusMessage
        props.insert((3, 3), json!(3)); // statusReportingDelay, s
        for (index, v) in info_props(info) {
            props.insert((4, index), v);
        }
        props.insert((4, 7), json!(0)); // state: Unknown
        props.insert((4, 8), Value::Null); // owner
        props.insert((4, 9), json!(locked)); // lockedPath
        props.insert((4, 10), Value::Null); // peer
        props.insert((4, 11), Value::Null); // peerReportedBy
        props.insert((4, 16), Value::Null); // peerLink
        props.insert((4, 13), json!([])); // receiverIds
        props.insert((4, 14), json!([])); // senderIds
        props.insert((4, 15), json!([])); // ownedOutputs
        props.insert((4, 17), Value::Null); // controlsRole
        let o = Object {
            class_id: CLASS_EDGE_PORT.to_vec(),
            role: role.into(),
            owner: Some(block),
            user_label: Some(info.label.clone()),
            touchpoints: json!([]),
            props,
            members: Vec::new(),
            counters: Default::default(),
            counter_totals: Default::default(),
            matrix: None,
        };
        let mut g = self.inner.lock().unwrap();
        let oid = match oid {
            Some(n) if n < 4 => return Err(format!("oid {n} is reserved")),
            Some(n) if g.objects.contains_key(&n) => return Err(format!("oid {n} is taken")),
            Some(n) => n,
            None => g.alloc_oid(),
        };
        g.objects.insert(oid, o);
        g.objects.get_mut(&block).unwrap().members.push(oid);
        drop(g);
        self.changed(block, (2, 2));
        Ok(EdgePort { ncp: self.clone(), oid })
    }
}

/// A port's peer report ([`EdgePort::peer`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PeerReport {
    pub model: Option<String>,
    pub reported_by: Option<String>,
    pub link: Option<String>,
    pub senders: Vec<String>,
}

/// One channel of an IS-08 output in the device's matrix (MaChannelRef, 4p15 ownedOutputs).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelRef {
    /// The IS-08 output id, as listed in /outputs (may contain "/").
    pub output_id: String,
    /// The output's channel, from 0 (as the keys of /map/active).
    pub channel: u32,
}

/// `[a-z0-9]+(-[a-z0-9]+)*`
pub fn is_slug(s: &str) -> bool {
    !s.is_empty() && s.split('-').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()))
}

fn info_props(info: &EdgePortInfo) -> [(i64, Value); 7] {
    [
        (1, json!(info.port_type as u8)),
        (2, json!(info.direction as u8)),
        (3, json!(info.channels_in)),
        (4, json!(info.channels_out)),
        (5, json!(info.label)),
        (6, json!(info.device_ids)),
        (12, json!(info.profile)),
    ]
}

impl std::fmt::Debug for EdgePort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EdgePort").field("oid", &self.oid).finish()
    }
}

impl EdgePort {
    /// What the device says the port is now; notifies only what changed.
    pub fn set_info(&self, info: &EdgePortInfo) {
        for (index, v) in info_props(info) {
            self.ncp.set_internal(self.oid, (4, index), v);
        }
    }

    /// The NMOS receivers feeding the port's outputs (4p13) and the senders carrying its inputs (4p14), as the edge
    /// device's routing has them now; each change is a property-changed event (C-EDGE, 33 2026-12-01).
    pub fn set_streams(&self, receivers: &[String], senders: &[String]) {
        self.ncp.set_internal(self.oid, (4, 13), json!(receivers));
        self.ncp.set_internal(self.oid, (4, 14), json!(senders));
    }

    /// The matrix output channels the port owns (4p15, C-EDGE-7): its own outputs and the outputs carrying its
    /// inputs into the plant, as the device's IS-08 map routes them now. Kept sorted, so an unchanged set sends no
    /// event; each change is a property-changed event. lockedPath refuses IS-08 changes to any of them.
    pub fn set_owned_outputs(&self, owned: &[ChannelRef]) {
        let mut v = owned.to_vec();
        v.sort();
        v.dedup();
        self.ncp.set_internal(self.oid, (4, 15), json!(v));
    }

    /// The port's own status (BCP-008 overallStatus and its message).
    pub fn set_status(&self, status: Status, message: Option<&str>) {
        self.ncp.set_internal(self.oid, (3, 1), json!(status as u8));
        self.ncp.set_internal(self.oid, (3, 2), json!(message));
    }

    /// The controls this port's lease covers (4p17 controlsRole, EDGE-FUNCTIONS §3.2): a role path below the device's
    /// `controls` block (`panel`, or `panel/faders`), its lease token then the write token of the MaPanelFaders and
    /// MaPanelMeters at or below it ([`crate::panel`]; a MaMatrix's `SetPoints` and plain Sets under it are not checked
    /// yet, a follow-up); None: no controls. Until a port names a member, and again once the port is removed, the
    /// member is open: call this before serving IS-12. Refused when a segment isn't a slug, or when another port's
    /// controlsRole is the same member, inside it, or around it (C-EDGE-9). The member need not exist yet.
    pub fn set_controls_role(&self, role: Option<&str>) -> Result<(), String> {
        if let Some(r) = role {
            if !r.split('/').all(is_slug) {
                return Err(format!("controlsRole '{r}' isn't a role path of slugs"));
            }
            let g = self.ncp.inner.lock().unwrap();
            let mine: Vec<&str> = r.split('/').collect();
            for (oid, o) in &g.objects {
                if *oid == self.oid || !crate::classes::derives_from(&o.class_id, CLASS_EDGE_PORT) {
                    continue;
                }
                let Some(theirs) = o.props.get(&(4, 17)).and_then(Value::as_str) else { continue };
                let theirs: Vec<&str> = theirs.split('/').collect();
                let n = mine.len().min(theirs.len());
                if mine[..n] == theirs[..n] {
                    return Err(format!("controlsRole '{r}' overlaps edge port '{}''s '{}'", o.role, theirs.join("/")));
                }
            }
        }
        self.ncp.set_internal(self.oid, (4, 17), json!(role));
        Ok(())
    }

    /// (state, owner, lockedPath) as the lease methods left them.
    pub fn lease(&self) -> (u8, Option<String>, bool) {
        let g = self.ncp.inner.lock().unwrap();
        let p = |i| g.objects.get(&self.oid).and_then(|o| o.props.get(&(4, i)).cloned()).unwrap_or(Value::Null);
        (p(7).as_u64().unwrap_or(0) as u8, p(8).as_str().map(str::to_string), p(9).as_bool().unwrap_or(false))
    }

    /// What the reporters said: (peer, peerReportedBy, peerLink), and the port's senders (senderIds, 4p14), so the
    /// application can set the port's status and its streams' from them.
    pub fn peer(&self) -> PeerReport {
        let g = self.ncp.inner.lock().unwrap();
        let p = |i| g.objects.get(&self.oid).and_then(|o| o.props.get(&(4, i)).cloned()).unwrap_or(Value::Null);
        let s = |v: Value| v.as_str().map(str::to_string);
        let senders = p(14).as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
        PeerReport { model: s(p(10)), reported_by: s(p(11)), link: s(p(16)), senders }
    }

    pub fn remove(&self) {
        let mut g = self.ncp.inner.lock().unwrap();
        g.edge.remove(&self.oid);
        let Some(o) = g.objects.remove(&self.oid) else { return };
        let block = o.owner;
        if let Some(b) = block.and_then(|b| g.objects.get_mut(&b)) {
            b.members.retain(|m| *m != self.oid);
        }
        drop(g);
        if let Some(b) = block {
            self.ncp.changed(b, (2, 2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DeviceInfo;

    fn ncp() -> Ncp {
        Ncp::new(DeviceInfo {
            manufacturer: "t".into(),
            product: "t".into(),
            product_key: "t".into(),
            revision: "0".into(),
            serial: "0".into(),
            device_name: "t".into(),
        })
    }

    fn aes(label: &str, ids: Vec<u32>) -> EdgePortInfo {
        EdgePortInfo {
            port_type: PortType::AesPair,
            direction: Direction::Both,
            channels_in: 2,
            channels_out: 2,
            label: label.into(),
            device_ids: ids,
            profile: None,
        }
    }

    #[test]
    fn a_port_at_a_fixed_oid_keeps_it_across_remove_and_re_add_and_the_counter_skips_it() {
        let n = ncp();
        let p = n.add_edge_port_at(Some(10211), "slot-2-aes-1-2", &aes("AES 1/2", vec![392, 393]), false).unwrap();
        assert_eq!(p.oid, 10211);
        // a lease on it goes with the port
        let t = n.invoke(p.oid, (4, 1), &json!({ "owner": "intercom/p1", "token": null }));
        assert_eq!(t.to_json()["status"], 409); // Unknown: the router's to resolve first
        assert_eq!(n.invoke(p.oid, (4, 2), &json!({ "token": null })).to_json()["status"], 200);
        assert_eq!(n.invoke(p.oid, (4, 1), &json!({ "owner": "intercom/p1", "token": null })).to_json()["status"], 200);
        p.remove();
        let q = n.add_edge_port_at(Some(10211), "slot-2-aes-1-2", &aes("AES 1/2", vec![392, 393]), false).unwrap();
        assert_eq!(q.oid, 10211);
        assert_eq!(q.lease(), (STATE_UNKNOWN, None, false));
        // taken or reserved oids are refused, the role check still applies
        assert!(n.add_edge_port_at(Some(10211), "slot-2-aes-3-4", &aes("AES 3/4", vec![]), false).unwrap_err().contains("taken"));
        assert!(n.add_edge_port_at(Some(2), "slot-2-aes-3-4", &aes("AES 3/4", vec![]), false).unwrap_err().contains("reserved"));
        assert!(n.add_edge_port_at(Some(10212), "slot-2-aes-1-2", &aes("again", vec![]), false).unwrap_err().contains("already"));
        // the counter steps over a fixed oid in its way
        let next = n.inner.lock().unwrap().next_oid;
        let f = n.add_edge_port_at(Some(next), "aes-5-6", &aes("AES 5/6", vec![]), false).unwrap();
        let g = n.add_edge_port("aes-7-8", &aes("AES 7/8", vec![]), false).unwrap();
        assert_eq!((f.oid, g.oid), (next, next + 1));
    }

    #[test]
    fn owned_outputs_start_empty_are_sorted_and_change_with_an_event() {
        let n = ncp();
        let p = n.add_edge_port("aes-1-2", &aes("AES 1/2", vec![392, 393]), false).unwrap();
        let get = || n.invoke(p.oid, (1, 1), &json!({ "id": { "level": 4, "index": 15 } })).value.unwrap();
        assert_eq!(get(), json!([]));
        let mut ev = n.subscribe_changes();
        let r = |o: &str, c| ChannelRef { output_id: o.into(), channel: c };
        p.set_owned_outputs(&[r("rav-tx/5", 1), r("slot-2", 0), r("rav-tx/5", 0), r("slot-2", 0)]);
        assert_eq!(
            get(),
            json!([
                { "outputId": "rav-tx/5", "channel": 0 },
                { "outputId": "rav-tx/5", "channel": 1 },
                { "outputId": "slot-2", "channel": 0 }
            ])
        );
        let c = ev.try_recv().unwrap();
        assert_eq!((c.oid, c.property), (p.oid, (4, 15)));
        // the same set in another order: no event
        p.set_owned_outputs(&[r("slot-2", 0), r("rav-tx/5", 1), r("rav-tx/5", 0)]);
        assert!(ev.try_recv().is_err());
    }

    #[test]
    fn a_ports_streams_start_empty_and_change_with_an_event() {
        let n = ncp();
        let p = n.add_edge_port("aes-3-4", &aes("AES 3/4", vec![394, 395]), false).unwrap();
        let get = |i| n.invoke(p.oid, (1, 1), &json!({ "id": { "level": 4, "index": i } })).value.unwrap();
        assert_eq!((get(13), get(14)), (json!([]), json!([])));
        let mut ev = n.subscribe_changes();
        p.set_streams(&["rx6".into()], &["snd6".into()]);
        assert_eq!((get(13), get(14)), (json!(["rx6"]), json!(["snd6"])));
        let c = ev.try_recv().unwrap();
        assert_eq!((c.oid, c.property), (p.oid, (4, 13)));
        // the same again: no event
        p.set_streams(&["rx6".into()], &["snd6".into()]);
        assert!(ev.try_recv().is_ok_and(|c| c.property == (4, 14)));
        assert!(ev.try_recv().is_err());
    }

    #[test]
    fn ports_live_in_their_block_and_start_unknown() {
        let n = ncp();
        let p = n.add_edge_port("aes-3-4", &aes("AES 3/4", vec![394, 395]), false).unwrap();
        let q = n.add_edge_port("aes-5-6", &aes("AES 5/6", vec![396, 397]), false).unwrap();
        // C-EDGE-1: slug roles, unique in the block
        assert!(n.add_edge_port("aes-3-4", &aes("again", vec![]), false).unwrap_err().contains("already"));
        for bad in ["AES-3-4", "aes--3", "-aes", "aes 3", ""] {
            assert!(n.add_edge_port(bad, &aes("x", vec![]), false).is_err(), "{bad}");
        }
        // the block is a root member; the ports are the block's
        let root = n.invoke(ROOT_OID, (1, 1), &json!({ "id": { "level": 2, "index": 2 } })).value.unwrap();
        let block = root.as_array().unwrap().iter().find(|m| m["role"] == "ports").unwrap()["oid"].as_u64().unwrap();
        let members = n.invoke(block, (1, 1), &json!({ "id": { "level": 2, "index": 2 } })).value.unwrap();
        let roles: Vec<&str> = members.as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["aes-3-4", "aes-5-6"]);
        assert_eq!(members[0]["classId"], json!([1, 2, 2, 0, 5]));
        let get = |oid, i| n.invoke(oid, (1, 1), &json!({ "id": { "level": 4, "index": i } })).value.unwrap();
        assert_eq!((get(p.oid, 1), get(p.oid, 6), get(p.oid, 7), get(p.oid, 9)), (json!(0), json!([394, 395]), json!(0), json!(false)));
        // read-only: a Set is refused
        let r = n.invoke(p.oid, (1, 2), &json!({ "id": { "level": 4, "index": 7 }, "value": 2 }));
        assert!(r.to_json()["status"].as_u64().unwrap() >= 400, "{:?}", r.to_json());
        assert_eq!(get(p.oid, 7), json!(STATE_UNKNOWN));
        p.set_status(Status::Healthy, None);
        assert_eq!(n.invoke(p.oid, (1, 1), &json!({ "id": { "level": 3, "index": 1 } })).value.unwrap(), json!(1));
        q.remove();
        let members = n.invoke(block, (1, 1), &json!({ "id": { "level": 2, "index": 2 } })).value.unwrap();
        assert_eq!(members.as_array().unwrap().len(), 1);
    }

    #[test]
    fn leases_go_by_token() {
        let n = ncp();
        let p = n.add_edge_port("aes-3-4", &aes("AES 3/4", vec![394, 395]), false).unwrap();
        let call = |i: i64, a: Value| n.invoke(p.oid, (4, i), &a).to_json();
        // Unknown is the router's to resolve: a fresh Lease(null) is refused, "no lease here" ends it
        let r = call(1, json!({ "owner": "mixer/x", "token": null }));
        assert_eq!(r["status"], 409);
        assert!(r["errorMessage"].as_str().unwrap().contains("waiting for the router"));
        assert_eq!(p.lease(), (STATE_UNKNOWN, None, false));
        assert_eq!(call(2, json!({ "token": null }))["status"], 200);
        assert_eq!(p.lease(), (STATE_FREE, None, false));
        let t = call(1, json!({ "owner": "intercom/prodigy-1-p2", "token": null }))["value"].as_str().unwrap().to_string();
        assert_eq!(t.len(), 32);
        assert_eq!(p.lease(), (STATE_LEASED, Some("intercom/prodigy-1-p2".into()), false));
        // another caller: refused, naming the owner; nothing changes
        let r = call(1, json!({ "owner": "mixer/x", "token": null }));
        assert_eq!(r["status"], 409);
        assert!(r["errorMessage"].as_str().unwrap().contains("intercom/prodigy-1-p2"));
        assert_eq!(call(3, json!({ "token": "nope", "locked": true }))["status"], 409);
        assert_eq!(call(2, json!({ "token": "nope" }))["status"], 409);
        // the owner re-asserts with its token, and locks the path
        assert_eq!(call(1, json!({ "owner": "intercom/prodigy-1-p2", "token": t }))["value"], json!(t));
        assert_eq!(call(3, json!({ "token": t, "locked": true }))["status"], 200);
        assert_eq!(p.lease().2, true);
        // ReportPeer needs no token
        assert_eq!(call(4, json!({ "source": "panel-gw:prodigy-1-p2", "model": "rcp-1012" }))["status"], 200);
        let get = |i| n.invoke(p.oid, (1, 1), &json!({ "id": { "level": 4, "index": i } })).value.unwrap();
        assert_eq!((get(10), get(11)), (json!("rcp-1012"), json!("panel-gw:prodigy-1-p2")));
        // no link argument (an older reporter): peerLink null; a link note is kept until the next report
        assert_eq!(get(16), Value::Null);
        let body = json!({ "source": "panel-gw:prodigy-1-p2", "model": null, "link": "no packets from the device for 4 s" });
        assert_eq!(call(4, body)["status"], 200);
        assert_eq!((get(10), get(16)), (Value::Null, json!("no packets from the device for 4 s")));
        assert_eq!(call(4, json!({ "source": "panel-gw:prodigy-1-p2", "model": "rcp-1012" }))["status"], 200);
        assert_eq!((get(10), get(16)), (json!("rcp-1012"), Value::Null));
        assert_eq!(p.peer(), PeerReport { model: Some("rcp-1012".into()), reported_by: Some("panel-gw:prodigy-1-p2".into()), link: None, senders: vec![] });
        // released: free, no owner, unlocked
        assert_eq!(call(2, json!({ "token": t }))["status"], 200);
        assert_eq!(p.lease(), (STATE_FREE, None, false));
        // after a bridge restart the router re-asserts the token it holds
        let q = n.add_edge_port("aes-5-6", &aes("AES 5/6", vec![396, 397]), false).unwrap();
        let r = n.invoke(q.oid, (4, 1), &json!({ "owner": "intercom/prodigy-1-p3", "token": "kept-by-the-router" })).to_json();
        assert_eq!(r["value"], "kept-by-the-router");
        assert_eq!(q.lease().0, STATE_LEASED);
    }

    #[test]
    fn an_unlocked_path_locks_again_unless_released() {
        let n = ncp();
        let p = n.add_edge_port("aes-1-2", &aes("AES 1/2", vec![392, 393]), false).unwrap();
        n.invoke(p.oid, (4, 2), &json!({ "token": null }));
        let t = n.invoke(p.oid, (4, 1), &json!({ "owner": "o", "token": null })).value.unwrap();
        // a control lease: never locked, an unlock opens no re-lock window
        n.invoke(p.oid, (4, 3), &json!({ "token": t, "locked": false }));
        assert!(n.inner.lock().unwrap().edge[&p.oid].unlocked_at.is_none());
        // a path lease: locked, then unlocked for a take
        n.invoke(p.oid, (4, 3), &json!({ "token": t, "locked": true }));
        n.invoke(p.oid, (4, 3), &json!({ "token": t, "locked": false }));
        n.edge_tick();
        assert!(!p.lease().2, "not yet");
        // the unlock time pushed back past the re-lock time
        n.inner.lock().unwrap().edge.get_mut(&p.oid).unwrap().unlocked_at = Some(Instant::now() - RELOCK_AFTER);
        n.edge_tick();
        assert!(p.lease().2, "locked again");
        // a released lease isn't locked again
        n.invoke(p.oid, (4, 3), &json!({ "token": t, "locked": false }));
        assert!(n.inner.lock().unwrap().edge[&p.oid].unlocked_at.is_some());
        n.invoke(p.oid, (4, 2), &json!({ "token": t }));
        n.edge_tick();
        assert_eq!(p.lease(), (STATE_FREE, None, false));
    }

    #[test]
    fn the_new_port_types_and_controls_role() {
        let n = ncp();
        let cm = crate::device::CLASS_MANAGER_OID;
        let t = n.invoke(cm, (3, 2), &json!({ "name": "MaEdgePortType", "includeInherited": false })).value.unwrap();
        let items: Vec<(u64, &str)> = t["items"].as_array().unwrap().iter().map(|i| (i["value"].as_u64().unwrap(), i["name"].as_str().unwrap())).collect();
        assert_eq!(items[7..], [(7, "Other"), (8, "UsbAudio"), (9, "ControlSurface"), (10, "DisplayOut"), (11, "GatewayLeg")]);
        for (pt, v) in [(PortType::UsbAudio, 8), (PortType::ControlSurface, 9), (PortType::DisplayOut, 10), (PortType::GatewayLeg, 11)] {
            assert_eq!(pt as u8, v);
        }
        let c = n.invoke(cm, (3, 1), &json!({ "classId": [1, 2, 2, 0, 5], "includeInherited": false })).value.unwrap();
        let cr = c["properties"].as_array().unwrap().iter().find(|p| p["name"] == "controlsRole").unwrap().clone();
        assert_eq!((cr["id"].clone(), cr["typeName"].clone(), cr["isNullable"].clone(), cr["isReadOnly"].clone()), (json!({ "level": 4, "index": 17 }), json!("NcString"), json!(true), json!(true)));
        let info = EdgePortInfo { port_type: PortType::ControlSurface, direction: Direction::Both, channels_in: 0, channels_out: 0, label: "FC8X".into(), device_ids: vec![], profile: None };
        let p = n.add_edge_port("fc8x-1", &info, false).unwrap();
        let get = |i| n.invoke(p.oid, (1, 1), &json!({ "id": { "level": 4, "index": i } })).value.unwrap();
        assert_eq!((get(1), get(17)), (json!(9), Value::Null));
        let mut ev = n.subscribe_changes();
        p.set_controls_role(Some("panel")).unwrap();
        assert_eq!(get(17), json!("panel"));
        let c = ev.try_recv().unwrap();
        assert_eq!((c.oid, c.property), (p.oid, (4, 17)));
        // read only over IS-12
        assert_eq!(n.invoke(p.oid, (1, 2), &json!({ "id": { "level": 4, "index": 17 }, "value": "x" })).status, 405);
    }

    #[test]
    fn a_restored_lock_starts_closed() {
        let n = ncp();
        let p = n.add_edge_port("aes-7-8", &aes("AES 7/8", vec![398, 399]), true).unwrap();
        assert_eq!(p.lease(), (STATE_UNKNOWN, None, true));
    }

    #[test]
    fn a_retried_unlock_keeps_the_relock_window() {
        let n = ncp();
        let p = n.add_edge_port("aes-3-4", &aes("AES 3/4", vec![394, 395]), false).unwrap();
        n.invoke(p.oid, (4, 2), &json!({ "token": null }));
        let t = n.invoke(p.oid, (4, 1), &json!({ "owner": "o", "token": null })).value.unwrap();
        n.invoke(p.oid, (4, 3), &json!({ "token": t, "locked": true }));
        n.invoke(p.oid, (4, 3), &json!({ "token": t, "locked": false }));
        let opened = n.inner.lock().unwrap().edge[&p.oid].unlocked_at;
        // the router retries its "clear"
        n.invoke(p.oid, (4, 3), &json!({ "token": t, "locked": false }));
        assert_eq!(n.inner.lock().unwrap().edge[&p.oid].unlocked_at, opened, "the window keeps running");
        n.inner.lock().unwrap().edge.get_mut(&p.oid).unwrap().unlocked_at = Some(Instant::now() - RELOCK_AFTER);
        n.edge_tick();
        assert!(p.lease().2, "locked again");
    }
}
