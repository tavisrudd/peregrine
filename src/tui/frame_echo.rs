//! Frame-owned notices and echo composition over borrowed window intents.
//! Painting borrows text and prompt descriptors; it never mutates a view or
//! becomes another message owner.
#[cfg(test)]
use super::ScreenSize;
use super::canvas::{self, Canvas};
use super::label::{LabelFit, push_elided};
use super::position_notice::{
    NoticeFade, PositionData, PositionNotice, should_show_position_notice,
};
use super::pulse::{LinkPulse, draw_link_pulse};
use super::{search_ui, window};
use crate::glyph_width::visible_width;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EchoPhase {
    Pulse,
    Mtime,
    Position,
    Notice,
}

pub(super) struct FrameEcho {
    #[cfg(test)]
    pub(super) test_clock: std::rc::Rc<std::cell::Cell<Option<Instant>>>,
    pub last_path: Option<PathBuf>,
    pub notice: Option<(String, Option<Instant>)>,
    pub pulse: Option<LinkPulse>,
    pub last_position_key: Option<(PathBuf, bool, usize)>,
    pub position_notice: Option<PositionNotice>,
    pub last_position_phase: usize,
    pub mtime_notice: Option<PositionNotice>,
    pub last_mtime_phase: usize,
    pub position: String,
    /// The last position notice's label storage while no notice shows, so
    /// the next notice reuses it rather than allocating.
    pub position_label: String,
    pub mtime: String,
    pub line: String,
}

/// An overlay either selects its own echo or permits the ordinary priority.
#[derive(Clone, Copy)]
pub(super) enum OverlayEcho<'a> {
    Ordinary,
    Exclusive(Option<&'a str>),
    /// A picker-owned message takes priority, then the ordinary buffer echo
    /// remains available on the shared frame echo row.
    Picker(Option<&'a str>),
}

/// Prepared color is optional; plain text remains the priority and pulse identity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Text<'a> {
    pub plain: &'a str,
    pub styled: Option<&'a str>,
}

impl<'a> Text<'a> {
    pub(super) fn plain(plain: &'a str) -> Self {
        Self {
            plain,
            styled: None,
        }
    }
}

/// Borrowed message intents; their owners retain logging and lifetime policy.
#[derive(Clone, Copy)]
pub(super) struct EchoSources<'a> {
    pub overlay: OverlayEcho<'a>,
    pub other_hover: Option<&'a str>,
    pub source: Option<&'a str>,
    pub document: Option<&'a str>,
    pub point_information: Option<Text<'a>>,
    pub overlay_menu_active: bool,
}

/// Optional hover metadata uses the same compositor and priority as its target.
pub(super) struct AnnotatedEcho<'a> {
    sources: EchoSources<'a>,
    hover: Option<Text<'a>>,
}
impl<'a> From<EchoSources<'a>> for AnnotatedEcho<'a> {
    fn from(sources: EchoSources<'a>) -> Self {
        Self {
            sources,
            hover: None,
        }
    }
}
impl<'a> EchoSources<'a> {
    pub(super) fn with_hover(self, hover: Option<Text<'a>>) -> AnnotatedEcho<'a> {
        AnnotatedEcho {
            sources: self,
            hover,
        }
    }
}

/// Borrowed frame footer and window query; the window retains its cursor.
#[derive(Clone, Copy)]
pub(super) struct PromptDisplay<'a> {
    pub prompt: Option<window::MinibufferPrompt<'a>>,
    pub fallback_notice: Option<window::MinibufferNotice<'a>>,
    pub prefix_footer: Option<&'a str>,
}

impl FrameEcho {
    pub(super) fn notice(&mut self, text: String, duration: Duration) {
        self.notice = Some((text, Some(Instant::now() + duration)));
    }

    pub(super) fn clear_notice(&mut self) {
        self.notice = None;
    }

    /// Advance one existing deadline boundary, sampling its clock only where
    /// the original transition did. The caller admits its distinct effect.
    #[inline]
    pub(super) fn tick(&mut self, phase: EchoPhase, observed: Instant) -> bool {
        #[cfg(test)]
        if let Some(now) = self.test_clock.get() {
            return self.tick_at(phase, observed, now);
        }
        self.tick_with(phase, observed, Instant::now)
    }

    #[cfg(test)]
    pub(super) fn test_clock(&self) -> std::rc::Rc<std::cell::Cell<Option<Instant>>> {
        std::rc::Rc::clone(&self.test_clock)
    }

    #[cfg(test)]
    pub(super) fn tick_at(&mut self, phase: EchoPhase, observed: Instant, now: Instant) -> bool {
        self.tick_with(phase, observed, || now)
    }

