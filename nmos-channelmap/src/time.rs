// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! NMOS times: TAI as `"<seconds>:<nanoseconds>"`.

use std::time::Duration;

/// Now in TAI (`CLOCK_TAI` where the platform has it; elsewhere UTC plus the current 37 s).
pub fn tai_now() -> Duration {
    #[cfg(target_os = "linux")]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: ts is a valid timespec for clock_gettime to fill
        if unsafe { libc::clock_gettime(libc::CLOCK_TAI, &mut ts) } == 0 && ts.tv_sec > 0 {
            return Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32);
        }
    }
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default() + Duration::from_secs(37)
}

pub fn format(t: Duration) -> String {
    format!("{}:{}", t.as_secs(), t.subsec_nanos())
}

/// `"<seconds>:<nanoseconds>"`.
pub fn parse(s: &str) -> Option<Duration> {
    let (sec, nsec) = s.split_once(':')?;
    let nsec: u32 = nsec.parse().ok()?;
    (nsec < 1_000_000_000).then_some(Duration::new(sec.parse().ok()?, nsec))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_round_trip_and_bad_ones_are_refused() {
        let t = Duration::new(1_791_891_078, 988_465_956);
        assert_eq!(parse(&format(t)), Some(t));
        assert_eq!(parse("5:0"), Some(Duration::from_secs(5)));
        assert_eq!(parse("5"), None);
        assert_eq!(parse("5:1000000000"), None);
        assert!(tai_now() > Duration::from_secs(1_700_000_000));
    }
}
