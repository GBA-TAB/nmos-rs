// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! The device model (inputs, outputs, the map) and the activation logic.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::{store, time};

/// Where an input's audio comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum Parent {
    /// One of the device's IS-04 receivers (post-RX: what it receives).
    Receiver(String),
    /// One of the device's IS-04 sources.
    Source(String),
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Input {
    pub id: String,
    pub name: String,
    pub description: String,
    pub parent: Parent,
    /// One label per channel (empty: unlabelled).
    pub channels: Vec<String>,
    /// Whether its channels may go to outputs in any order (IS-08 caps). This crate does not
    /// enforce `reordering: false` / `block_size`: a device using it declares what it supports.
    pub reordering: bool,
    pub block_size: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub id: String,
    pub name: String,
    pub description: String,
    /// The IS-04 source its channels become (pre-TX); `None` for a pool the device's own
    /// processing reads (post-RX).
    pub source_id: Option<String>,
    pub channels: Vec<String>,
    /// The inputs that may feed it; `None`: any of the device's inputs.
    pub routable: Option<Vec<String>>,
}

/// A mapped output channel: the input and its channel.
pub type Entry = Option<(String, usize)>;

/// Output id -> one entry per output channel.
pub type Map = BTreeMap<String, Vec<Entry>>;

/// The IS-04 device tag naming the IS-08 outputs that render when unmapped ([`ChannelMap::tags`]).
pub const RENDER_TAG: &str = "urn:x-mxl:tag:is08-render/v1.0";

/// What a function implements to have IS-08.
pub trait Device: Send + Sync + 'static {
    fn inputs(&self) -> Vec<Input>;
    fn outputs(&self) -> Vec<Output>;
    /// Makes `map` live: every current output, each sized to its channels, already validated.
    /// It takes effect at the device's next period boundary, never mid-period (C-AUD-4). An error
    /// refuses the activation and nothing changes.
    fn apply(&self, map: &Map) -> Result<(), String>;
    /// The map the device holds itself, when it owns it: kept in its own state, or changed through
    /// another control surface of its own. Then this is the truth: [`ChannelMap`] reads it every
    /// time, keeps no file and restores nothing. `None` (the default): [`ChannelMap`] keeps the map.
    fn current(&self) -> Option<Map> {
        None
    }
    /// An elastic output's capacity: it may be mapped past its current width, up to this many
    /// channels, and [`Device::apply`] grows it to the last channel mapped (the 2110 bridge's send
    /// streams, which carry what is packed into them). `None` (the default): its width is all.
    fn capacity(&self, output: &str) -> Option<usize> {
        let _ = output;
        None
    }
    /// The outputs whose unmapped channels are a rendering of the input (a listener's ears: its
    /// choice rendered to stereo with EAR; a station monitor's downmix), not the same input
    /// channel. A controller tracing where a channel comes from (the router's channel identity)
    /// reads it as "rendered from", not as identity. Default: none (unmapped = identity).
    fn renders(&self) -> Vec<String> {
        Vec::new()
    }
}

/// A pending or completed activation, as IS-08 shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Activation {
    pub mode: String,
    pub requested_time: Option<String>,
    pub activation_time: Option<String>,
}

impl Activation {
    fn json(&self) -> Value {
        json!({ "mode": self.mode, "requested_time": self.requested_time, "activation_time": self.activation_time })
    }
}

struct Pending {
    activation: Activation,
    action: Value,
    task: tokio::task::AbortHandle,
}

struct State {
    map: Map,
    last: Activation,
    pending: BTreeMap<String, Pending>,
    seq: u64,
}

/// A device's IS-08: its map, the activations, the API ([`ChannelMap::router`]).
pub struct ChannelMap {
    pub(crate) device: Arc<dyn Device>,
    state: Mutex<State>,
    path: Option<PathBuf>,
}

pub(crate) type Refusal = (u16, String);