    #[inline]
    fn tick_with(
        &mut self,
        phase: EchoPhase,
        observed: Instant,
        mut clock: impl FnMut() -> Instant,
    ) -> bool {
        match phase {
            EchoPhase::Pulse => self.expire_pulse(observed),
            EchoPhase::Notice => {
                let now = clock();
                self.notice
                    .take_if(|(_, until)| until.is_some_and(|until| now >= until))
                    .is_some()
            }
            EchoPhase::Mtime | EchoPhase::Position => {
                let (notice, last) = if phase == EchoPhase::Mtime {
                    (&mut self.mtime_notice, &mut self.last_mtime_phase)
                } else {
                    (&mut self.position_notice, &mut self.last_position_phase)
                };
                let Some(current) = notice.as_ref() else {
                    return false;
                };
                let next = current.phase(clock());
                if next == *last {
                    return false;
                }
                *last = next;
                if current.expired(clock()) {
                    if phase == EchoPhase::Position {
                        self.clear_position_notice();
                    } else {
                        self.mtime_notice = None;
                    }
                }
                true
            }
        }
    }

    /// Resolve notices from the same point as the privately composed frame.
    pub(super) fn refresh_position(&mut self, navigation: &super::Navigation, menu_active: bool) {
        let panel_active = menu_active
            || navigation.source_view.as_ref().map_or(
                navigation.app.search().is_some() || navigation.app.tree_search().is_some(),
                |view| !view.position_notice_allowed(),
            );
        if panel_active {
            self.clear_position_notice();
        }
        if menu_active {
            self.mtime_notice = None;
        }
        let position: &dyn PositionData = navigation
            .source_view
            .as_ref()
            .map_or(&navigation.app as &dyn PositionData, |view| {
                view as &dyn PositionData
            });
        let (tree, line) = position.position_key();
        if position.link_pulse_line() == Some(line) {
            self.clear_position_notice();
        }
        let position_changed =
            self.last_position_key
                .as_ref()
                .is_none_or(|(path, old_tree, old_line)| {
                    path != position.position_path() || *old_tree != tree || *old_line != line
                });
        if position_changed {
            let show_notice = should_show_position_notice(
                self.last_position_key
                    .as_ref()
                    .map(|(path, _, _)| path.as_path()),
                position,
                line,
                panel_active,
            );
            // The path is copied only when the buffer changes; a moving point
            // updates the key in place.
            match &mut self.last_position_key {
                Some((path, old_tree, old_line)) => {
                    if path != position.position_path() {
                        *path = position.position_path().to_owned();
                    }
                    *old_tree = tree;
                    *old_line = line;
                }
                None => {
                    self.last_position_key = Some((position.position_path().to_owned(), tree, line))
                }
            }
            if show_notice {
                let mut label = match self.position_notice.take() {
                    Some(notice) => notice.label,
                    None => std::mem::take(&mut self.position_label),
                };
                label.clear();
                position.position_label_into(&mut label);
                self.position_notice = Some(PositionNotice {
                    label,
                    since: Instant::now(),
                    fade: NoticeFade::Position,
                });
                self.last_position_phase = 0;
            } else {
                self.clear_position_notice();
            }
        }
    }

    /// Hide the position notice, keeping its label storage for the next one.
    pub(super) fn clear_position_notice(&mut self) {
        if let Some(notice) = self.position_notice.take() {
            self.position_label = notice.label;
        }
    }

