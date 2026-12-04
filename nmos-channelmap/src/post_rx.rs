// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! IS-08 post-RX for a function with audio input slots (C-AUD-2), ready made: every audio
//! receiver is an input (its capacity as the channel count), every slot an output with no
//! source, any input routable to any slot. [`PostRx`] is the [`Device`]; give it to
//! [`crate::ChannelMap::new`] (W-911, the meter pilot, and mxlfn's C functions; be, 2026-12-04).
//!
//! The RT side reads the live map with [`PostRx::read`]: one pick per slot channel (an input
//! index from [`PostRx::add_input`] and its channel, or unmapped), the whole map at once. A map is
//! written under a seqlock and the reader never blocks: a read that meets a write retries a few
//! times (a write is a few hundred ns), else says [`Read::Busy`] and the period goes on with the
//! picks it has, so a new map takes effect at a period boundary, never in the middle of one
//! (C-AUD-4). [`PostRx::read_with`] reads into the caller's own layout, from any number of threads.

use std::sync::atomic::{AtomicU64, Ordering, fence};
use std::sync::{Arc, Mutex};

use crate::model::{Device, Input, Map, Output, Parent};

/// One of the function's slots: an IS-08 output.
#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    pub id: String,
    pub name: String,
    pub channels: usize,
}

/// A slot channel's source: the input's index ([`PostRx::add_input`]) and its channel.
pub type Pick = Option<(u32, u32)>;

/// What [`PostRx::read`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
    /// The map is the one the caller has (its generation): nothing copied.
    Unchanged,
    /// A new map was copied and the caller's generation moved.
    Updated,
    /// A map was being written: nothing copied, keep the picks you have and read next period.
    Busy,
}

#[derive(Debug, Clone)]
struct In {
    id: String,
    name: String,
    receiver: String,
    channels: usize,
}

/// The post-RX device: fixed slots, receivers that come and go.
pub struct PostRx {
    slots: Vec<Slot>,
    offsets: Vec<usize>,
    inputs: Mutex<Vec<Option<In>>>,
    /// Even = stable (2 × generation), odd while a map is written.
    seq: AtomicU64,
    /// One per slot channel: 0 unmapped, else (input index + 1) << 32 | channel.
    table: Box<[AtomicU64]>,
    write: Mutex<()>,
}

fn pack(p: Pick) -> u64 {
    p.map_or(0, |(i, c)| ((i as u64 + 1) << 32) | c as u64)
}

fn unpack(v: u64) -> Pick {
    (v != 0).then(|| ((v >> 32) as u32 - 1, v as u32))
}

impl PostRx {
    /// The function's slots, fixed for its life.
    pub fn new(slots: Vec<Slot>) -> Arc<PostRx> {
        let mut offsets = Vec::with_capacity(slots.len());
        let mut n = 0;
        for s in &slots {
            offsets.push(n);
            n += s.channels;
        }
        Arc::new(PostRx { slots, offsets, inputs: Mutex::new(Vec::new()), seq: AtomicU64::new(0), table: (0..n).map(|_| AtomicU64::new(0)).collect(), write: Mutex::new(()) })
    }

    /// The slot channels in all, the length [`PostRx::read`] fills.
    pub fn channels(&self) -> usize {
        self.table.len()
    }

    /// Where slot `i`'s channels start in what [`PostRx::read`] fills.
    pub fn offset(&self, slot: usize) -> Option<usize> {
        self.offsets.get(slot).copied()
    }

    /// A receiver as an input (IS-08 id `id`, e.g. the leg's role): its index for the picks. The
    /// same id keeps its index; a removed one's index is taken again by the next new input.
    pub fn add_input(&self, id: &str, name: &str, receiver_id: &str, channels: usize) -> u32 {
        let mut v = self.inputs.lock().unwrap();
        let x = In { id: id.into(), name: name.into(), receiver: receiver_id.into(), channels };
        if let Some(i) = v.iter().position(|s| s.as_ref().is_some_and(|s| s.id == id)) {
            v[i] = Some(x);
            return i as u32;
        }
        match v.iter().position(Option::is_none) {
            Some(i) => {
                v[i] = Some(x);
                i as u32
            }
            None => {
                v.push(Some(x));
                (v.len() - 1) as u32
            }
        }
    }

