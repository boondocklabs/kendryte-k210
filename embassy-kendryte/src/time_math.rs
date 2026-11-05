//! Conversion between the native CPU/50 counter and Embassy microseconds.
pub(crate) const TICK_HZ: u64 = 1_000_000;

pub(crate) fn ticks_from_raw(elapsed: u64, hz: u32) -> u64 {
    // Saturation only matters for frequencies below the supported K210 clocks.
    (u128::from(elapsed) * u128::from(TICK_HZ) / u128::from(hz)).min(u128::from(u64::MAX)) as u64
}

pub(crate) fn raw_deadline(origin: u64, at: u64, hz: u32) -> u64 {
    // Round up so a timer cannot fire early because of integer conversion.
    let delta = (u128::from(at) * u128::from(hz)).div_ceil(u128::from(TICK_HZ));
    (u128::from(origin) + delta).min(u128::from(u64::MAX)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fractional_native_ticks_never_wake_early() {
        for hz in [520_000, 7_800_000, 8_000_000] {
            for at in [0, 1, 2, 37, 999, 1_000_001, 123_456_789] {
                let raw = raw_deadline(100, at, hz);
                assert!(ticks_from_raw(raw - 100, hz) >= at);
                if at > 0 {
                    assert!(ticks_from_raw(raw - 101, hz) < at);
                }
            }
        }
    }
    #[test]
    fn long_uptimes_do_not_overflow_intermediate_multiplication() {
        let seconds = 10_000u64 * 365 * 24 * 3600;
        let raw = seconds * 7_800_000;
        assert_eq!(ticks_from_raw(raw, 7_800_000), seconds * TICK_HZ);
        assert_eq!(raw_deadline(0, seconds * TICK_HZ, 7_800_000), raw);
        assert_eq!(raw_deadline(1, u64::MAX, 7_800_000), u64::MAX);
        assert_eq!(raw_deadline(u64::MAX - 1, 1, 7_800_000), u64::MAX);
    }
    #[test]
    fn origin_and_submicrosecond_counter_progress() {
        assert_eq!(raw_deadline(1234, 250_000, 7_800_000), 1_951_234);
        assert_eq!(ticks_from_raw(7, 7_800_000), 0);
        assert_eq!(ticks_from_raw(8, 7_800_000), 1);
    }
}