    pub(super) fn paint<'a>(
        &mut self,
        canvas: &mut Canvas,
        rect: canvas::Rect,
        now: Instant,
        sources: impl Into<AnnotatedEcho<'a>>,
        prompt: PromptDisplay<'a>,
    ) {
        let AnnotatedEcho { sources, hover } = sources.into();
        let position_phase = self
            .position_notice
            .as_ref()
            .filter(|notice| !notice.expired(now))
            .map(|notice| notice.phase(now));
        let mtime_phase = self
            .mtime_notice
            .as_ref()
            .filter(|notice| !sources.overlay_menu_active && !notice.expired(now))
            .map(|notice| notice.phase(now));
        let notice = self.notice.as_ref().map(|(message, _)| message.as_str());
        let left = match sources.overlay {
            OverlayEcho::Exclusive(echo) => echo.map(Text::plain),
            OverlayEcho::Picker(echo) => echo
                .or(notice)
                .or(sources.source)
                .or(sources.document)
                .map(Text::plain),
            OverlayEcho::Ordinary => notice
                .map(Text::plain)
                .or(hover)
                .or(sources
                    .other_hover
                    .or(sources.source)
                    .or(sources.document)
                    .map(Text::plain))
                .or(sources
                    .point_information
                    .filter(|_| prompt.prompt.is_none())),
        }
        .or(notice.map(Text::plain));
        let use_position = left.is_none()
            && matches!(sources.overlay, OverlayEcho::Ordinary)
            && position_phase.is_some();
        let left_key = if use_position {
            self.position_notice
                .as_ref()
                .map(|notice| notice.label.as_str())
        } else {
            left.map(|text| text.styled.unwrap_or(text.plain))
        };
        let right_key = mtime_phase.and_then(|_| {
            self.mtime_notice
                .as_ref()
                .map(|notice| notice.label.as_str())
        });
        let styled = left.is_some_and(|text| text.styled.is_some());
        let query = prompt.prompt;
        let fallback = prompt.fallback_notice;
        let animated = self.pulse.as_ref().is_some_and(|pulse| pulse.active(now));
        if let Some(query) = query {
            // A kept echo row is not drawn again, but its rows stay wanted,
            // with room for the window's notice (a directory's match count)
            // after the input, so it is never cut off by a full last row.
            let tail =
                fallback.map_or_default(|notice| notice.query_gap + visible_width(notice.text));
            canvas.want_minibuffer_rows(search_ui::query_prompt_rows(
                query.label,
                query.query,
                rect.width,
                tail,
            ));
        }
        if !canvas.plan_echo(
            rect,
            [
                left_key,
                right_key,
                prompt.prefix_footer,
                query.map(|query| query.label),
                query.map(|query| query.query),
                fallback.map(|notice| notice.text),
            ],
            super::cell_map::TextOptions {
                prompt: query.is_some(),
                cursor: query.map_or_default(|query| query.cursor_byte),
                suppressed_attrs: query.map_or_default(|query| query.suppressed_attrs),
                gap: fallback.map_or_default(|notice| notice.query_gap),
                styled,
                position_phase: if use_position { position_phase } else { None },
                mtime_phase,
            },
            [
                query.map(|query| query.label_face),
                fallback.map(|notice| notice.face),
            ],
            animated,
        ) {
            return;
        }
        if use_position {
            self.position_notice
                .as_ref()
                .unwrap()
                .render_into(now, &mut self.position);
        }
        if mtime_phase.is_some() {
            self.mtime_notice
                .as_ref()
                .unwrap()
                .render_into(now, &mut self.mtime);
        }
        let left = if use_position {
            Some(Text::plain(self.position.as_str()))
        } else {
            left
        };
        let visible = echo_with_right_into(
            &mut self.line,
            left.map(|text| text.styled.unwrap_or(text.plain)),
            mtime_phase.map(|_| self.mtime.as_str()),
            rect.width,
            styled,
        );
        let pulse = self.pulse.as_ref().filter(|pulse| {
            notice.is_some_and(|message| left.map(|text| text.plain) == Some(message))
                && pulse.active(now)
        });
        let echo = visible.then_some(self.line.as_str());
        let prompt_echo = prompt.prefix_footer.or(echo);
        let prompt_notice = prompt_echo
            .map(window::MinibufferNotice::echo)
            .or(prompt.fallback_notice);
        if let Some(query) = prompt.prompt {
            draw_minibuffer_prompt(canvas, rect, query, prompt_notice);
        } else {
            draw_echo_area_in(canvas, rect, prompt.prefix_footer, echo, pulse, now, styled);
        }
    }

    pub(super) fn expire_pulse(&mut self, now: Instant) -> bool {
        super::pulse::tick(&mut self.pulse, now)
    }
}

#[cfg(test)]
pub(super) fn echo_with_right(
    left: Option<&str>,
    right: Option<&str>,
    columns: usize,
) -> Option<String> {
    let mut output = String::new();
    echo_with_right_into(&mut output, left, right, columns, false).then_some(output)
}

fn echo_with_right_into(
    output: &mut String,
    left: Option<&str>,
    right: Option<&str>,
    columns: usize,
    styled: bool,
) -> bool {
    output.clear();
    let left = left.unwrap_or("");
    let right = right.unwrap_or("");
    // Empty right notices do not require measuring either text.
    let decision = window::ResponsivePolicy::right_notice(window::RightNoticeRequest {
        allocated_columns: columns,
        left_cells: if right.is_empty() {
            0
        } else {
            visible_width(left)
        },
        right_cells: if right.is_empty() {
            0
        } else {
            visible_width(right)
        },
        has_right: !right.is_empty(),
    });
    let gap = match decision {
        window::RightNoticeDecision::LeftOnly { usable_cells } => {
            if styled {
                // The canvas clips styled rows without cutting an SGR sequence.
                output.push_str(left);
            } else {
                push_elided(output, left, usable_cells);
            }
            return !left.is_empty();
        }
        window::RightNoticeDecision::Paired { gap_cells } => gap_cells,
    };
    output.push_str(left);
    for _ in 0..gap {
        output.push(' ');
    }
    output.push_str(right);
    true
}

