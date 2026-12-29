//! Pure decision logic: when to act on a window.

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Decision {
    /// You're actively playing: Roblox's idle timer is reset.
    Playing,
    /// Not due yet.
    Wait,
    /// Due, but you're using the PC: don't steal the focus yet.
    Postpone,
    Nudge,
    /// Postponed too long: act before Roblox kicks.
    Force,
}

/// Below this many seconds of idle, input on a focused Roblox window is "playing".
const PLAYING_IDLE_SECONDS: f64 = 5.0;

pub struct Situation {
    pub elapsed: f64,
    pub interval: f64,
    pub user_idle: f64,
    pub roblox_foreground: bool,
    pub required_idle: f64,
    pub force_after: f64,
}

pub fn decide(s: Situation) -> Decision {
    if s.roblox_foreground && s.user_idle < PLAYING_IDLE_SECONDS {
        Decision::Playing
    } else if s.elapsed < s.interval {
        Decision::Wait
    } else if s.user_idle >= s.required_idle {
        Decision::Nudge
    } else if s.elapsed >= s.force_after {
        Decision::Force
    } else {
        Decision::Postpone
    }
}

/// Seconds before relaunch attempt `attempt` (from 0): 60, 120, 240… 600 at most.
pub fn backoff(attempt: u32) -> f64 {
    (60.0 * 2f64.powi(attempt.min(10) as i32)).min(600.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(elapsed: f64, user_idle: f64, roblox_foreground: bool) -> Decision {
        decide(Situation { elapsed, user_idle, roblox_foreground, interval: 600.0, required_idle: 30.0, force_after: 1080.0 })
    }

    #[test]
    fn decisions() {
        assert_eq!(at(900.0, 1.0, true), Decision::Playing);
        assert_eq!(at(100.0, 999.0, false), Decision::Wait);
        assert_eq!(at(600.0, 60.0, false), Decision::Nudge);
        assert_eq!(at(700.0, 2.0, false), Decision::Postpone);
        assert_eq!(at(1080.0, 2.0, false), Decision::Force);
        assert_eq!(at(650.0, 120.0, true), Decision::Nudge, "idle user on a focused Roblox");
        assert_eq!(at(650.0, f64::INFINITY, false), Decision::Nudge, "unknown idle counts as away");
    }

    #[test]
    fn backoff_doubles_then_caps() {
        assert_eq!([0, 1, 2, 3, 4, 500].map(backoff), [60.0, 120.0, 240.0, 480.0, 600.0, 600.0]);
    }
}
