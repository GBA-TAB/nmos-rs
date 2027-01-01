//! The BCP-008 monitors an application feeds: one per IS-04 receiver (BCP-008-01) or sender
//! (BCP-008-02), linked to it by its touchpoint, with our per-channel audio presence and peaks
//! (spec/vendor). The application sets statuses; the monitor keeps the messages, the transition
//! counters and `overallStatus` (the worst domain status) as BCP-008 asks.
//!
//! A leg whose edge follows a source on another clock than the plant's (W-983 E4) also reports
//! `foreignClock` (5p7, an `MaForeignClock`) on the audio monitors and on the stream monitors
//! ([`Ncp::add_stream_monitor`]); synchronization stays NotUsed for the source side, and a slip
//! degrades the Stream status with the reason [`FOREIGN_CLOCK_SLIP`] for 10 s. The way to use it:
//! [`Monitor::report_foreign_clock`] on every report, which does both.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::device::{
    CLASS_AUDIO_RECEIVER_MONITOR, CLASS_AUDIO_SENDER_MONITOR, CLASS_RECEIVER_MONITOR, CLASS_SENDER_MONITOR, CLASS_STREAM_RECEIVER_MONITOR, CLASS_STREAM_SENDER_MONITOR, Ncp,
    Object,
};

/// `foreignClock` (W-983 E4), the same id on every Ma monitor class.
pub const FOREIGN_CLOCK_PROPERTY: (i64, i64) = (5, 7);
/// W-983 E4: the reason a foreign-clock slip lists in the status it degrades (PartiallyHealthy).
pub const FOREIGN_CLOCK_SLIP: &str = "foreign clock slip";
/// W-983 E4: a drop or repeat keeps the stream degraded this long after it ([`Monitor::report_foreign_clock`]).
pub const FOREIGN_CLOCK_SLIP_WINDOW: Duration = Duration::from_secs(10);
/// `foreignClock`'s ppm is published in steps of this; a change smaller than it is no change.
pub const FOREIGN_CLOCK_PPM_STEP: f64 = 0.1;
/// A change of `foreignClock` that is only its ppm is notified at most once per this.
pub const FOREIGN_CLOCK_PPM_INTERVAL: Duration = Duration::from_secs(1);

/// `MaForeignClockState`: how an edge follows a source on another clock than the plant's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FollowState {
    /// Tracking the source: its drift corrected, no slip in the last 10 s.
    Following = 0,
    /// No source to follow (no input, or buffering after a dry spell): the correction is held.
    Holding = 1,
    /// A drop or repeat in the last 10 s, or the correction out of range.
    Slipping = 2,
}

/// `MaForeignClock` (W-983 E4): `foreignClock { state, ppm, drops, repeats }`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ForeignClock {
    pub state: FollowState,
    /// The source's clock against the plant's, ppm (positive: the source runs fast); None while
    /// not known yet (a value that isn't finite is published as null too).
    pub ppm: Option<f64>,
    /// Slips that dropped source time, since the edge started.
    pub drops: u64,
    /// Slips that repeated or inserted time, since the edge started.
    pub repeats: u64,
}

impl ForeignClock {
    /// The `MaForeignClock` value as the monitor serves it.
    pub fn to_value(&self) -> Value {
        json!({ "state": self.state as u8, "ppm": self.ppm.filter(|p| p.is_finite()), "drops": self.drops, "repeats": self.repeats })
    }

    /// The ppm as published: finite, in [`FOREIGN_CLOCK_PPM_STEP`]s.
    fn ppm_shown(&self) -> Option<f64> {
        // steps per ppm, divided (not multiplied by 0.1): 146 / 10 is 14.6, 146 * 0.1 is 14.600000000000001
        let per_ppm = (1.0 / FOREIGN_CLOCK_PPM_STEP).round();
        self.ppm.filter(|p| p.is_finite()).map(|p| (p * per_ppm).round() / per_ppm)
    }

    /// How this differs from `value` (a stored `MaForeignClock`, or null for None), without building one.
    fn diff(this: Option<&ForeignClock>, value: &Value) -> Diff {
        let Some(f) = this else { return if value.is_null() { Diff::Same } else { Diff::Other } };
        if !value.is_object()
            || value["state"].as_u64() != Some(f.state as u64)
            || value["drops"].as_u64() != Some(f.drops)
            || value["repeats"].as_u64() != Some(f.repeats)
        {
            return Diff::Other;
        }
        match (value["ppm"].as_f64(), f.ppm.filter(|p| p.is_finite())) {
            (None, None) => Diff::Same,
            (Some(_), None) | (None, Some(_)) => Diff::Other,
            // hysteresis: against the published value, so jitter around a step's edge sends nothing
            (Some(shown), Some(p)) if (p - shown).abs() < FOREIGN_CLOCK_PPM_STEP - 1e-9 => Diff::Same,
            (Some(_), Some(_)) => Diff::PpmOnly,
        }
    }
}

#[derive(Debug, PartialEq)]
enum Diff {
    Same,
    /// Only the ppm moved (a step or more): rate-limited.
    PpmOnly,
    /// The state, drops, repeats, or null-ness changed: sent at once.
    Other,
}

/// A monitor's memory for `foreignClock` (shared by its clones).
#[derive(Debug, Default)]
struct ForeignTrack {
    /// When foreignClock was last notified.
    sent: Option<Instant>,
    /// drops + repeats at the last report, and when they last went up.
    slips: Option<u64>,
    last_slip: Option<Instant>,
}

/// `NcOverallStatus` / `NcStreamStatus` / `NcEssenceStatus` / `NcConnectionStatus` /
/// `NcTransmissionStatus` / `NcSynchronizationStatus` (NotUsed = Inactive): one scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Status {
    Inactive = 0,
    Healthy = 1,
    PartiallyHealthy = 2,
    Unhealthy = 3,
}