/// The selected window lends its persistent query to the frame's last row.
/// Overlays replace this draw without taking or copying the window's state.
pub(super) fn draw_minibuffer_prompt(
    canvas: &mut Canvas,
    rect: canvas::Rect,
    prompt: window::MinibufferPrompt<'_>,
    notice: Option<window::MinibufferNotice<'_>>,
) {
    if rect.height == 0 {
        return;
    }
    canvas.without_attributes(prompt.suppressed_attrs, |canvas| {
        let end = search_ui::draw_minibuffer_query(
            canvas,
            rect,
            prompt.label,
            prompt.query,
            prompt.cursor_byte,
        );
        let mut rows = canvas.region(rect);
        // The label shows unless the rows scrolled past its row.
        if end.first == 0 {
            let label_columns =
                window::ResponsivePolicy::query_prompt(window::QueryPromptRequest {
                    allocated_columns: rect.width,
                    label_columns: visible_width(prompt.label),
                })
                .label_columns;
            rows.patch(0, 0, label_columns, canvas::Patch::face(&prompt.label_face));
        }
        if let Some(notice) = notice {
            // A notice that does not fit after the input takes the next row
            // when the minibuffer has one.
            let fits = end.occupied + notice.query_gap + visible_width(notice.text) <= rect.width;
            let (row, occupied) = if fits || end.row + 1 >= rect.height {
                (end.row, end.occupied)
            } else {
                (end.row + 1, 0)
            };
            let tail =
                window::ResponsivePolicy::minibuffer_echo(rect.width, occupied, notice.query_gap);
            let width = tail.len();
            if matches!(notice.fit, window::NoticeFit::WholeParts)
                && !matches!(LabelFit::of(notice.text, width), LabelFit::Whole { .. })
            {
                let prefix = notice
                    .text
                    .match_indices(" · ")
                    .map(|(end, _)| &notice.text[..end])
                    .take_while(|part| {
                        matches!(
                            LabelFit::of(part, width.saturating_sub(2)),
                            LabelFit::Whole { .. }
                        )
                    })
                    .last();
                if let Some(prefix) = prefix {
                    let end = rows.text_face(row, tail.start, prefix, width, notice.face.get());
                    rows.text_face(
                        row,
                        end,
                        " …",
                        width.saturating_sub(end - tail.start),
                        notice.face.get(),
                    );
                } else {
                    let end = rows.text_mapped_elided(row, tail.start, notice.text, width);
                    rows.patch(row, tail.start, end, canvas::Patch::face(notice.face.get()));
                }
            } else {
                rows.text_face(row, tail.start, notice.text, width, notice.face.get());
            }
        }
    });
}

/// Draw the echo area, the frame's last row: the which-key hint while one
/// is shown, else `echo` with its landing pulse, else an empty minibuffer.
#[cfg(test)]
pub(super) fn draw_echo_area(
    canvas: &mut Canvas,
    which_key: Option<&str>,
    echo: Option<&str>,
    pulse: Option<&LinkPulse>,
) {
    let layout = window::FrameLayout::single(
        ScreenSize {
            width: canvas.width(),
            height: canvas.height(),
        },
        window::PanelRequest::default(),
        0,
    );
    draw_echo_area_in(
        canvas,
        layout.echo,
        which_key,
        echo,
        pulse,
        Instant::now(),
        false,
    );
}

fn draw_echo_area_in(
    canvas: &mut Canvas,
    rect: canvas::Rect,
    which_key: Option<&str>,
    echo: Option<&str>,
    pulse: Option<&LinkPulse>,
    now: Instant,
    styled: bool,
) {
    if rect.height == 0 {
        return;
    }
    let row = rect.y;
    let width = rect.width;
    if styled && which_key.is_none() {
        canvas.clear_row(row);
        canvas.text_mapped_elided(row, 0, echo.unwrap_or(""), width);
    } else {
        search_ui::draw_prompt(canvas, row, which_key.or(echo).unwrap_or(""), width);
    }
    if let Some(pulse) = pulse.filter(|_| which_key.is_none() && echo.is_some()) {
        draw_link_pulse(canvas, row, pulse, now, None);
    }
}