impl ChannelMap {
    /// The device's IS-08, with the map kept at `path` (restored and made live now, fitted to the
    /// device's current outputs: channels beyond an output's width and outputs that are gone are
    /// dropped, new ones unmapped).
    pub fn new(device: Arc<dyn Device>, path: Option<PathBuf>) -> Arc<ChannelMap> {
        let owned = device.current();
        let path = if owned.is_some() { None } else { path };
        let saved = owned.unwrap_or_else(|| path.as_deref().map(store::load).unwrap_or_default());
        let map = fit(&saved, &device.outputs());
        let mapped = map.values().flatten().filter(|e| e.is_some()).count();
        if mapped > 0 && path.is_some() {
            match device.apply(&map) {
                Ok(()) => tracing::info!(mapped, "IS-08 map restored"),
                Err(e) => tracing::warn!(%e, "IS-08: the restored map was refused by the device"),
            }
        }
        let last = Activation { mode: "activate_immediate".into(), requested_time: None, activation_time: None };
        Arc::new(ChannelMap { device, state: Mutex::new(State { map, last, pending: BTreeMap::new(), seq: 0 }), path })
    }

    /// The map in force, fitted to the outputs the device has now.
    pub fn map(&self) -> Map {
        let outputs = self.device.outputs();
        match self.device.current() {
            Some(m) => fit(&m, &outputs),
            None => fit(&self.state.lock().unwrap().map, &outputs),
        }
    }

    /// Whether there is anything to map (the API is advertised only then: C-AUD-3).
    pub fn has_outputs(&self) -> bool {
        !self.device.outputs().is_empty()
    }

    /// The IS-04 `device.controls` entry, for the device's HTTP base (`http://host:port`); `None`
    /// while it has no outputs.
    pub fn control(&self, base_http: &str) -> Option<Value> {
        self.has_outputs().then(|| {
            json!({
                "href": format!("{}{}/", base_http.trim_end_matches('/'), crate::BASE),
                "type": "urn:x-nmos:control:cm-ctrl/v1.0",
                "authorization": false
            })
        })
    }

    /// The descriptor's `channelMapping` block (C-AUD-7), from the device as it is now: the side
    /// (post-RX: outputs with no source; pre-TX: outputs that are sources; both), the counts, the
    /// output channels (`slots`) and the API's path. A device with no outputs yet (a gateway
    /// before its first listener) declares post-RX, what its outputs will be.
    pub fn descriptor(&self) -> Value {
        let (inputs, outputs) = (self.device.inputs(), self.device.outputs());
        let post = outputs.iter().filter(|o| o.source_id.is_none()).count();
        let side = match (post, outputs.len() - post) {
            (_, 0) => "post-rx",
            (0, _) => "pre-tx",
            _ => "both",
        };
        let renders = self.device.renders();
        let mut d = json!({
            "side": side,
            "inputs": inputs.len(),
            "outputs": outputs.len(),
            "slots": outputs.iter().map(|o| o.channels.len()).sum::<usize>(),
            "api": format!("{}/", crate::BASE),
        });
        // only the outputs that render when unmapped; every other one is identity
        if !renders.is_empty() {
            d["unmapped"] = Value::Object(renders.into_iter().map(|o| (o, json!("render"))).collect());
        }
        d
    }

    /// The IS-04 device tag that declares the outputs rendering when unmapped
    /// ([`Device::renders`]): `{"urn:x-mxl:tag:is08-render/v1.0": [output ids]}`, empty when none.
    /// A device adds it to its `tags`; the router reads it from the registry.
    pub fn tags(&self) -> Value {
        let renders = self.device.renders();
        if renders.is_empty() { json!({}) } else { json!({ RENDER_TAG: renders }) }
    }

    /// Sets one output channel (`None`: unmapped) at once: what a function's own UI calls.
    pub fn set(&self, output: &str, channel: usize, entry: Entry) -> Result<(), String> {
        let action = json!({ output: { channel.to_string(): match entry {
            Some((input, ch)) => json!({ "input": input, "channel_index": ch }),
            None => json!({ "input": null, "channel_index": null }),
        } } });
        self.apply_action(&action, "activate_immediate", None).map(|_| ()).map_err(|(_, e)| e)
    }