/// `NcLinkStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LinkStatus {
    AllUp = 1,
    SomeDown = 2,
    AllDown = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Receiver,
    Sender,
}

/// A domain of a monitor's status: (value, message, transition counter) property indices at level 4.
#[derive(Debug, Clone, Copy)]
pub enum Domain {
    Link,
    /// Receiver: connectionStatus; sender: transmissionStatus.
    Connection,
    Synchronization,
    /// Receiver: streamStatus; sender: essenceStatus.
    Stream,
}

impl Domain {
    fn props(self) -> (i64, i64, i64) {
        match self {
            Domain::Link => (1, 2, 3),
            Domain::Connection => (4, 5, 6),
            Domain::Synchronization => (7, 8, 9),
            Domain::Stream => (11, 12, 13),
        }
    }
}

/// A touchpoint outside NMOS (MS-05-02 `NcTouchpointResource`): `context_namespace` names the
/// application's namespace (e.g. `x-intercom-session`), `resource_type` and `id` the thing in it.
pub fn touchpoint(context_namespace: &str, resource_type: &str, id: &str) -> Value {
    json!({ "contextNamespace": context_namespace, "resource": { "resourceType": resource_type, "id": id } })
}

/// A counter (`NcCounter`).
#[derive(Debug, Clone)]
pub struct Counter {
    pub name: String,
    pub value: u64,
    pub description: String,
}

/// A monitor's class: which level-5 setters do something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ext {
    /// NcReceiverMonitor / NcSenderMonitor: no level 5, its level-5 setters do nothing.
    Plain,
    /// MaStream*Monitor: foreignClock only.
    Stream,
    /// MaAudio*Monitor: presence, peaks, clock, foreignClock.
    Audio,
}

/// A monitor in a device; cheap to clone, removed with [`Monitor::remove`].
#[derive(Clone)]
pub struct Monitor {
    ncp: Ncp,
    pub oid: u64,
    pub kind: Kind,
    ext: Ext,
    foreign: Arc<Mutex<ForeignTrack>>,
}

impl Ncp {
    /// A monitor for an IS-04 receiver (`kind` Receiver) or sender, `role` unique in the device
    /// (e.g. "s03-in"), carrying `channels` audio channels.
    pub fn add_monitor(&self, kind: Kind, role: &str, resource_id: &str, channels: usize) -> Monitor {
        self.add_monitor_of(kind, role, resource_id, Ext::Audio, channels)
    }

    /// A plain BCP-008 monitor (NcReceiverMonitor 1.2.2.1 / NcSenderMonitor 1.2.2.2, no audio
    /// extension): for a stream that isn't audio (video, data). `set_channels`,
    /// `set_clock_detail` and `set_foreign_clock` do nothing on it.
    pub fn add_plain_monitor(&self, kind: Kind, role: &str, resource_id: &str) -> Monitor {
        self.add_monitor_of(kind, role, resource_id, Ext::Plain, 0)
    }

    /// A monitor for a stream that isn't audio (video, data, any RTP) on a leg that may follow a
    /// foreign clock (W-983 E4): MaStreamReceiverMonitor 1.2.2.1.0.2 / MaStreamSenderMonitor
    /// 1.2.2.2.0.2, BCP-008 plus `foreignClock` (5p7, [`Monitor::set_foreign_clock`]);
    /// `set_channels` and `set_clock_detail` do nothing on it.
    pub fn add_stream_monitor(&self, kind: Kind, role: &str, resource_id: &str) -> Monitor {
        self.add_monitor_of(kind, role, resource_id, Ext::Stream, 0)
    }

    fn add_monitor_of(&self, kind: Kind, role: &str, resource_id: &str, ext: Ext, channels: usize) -> Monitor {
        let (class, resource_type) = match (kind, ext) {
            (Kind::Receiver, Ext::Audio) => (CLASS_AUDIO_RECEIVER_MONITOR, "receiver"),
            (Kind::Sender, Ext::Audio) => (CLASS_AUDIO_SENDER_MONITOR, "sender"),
            (Kind::Receiver, Ext::Stream) => (CLASS_STREAM_RECEIVER_MONITOR, "receiver"),
            (Kind::Sender, Ext::Stream) => (CLASS_STREAM_SENDER_MONITOR, "sender"),
            (Kind::Receiver, Ext::Plain) => (CLASS_RECEIVER_MONITOR, "receiver"),
            (Kind::Sender, Ext::Plain) => (CLASS_SENDER_MONITOR, "sender"),
        };
        let mut props = std::collections::BTreeMap::new();
        props.insert((2, 1), json!(true)); // NcWorker.enabled
        props.insert((3, 1), json!(Status::Inactive as u8)); // overallStatus
        props.insert((3, 2), Value::Null);
        props.insert((3, 3), json!(3)); // statusReportingDelay, s
        for d in [Domain::Link, Domain::Connection, Domain::Synchronization, Domain::Stream] {
            let (v, m, c) = d.props();
            let initial = match d {
                Domain::Link => LinkStatus::AllUp as u8,
                _ => Status::Inactive as u8,
            };
            props.insert((4, v), json!(initial));
            props.insert((4, m), Value::Null);
            props.insert((4, c), json!(0));
        }
        props.insert((4, 10), Value::Null); // synchronizationSourceId
        props.insert((4, 14), json!(true)); // autoResetCountersAndMessages
        if ext == Ext::Audio {
            props.insert((5, 1), json!(vec![false; channels]));
            props.insert((5, 2), json!(vec![-128; channels]));
            props.insert((5, 3), json!(-60.0));
            props.insert((5, 4), json!(2000));
            props.insert((5, 5), json!(channels));
            props.insert((5, 6), Value::Null); // clock (MaClockStatus)
        }
        if ext != Ext::Plain {
            props.insert(FOREIGN_CLOCK_PROPERTY, Value::Null); // foreignClock (MaForeignClock)
        }
        let o = Object {
            class_id: class.to_vec(),
            role: role.to_string(),
            owner: None,
            user_label: None,
            touchpoints: json!([{
                "contextNamespace": "x-nmos",
                "resource": { "resourceType": resource_type, "id": resource_id },
            }]),
            props,
            members: Vec::new(),
            counters: Default::default(),
            counter_totals: Default::default(),
            matrix: None,
        };
        let oid = self.add_object(o);
        self.update_health();
        Monitor { ncp: self.clone(), oid, kind, ext, foreign: Default::default() }
    }
}

