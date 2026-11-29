// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! An edge device's physical ports (`MaEdgePort`, 1.2.2.0.5, an `NcStatusMonitor`; mxl-orchestrator
//! proposal-models, Intercom EDGE-RESOURCES §3): one object per connector in an `NcBlock` with role `ports`, the
//! member's role a stable slug of the connector (`aes-3-4`). What the port is comes from the application
//! ([`EdgePort::set_info`]); its status is the object's own `overallStatus`. `state`, `owner` and `lockedPath` are
//! read-only and change only through the lease methods (Lease / Release / SetPathLock / ReportPeer), which this
//! version doesn't implement yet: they answer `MethodNotImplemented`, every port stays `Unknown` until the router
//! re-asserts its lease (the lease step).

use serde_json::{Value, json};

use crate::device::{CLASS_BLOCK, Ncp, Object, ROOT_OID};
use crate::monitor::Status;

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
        let oid = g.next_oid;
        g.next_oid += 1;
        g.objects.insert(oid, o);
        g.objects.get_mut(&ROOT_OID).unwrap().members.push(oid);
        drop(g);
        self.changed(ROOT_OID, (2, 2));
        oid
    }

    /// A port in the `ports` block, `role` its connector slug, state `Unknown`, no owner. Refused (C-EDGE-1) when the
    /// role isn't a slug (`[a-z0-9]+(-[a-z0-9]+)*`) or is already in the block.
    pub fn add_edge_port(&self, role: &str, info: &EdgePortInfo) -> Result<EdgePort, String> {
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
        props.insert((4, 9), json!(false)); // lockedPath
        props.insert((4, 10), Value::Null); // peer
        props.insert((4, 11), Value::Null); // peerReportedBy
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
        let oid = g.next_oid;
        g.next_oid += 1;
        g.objects.insert(oid, o);
        g.objects.get_mut(&block).unwrap().members.push(oid);
        drop(g);
        self.changed(block, (2, 2));
        Ok(EdgePort { ncp: self.clone(), oid })
    }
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

    /// The port's own status (BCP-008 overallStatus and its message).
    pub fn set_status(&self, status: Status, message: Option<&str>) {
        self.ncp.set_internal(self.oid, (3, 1), json!(status as u8));
        self.ncp.set_internal(self.oid, (3, 2), json!(message));
    }

    pub fn remove(&self) {
        let mut g = self.ncp.inner.lock().unwrap();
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
    fn ports_live_in_their_block_and_start_unknown() {
        let n = ncp();
        let p = n.add_edge_port("aes-3-4", &aes("AES 3/4", vec![394, 395])).unwrap();
        let q = n.add_edge_port("aes-5-6", &aes("AES 5/6", vec![396, 397])).unwrap();
        // C-EDGE-1: slug roles, unique in the block
        assert!(n.add_edge_port("aes-3-4", &aes("again", vec![])).unwrap_err().contains("already"));
        for bad in ["AES-3-4", "aes--3", "-aes", "aes 3", ""] {
            assert!(n.add_edge_port(bad, &aes("x", vec![])).is_err(), "{bad}");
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
        // the lease methods come with the lease step: not implemented yet, nothing changes
        let r = n.invoke(p.oid, (4, 1), &json!({ "owner": "intercom/x", "token": null })).to_json();
        assert_eq!(r["status"], json!(crate::device::status::METHOD_NOT_IMPLEMENTED), "{r:?}");
        assert_eq!(get(p.oid, 7), json!(0));
        p.set_status(Status::Healthy, None);
        assert_eq!(n.invoke(p.oid, (1, 1), &json!({ "id": { "level": 3, "index": 1 } })).value.unwrap(), json!(1));
        q.remove();
        let members = n.invoke(block, (1, 1), &json!({ "id": { "level": 2, "index": 2 } })).value.unwrap();
        assert_eq!(members.as_array().unwrap().len(), 1);
    }
}
