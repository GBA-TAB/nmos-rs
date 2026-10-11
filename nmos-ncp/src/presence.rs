//! Per-channel signal presence, cheap enough for the sample loops that already touch every
//! sample (a bridge's send / receive path, a mixer, a gateway): one `abs` + `max` per sample, no
//! copy, no allocation. A channel is present while its peak passed the floor within the hold
//! time; a reporting tick turns the peaks since the last tick into the presence flags and the
//! dBFS peak values a monitor publishes.
use std::time::{Duration, Instant};

pub struct Presence {
    floor: f32,
    hold: Duration,
    /// Peak since the last report, per channel (linear).
    window: Vec<f32>,
    /// When each channel last passed the floor.
    last_above: Vec<Option<Instant>>,
}

impl Presence {
    pub fn new(channels: usize) -> Self {
        Presence { floor: db_to_lin(-60.0), hold: Duration::from_millis(2000), window: vec![0.0; channels], last_above: vec![None; channels] }
    }

    pub fn channels(&self) -> usize {
        self.window.len()
    }

    /// The floor (dBFS) and hold (ms): a monitor's `presenceFloorDb` / `presenceHoldMs`.
    pub fn set(&mut self, floor_db: f32, hold_ms: u32) {
        self.floor = db_to_lin(floor_db);
        self.hold = Duration::from_millis(hold_ms as u64);
    }

    /// Interleaved samples (`channels` per frame).
    #[inline]
    pub fn feed_interleaved(&mut self, samples: &[f32]) {
        let n = self.window.len();
        if n == 0 {
            return;
        }
        for frame in samples.chunks_exact(n) {
            for (w, s) in self.window.iter_mut().zip(frame) {
                *w = w.max(s.abs());
            }
        }
    }

    /// One channel's samples.
    #[inline]
    pub fn feed_channel(&mut self, channel: usize, samples: &[f32]) {
        if let Some(w) = self.window.get_mut(channel) {
            *w = samples.iter().fold(*w, |m, s| m.max(s.abs()));
        }
    }

    /// Peaks the caller already collected (linear, per channel): a sample loop that keeps its own
    /// lock-free peaks hands them over here at report time.
    pub fn feed_peaks(&mut self, peaks: &[f32]) {
        for (w, p) in self.window.iter_mut().zip(peaks) {
            *w = w.max(*p);
        }
    }

    /// The report: each channel's presence and its peak since the last report (dBFS rounded down,
    /// -128 = silence); the window starts again.
    pub fn report(&mut self, now: Instant) -> (Vec<bool>, Vec<i16>) {
        let mut present = Vec::with_capacity(self.window.len());
        let mut peaks = Vec::with_capacity(self.window.len());
        for (w, last) in self.window.iter_mut().zip(self.last_above.iter_mut()) {
            if *w >= self.floor {
                *last = Some(now);
            }
            present.push(last.is_some_and(|t| now.duration_since(t) <= self.hold));
            peaks.push(lin_to_db_i16(*w));
            *w = 0.0;
        }
        (present, peaks)
    }
}

fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

fn lin_to_db_i16(lin: f32) -> i16 {
    if lin <= 1e-7 {
        return -128;
    }
    (20.0 * lin.log10()).floor().clamp(-128.0, 24.0) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_holds_and_drops() {
        let mut p = Presence::new(2);
        let t0 = Instant::now();
        p.feed_interleaved(&[0.5, 0.0, -0.25, 0.0001]); // ch0 -6 dBFS, ch1 -80 dBFS
        let (on, peaks) = p.report(t0);
        assert_eq!(on, [true, false]);
        assert_eq!(peaks, [-7, -80]);
        // silence after: still present within the hold, absent after
        assert_eq!(p.report(t0 + Duration::from_millis(1500)).0, [true, false]);
        assert_eq!(p.report(t0 + Duration::from_millis(2500)).0, [false, false]);
        assert_eq!(p.report(t0 + Duration::from_millis(2600)).1, [-128, -128]);
    }

    #[test]
    fn the_floor_is_a_setting() {
        let mut p = Presence::new(1);
        p.set(-90.0, 500);
        p.feed_channel(0, &[0.0001]);
        assert_eq!(p.report(Instant::now()).0, [true]);
    }
}