    /// The receiver is gone: its input leaves, and the slot channels it fed are unmapped in the
    /// live picks at once (the kept IS-08 map shows them until the next activation).
    pub fn remove_input(&self, id: &str) {
        let gone = {
            let mut v = self.inputs.lock().unwrap();
            let Some(i) = v.iter().position(|s| s.as_ref().is_some_and(|s| s.id == id)) else { return };
            v[i] = None;
            i as u32
        };
        let picks: Vec<Pick> = self.table.iter().map(|w| unpack(w.load(Ordering::Relaxed)).filter(|(i, _)| *i != gone)).collect();
        self.write(&picks);
    }

    /// [RT] The live picks into `out` ([`PostRx::channels`] long) when they changed since
    /// `generation` (start with 0, an unmapped table). No lock, no allocation, no wait.
    pub fn read(&self, generation: &mut u64, out: &mut [Pick]) -> Read {
        self.read_with(generation, out, |p| p)
    }

    /// [RT] As [`PostRx::read`], each pick converted by `conv` into the caller's own layout (a C
    /// struct): no scratch copy, so any number of threads may read, each into its own buffer.
    /// `out` is written only when the map changed: `Unchanged` and a `Busy` found before the copy
    /// leave it as it was. A write that lands during the copy is retried at once (a map write is a
    /// few hundred ns); only if writes keep landing for every retry is the result `Busy` with
    /// `out` partly written and `generation` unchanged, so the next read copies the whole map.
    pub fn read_with<T>(&self, generation: &mut u64, out: &mut [T], conv: impl Fn(Pick) -> T) -> Read {
        for _ in 0..16 {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 & 1 == 1 {
                std::hint::spin_loop();
                continue;
            }
            if s1 / 2 == *generation {
                return Read::Unchanged;
            }
            for (o, w) in out.iter_mut().zip(self.table.iter()) {
                *o = conv(unpack(w.load(Ordering::Relaxed)));
            }
            // the table is read before the seq is checked again
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) == s1 {
                *generation = s1 / 2;
                return Read::Updated;
            }
        }
        Read::Busy
    }

    fn write(&self, picks: &[Pick]) {
        let _w = self.write.lock().unwrap();
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s + 1, Ordering::Relaxed);
        // the odd seq is visible before any entry of the new map
        fence(Ordering::Release);
        for (w, p) in self.table.iter().zip(picks) {
            w.store(pack(*p), Ordering::Relaxed);
        }
        self.seq.store(s + 2, Ordering::Release);
    }
}

impl Device for PostRx {
    fn inputs(&self) -> Vec<Input> {
        self.inputs
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .map(|i| Input {
                id: i.id.clone(),
                name: i.name.clone(),
                description: String::new(),
                parent: Parent::Receiver(i.receiver.clone()),
                channels: vec![String::new(); i.channels],
                reordering: true,
                block_size: 1,
            })
            .collect()
    }

    fn outputs(&self) -> Vec<Output> {
        self.slots
            .iter()
            .map(|s| Output { id: s.id.clone(), name: s.name.clone(), description: String::new(), source_id: None, channels: vec![String::new(); s.channels], routable: None })
            .collect()
    }