    /// The `map/active` resource.
    pub(crate) fn active_json(&self) -> Value {
        let map = self.map();
        let last = self.state.lock().unwrap().last.json();
        let out: serde_json::Map<String, Value> = map
            .iter()
            .map(|(o, chans)| {
                let chans: serde_json::Map<String, Value> = chans
                    .iter()
                    .enumerate()
                    .map(|(i, e)| {
                        let v = match e {
                            Some((input, ch)) => json!({ "input": input, "channel_index": ch }),
                            None => json!({ "input": null, "channel_index": null }),
                        };
                        (i.to_string(), v)
                    })
                    .collect();
                (o.clone(), Value::Object(chans))
            })
            .collect();
        json!({ "activation": last, "map": out })
    }

    /// The pending (scheduled) activations.
    pub(crate) fn pending_json(&self) -> Value {
        let st = self.state.lock().unwrap();
        Value::Object(
            st.pending
                .iter()
                .map(|(id, p)| (id.clone(), json!({ "activation": p.activation.json(), "action": p.action })))
                .collect(),
        )
    }

    pub(crate) fn cancel(&self, id: &str) -> bool {
        match self.state.lock().unwrap().pending.remove(id) {
            Some(p) => {
                p.task.abort();
                true
            }
            None => false,
        }
    }

    /// `POST map/activations`: validates the whole action first (nothing changes when any entry is
    /// wrong), then applies it now or at its time. The answer: (HTTP status, body).
    pub(crate) fn activate(self: &Arc<Self>, body: &Value) -> Result<(u16, Value), Refusal> {
        let mode = body["activation"]["mode"].as_str().ok_or((400, "activation.mode is required".to_string()))?;
        let action = body.get("action").filter(|a| a.is_object()).ok_or((400, "action is required".to_string()))?;
        let requested = body["activation"]["requested_time"].as_str();
        // validate now, whatever the mode: a scheduled action that is already wrong is refused at once
        self.resolve(action)?;
        // IS-08: an output with a scheduled activation pending is locked until it ran or was cancelled
        {
            let st = self.state.lock().unwrap();
            let locked = action.as_object().into_iter().flat_map(|a| a.keys()).find(|o| st.pending.values().any(|p| p.action.get(o.as_str()).is_some()));
            if let Some(o) = locked {
                return Err((423, format!("output {o} is locked by a pending scheduled activation")));
            }
        }
        match mode {
            "activate_immediate" => {
                let (id, act) = self.apply_action(action, mode, None)?;
                Ok((200, json!({ id: { "activation": act.json(), "action": action } })))
            }
            "activate_scheduled_relative" | "activate_scheduled_absolute" => {
                let t = requested.and_then(time::parse).ok_or((400, "requested_time \"<seconds>:<nanoseconds>\" is required".to_string()))?;
                let now = time::tai_now();
                let (delay, at): (std::time::Duration, std::time::Duration) = if mode == "activate_scheduled_relative" { (t, now + t) } else { (t.saturating_sub(now), t) };
                let id = self.next_id();
                let activation = Activation { mode: mode.into(), requested_time: requested.map(str::to_string), activation_time: Some(time::format(at)) };
                let (me, act_id, act_body, act) = (self.clone(), id.clone(), action.clone(), activation.clone());
                let task = tokio::spawn(async move {
                    tokio::time::sleep(delay).await;
                    me.state.lock().unwrap().pending.remove(&act_id);
                    if let Err((_, e)) = me.apply_action(&act_body, &act.mode, act.requested_time.clone()) {
                        tracing::warn!(%e, activation = %act_id, "IS-08: a scheduled activation failed at its time");
                    }
                })
                .abort_handle();
                self.state.lock().unwrap().pending.insert(id.clone(), Pending { activation: activation.clone(), action: action.clone(), task });
                Ok((202, json!({ id: { "activation": activation.json(), "action": action } })))
            }
            other => Err((400, format!("activation mode {other} is not an IS-08 mode"))),
        }
    }

    fn next_id(&self) -> String {
        let mut st = self.state.lock().unwrap();
        st.seq += 1;
        st.seq.to_string()
    }