impl Monitor {
    /// Sets a domain's status (and message); counts a transition into a lesser state than
    /// Healthy, and updates `overallStatus`.
    pub fn set_status(&self, domain: Domain, status: Status, message: Option<&str>) {
        let (v, m, c) = domain.props();
        let value = match domain {
            // NcLinkStatus has no Inactive: Inactive and Healthy are AllUp
            Domain::Link => json!(match status {
                Status::Inactive | Status::Healthy => LinkStatus::AllUp as u8,
                Status::PartiallyHealthy => LinkStatus::SomeDown as u8,
                Status::Unhealthy => LinkStatus::AllDown as u8,
            }),
            _ => json!(status as u8),
        };
        let before = self.ncp.get_internal(self.oid, (4, v));
        if self.ncp.set_internal(self.oid, (4, v), value.clone()) {
            let was_healthy = before.as_ref().and_then(Value::as_u64).is_none_or(|b| b <= 1);
            if was_healthy && status >= Status::PartiallyHealthy {
                let n = self.ncp.get_internal(self.oid, (4, c)).and_then(|x| x.as_u64()).unwrap_or(0);
                self.ncp.set_internal(self.oid, (4, c), json!(n + 1));
            }
        }
        self.ncp.set_internal(self.oid, (4, m), message.map_or(Value::Null, |s| json!(s)));
        self.update_overall();
    }

    pub fn set_sync_source(&self, source: Option<&str>) {
        self.ncp.set_internal(self.oid, (4, 10), source.map_or(Value::Null, |s| json!(s)));
    }

    /// The clock (mxl-stack `docs/PTP-HARDENING.md` 1.1, from `mxl_function::clock`): the source
    /// (4p10, the grandmaster while locked) first, then the status and message (4p7/4p8), so a
    /// controller notified of the status reads the matching source. A leg that doesn't use the
    /// clock passes `Status::Inactive` (NotUsed) and no source.
    pub fn set_clock(&self, status: Status, message: Option<&str>, source: Option<&str>) {
        self.set_sync_source(source);
        self.set_status(Domain::Synchronization, status, message);
    }

    /// Replaces the monitor's touchpoints (1p7) with `touchpoints`, an array of MS-05-02
    /// `NcTouchpoint`s: for a leg that isn't an IS-04 resource (a SIP call, a WebRTC client in
    /// normal mode) a [`touchpoint`] in the application's own namespace instead of the
    /// `x-nmos` one `add_monitor` writes. Notified only when it changes.
    pub fn set_touchpoints(&self, touchpoints: Value) {
        let mut g = self.ncp.inner.lock().unwrap();
        let Some(o) = g.objects.get_mut(&self.oid) else { return };
        if o.touchpoints == touchpoints {
            return;
        }
        o.touchpoints = touchpoints;
        drop(g);
        self.ncp.changed(self.oid, (1, 7));
    }

    /// Another IS-04 resource this monitor covers (`NcTouchpointNmos`, 1p7): one monitor per leg
    /// may name both ids of a stream, e.g. a bridge's 2110 receiver and the MXL sender it feeds
    /// (the IS-12 profile's C-CTL-3). `resource_type` is "sender" or "receiver".
    pub fn add_touchpoint(&self, resource_type: &str, resource_id: &str) {
        let t = json!({ "contextNamespace": "x-nmos", "resource": { "resourceType": resource_type, "id": resource_id } });
        let mut g = self.ncp.inner.lock().unwrap();
        let Some(o) = g.objects.get_mut(&self.oid) else { return };
        let list = o.touchpoints.as_array_mut();
        let Some(list) = list else { return };
        if list.contains(&t) {
            return;
        }
        list.push(t);
        drop(g);
        self.ncp.changed(self.oid, (1, 7));
    }

    /// The clock's detail (`clock`, 5p6, an `MaClockStatus`; `mxl_function::clock::Poll::detail`),
    /// or null on a leg that doesn't use the clock.
    pub fn set_clock_detail(&self, detail: Option<&Value>) {
        if self.ext != Ext::Audio {
            return;
        }
        self.ncp.set_internal(self.oid, (5, 6), detail.cloned().unwrap_or(Value::Null));
    }

    /// W-983 E4, the way to use `foreignClock`: on every report, the leg's follow state (None: the
    /// leg has no foreign clock) and the Stream status the application judged with its other
    /// reasons (e.g. "source loss"). Sets `foreignClock` ([`Monitor::set_foreign_clock_at`]) and the
    /// Stream status: while the state is Slipping, or for [`FOREIGN_CLOCK_SLIP_WINDOW`] after drops
    /// or repeats went up, at least PartiallyHealthy with [`FOREIGN_CLOCK_SLIP`] first in the reason
    /// ("foreign clock slip; source loss"); otherwise `stream` and `reasons` as given (joined with
    /// "; "). The first report's counts are the baseline, not a slip. Returns whether the slip
    /// degraded the stream. Synchronization is not touched (it stays NotUsed for the source side).
    pub fn report_foreign_clock(&self, foreign_clock: Option<ForeignClock>, now: Instant, stream: Status, reasons: &[&str]) -> bool {
        let slipped = {
            let mut t = self.foreign.lock().unwrap();
            if let Some(f) = &foreign_clock {
                let n = f.drops.saturating_add(f.repeats);
                if t.slips.is_some_and(|before| n > before) {
                    t.last_slip = Some(now);
                }
                t.slips = Some(n);
            }
            t.last_slip.is_some_and(|at| now.saturating_duration_since(at) < FOREIGN_CLOCK_SLIP_WINDOW)
        };
        let degraded = slipped || foreign_clock.is_some_and(|f| f.state == FollowState::Slipping);
        self.set_foreign_clock_at(foreign_clock, now);
        let message = match (degraded, reasons) {
            (_, []) if !degraded => None,
            (true, []) => Some(FOREIGN_CLOCK_SLIP.to_string()),
            (true, r) => Some(format!("{FOREIGN_CLOCK_SLIP}; {}", r.join("; "))),
            (false, r) => Some(r.join("; ")),
        };
        let status = if degraded { stream.max(Status::PartiallyHealthy) } else { stream };
        self.set_status(Domain::Stream, status, message.as_deref());
        degraded
    }