    fn apply(&self, map: &Map) -> Result<(), String> {
        let index: Vec<Option<String>> = self.inputs.lock().unwrap().iter().map(|i| i.as_ref().map(|i| i.id.clone())).collect();
        let mut picks = vec![None; self.table.len()];
        for (slot, off) in self.slots.iter().zip(&self.offsets) {
            let Some(entries) = map.get(&slot.id) else { continue };
            for (ch, e) in entries.iter().enumerate().take(slot.channels) {
                if let Some((input, c)) = e {
                    let i = index.iter().position(|x| x.as_deref() == Some(input.as_str())).ok_or_else(|| format!("input {input} is gone"))?;
                    picks[off + ch] = Some((i as u32, *c as u32));
                }
            }
        }
        self.write(&picks);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> Arc<PostRx> {
        let d = PostRx::new(vec![Slot { id: "slot-1".into(), name: "Slot 1".into(), channels: 2 }, Slot { id: "slot-2".into(), name: "Slot 2".into(), channels: 2 }]);
        assert_eq!(d.add_input("in-1", "In 1", "rx-1", 8), 0);
        assert_eq!(d.add_input("in-2", "In 2", "rx-2", 2), 1);
        d
    }

    #[tokio::test]
    async fn an_is08_activation_reaches_the_rt_picks_whole() {
        let d = device();
        let map = crate::ChannelMap::new(d.clone(), None);
        assert_eq!(map.descriptor()["side"], "post-rx");
        assert_eq!((map.descriptor()["inputs"].as_u64(), map.descriptor()["slots"].as_u64()), (Some(2), Some(4)));
        let (mut generation, mut picks) = (0u64, vec![None; d.channels()]);
        assert_eq!(d.read(&mut generation, &mut picks), Read::Unchanged, "nothing mapped yet");
        map.set("slot-2", 1, Some(("in-1".into(), 7))).unwrap();
        assert_eq!(d.read(&mut generation, &mut picks), Read::Updated);
        assert_eq!(picks, vec![None, None, None, Some((0, 7))]);
        assert_eq!(d.offset(1), Some(2));
        assert_eq!(d.read(&mut generation, &mut picks), Read::Unchanged);
        // the receiver goes: its picks go with it
        d.remove_input("in-1");
        assert_eq!(d.read(&mut generation, &mut picks), Read::Updated);
        assert_eq!(picks, vec![None; 4]);
        assert!(d.inputs().iter().all(|i| i.id != "in-1"));
        // its index is taken by the next new input
        assert_eq!(d.add_input("in-3", "In 3", "rx-3", 2), 0);
    }

    #[test]
    fn read_with_fills_a_c_layout_from_several_threads() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        #[repr(C)]
        struct CPick {
            input: i32,
            channel: i32,
        }
        let d = device();
        let mut m = Map::new();
        m.insert("slot-1".into(), vec![Some(("in-2".into(), 1)), None]);
        d.apply(&m).unwrap();
        let conv = |p: Pick| p.map_or(CPick { input: -1, channel: -1 }, |(i, c)| CPick { input: i as i32, channel: c as i32 });
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let d = d.clone();
                std::thread::spawn(move || {
                    let (mut g, mut out) = (0u64, vec![CPick { input: 9, channel: 9 }; 4]);
                    assert_eq!(d.read_with(&mut g, &mut out, conv), Read::Updated);
                    assert_eq!(d.read_with(&mut g, &mut out, conv), Read::Unchanged);
                    out
                })
            })
            .collect();
        for r in readers {
            assert_eq!(r.join().unwrap(), vec![CPick { input: 1, channel: 1 }, CPick { input: -1, channel: -1 }, CPick { input: -1, channel: -1 }, CPick { input: -1, channel: -1 }]);
        }
    }

    #[test]
    fn a_reader_racing_maps_never_sees_half_of_one() {
        let d = PostRx::new(vec![Slot { id: "s".into(), name: "S".into(), channels: 64 }]);
        d.add_input("a", "A", "rx-a", 64);
        let w = {
            let d = d.clone();
            std::thread::spawn(move || {
                for g in 0..5_000u32 {
                    let mut m = Map::new();
                    m.insert("s".into(), (0..64).map(|_| Some(("a".to_string(), (g % 64) as usize))).collect());
                    d.apply(&m).unwrap();
                }
            })
        };
        let (mut generation, mut picks) = (0u64, vec![None; 64]);
        let mut updated = 0;
        while !w.is_finished() {
            if d.read(&mut generation, &mut picks) == Read::Updated {
                updated += 1;
                assert!(picks.iter().all(|p| *p == picks[0]), "half a map: {picks:?}");
            }
        }
        w.join().unwrap();
        assert!(updated > 0);
    }
}
