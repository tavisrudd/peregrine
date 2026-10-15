//! Frame-owned publication timing. Previews borrow resolved intervals.
use std::{fmt, time::Duration};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FrameRate {
    Fps30,
    #[default]
    Fps60,
    Fps120,
    /// Explicit CLI diagnostic override; configuration never produces this.
    Unpaced,
}

impl FrameRate {
    pub(super) fn from_fps(rate: i64) -> Option<Self> {
        match rate {
            30 => Some(Self::Fps30),
            60 => Some(Self::Fps60),
            120 => Some(Self::Fps120),
            _ => None,
        }
    }

    /// Resolve the startup default once from the whole terminal, never a pane.
    /// Explicit configuration and later interactive choices retain precedence.
    pub(super) fn startup(configured: Option<Self>, columns: usize, no_fps_wait: bool) -> Self {
        if no_fps_wait {
            return Self::Unpaced;
        }
        configured.unwrap_or(if columns <= 60 {
            Self::Fps30
        } else {
            Self::Fps60
        })
    }

    pub(super) fn cycle(self) -> Self {
        match self {
            Self::Fps30 => Self::Fps60,
            Self::Fps60 => Self::Fps120,
            Self::Fps120 => Self::Fps30,
            Self::Unpaced => Self::Fps30,
        }
    }

    fn fps(self) -> u64 {
        match self {
            Self::Fps30 => 30,
            Self::Fps60 => 60,
            Self::Fps120 => 120,
            Self::Unpaced => 0,
        }
    }

    pub(super) fn interval(self) -> Duration {
        if self == Self::Unpaced {
            return Duration::ZERO;
        }
        Duration::from_nanos(1_000_000_000u64.div_ceil(self.fps()))
    }
}

impl fmt::Display for FrameRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unpaced => f.write_str("unlimited (no FPS wait)"),
            _ => write!(f, "{} fps", self.fps()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cycle_and_validation() {
        assert_eq!(FrameRate::default(), FrameRate::Fps60);
        let mut rate = FrameRate::Fps30;
        for expected in [60, 120, 30] {
            rate = rate.cycle();
            assert_eq!(rate, FrameRate::from_fps(expected).unwrap());
        }
        for invalid in [-1, 0, 1, 5, 10, 15, 59, 61, 240, 241, i64::MAX] {
            assert!(FrameRate::from_fps(invalid).is_none());
        }
    }
    #[test]
    fn startup_uses_phone_default_unless_configured() {
        for width in [0, 1, 54, 60] {
            assert_eq!(FrameRate::startup(None, width, false), FrameRate::Fps30);
        }
        for width in [61, 100, 157] {
            assert_eq!(FrameRate::startup(None, width, false), FrameRate::Fps60);
        }
        for width in [54, 100] {
            for rate in [FrameRate::Fps30, FrameRate::Fps60, FrameRate::Fps120] {
                assert_eq!(FrameRate::startup(Some(rate), width, false), rate);
            }
        }
    }

    #[test]
    fn explicit_no_wait_overrides_startup_defaults_and_cycle_restores_pacing() {
        for width in [54, 100] {
            for configured in [None, Some(FrameRate::Fps30), Some(FrameRate::Fps120)] {
                let rate = FrameRate::startup(configured, width, true);
                assert_eq!(rate, FrameRate::Unpaced);
                assert_eq!(rate.interval(), Duration::ZERO);
                assert_eq!(rate.to_string(), "unlimited (no FPS wait)");
                assert_eq!(rate.cycle(), FrameRate::Fps30);
            }
        }
        assert!(FrameRate::from_fps(0).is_none());
    }

    #[test]
    fn exact_intervals() {
        for (rate, nanos) in [
            (FrameRate::Fps30, 33_333_334),
            (FrameRate::Fps60, 16_666_667),
            (FrameRate::Fps120, 8_333_334),
        ] {
            assert_eq!(rate.interval(), Duration::from_nanos(nanos));
        }
    }
}