    /// Validates `action` against the device as it is and applies it: the whole new map goes to the
    /// device at once, then is kept and saved.
    fn apply_action(&self, action: &Value, mode: &str, requested: Option<String>) -> Result<(String, Activation), Refusal> {
        let changes = self.resolve(action)?;
        let mut next = self.map();
        for (output, channel, entry) in changes {
            let chans = next.get_mut(&output).expect("resolved against the outputs");
            // an elastic output mapped past its width (its capacity allows it): the device grows it
            if channel >= chans.len() {
                chans.resize(channel + 1, None);
            }
            chans[channel] = entry;
        }
        self.device.apply(&next).map_err(|e| (500, format!("the device refused the map: {e}")))?;
        let activation = Activation { mode: mode.into(), requested_time: requested, activation_time: Some(time::format(time::tai_now())) };
        let id = {
            let mut st = self.state.lock().unwrap();
            st.map = next.clone();
            st.last = activation.clone();
            st.seq += 1;
            st.seq.to_string()
        };
        if let Some(p) = &self.path {
            if let Err(e) = store::save(p, &next) {
                tracing::warn!(%e, path = %p.display(), "IS-08: could not save the map");
            }
        }
        Ok((id, activation))
    }

    /// The action's entries checked against the device: every output, channel and input exists,
    /// the input may feed that output, its channel exists.
    fn resolve(&self, action: &Value) -> Result<Vec<(String, usize, Entry)>, Refusal> {
        let outputs = self.device.outputs();
        let inputs = self.device.inputs();
        let mut out = Vec::new();
        for (oid, chans) in action.as_object().ok_or((400, "action must be an object".to_string()))? {
            let o = outputs.iter().find(|o| &o.id == oid).ok_or((400, format!("no output {oid}")))?;
            for (ch, e) in chans.as_object().ok_or((400, format!("action.{oid} must be an object")))? {
                let c: usize = ch.parse().map_err(|_| (400, format!("output {oid}: channel {ch} is not an index")))?;
                let limit = self.device.capacity(oid).unwrap_or(0).max(o.channels.len());
                if c >= limit {
                    return Err((400, format!("output {oid} has {limit} channels, no channel {c}")));
                }
                let entry = match e["input"].as_str() {
                    None => None,
                    Some(iid) => {
                        let i = inputs.iter().find(|i| i.id == iid).ok_or((400, format!("no input {iid}")))?;
                        if o.routable.as_ref().is_some_and(|r| !r.iter().any(|x| x == iid)) {
                            return Err((400, format!("input {iid} cannot feed output {oid}")));
                        }
                        let ic = e["channel_index"].as_u64().ok_or((400, format!("{oid}/{c}: channel_index is required with an input")))? as usize;
                        if ic >= i.channels.len() {
                            return Err((400, format!("input {iid} has {} channels, no channel {ic}", i.channels.len())));
                        }
                        Some((iid.to_string(), ic))
                    }
                };
                out.push((oid.clone(), c, entry));
            }
        }
        Ok(out)
    }
}

