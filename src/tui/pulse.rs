//! Shared timing and compositing for link landing pulses.

use super::canvas::{Canvas, PulseCanvas};
use crate::glyph_width::visible_width;

use crate::faces;
use std::time::{Duration, Instant};

pub(super) const LINK_PULSE_DURATION: Duration = Duration::from_millis(800);
pub(super) const LINK_PULSE_FRAME: Duration = Duration::from_millis(16);

#[derive(Clone)]
pub(super) struct LinkPulse {
    pub(super) line: usize,
    pub(super) needle: String,
    /// Caps the pulse at this many columns from where it starts; `None`
    /// pulses the whole needle, or the whole trimmed row for an empty one.
    pub(super) max_columns: Option<usize>,
    /// The character offset in the line where the needle to pulse starts,
    /// when known; otherwise its first occurrence.
    pub(super) at: Option<usize>,
    pub(super) started: Instant,
    frame: u8,
}

impl LinkPulse {
    pub(super) fn new(line: usize, needle: String) -> Self {
        Self {
            line,
            needle,
            max_columns: None,
            at: None,
            started: Instant::now(),
            frame: 0,
        }
    }

    /// The pulse with its needle at character offset `at` of the line.
    pub(super) fn at(mut self, at: Option<usize>) -> Self {
        self.at = at;
        self
    }

    /// The pulse of an echo-area `message`: it covers the message only, not
    /// the file time the row may also show at the right.
    pub(super) fn echo(message: &str) -> Self {
        Self {
            max_columns: Some(visible_width(message)),
            ..Self::new(0, String::new())
        }
    }

    pub(super) fn active(&self, now: Instant) -> bool {
        now >= self.started && !self.finished(now)
    }

    pub(super) fn finished(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= LINK_PULSE_DURATION
    }

    pub(super) fn next_deadline(&self) -> Instant {
        (self.started + LINK_PULSE_FRAME * (u32::from(self.frame) + 1))
            .min(self.started + LINK_PULSE_DURATION)
    }

    fn advance(&mut self, now: Instant) -> bool {
        let frame = (now.saturating_duration_since(self.started).as_millis() / 16)
            .min(u128::from(u8::MAX)) as u8;
        if frame > self.frame {
            self.frame = frame;
            true
        } else {
            false
        }
    }

    pub(super) fn strength(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.started).as_secs_f32();
        let phase = if elapsed < 0.3 {
            elapsed / 0.3
        } else {
            (0.8 - elapsed).max(0.0) / 0.5
        }
        .clamp(0.0, 1.0);
        // Reuse the same finite ramp for background and foreground colours,
        // so a warmed palette does not grow with clock-dependent samples.
        const STEPS: f32 = 32.0;
        (phase * phase * (3.0 - 2.0 * phase) * STEPS).round() / STEPS
    }

    /// The pulse's background at `now`, fading into `under`, the row's own
    /// background (the current line's), or the pulse's resting colour.
    pub(super) fn background_rgb(&self, now: Instant, under: Option<[u8; 3]>) -> [u8; 3] {
        let strength = self.strength(now);
        let base = under
            .or(faces::PULSE_REST.bg)
            .unwrap_or_default()
            .map(f32::from);
        let peak = faces::PULSE_START.bg.unwrap_or_default().map(f32::from);
        let channel =
            |index: usize| (base[index] + (peak[index] - base[index]) * strength).round() as u8;
        [channel(0), channel(1), channel(2)]
    }
}

/// Advance one pulse slot, returning whether its owner should repaint.
pub(super) fn tick(slot: &mut Option<LinkPulse>, now: Instant) -> bool {
    let Some(pulse) = slot.as_mut() else {
        return false;
    };
    if pulse.finished(now) {
        *slot = None;
        return true;
    }
    pulse.advance(now)
}

/// The extent of a row's current-line background beneath a landing pulse.
#[derive(Clone, Copy)]
pub(super) enum PulseUnderlay {
    Row([u8; 3]),
    FirstCell([u8; 3]),
}

/// Composite a pulse over a caller-proved cell span. Callers retain the
/// geometry policy for their own rendered text.
pub(super) fn paint(
    canvas: &mut impl PulseCanvas,
    row: usize,
    pulse: &LinkPulse,
    now: Instant,
    under: Option<PulseUnderlay>,
    span: Option<(usize, usize)>,
) {
    if let Some((from, to)) = span {
        let to = pulse
            .max_columns
            .map_or(to, |limit| to.min(from.saturating_add(limit)));
        let mut paint_span = |from, to, background| {
            if from < to {
                canvas.pulse(
                    row,
                    from,
                    to,
                    pulse.background_rgb(now, background),
                    pulse.strength(now),
                );
            }
        };
        match under {
            Some(PulseUnderlay::FirstCell(background)) => {
                paint_span(from, to.min(1), Some(background));
                paint_span(from.max(1), to, None);
            }
            Some(PulseUnderlay::Row(background)) => paint_span(from, to, Some(background)),
            None => paint_span(from, to, None),
        }
    }
}

/// The echo-row adapter resolves its own text geometry before delegating to
/// the shared compositor.
pub(super) fn draw_link_pulse(
    canvas: &mut Canvas,
    row: usize,
    pulse: &LinkPulse,
    now: Instant,
    under: Option<[u8; 3]>,
) {
    let span = canvas.pulse_columns(&pulse.needle);
    paint(canvas, row, pulse, now, under.map(PulseUnderlay::Row), span);
}
