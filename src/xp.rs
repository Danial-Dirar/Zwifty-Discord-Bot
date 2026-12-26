//! Level maths. Pure functions, so they are easy to test and to tune.

use std::ops::RangeInclusive;

/// XP given for one counted message.
pub const XP_PER_MESSAGE: RangeInclusive<u64> = 15..=25;
/// A member earns XP at most once in this many seconds, so spam does not pay.
pub const COOLDOWN_SECONDS: i64 = 60;

/// XP needed to go from `level` to `level + 1`.
pub fn xp_to_next(level: u64) -> u64 {
    5 * level * level + 50 * level + 100
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub level: u64,
    /// XP earned inside the current level.
    pub into_level: u64,
    /// XP the current level takes in full.
    pub level_size: u64,
}

pub fn progress(total_xp: u64) -> Progress {
    let mut level = 0;
    let mut rest = total_xp;
    loop {
        let need = xp_to_next(level);
        if rest < need {
            return Progress { level, into_level: rest, level_size: need };
        }
        rest -= need;
        level += 1;
    }
}

pub fn level(total_xp: u64) -> u64 {
    progress(total_xp).level
}

/// A ten-step text bar, for example `▰▰▰▱▱▱▱▱▱▱`.
pub fn bar(p: Progress) -> String {
    let filled = (p.into_level * 10 / p.level_size.max(1)).min(10) as usize;
    format!("{}{}", "▰".repeat(filled), "▱".repeat(10 - filled))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_levels_cost_what_the_formula_says() {
        assert_eq!(xp_to_next(0), 100);
        assert_eq!(xp_to_next(1), 155);
        assert_eq!(xp_to_next(2), 220);
    }

    #[test]
    fn progress_sits_on_the_level_edges() {
        assert_eq!(progress(0), Progress { level: 0, into_level: 0, level_size: 100 });
        assert_eq!(progress(99), Progress { level: 0, into_level: 99, level_size: 100 });
        assert_eq!(progress(100), Progress { level: 1, into_level: 0, level_size: 155 });
        assert_eq!(progress(254), Progress { level: 1, into_level: 154, level_size: 155 });
        assert_eq!(progress(255), Progress { level: 2, into_level: 0, level_size: 220 });
    }

    #[test]
    fn level_never_goes_down_as_xp_grows() {
        let mut last = 0;
        for xp in (0..200_000).step_by(37) {
            let now = level(xp);
            assert!(now >= last);
            last = now;
        }
    }

    #[test]
    fn bar_is_always_ten_steps() {
        for xp in [0, 50, 99, 100, 5_000] {
            assert_eq!(bar(progress(xp)).chars().count(), 10);
        }
        assert_eq!(bar(progress(50)), "▰▰▰▰▰▱▱▱▱▱");
    }
}
