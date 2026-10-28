//! Frame-owned publication timing. Previews borrow resolved intervals.
//! `core/set-frame-rate` chooses the frame's policy from a choice list.
use super::choice_list::{Choice, ChoiceClient, ChoiceEffects, ChoiceList};
use super::ViewCommand;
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
    /// Every policy, in the order the frame-rate menu lists them.
    const ALL: [Self; 5] = [
        Self::Unrestricted,
        Self::Auto,
        Self::Fps30,
        Self::Fps60,
        Self::Fps120,
    ];

    /// The policy's spelling, as `--fps` and `[display] frame-rate` take it.
    fn label(self) -> &'static str {
        match self {
            Self::Unrestricted => "none",
            Self::Auto => "auto",
            Self::Fps30 => "30",
            Self::Fps60 => "60",
            Self::Fps120 => "120",
        }
    }

    /// What the policy does, as the frame-rate menu notes it.
    fn note(self) -> &'static str {
        match self {
            Self::Unrestricted => "unrestricted at every width",
            Self::Auto => "60 FPS at phone width, else unrestricted",
            Self::Fps30 => "30 FPS at every width",
            Self::Fps60 => "60 FPS at every width",
            Self::Fps120 => "120 FPS at every width",
        }
    }

    pub(super) fn from_fps(value: i64) -> Option<Self> {
        match value {
            30 => Some(Self::Fps30),
            60 => Some(Self::Fps60),
            120 => Some(Self::Fps120),
            _ => None,
        }
    }
    pub(super) fn resolve(self, columns: usize) -> FrameRate {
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

    /// The policy this rate was resolved from.
    fn policy(self) -> FpsPolicy {
        match self {
            Self::Unrestricted => FpsPolicy::Unrestricted,
            Self::AutoDesktop | Self::AutoPhone => FpsPolicy::Auto,
            Self::Fps30 => FpsPolicy::Fps30,
            Self::Fps60 => FpsPolicy::Fps60,
            Self::Fps120 => FpsPolicy::Fps120,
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

/// The frame-rate menu's side of the choice list: entry `i` is
/// `FpsPolicy::ALL[i]`.
struct FrameRateChoices;

impl ChoiceClient for FrameRateChoices {
    fn command(&self) -> ViewCommand {
        ViewCommand::SetFrameRate
    }

    /// Makes the chosen policy the frame's, resolving `auto` against the
    /// terminal's width, and echoes the rate. Configuration is unchanged.
    fn accept(&mut self, entry: usize, effects: &mut ChoiceEffects<'_>) {
        *effects.frame_rate = FpsPolicy::ALL[entry].resolve(effects.columns);
        effects
            .navigation
            .echo(format!("Frame rate: {}", effects.frame_rate));
    }
}

/// The menu of `core/set-frame-rate` for a frame publishing at `current`:
/// every policy, with `current`'s selected and noted.
pub(super) fn menu(current: FrameRate) -> ChoiceList {
    let current = current.policy();
    let entries = FpsPolicy::ALL
        .iter()
        .map(|&policy| Choice {
            label: policy.label().to_owned(),
            note: if policy == current {
                format!("{}, current", policy.note())
            } else {
                policy.note().to_owned()
            },
        })
        .collect();
    let selected = FpsPolicy::ALL
        .iter()
        .position(|&policy| policy == current)
        .unwrap_or(0);
    ChoiceList::open(Box::new(FrameRateChoices), entries, selected)
}

#[cfg(test)]
mod tests;
