//! Position and modification-time notices painted by the event loop.

use crate::faces;
use std::path::Path;
use std::time::{Duration, Instant};

pub(super) trait PositionData {
    /// Whether this view permits a position notice outside search.
    fn position_notice_allowed(&self) -> bool {
        true
    }
    fn position_path(&self) -> &Path;
    fn position_key(&self) -> (bool, usize);
    /// Write the position label (such as `12/340`) into `label`, which
    /// the caller has cleared, so a moving point reuses one buffer.
    fn position_label_into(&self, label: &mut String);
    fn modified_label(&self) -> Option<&str>;
    fn link_pulse_line(&self) -> Option<usize>;
}

pub(super) fn should_show_position_notice(
    previous_path: Option<&Path>,
    position: &dyn PositionData,
    line: usize,
    panel_active: bool,
) -> bool {
    !panel_active
        && previous_path == Some(position.position_path())
        && position.link_pulse_line() != Some(line)
}

pub(super) struct PositionNotice {
    pub(super) label: String,
    pub(super) since: Instant,
    pub(super) fade: NoticeFade,
}

/// How a transient notice at the right of the echo row fades.
///
/// Layout rule: the echo row shows the message at the left and a notice at
/// the right only while the notice is visible and both fit
/// (`echo_with_right_into`). The file time (`Mtime`) is a notice of its own
/// clock, not of the message: it starts when the file is shown, and fades
/// over about 1.8 s. A message that outlives that, such as a 2 s
/// "No outline for this file", then shows alone. That is intended, so the
/// file time never stays beside a message.
#[derive(Clone, Copy)]
pub(super) enum NoticeFade {
    Position,
    Mtime,
}

impl PositionNotice {
    pub(super) fn render_into(&self, now: Instant, output: &mut String) -> bool {
        output.clear();
        let phase = self.phase(now);
        let shade = match self.fade {
            NoticeFade::Position if phase < 13 => 128 - 8 * phase,
            NoticeFade::Mtime => match phase {
                0 => 125,
                1 => 94,
                2 => 65,
                _ => return false,
            },
            NoticeFade::Position => return false,
        };
        // The notice's face at `shade` of 128, its full strength.
        let [r, g, b] = faces::POSITION_NOTICE
            .fg
            .unwrap_or([128; 3])
            .map(|channel| (u32::from(channel) * shade as u32 / 128).min(255) as u8);
        let _ = std::fmt::Write::write_fmt(
            output,
            format_args!("\x1b[38;2;{r};{g};{b}m{}\x1b[0m", self.label),
        );
        true
    }

    pub(super) fn phase(&self, now: Instant) -> usize {
        let elapsed = now.saturating_duration_since(self.since).as_millis();
        match self.fade {
            NoticeFade::Position if elapsed < 1000 => 0,
            NoticeFade::Position => (1 + (elapsed - 1000) / 40).min(13) as usize,
            NoticeFade::Mtime => (elapsed / 600).min(3) as usize,
        }
    }

    pub(super) fn expired(&self, now: Instant) -> bool {
        self.phase(now)
            == match self.fade {
                NoticeFade::Position => 13,
                NoticeFade::Mtime => 3,
            }
    }

    pub(super) fn until_next_phase(&self, now: Instant) -> Duration {
        let elapsed = now.saturating_duration_since(self.since).as_millis();
        let remaining = match self.fade {
            NoticeFade::Position if elapsed < 1000 => 1000 - elapsed,
            NoticeFade::Position => 40 - (elapsed - 1000) % 40,
            NoticeFade::Mtime => 600 - elapsed % 600,
        };
        Duration::from_millis(remaining as u64)
    }
}
