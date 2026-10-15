// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! The read side of a post-RX map (feature `reader`): chosen channels of several MXL audio flows,
//! read as one block (C-AUD-3..5).
//!
//! A function's map gives, per channel it processes, a `(flow, channel)` pick or none.
//! [`MappedReader`] holds one reader per distinct flow, however many channels come from it, and
//! reads every flow once per block at the same index. One MXL clock per domain keeps the channels
//! aligned. What it cannot read is silence, never an error:
//! - an unmapped channel;
//! - a channel its flow does not have (a narrower sender routed in, C-AUD-5);
//! - a flow that is absent. It is opened again at most once a second.
//!
//! A flow whose writer restarted is opened again. The writer re-creates the flow under the same id,
//! and a reader of the old one stays open but silent: it reads `FlowInvalid`, or a head that does
//! not move. A head still for [`STALE`] is taken as that.
//!
//! The timing stays the function's: [`MappedReader::poll`] gives the slowest open flow's head, and
//! the function picks the index it reads (behind the head, or on its own clock).
//!
//! ```ignore
//! let mut r = MappedReader::new(&[Some(("<flow a>".into(), 2)), None, Some(("<flow b>".into(), 0))]);
//! let mut planes = vec![Vec::new(); r.channels()];
//! loop {
//!     let p = r.poll(&inst);
//!     let Some(head) = p.head else { continue };
//!     r.read(head, 480, &mut planes);   // the 480 samples up to and including `head`
//! }
//! ```

use std::time::{Duration, Instant};

/// A head still for this long: its writer stopped or re-created the flow.
pub const STALE: Duration = Duration::from_secs(2);

/// How often an absent flow is opened again.
pub const RETRY: Duration = Duration::from_secs(1);

/// A processed channel's pick: a flow id and a channel of it (0-based), or none (silence).
pub type Pick = Option<(String, usize)>;

struct Flow {
    id: String,
    reader: Option<mxl::SamplesReader>,
    tried: Option<Instant>,
    head: u64,
    moved: Instant,
}

/// What [`MappedReader::poll`] found.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Poll {
    /// The slowest open flow's head: every open flow has samples up to it. None: no flow is open.
    pub head: Option<u64>,
    /// The flows not open now (their channels are silent).
    pub missing: Vec<String>,
}

/// What one [`MappedReader::read`] did, per distinct flow.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Read {
    pub flows_read: usize,
    /// Not written yet at that index: silent in this block.
    pub too_early: usize,
    /// Already overwritten at that index (the function fell behind): silent in this block.
    pub too_late: usize,
}

/// Chosen channels of several MXL audio flows (32-bit float, as MXL writes audio), read as one
/// block. See the module.
pub struct MappedReader {
    /// Per processed channel: the flow (into `flows`) and its channel.
    picks: Vec<Option<(usize, usize)>>,
    flows: Vec<Flow>,
}

impl MappedReader {
    pub fn new(picks: &[Pick]) -> Self {
        let mut flows: Vec<Flow> = Vec::new();
        let picks = picks
            .iter()
            .map(|p| {
                let (id, ch) = p.as_ref()?;
                let i = match flows.iter().position(|f| &f.id == id) {
                    Some(i) => i,
                    None => {
                        flows.push(Flow { id: id.clone(), reader: None, tried: None, head: 0, moved: Instant::now() });
                        flows.len() - 1
                    }
                };
                Some((i, *ch))
            })
            .collect();
        Self { picks, flows }
    }

    /// The processed channels: one plane each in [`read`](Self::read).
    pub fn channels(&self) -> usize {
        self.picks.len()
    }

    /// The distinct flows read.
    pub fn flows(&self) -> impl Iterator<Item = &str> {
        self.flows.iter().map(|f| f.id.as_str())
    }

    /// Opens what is not open (at most once per [`RETRY`] per flow), closes a flow whose writer is
    /// gone or stalled, and gives the slowest open head. Called before every block.
    pub fn poll(&mut self, inst: &mxl::MxlInstance) -> Poll {
        let now = Instant::now();
        for f in self.flows.iter_mut() {
            if let Some(r) = &f.reader {
                match r.get_runtime_info() {
                    Ok(i) if i.headIndex != f.head => {
                        f.head = i.headIndex;
                        f.moved = now;
                    }
                    Ok(_) if now.duration_since(f.moved) > STALE => {
                        tracing::info!(flow = %f.id, "flow head still: opening it again");
                        f.reader = None;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::info!(flow = %f.id, error = ?e, "flow gone: opening it again");
                        f.reader = None;
                    }
                }
            }
            if f.reader.is_none() && f.tried.is_none_or(|t| now.duration_since(t) >= RETRY) {
                f.tried = Some(now);
                f.reader = inst.create_flow_reader(&f.id).and_then(|r| r.to_samples_reader()).ok();
                if let Some(r) = &f.reader {
                    f.head = r.get_runtime_info().map(|i| i.headIndex).unwrap_or(0);
                    f.moved = now;
                    tracing::info!(flow = %f.id, "flow open");
                }
            }
        }
        Poll {
            head: self.flows.iter().filter(|f| f.reader.is_some()).map(|f| f.head).min(),
            missing: self.flows.iter().filter(|f| f.reader.is_none()).map(|f| f.id.clone()).collect(),
        }
    }

    /// Reads the `count` samples up to and including `index` into `planes`, one per processed
    /// channel (resized to `count`). Every flow is read once, without waiting; what is not readable
    /// is silence.
    pub fn read(&mut self, index: u64, count: usize, planes: &mut [Vec<f32>]) -> Read {
        self.read_with(planes, count, |r| r.get_samples_non_blocking(index, count))
    }

    /// [`read`](Self::read), waiting up to `timeout` per flow for a writer that has not committed
    /// `index` yet (a function on its own clock, reading just behind it).
    pub fn read_blocking(&mut self, index: u64, count: usize, timeout: Duration, planes: &mut [Vec<f32>]) -> Read {
        self.read_with(planes, count, |r| r.get_samples(index, count, timeout))
    }

    fn read_with(
        &mut self,
        planes: &mut [Vec<f32>],
        count: usize,
        get: impl Fn(&mxl::SamplesReader) -> mxl::Result<mxl::SamplesData<'_>>,
    ) -> Read {
        for p in planes.iter_mut() {
            p.clear();
            p.resize(count, 0.0);
        }
        let mut out = Read::default();
        for (i, f) in self.flows.iter_mut().enumerate() {
            let Some(r) = &f.reader else { continue };
            match get(r) {
                Ok(data) => {
                    out.flows_read += 1;
                    for (plane, pick) in planes.iter_mut().zip(&self.picks) {
                        let Some((fi, ch)) = pick else { continue };
                        if *fi != i {
                            continue;
                        }
                        // a channel the flow does not have: silence
                        let Ok((a, b)) = data.channel_data(*ch) else { continue };
                        for (x, v) in plane.iter_mut().zip(a.chunks_exact(4).chain(b.chunks_exact(4))) {
                            *x = f32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                        }
                    }
                }
                Err(mxl::Error::OutOfRangeTooEarly) | Err(mxl::Error::Timeout) => out.too_early += 1,
                Err(mxl::Error::OutOfRangeTooLate) => out.too_late += 1,
                Err(e) => {
                    tracing::info!(flow = %f.id, error = ?e, "flow unreadable: opening it again");
                    f.reader = None;
                }
            }
        }
        out
    }
}