    /// `foreignClock` (W-983 E4, 5p7, an `MaForeignClock`), or None (null) when the leg has no
    /// foreign clock; [`Monitor::report_foreign_clock`] calls it with the stream status. Call it on
    /// every report. The ppm is published in [`FOREIGN_CLOCK_PPM_STEP`]s and a move smaller than one
    /// step from the published value is no change (a servo's jitter sends nothing); a change that is
    /// only the ppm is notified at most once per [`FOREIGN_CLOCK_PPM_INTERVAL`] (the latest value
    /// then); a change of the state, drops, repeats or to/from null at once. An unchanged value
    /// costs a compare under the device lock (nothing built, nothing sent). Does nothing on a plain
    /// monitor.
    pub fn set_foreign_clock(&self, foreign_clock: Option<ForeignClock>) {
        self.set_foreign_clock_at(foreign_clock, Instant::now());
    }

    /// [`Monitor::set_foreign_clock`] at `now`.
    pub fn set_foreign_clock_at(&self, foreign_clock: Option<ForeignClock>, now: Instant) {
        if self.ext == Ext::Plain {
            return;
        }
        let diff = {
            let g = self.ncp.inner.lock().unwrap();
            let Some(o) = g.objects.get(&self.oid) else { return };
            o.props.get(&FOREIGN_CLOCK_PROPERTY).map_or(Diff::Other, |v| ForeignClock::diff(foreign_clock.as_ref(), v))
        };
        let mut t = self.foreign.lock().unwrap();
        match diff {
            Diff::Same => return,
            Diff::PpmOnly if t.sent.is_some_and(|at| now.saturating_duration_since(at) < FOREIGN_CLOCK_PPM_INTERVAL) => return,
            _ => {}
        }
        let value = foreign_clock.map_or(Value::Null, |f| ForeignClock { ppm: f.ppm_shown(), ..f }.to_value());
        if self.ncp.set_internal(self.oid, FOREIGN_CLOCK_PROPERTY, value) {
            t.sent = Some(now);
        }
    }

    /// BCP-008: Inactive while the receiver is not connected / the sender not transmitting,
    /// else the worst of the domains (a link's AllUp counts as Healthy, NotUsed sync as nothing).
    fn update_overall(&self) {
        let get = |i| self.ncp.get_internal(self.oid, (4, i)).and_then(|x| x.as_u64()).unwrap_or(0);
        let connection = get(4);
        let overall = if connection == 0 {
            0
        } else {
            [get(1), connection, get(7), get(11)].into_iter().max().unwrap_or(0)
        };
        if self.ncp.set_internal(self.oid, (3, 1), json!(overall)) {
            self.ncp.update_health();
        }
    }

    /// The monitor's userLabel (NcObject 1p6), e.g. a per-slot name a controller shows; None clears
    /// it. A controller may set it too (it is writable); the last write wins. Notifies only a change.
    pub fn set_user_label(&self, label: Option<&str>) {
        self.ncp.set_user_label_internal(self.oid, label);
    }

    pub fn set_overall_message(&self, message: Option<&str>) {
        if self.ncp.set_internal(self.oid, (3, 2), message.map_or(Value::Null, |s| json!(s))) {
            self.ncp.update_health();
        }
    }

    /// The per-channel presence and peaks (our extension); notified only when they change.
    pub fn set_channels(&self, presence: &[bool], peak_db: &[i16]) {
        if self.ext != Ext::Audio {
            return;
        }
        self.ncp.set_internal(self.oid, (5, 1), json!(presence));
        self.ncp.set_internal(self.oid, (5, 2), json!(peak_db));
        self.ncp.set_internal(self.oid, (5, 5), json!(presence.len()));
    }

    /// The presence floor (dBFS) and hold (ms) a controller may have set.
    pub fn presence_settings(&self) -> (f32, u32) {
        let floor = self.ncp.get_internal(self.oid, (5, 3)).and_then(|v| v.as_f64()).unwrap_or(-60.0) as f32;
        let hold = self.ncp.get_internal(self.oid, (5, 4)).and_then(|v| v.as_u64()).unwrap_or(2000) as u32;
        (floor, hold)
    }

    /// Receiver: lost (`GetLostPacketCounters`, 4m1) or late (4m2) packet counters; sender:
    /// transmission errors (`GetTransmissionErrorCounters`, 4m1).
    /// A counter method's answer, from the application's running totals: each value is published
    /// relative to the total at the last ResetCountersAndMessages (a total that went down, e.g.
    /// after a pipeline restart, starts the count afresh).
    pub fn set_counters(&self, method_index: i64, counters: &[Counter]) {
        let mut g = self.ncp.inner.lock().unwrap();
        let Some(o) = g.objects.get_mut(&self.oid) else { return };
        let list: Vec<Value> = counters
            .iter()
            .map(|c| {
                let (last, base) = o.counter_totals.entry(format!("4.{method_index}:{}", c.name)).or_insert((c.value, 0));
                if c.value < *base {
                    *base = 0;
                }
                *last = c.value;
                json!({ "name": c.name, "value": c.value - *base, "description": c.description })
            })
            .collect();
        o.counters.insert((4, method_index), list);
    }

