//! Frame-owned publication timing. Previews borrow resolved intervals.
use std::{fmt, time::Duration};

/// Startup policy shared by configuration and every interactive CLI route.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FpsPolicy {
    #[default]
    Unrestricted,
    Auto,
    Fps30,
    Fps60,
    Fps120,
}

impl std::str::FromStr for FpsPolicy {
    type Err = &'static str;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "none" | "no" => Ok(Self::Unrestricted),
            "auto" => Ok(Self::Auto),
            "30" => Ok(Self::Fps30),
            "60" => Ok(Self::Fps60),
            "120" => Ok(Self::Fps120),
            _ => Err("expected none, auto, 30, 60 or 120"),
        }
    }
}

impl FpsPolicy {
    pub(super) fn from_fps(value: i64) -> Option<Self> {
        match value {
            30 => Some(Self::Fps30),
            60 => Some(Self::Fps60),
            120 => Some(Self::Fps120),
            _ => None,
        }
    }
    fn resolve(self, columns: usize) -> FrameRate {
        match self {
            Self::Unrestricted => FrameRate::Unrestricted,
            Self::Auto if super::window::ResponsivePolicy::phone_width(columns) => {
                FrameRate::AutoPhone
            }
            Self::Auto => FrameRate::AutoDesktop,
            Self::Fps30 => FrameRate::Fps30,
            Self::Fps60 => FrameRate::Fps60,
            Self::Fps120 => FrameRate::Fps120,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FrameRate {
    #[default]
    Unrestricted,
    Fps30,
    Fps60,
    Fps120,
    AutoDesktop,
    AutoPhone,
}

impl FrameRate {
    #[cfg(test)]
    pub(super) fn from_fps(rate: i64) -> Option<Self> {
        match rate {
            30 => Some(Self::Fps30),
            60 => Some(Self::Fps60),
            120 => Some(Self::Fps120),
            _ => None,
        }
    }

    /// An explicit CLI policy, including auto, overrides configuration.
    pub(super) fn startup(
        configured: Option<FpsPolicy>,
        columns: usize,
        cli: Option<FpsPolicy>,
    ) -> Self {
        cli.or(configured).unwrap_or_default().resolve(columns)
    }

    /// Automatic policy follows the whole terminal; explicit selections persist.
    pub(super) fn resized(self, columns: usize) -> Self {
        match self {
            Self::AutoDesktop | Self::AutoPhone => FpsPolicy::Auto.resolve(columns),
            _ => self,
        }
    }

    pub(super) fn cycle(self) -> Self {
        match self {
            Self::Fps30 => Self::Fps60,
            Self::Fps60 => Self::Fps120,
            Self::Fps120 => Self::Unrestricted,
            Self::Unrestricted | Self::AutoDesktop | Self::AutoPhone => Self::Fps30,
        }
    }

    fn fps(self) -> u64 {
        match self {
            Self::Fps30 => 30,
            Self::Fps60 | Self::AutoPhone => 60,
            Self::Fps120 => 120,
            Self::Unrestricted | Self::AutoDesktop => 0,
        }
    }

    pub(super) fn interval(self) -> Duration {
        if self.fps() == 0 {
            return Duration::ZERO;
        }
        Duration::from_nanos(1_000_000_000u64.div_ceil(self.fps()))
    }
}

impl fmt::Display for FrameRate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unrestricted => f.write_str("unrestricted"),
            Self::AutoDesktop => f.write_str("auto (unrestricted)"),
            Self::AutoPhone => f.write_str("auto (60 fps)"),
            _ => write!(f, "{} fps", self.fps()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cycle_and_validation() {
        assert_eq!(FrameRate::default(), FrameRate::Unrestricted);
        let mut rate = FrameRate::Fps30;
        for expected in [60, 120] {
            rate = rate.cycle();
            assert_eq!(rate, FrameRate::from_fps(expected).unwrap());
        }
        assert_eq!(rate.cycle(), FrameRate::Unrestricted);
        assert_eq!(FrameRate::Unrestricted.cycle(), FrameRate::Fps30);
        for invalid in [-1, 0, 1, 5, 10, 15, 59, 61, 240, 241, i64::MAX] {
            assert!(FrameRate::from_fps(invalid).is_none());
        }
    }
    #[test]
    fn default_is_unrestricted_at_every_width() {
        for width in [0, 1, 54, 60, 61, 100, 157] {
            let rate = FrameRate::startup(None, width, None);
            assert_eq!(rate, FrameRate::Unrestricted);
            assert_eq!(rate.interval(), Duration::ZERO);
            assert_eq!(rate.resized(54), FrameRate::Unrestricted);
        }
        for spelling in ["none", "no"] {
            assert_eq!(spelling.parse::<FpsPolicy>(), Ok(FpsPolicy::Unrestricted));
        }
    }

    #[test]
    fn auto_resolves_desktop_and_phone_and_tracks_terminal_resize() {
        for width in [0, 1, 54, 60] {
            let rate = FrameRate::startup(Some(FpsPolicy::Auto), width, None);
            assert_eq!(rate, FrameRate::AutoPhone);
            assert_eq!(rate.interval(), FrameRate::Fps60.interval());
            assert_eq!(rate.resized(100), FrameRate::AutoDesktop);
        }
        for width in [61, 100, 157] {
            let rate = FrameRate::startup(Some(FpsPolicy::Auto), width, None);
            assert_eq!(rate, FrameRate::AutoDesktop);
            assert_eq!(rate.interval(), Duration::ZERO);
            assert_eq!(rate.resized(54), FrameRate::AutoPhone);
        }
    }

    #[test]
    fn cli_overrides_configuration_and_explicit_rates_survive_resize() {
        for width in [54, 100] {
            for policy in [
                FpsPolicy::Unrestricted,
                FpsPolicy::Auto,
                FpsPolicy::Fps30,
                FpsPolicy::Fps60,
                FpsPolicy::Fps120,
            ] {
                assert_eq!(
                    FrameRate::startup(Some(FpsPolicy::Fps120), width, Some(policy)),
                    policy.resolve(width)
                );
                assert_eq!(
                    FrameRate::startup(Some(policy), width, None),
                    policy.resolve(width)
                );
            }
        }
        for policy in [FpsPolicy::Fps30, FpsPolicy::Fps60, FpsPolicy::Fps120] {
            let rate = policy.resolve(100);
            assert_eq!(rate.resized(54), rate);
        }
        assert_eq!(FrameRate::AutoDesktop.cycle(), FrameRate::Fps30);
        assert_eq!(FrameRate::AutoPhone.cycle(), FrameRate::Fps30);
        assert_eq!(FrameRate::AutoDesktop.cycle().resized(54), FrameRate::Fps30);
        for invalid in ["0", "unrestricted", "fast", "240", "AUTO", "NONE"] {
            assert!(invalid.parse::<FpsPolicy>().is_err());
        }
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