/// `map` fitted to `outputs`: each output sized to its channels, kept entries where they still fit.
pub(crate) fn fit(map: &Map, outputs: &[Output]) -> Map {
    outputs
        .iter()
        .map(|o| {
            let old = map.get(&o.id);
            let v = (0..o.channels.len()).map(|c| old.and_then(|v| v.get(c).cloned()).flatten()).collect();
            (o.id.clone(), v)
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::Duration;

    /// A device with two 8-channel inputs (receivers) and one 4-channel pool, recording what is applied.
    pub struct Fake {
        pub applied: Mutex<Vec<Map>>,
        pub refuse: Mutex<bool>,
        pub pool: Mutex<usize>,
    }

    impl Fake {
        pub fn new() -> Arc<Fake> {
            Arc::new(Fake { applied: Mutex::new(vec![]), refuse: Mutex::new(false), pool: Mutex::new(4) })
        }
    }

    impl Device for Fake {
        fn inputs(&self) -> Vec<Input> {
            ["rx-a", "rx-b"]
                .iter()
                .map(|r| Input {
                    id: format!("in-{r}"),
                    name: r.to_string(),
                    description: String::new(),
                    parent: Parent::Receiver(r.to_string()),
                    channels: vec![String::new(); 8],
                    reordering: true,
                    block_size: 1,
                })
                .collect()
        }
        fn outputs(&self) -> Vec<Output> {
            let n = *self.pool.lock().unwrap();
            if n == 0 {
                return vec![];
            }
            vec![Output {
                id: "pool".into(),
                name: "Pool".into(),
                description: String::new(),
                source_id: None,
                channels: vec![String::new(); n],
                routable: Some(vec!["in-rx-a".into(), "in-rx-b".into()]),
            }]
        }
        fn apply(&self, map: &Map) -> Result<(), String> {
            if *self.refuse.lock().unwrap() {
                return Err("busy".into());
            }
            self.applied.lock().unwrap().push(map.clone());
            Ok(())
        }
    }

    fn act(v: Value) -> Value {
        json!({ "activation": { "mode": "activate_immediate" }, "action": v })
    }

    #[tokio::test]
    async fn the_descriptor_block_follows_the_device() {
        let map = ChannelMap::new(Fake::new(), None);
        // nothing renders by default: no unmapped block, no tag
        assert!(map.descriptor().get("unmapped").is_none());
        assert_eq!(map.tags(), json!({}));
        let d = map.descriptor();
        assert_eq!(d["side"], "post-rx");
        assert_eq!((d["inputs"].as_u64(), d["outputs"].as_u64(), d["slots"].as_u64()), (Some(2), Some(1), Some(4)));
        assert_eq!(d["api"], format!("{}/", crate::BASE));
    }

    /// The Fake, whose pool renders when unmapped (as a listener's ears do).
    struct Rendering(Arc<Fake>);
    impl Device for Rendering {
        fn inputs(&self) -> Vec<Input> {
            self.0.inputs()
        }
        fn outputs(&self) -> Vec<Output> {
            self.0.outputs()
        }
        fn apply(&self, map: &Map) -> Result<(), String> {
            self.0.apply(map)
        }
        fn renders(&self) -> Vec<String> {
            self.0.outputs().into_iter().map(|o| o.id).collect()
        }
    }

    #[tokio::test]
    async fn a_device_that_renders_declares_it_in_the_descriptor_and_a_tag() {
        let map = ChannelMap::new(Arc::new(Rendering(Fake::new())), None);
        let out = map.device.outputs()[0].id.clone();
        assert_eq!(map.descriptor()["unmapped"][&out], "render");
        assert_eq!(map.tags()[RENDER_TAG], json!([out]));
    }

    #[tokio::test]
    async fn a_whole_action_is_checked_before_anything_changes() {
        let dev = Fake::new();
        let m = ChannelMap::new(dev.clone(), None);
        // one good entry, one bad: nothing applied
        let bad = act(json!({ "pool": { "0": { "input": "in-rx-a", "channel_index": 2 }, "1": { "input": "in-rx-a", "channel_index": 9 } } }));
        let e = m.activate(&bad).unwrap_err();
        assert_eq!(e.0, 400);
        assert!(e.1.contains("no channel 9"), "{}", e.1);
        assert!(dev.applied.lock().unwrap().is_empty());
        for (v, why) in [
            (json!({ "nope": { "0": { "input": "in-rx-a", "channel_index": 0 } } }), "no output nope"),
            (json!({ "pool": { "4": { "input": "in-rx-a", "channel_index": 0 } } }), "no channel 4"),
            (json!({ "pool": { "0": { "input": "in-rx-z", "channel_index": 0 } } }), "no input in-rx-z"),
            (json!({ "pool": { "0": { "input": "in-rx-a" } } }), "channel_index is required"),
        ] {
            assert!(m.activate(&act(v)).unwrap_err().1.contains(why), "{why}");
        }
        // the good one
        let (code, _) = m.activate(&act(json!({ "pool": { "0": { "input": "in-rx-a", "channel_index": 2 }, "3": { "input": "in-rx-b", "channel_index": 7 } } }))).unwrap();
        assert_eq!(code, 200);
        let map = m.map();
        assert_eq!(map["pool"], vec![Some(("in-rx-a".into(), 2)), None, None, Some(("in-rx-b".into(), 7))]);
        assert_eq!(dev.applied.lock().unwrap().last().unwrap(), &map);
        // unmapping
        m.activate(&act(json!({ "pool": { "0": { "input": null, "channel_index": null } } }))).unwrap();
        assert_eq!(m.map()["pool"][0], None);
        // a refusing device changes nothing
        *dev.refuse.lock().unwrap() = true;
        assert_eq!(m.activate(&act(json!({ "pool": { "1": { "input": "in-rx-a", "channel_index": 0 } } }))).unwrap_err().0, 500);
        assert_eq!(m.map()["pool"][1], None);
    }

    #[tokio::test]
    async fn the_map_is_kept_and_refitted_to_the_device_on_start() {
        let dir = std::env::temp_dir().join(format!("nmos-channelmap-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("is08.json");
        let dev = Fake::new();
        let m = ChannelMap::new(dev.clone(), Some(path.clone()));
        m.set("pool", 0, Some(("in-rx-a".into(), 1))).unwrap();
        m.set("pool", 3, Some(("in-rx-b".into(), 0))).unwrap();
        drop(m);
        // the same device: the same map, made live at once
        let dev2 = Fake::new();
        let m2 = ChannelMap::new(dev2.clone(), Some(path.clone()));
        assert_eq!(m2.map()["pool"][0], Some(("in-rx-a".into(), 1)));
        assert_eq!(dev2.applied.lock().unwrap().len(), 1, "restored and applied");
        // a smaller pool keeps what fits; none at all: no outputs, no control
        let dev3 = Fake::new();
        *dev3.pool.lock().unwrap() = 2;
        let m3 = ChannelMap::new(dev3, Some(path.clone()));
        assert_eq!(m3.map()["pool"], vec![Some(("in-rx-a".into(), 1)), None]);
        let dev4 = Fake::new();
        *dev4.pool.lock().unwrap() = 0;
        let m4 = ChannelMap::new(dev4, Some(path));
        assert!(m4.map().is_empty() && !m4.has_outputs() && m4.control("http://h:1").is_none());
        assert!(m2.control("http://h:1").unwrap()["href"].as_str().unwrap().ends_with("/x-nmos/channelmapping/v1.0/"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A device that keeps its map itself (and changes it through its own UI too).
    struct Owner {
        inner: Arc<Fake>,
        own: Mutex<Map>,
    }

    impl Device for Owner {
        fn inputs(&self) -> Vec<Input> {
            self.inner.inputs()
        }
        fn outputs(&self) -> Vec<Output> {
            self.inner.outputs()
        }
        fn apply(&self, map: &Map) -> Result<(), String> {
            *self.own.lock().unwrap() = map.clone();
            Ok(())
        }
        fn current(&self) -> Option<Map> {
            Some(self.own.lock().unwrap().clone())
        }
    }

    #[tokio::test]
    async fn a_device_that_owns_its_map_is_the_truth() {
        let mut held = Map::new();
        held.insert("pool".into(), vec![Some(("in-rx-a".into(), 5)), None, None, None]);
        let dev = Arc::new(Owner { inner: Fake::new(), own: Mutex::new(held) });
        let m = ChannelMap::new(dev.clone(), Some(std::env::temp_dir().join("never-written.json")));
        assert_eq!(m.map()["pool"][0], Some(("in-rx-a".into(), 5)), "what the device holds, not a file");
        // the device's own UI changes it: IS-08 shows that at once
        dev.own.lock().unwrap().get_mut("pool").unwrap()[1] = Some(("in-rx-b".into(), 0));
        assert_eq!(m.map()["pool"][1], Some(("in-rx-b".into(), 0)));
        // an IS-08 change keeps what the device changed itself
        m.set("pool", 2, Some(("in-rx-a".into(), 7))).unwrap();
        let now = dev.own.lock().unwrap()["pool"].clone();
        assert_eq!(now, vec![Some(("in-rx-a".into(), 5)), Some(("in-rx-b".into(), 0)), Some(("in-rx-a".into(), 7)), None]);
        assert!(!std::env::temp_dir().join("never-written.json").exists());
    }

    /// A device whose one output is elastic: 2 wide, up to 6.
    struct Elastic {
        inner: Arc<Fake>,
        width: Mutex<usize>,
        own: Mutex<Map>,
    }

    impl Device for Elastic {
        fn inputs(&self) -> Vec<Input> {
            self.inner.inputs()
        }
        fn outputs(&self) -> Vec<Output> {
            let mut o = self.inner.outputs();
            o[0].channels = vec![String::new(); *self.width.lock().unwrap()];
            o
        }
        fn apply(&self, map: &Map) -> Result<(), String> {
            let chans = &map["pool"];
            let last = chans.iter().rposition(Option::is_some).map(|i| i + 1).unwrap_or(0);
            let mut w = self.width.lock().unwrap();
            *w = (*w).max(last);
            let mut m = map.clone();
            m.get_mut("pool").unwrap().resize(*w, None);
            *self.own.lock().unwrap() = m;
            Ok(())
        }
        fn current(&self) -> Option<Map> {
            Some(self.own.lock().unwrap().clone())
        }
        fn capacity(&self, output: &str) -> Option<usize> {
            (output == "pool").then_some(6)
        }
    }

    #[tokio::test]
    async fn an_elastic_output_is_mapped_past_its_width_and_grows() {
        let dev = Arc::new(Elastic { inner: Fake::new(), width: Mutex::new(2), own: Mutex::new(Map::new()) });
        dev.own.lock().unwrap().insert("pool".into(), vec![None, None]);
        let m = ChannelMap::new(dev.clone(), None);
        // channel 5 of a 2-wide output: allowed (capacity 6), the output grows to 6
        m.set("pool", 5, Some(("in-rx-a".into(), 0))).unwrap();
        assert_eq!(*dev.width.lock().unwrap(), 6);
        assert_eq!(m.map()["pool"].len(), 6);
        assert_eq!(m.map()["pool"][5], Some(("in-rx-a".into(), 0)));
        // past the capacity: refused
        assert_eq!(m.set("pool", 6, Some(("in-rx-a".into(), 0))).unwrap_err(), "output pool has 6 channels, no channel 6");
        // unmapping past the width is nothing
        let dev2 = Arc::new(Elastic { inner: Fake::new(), width: Mutex::new(2), own: Mutex::new(Map::new()) });
        dev2.own.lock().unwrap().insert("pool".into(), vec![None, None]);
        let m2 = ChannelMap::new(dev2.clone(), None);
        m2.set("pool", 4, None).unwrap();
        assert_eq!(*dev2.width.lock().unwrap(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_scheduled_activation_waits_and_can_be_cancelled() {
        let dev = Fake::new();
        let m = ChannelMap::new(dev.clone(), None);
        let body = json!({ "activation": { "mode": "activate_scheduled_relative", "requested_time": "2:0" },
            "action": { "pool": { "1": { "input": "in-rx-b", "channel_index": 4 } } } });
        let (code, v) = m.activate(&body).unwrap();
        assert_eq!(code, 202);
        let id = v.as_object().unwrap().keys().next().unwrap().clone();
        assert!(m.pending_json().get(&id).is_some());
        assert_eq!(m.map()["pool"][1], None, "not yet");
        tokio::time::sleep(Duration::from_secs(3)).await;
        tokio::task::yield_now().await;
        assert_eq!(m.map()["pool"][1], Some(("in-rx-b".into(), 4)));
        assert!(m.pending_json().as_object().unwrap().is_empty());
        // cancelled before its time: never applied
        let (_, v) = m.activate(&json!({ "activation": { "mode": "activate_scheduled_relative", "requested_time": "5:0" },
            "action": { "pool": { "2": { "input": "in-rx-a", "channel_index": 0 } } } })).unwrap();
        let id = v.as_object().unwrap().keys().next().unwrap().clone();
        // the output is locked while that one is pending (IS-08: 423), immediate or scheduled
        let now = json!({ "activation": { "mode": "activate_immediate" }, "action": { "pool": { "0": { "input": "in-rx-a", "channel_index": 1 } } } });
        assert_eq!(m.activate(&now).unwrap_err().0, 423);
        assert!(m.cancel(&id));
        assert_eq!(m.activate(&now).unwrap().0, 200, "free again once cancelled");
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert_eq!(m.map()["pool"][2], None);
        // a scheduled action that is already wrong is refused at once
        assert_eq!(m.activate(&json!({ "activation": { "mode": "activate_scheduled_relative", "requested_time": "1:0" },
            "action": { "pool": { "9": { "input": "in-rx-a", "channel_index": 0 } } } })).unwrap_err().0, 400);
    }
}