    pub fn remove(&self) {
        self.ncp.remove_object(self.oid);
        self.ncp.update_health();
    }
}

/// A monitor's channels on a reporting tick: presence each report, the peaks (the maximum since
/// they were last published) every `every`-th - presence flips rarely, levels change all the
/// time, and every change is a notification to each subscriber. Follows a change of the channel
/// count and the presence settings a controller sets on the monitor.
pub struct ChannelReporter {
    presence: crate::Presence,
    acc: Vec<i16>,
    shown: Vec<i16>,
    reports: u32,
    every: u32,
}

impl ChannelReporter {
    pub fn new(channels: usize, every: u32) -> Self {
        ChannelReporter { presence: crate::Presence::new(channels), acc: vec![-128; channels], shown: vec![-128; channels], reports: 0, every: every.max(1) }
    }

    /// `peaks`: each channel's linear peak since the last report. Returns the presence.
    pub fn report(&mut self, monitor: &Monitor, peaks: &[f32], now: std::time::Instant) -> Vec<bool> {
        let channels = peaks.len();
        if self.presence.channels() != channels {
            *self = ChannelReporter::new(channels, self.every);
        }
        let (floor, hold) = monitor.presence_settings();
        self.presence.set(floor, hold);
        self.presence.feed_peaks(peaks);
        let (present, db) = self.presence.report(now);
        for (a, p) in self.acc.iter_mut().zip(&db) {
            *a = (*a).max(*p);
        }
        self.reports += 1;
        if self.reports >= self.every {
            self.shown = std::mem::replace(&mut self.acc, vec![-128; channels]);
            self.reports = 0;
        }
        monitor.set_channels(&present, &self.shown);
        present
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{DeviceInfo, ROOT_OID};

    fn device() -> Ncp {
        Ncp::new(DeviceInfo {
            manufacturer: "GBA".into(),
            product: "test".into(),
            product_key: "test".into(),
            revision: "0".into(),
            serial: "1".into(),
            device_name: "dev".into(),
        })
    }

    #[test]
    fn a_plain_sender_monitor_is_the_standard_class_without_audio() {
        // a video sender (intercom-27's JPEG XS): NcSenderMonitor 1.2.2.2, no level 5
        let d = device();
        let m = d.add_plain_monitor(Kind::Sender, "v01-out", "5b2f0c7e-1a3d-5e4f-9a8b-7c6d5e4f3a2b");
        let found = d.invoke(ROOT_OID, (2, 4), &json!({ "classId": [1, 2, 2, 2], "includeDerived": false, "recurse": true }));
        let list = found.value.unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["classId"], json!([1, 2, 2, 2]));
        let get = |l, i| d.invoke(m.oid, (1, 1), &json!({ "id": { "level": l, "index": i } })).to_json();
        assert_eq!(get(3, 1)["value"], json!(0)); // overallStatus Inactive
        assert!(get(5, 1)["status"].as_u64().unwrap() >= 400, "no audio presence on a plain monitor");
        // the audio setters do nothing
        m.set_channels(&[true], &[-6]);
        m.set_clock_detail(Some(&json!({ "portState": "SLAVE" })));
        assert!(get(5, 1)["status"].as_u64().unwrap() >= 400);
        assert!(get(5, 6)["status"].as_u64().unwrap() >= 400);
        // BCP-008 status still works, and MaDeviceHealth counts it
        m.set_status(Domain::Connection, Status::Healthy, None);
        assert_eq!(get(3, 1)["value"], json!(1));
    }

    #[test]
    fn the_application_sets_a_monitors_user_label_and_a_controller_reads_it() {
        let d = device();
        let m = d.add_plain_monitor(Kind::Receiver, "slot-3", "36e0bc11-0d67-58e1-8d7e-41f1a7b4f8ae");
        let label = || d.invoke(m.oid, (1, 1), &json!({ "id": { "level": 1, "index": 6 } })).value.unwrap();
        assert_eq!(label(), Value::Null);
        m.set_user_label(Some("Slot 3: R440 -> caspar"));
        assert_eq!(label(), json!("Slot 3: R440 -> caspar"));
        assert!(!d.set_user_label_internal(m.oid, Some("Slot 3: R440 -> caspar")), "the same label is no change");
        m.set_user_label(None);
        assert_eq!(label(), Value::Null);
        m.remove();
        assert!(!d.set_user_label_internal(m.oid, Some("gone")), "no object, no change");
    }

    #[test]
    fn a_monitor_is_found_by_class_and_linked_by_touchpoint() {
        let d = device();
        let m = d.add_monitor(Kind::Receiver, "s03-in", "36e0bc11-0d67-58e1-8d7e-41f1a7b4f8ae", 8);
        let found = d.invoke(ROOT_OID, (2, 4), &json!({ "classId": [1, 2, 2, 1], "includeDerived": true, "recurse": true }));
        let list = found.value.unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["oid"], m.oid);
        let tp = d.invoke(m.oid, (1, 1), &json!({ "id": { "level": 1, "index": 7 } })).value.unwrap();
        assert_eq!(tp[0]["contextNamespace"], "x-nmos");
        assert_eq!(tp[0]["resource"]["resourceType"], "receiver");
        assert_eq!(tp[0]["resource"]["id"], "36e0bc11-0d67-58e1-8d7e-41f1a7b4f8ae");
    }

    #[test]
    fn statuses_counters_and_overall_follow_bcp_008() {
        let d = device();
        let m = d.add_monitor(Kind::Receiver, "rx", "id", 2);
        let get = |p: (i64, i64)| d.invoke(m.oid, (1, 1), &json!({ "id": { "level": p.0, "index": p.1 } })).value.unwrap();
        assert_eq!(get((3, 1)), json!(0)); // not connected: Inactive
        m.set_status(Domain::Connection, Status::Healthy, None);
        m.set_status(Domain::Stream, Status::Healthy, None);
        assert_eq!(get((3, 1)), json!(1));
        m.set_status(Domain::Stream, Status::PartiallyHealthy, Some("channel 3 silent"));
        assert_eq!((get((3, 1)), get((4, 12)), get((4, 13))), (json!(2), json!("channel 3 silent"), json!(1)));
        m.set_status(Domain::Stream, Status::Unhealthy, None);
        assert_eq!(get((4, 13)), json!(1)); // worse again, but not from Healthy: no new transition
        m.set_status(Domain::Link, Status::PartiallyHealthy, Some("eth1 down"));
        assert_eq!(get((4, 1)), json!(2)); // SomeDown
        m.set_channels(&[true, false], &[-12, -128]);
        assert_eq!(get((5, 1)), json!([true, false]));
        m.set_counters(1, &[Counter { name: "lost".into(), value: 7, description: "sequence gaps".into() }]);
        assert_eq!(d.invoke(m.oid, (4, 1), &json!({})).value.unwrap()[0]["value"], 7);
        assert_eq!(d.invoke(m.oid, (4, 3), &json!({})).status, 200); // ResetCountersAndMessages
        assert_eq!(d.invoke(m.oid, (4, 1), &json!({})).value.unwrap(), json!([]));
        // the application keeps passing its running total: after the reset it counts from there
        m.set_counters(1, &[Counter { name: "lost".into(), value: 7, description: "sequence gaps".into() }]);
        assert_eq!(d.invoke(m.oid, (4, 1), &json!({})).value.unwrap()[0]["value"], 0);
        m.set_counters(1, &[Counter { name: "lost".into(), value: 10, description: "sequence gaps".into() }]);
        assert_eq!(d.invoke(m.oid, (4, 1), &json!({})).value.unwrap()[0]["value"], 3);
        // a controller sets the presence floor
        assert_eq!(d.invoke(m.oid, (1, 2), &json!({ "id": { "level": 5, "index": 3 }, "value": -50.0 })).status, 200);
        assert_eq!(m.presence_settings(), (-50.0, 2000));
    }

    #[test]
    fn a_monitor_can_point_outside_nmos() {
        let d = device();
        let m = d.add_monitor(Kind::Receiver, "sip-call-17", "placeholder", 1);
        m.set_touchpoints(json!([touchpoint("x-intercom-session", "sip-call", "17")]));
        let tp = d.invoke(m.oid, (1, 1), &json!({ "id": { "level": 1, "index": 7 } })).value.unwrap();
        assert_eq!(tp, json!([{ "contextNamespace": "x-intercom-session", "resource": { "resourceType": "sip-call", "id": "17" } }]));
    }

    #[test]
    fn a_monitor_names_both_legs_of_a_stream() {
        let d = device();
        let m = d.add_monitor(Kind::Receiver, "s00-in", "rx-2110", 2);
        m.add_touchpoint("sender", "tx-mxl");
        m.add_touchpoint("sender", "tx-mxl"); // once
        let tp = d.invoke(m.oid, (1, 1), &json!({ "id": { "level": 1, "index": 7 } })).value.unwrap();
        let ids: Vec<_> = tp.as_array().unwrap().iter().map(|t| (t["resource"]["resourceType"].as_str().unwrap(), t["resource"]["id"].as_str().unwrap())).collect();
        assert_eq!(ids, [("receiver", "rx-2110"), ("sender", "tx-mxl")]);
    }

    #[test]
    fn the_clock_sets_source_status_message_and_counts_a_grandmaster_change() {
        let d = device();
        let m = d.add_monitor(Kind::Sender, "tx", "id", 2);
        let get = |p: (i64, i64)| d.invoke(m.oid, (1, 1), &json!({ "id": { "level": p.0, "index": p.1 } })).value.unwrap();
        m.set_clock(Status::Healthy, Some("locked to d0-a4-b1-ff-fe-00-20-db, offset 12 ns"), Some("d0-a4-b1-ff-fe-00-20-db"));
        assert_eq!((get((4, 7)), get((4, 9)), get((4, 10))), (json!(1), json!(0), json!("d0-a4-b1-ff-fe-00-20-db")));
        m.set_clock(Status::PartiallyHealthy, Some("grandmaster changed"), Some("64-9d-99-ff-fe-35-84-68"));
        assert_eq!((get((4, 7)), get((4, 8)), get((4, 9)), get((4, 10))), (json!(2), json!("grandmaster changed"), json!(1), json!("64-9d-99-ff-fe-35-84-68")));
        m.set_clock(Status::PartiallyHealthy, Some("clock in holdover"), None);
        assert_eq!((get((4, 9)), get((4, 10))), (json!(1), Value::Null));
    }

    #[test]
    fn the_class_manager_describes_foreign_clock_on_every_ma_monitor() {
        use crate::device::CLASS_MANAGER_OID;
        let d = device();
        for id in [json!([1, 2, 2, 1, 0, 1]), json!([1, 2, 2, 2, 0, 1]), json!([1, 2, 2, 1, 0, 2]), json!([1, 2, 2, 2, 0, 2])] {
            let c = d.invoke(CLASS_MANAGER_OID, (3, 1), &json!({ "classId": id, "includeInherited": true })).value.unwrap();
            let p = c["properties"].as_array().unwrap().iter().find(|p| p["name"] == "foreignClock").unwrap_or_else(|| panic!("{id}: no foreignClock"));
            assert_eq!((&p["id"], &p["typeName"], &p["isNullable"], &p["isReadOnly"]), (&json!({ "level": 5, "index": 7 }), &json!("MaForeignClock"), &json!(true), &json!(true)), "{id}");
            // the BCP-008 base is there too
            assert!(c["properties"].as_array().unwrap().iter().any(|p| p["name"] == "overallStatus"), "{id}");
        }
        let names = |c: &Value| c["name"].clone();
        assert_eq!(names(&d.invoke(CLASS_MANAGER_OID, (3, 1), &json!({ "classId": [1, 2, 2, 1, 0, 2] })).value.unwrap()), "MaStreamReceiverMonitor");
        assert_eq!(names(&d.invoke(CLASS_MANAGER_OID, (3, 1), &json!({ "classId": [1, 2, 2, 2, 0, 2] })).value.unwrap()), "MaStreamSenderMonitor");
        let t = d.invoke(CLASS_MANAGER_OID, (3, 2), &json!({ "name": "MaForeignClock" })).value.unwrap();
        let fields: Vec<_> = t["fields"].as_array().unwrap().iter().map(|f| (f["name"].as_str().unwrap(), f["typeName"].as_str().unwrap(), f["isNullable"].as_bool().unwrap())).collect();
        assert_eq!(fields, [("state", "MaForeignClockState", false), ("ppm", "NcFloat64", true), ("drops", "NcUint64", false), ("repeats", "NcUint64", false)]);
        let e = d.invoke(CLASS_MANAGER_OID, (3, 2), &json!({ "name": "MaForeignClockState" })).value.unwrap();
        let items: Vec<_> = e["items"].as_array().unwrap().iter().map(|i| (i["name"].as_str().unwrap(), i["value"].as_u64().unwrap())).collect();
        assert_eq!(items, [("Following", FollowState::Following as u64), ("Holding", FollowState::Holding as u64), ("Slipping", FollowState::Slipping as u64)]);
    }

    #[test]
    fn foreign_clock_reads_null_then_the_value_and_notifies_only_a_change() {
        let d = device();
        for m in [d.add_monitor(Kind::Receiver, "srt-in", "id-a", 2), d.add_stream_monitor(Kind::Sender, "rx.video", "id-b")] {
            let get = || d.invoke(m.oid, (1, 1), &json!({ "id": { "level": 5, "index": 7 } })).value.unwrap();
            assert_eq!(get(), Value::Null);
            let mut changes = d.subscribe_changes();
            let mut notified = || {
                let mut n = vec![];
                while let Ok(c) = changes.try_recv() {
                    if c.oid == m.oid && c.property == FOREIGN_CLOCK_PROPERTY {
                        n.push(c.value);
                    }
                }
                n
            };
            let f = ForeignClock { state: FollowState::Following, ppm: Some(-12.5), drops: 0, repeats: 0 };
            m.set_foreign_clock(Some(f));
            let want = json!({ "state": 0, "ppm": -12.5, "drops": 0, "repeats": 0 });
            assert_eq!(get(), want);
            assert_eq!(notified(), [want]);
            m.set_foreign_clock(Some(f));
            m.set_foreign_clock(Some(f));
            assert!(notified().is_empty(), "unchanged: nothing sent");
            let g = ForeignClock { state: FollowState::Slipping, drops: 1, ..f };
            m.set_foreign_clock(Some(g));
            assert_eq!(notified(), [json!({ "state": 2, "ppm": -12.5, "drops": 1, "repeats": 0 })]);
            // ppm not known yet, or not finite: null
            let h = ForeignClock { state: FollowState::Holding, ppm: None, ..g };
            m.set_foreign_clock(Some(h));
            m.set_foreign_clock(Some(ForeignClock { ppm: Some(f64::NAN), ..h }));
            assert_eq!(notified(), [json!({ "state": 1, "ppm": null, "drops": 1, "repeats": 0 })]);
            m.set_foreign_clock(None);
            m.set_foreign_clock(None);
            assert_eq!(get(), Value::Null);
            assert_eq!(notified(), [Value::Null]);
            // read only for a controller
            assert!(d.invoke(m.oid, (1, 2), &json!({ "id": { "level": 5, "index": 7 }, "value": null })).status >= 400);
        }
    }

    /// The foreignClock notifications of `m` since the last call.
    fn foreign_changes(rx: &mut tokio::sync::broadcast::Receiver<crate::device::Change>, m: &Monitor) -> Vec<Value> {
        let mut n = vec![];
        while let Ok(c) = rx.try_recv() {
            if c.oid == m.oid && c.property == FOREIGN_CLOCK_PROPERTY {
                n.push(c.value);
            }
        }
        n
    }

    #[test]
    fn foreign_clock_ppm_jitter_sends_nothing_and_a_ppm_move_is_throttled_a_state_change_is_not() {
        let d = device();
        let m = d.add_stream_monitor(Kind::Receiver, "in", "id");
        let mut rx = d.subscribe_changes();
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let f = |ppm: f64| ForeignClock { state: FollowState::Following, ppm: Some(ppm), drops: 0, repeats: 0 };
        m.set_foreign_clock_at(Some(f(12.34)), at(0));
        assert_eq!(foreign_changes(&mut rx, &m), [json!({ "state": 0, "ppm": 12.3, "drops": 0, "repeats": 0 })], "quantized to 0.1 ppm");
        // a servo's jitter below 0.05 ppm around the value, also across a step's edge, reports after reports: nothing
        for (i, p) in [12.33, 12.36, 12.31, 12.38, 12.349, 12.351, 12.34].iter().enumerate() {
            m.set_foreign_clock_at(Some(f(*p)), at(2000 + 250 * i as u64));
        }
        assert!(foreign_changes(&mut rx, &m).is_empty());
        // a real ppm move: once now, then at most once per second (the latest value)
        m.set_foreign_clock_at(Some(f(13.0)), at(5000));
        assert_eq!(foreign_changes(&mut rx, &m)[0]["ppm"], json!(13.0));
        m.set_foreign_clock_at(Some(f(13.5)), at(5250));
        m.set_foreign_clock_at(Some(f(14.0)), at(5500));
        assert!(foreign_changes(&mut rx, &m).is_empty(), "ppm only, within the second: held");
        // a state change is sent at once, with the current ppm
        m.set_foreign_clock_at(Some(ForeignClock { state: FollowState::Slipping, drops: 1, ..f(14.0) }), at(5600));
        assert_eq!(foreign_changes(&mut rx, &m), [json!({ "state": 2, "ppm": 14.0, "drops": 1, "repeats": 0 })]);
        m.set_foreign_clock_at(Some(ForeignClock { state: FollowState::Slipping, drops: 1, ..f(14.6) }), at(6000));
        assert!(foreign_changes(&mut rx, &m).is_empty(), "the second counts from the last notification");
        m.set_foreign_clock_at(Some(ForeignClock { state: FollowState::Slipping, drops: 1, ..f(14.6) }), at(6600));
        assert_eq!(foreign_changes(&mut rx, &m)[0]["ppm"], json!(14.6));
        // drops and null are immediate too
        m.set_foreign_clock_at(Some(ForeignClock { state: FollowState::Slipping, drops: 2, ..f(14.6) }), at(6700));
        m.set_foreign_clock_at(None, at(6800));
        assert_eq!(foreign_changes(&mut rx, &m).len(), 2);
    }

    #[test]
    fn report_foreign_clock_merges_the_slip_reason_and_clears_it_after_the_window() {
        let d = device();
        let m = d.add_monitor(Kind::Sender, "srt-in", "id", 2);
        m.set_status(Domain::Connection, Status::Healthy, None);
        let get = |i| d.invoke(m.oid, (1, 1), &json!({ "id": { "level": 4, "index": i } })).value.unwrap();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let f = |state, drops| Some(ForeignClock { state, ppm: Some(5.0), drops, repeats: 0 });
        // the first report's counts are the baseline
        assert!(!m.report_foreign_clock(f(FollowState::Following, 4), at(0), Status::Healthy, &[]));
        assert_eq!((get(11), get(12)), (json!(1), Value::Null));
        assert!(!m.report_foreign_clock(f(FollowState::Following, 4), at(1), Status::Healthy, &["source loss"]));
        assert_eq!((get(11), get(12)), (json!(1), json!("source loss")));
        // a drop: degraded, the slip reason first, merged with the others
        assert!(m.report_foreign_clock(f(FollowState::Following, 5), at(2), Status::Healthy, &["source loss"]));
        assert_eq!((get(11), get(12)), (json!(2), json!("foreign clock slip; source loss")));
        assert!(m.report_foreign_clock(f(FollowState::Following, 5), at(11), Status::Healthy, &[]));
        assert_eq!(get(12), json!("foreign clock slip"));
        // 10 s after the last slip: cleared
        assert!(!m.report_foreign_clock(f(FollowState::Following, 5), at(12), Status::Healthy, &[]));
        assert_eq!((get(11), get(12)), (json!(1), Value::Null));
        // the state Slipping degrades while it lasts; a worse status of the application's own stays
        assert!(m.report_foreign_clock(f(FollowState::Slipping, 5), at(13), Status::Unhealthy, &["decoder failed"]));
        assert_eq!((get(11), get(12)), (json!(3), json!("foreign clock slip; decoder failed")));
        assert!(!m.report_foreign_clock(None, at(14), Status::Healthy, &[]));
        assert_eq!(get(11), json!(1));
        assert_eq!(d.invoke(m.oid, (1, 1), &json!({ "id": { "level": 5, "index": 7 } })).value.unwrap(), Value::Null);
    }

    #[test]
    fn a_stream_monitor_has_foreign_clock_and_no_audio_a_plain_one_neither() {
        let d = device();
        let s = d.add_stream_monitor(Kind::Receiver, "v-in", "id-v");
        let p = d.add_plain_monitor(Kind::Receiver, "p-in", "id-p");
        let get = |oid, l, i| d.invoke(oid, (1, 1), &json!({ "id": { "level": l, "index": i } }));
        assert_eq!(get(s.oid, 1, 1).value, Some(json!([1, 2, 2, 1, 0, 2])));
        s.set_channels(&[true], &[-6]);
        assert!(get(s.oid, 5, 1).status >= 400, "no presence on a stream monitor");
        let f = ForeignClock { state: FollowState::Following, ppm: Some(3.0), drops: 0, repeats: 0 };
        p.set_foreign_clock(Some(f));
        assert!(get(p.oid, 5, 7).status >= 400, "no foreignClock on a plain monitor");
        // a stream monitor is found as a BCP-008 receiver monitor
        let found = d.invoke(crate::device::ROOT_OID, (2, 4), &json!({ "classId": [1, 2, 2, 1], "includeDerived": true, "recurse": true })).value.unwrap();
        assert_eq!(found.as_array().unwrap().len(), 2);
    }

    #[test]
    fn the_channel_reporter_publishes_presence_each_time_and_peaks_every_nth() {
        let d = device();
        let m = d.add_monitor(Kind::Sender, "tx", "id", 2);
        let get = |p: (i64, i64)| d.invoke(m.oid, (1, 1), &json!({ "id": { "level": p.0, "index": p.1 } })).value.unwrap();
        let mut r = ChannelReporter::new(2, 2);
        let t = std::time::Instant::now();
        r.report(&m, &[0.5, 0.0], t);
        assert_eq!(get((5, 1)), json!([true, false]));
        assert_eq!(get((5, 2)), json!([-128, -128])); // not yet
        r.report(&m, &[0.1, 0.0], t);
        assert_eq!(get((5, 2)), json!([-7, -128])); // the max of the two
        // a third channel appears
        r.report(&m, &[0.5, 0.5, 0.5], t);
        assert_eq!(get((5, 5)), json!(3));
    }
}
