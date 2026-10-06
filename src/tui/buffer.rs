//! Small interfaces over a buffer's view, one per behaviour, for code that
//! works on any buffer without knowing its mode.
//!
//! Each view (the Org and Markdown `App`, including generated buffers such
//! as `*log*`, and the source `SourceView`) implements the ones it
//! supports; a method with a default answers for views that lack the
//! behaviour. Each answers a small question about the view: whether its
//! rows on screen are styled yet, how much room a picker takes, where point
//! lands. The behaviour built on them, such as the picker preview in
//! `preview.rs`, is written once against these traits.

use super::{FileMark, Mark};
use std::time::{Duration, Instant};

/// Links at point, supplied by the buffer's displayed rows.
/// A buffer without links leaves the context-sensitive Enter command idle.
pub(super) struct SelectedLink {
    pub(super) target: String,
    /// Byte in the canonical prepared document, independent of displayed row.
    pub(super) prepared_offset: Option<usize>,
}
/// A view's link hover state: the hovered link's row and columns, the
/// header segment under the pointer, and the echo area message the hover
/// writes its target into.
pub(super) struct HoverState<'a> {
    pub(super) link: &'a mut Option<(usize, usize, usize)>,
    pub(super) header: &'a mut super::header_line::HeaderLine,
    pub(super) echo: &'a mut Option<super::message_log::Echo>,
}

/// Link hover, Emacs's `mouse-face` and `help-echo`: the link under the
/// pointer is highlighted and its target echoed, in whichever window the
/// pointer is over, selected or not. The frame decides which window the
/// pointer is in and clears the hover on every focus change; the view only
/// finds the link under the pointer.
pub(super) trait LinkHover {
    /// Hover the link under `mouse`, routed to `target` in the window's
    /// presented `layout` (window-local coordinates, as
    /// `FrameLayout::route_mouse` gives them); nothing is hovered off its
    /// contents body. True when the highlight or the echo changed.
    fn hover_link(
        &mut self,
        mouse: crossterm::event::MouseEvent,
        layout: super::window::FrameLayout,
        target: super::window::MouseTarget,
    ) -> bool;
    /// The fields the hover lives in, which every view keeps alike.
    fn hover_state(&mut self) -> HoverState<'_>;
    /// Drop the hover (the link's and a header segment's) and its echoed
    /// target; true when either hover was shown.
    fn clear_link_hover(&mut self) -> bool {
        let HoverState { link, header, echo } = self.hover_state();
        if link.is_none() && header.hover().is_none() {
            return false;
        }
        *link = None;
        header.set_hover(None);
        if echo
            .as_ref()
            .is_some_and(|echo| echo.kind() == super::message_log::EchoKind::Transient)
        {
            *echo = None;
        }
        true
    }
    /// The hovered link's target while it is echoed.
    fn link_hover_echo(&self) -> Option<&str>;
}

/// Checks `clear_link_hover` on any view: a hovered link and a hovered
/// header segment both end with their transient echo, a logged message stays,
/// and clearing again reports nothing shown.
#[cfg(test)]
pub(super) fn check_clear_link_hover(view: &mut dyn LinkHover) {
    use super::message_log::Echo;
    let state = view.hover_state();
    *state.link = Some((0, 1, 2));
    *state.echo = Some(Echo::transient("https://example.com".to_owned()));
    assert!(view.clear_link_hover());
    let state = view.hover_state();
    assert_eq!((*state.link, state.echo.is_none()), (None, true));
    state.header.set_hover(Some(0));
    *state.echo = Some(Echo::from("kept".to_owned()));
    assert!(view.clear_link_hover());
    let state = view.hover_state();
    assert_eq!(state.header.hover(), None);
    assert_eq!(state.echo.as_deref(), Some("kept"));
    assert!(!view.clear_link_hover());
}

pub(super) trait LineLinks {
    fn link_at_point(&self) -> Option<SelectedLink> {
        None
    }
    fn first_link_on_line(&self) -> Option<SelectedLink> {
        None
    }
    fn enter_link(&self) -> Option<SelectedLink> {
        self.link_at_point().or_else(|| self.first_link_on_line())
    }
}

/// Where point is in the file a buffer shows, for `core/store-link`: the
/// file, its text as loaded, point's one-based line in that text and the
/// outline heading containing point when the buffer has an outline.
pub(super) struct PointPlace {
    pub(super) path: std::path::PathBuf,
    pub(super) resource: std::sync::Arc<crate::resource::ResourceData>,
    pub(super) line: usize,
    pub(super) heading: Option<PointHeading>,
}

/// The heading containing point: its title as the outline shows it
/// (without TODO keyword, priority or tags) and its `ID` property.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PointHeading {
    pub(super) title: String,
    pub(super) id: Option<String>,
}

/// Point's place in its file. A buffer that shows no file position, or
/// one still being prepared, answers `None`.
pub(super) trait StorePoint {
    fn point_place(&self) -> Option<PointPlace> {
        None
    }
}

/// Rows on screen and their styling.
pub(super) trait StyledRows {
    /// Geometry still being prepared cannot be drawn through a styling timeout.
    fn geometry_pending(&self) -> bool {
        false
    }

    /// Starts styling the rows on screen (syntax colour, code blocks) and
    /// answers whether every one of them is styled, or can never be.
    fn visible_rows_styled(&mut self) -> bool {
        true
    }
}

/// How long a frame waits for its rows to be styled before drawing them
/// plain. A safety bound for a pathologically slow highlighter: the frame
/// is held while rows are styled (performance.org, frame invariant 2), but
/// not forever. Tests wait on the highlight worker itself: a loaded machine
/// must not reach the bound and publish plain rows.
#[cfg(not(test))]
pub(super) const STYLE_HOLD_LIMIT: Duration = Duration::from_secs(1);
#[cfg(test)]
pub(super) const STYLE_HOLD_LIMIT: Duration = Duration::from_secs(60);

/// Whether to hold the frame of `view`, keeping the previous screen whole,
/// because rows on screen are not styled yet. `since` is when the hold
/// started; it resets once the rows are styled.
pub(super) fn hold_for_styling(
    view: &mut dyn StyledRows,
    since: &mut Option<Instant>,
    now: Instant,
) -> bool {
    let ready = view.visible_rows_styled();
    if view.geometry_pending() {
        *since = None;
        return true;
    }
    if ready {
        *since = None;
        return false;
    }
    let started = *since.get_or_insert(now);
    now.saturating_duration_since(started) < STYLE_HOLD_LIMIT
}

/// The picker panel below a window that shows a preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PickerRows {
    /// Rows the picker takes below the window.
    pub(super) rows: usize,
    /// Suppress companions while another buffer is being previewed.
    pub(super) contents_only: bool,
    /// Draw the current-line highlight on the previewed line.
    pub(super) current_line: bool,
}

/// Room for a picker below the window.
pub(super) trait PickerPanel {
    /// Shows the window above a picker panel, or with `None` alone again.
    fn set_picker(&mut self, picker: Option<PickerRows>);
}

/// The screen size a view is laid out for.
pub(super) trait Fit {
    fn fitted(&self) -> (usize, usize);
    fn fit(&mut self, width: usize, height: usize);
}

/// Putting point on a saved mark.
pub(super) trait LandOnMark {
    /// Puts point on `mark` and shows it; `false` when this view does not
    /// hold the marked line, such as a view of part of a file.
    fn land_on_mark(&mut self, _mark: &FileMark) -> bool {
        false
    }
    /// Preview a position while preserving which window has focus.
    fn preview_mark(&mut self, mark: &FileMark) -> bool {
        self.land_on_mark(mark)
    }
    /// Restore a saved viewport rather than placing a fresh jump.
    fn restore_on_mark(&mut self, mark: &FileMark) -> bool {
        self.land_on_mark(mark)
    }
}

/// The buffer's own mark ring: the marks set in it since it was last
/// shown. Leaving the buffer moves them to the global ring, which keeps
/// them under the buffer's key, so the buffer's ring as `g m` lists it is
/// these marks and the global ring's entries for the buffer.
pub(super) trait BufferMarks {
    /// The marks, oldest first.
    fn own_marks(&self) -> Vec<Mark>;
    /// Drops the marks, once the global ring holds them.
    fn clear_marks(&mut self);
}

/// Background highlighting that a buffer off screen does not keep.
pub(super) trait Highlighting {
    /// Stops highlighting and drops highlighted rows, for a buried buffer.
    fn pause_highlighting(&mut self) {}
    /// Starts highlighting again for a buffer about to be shown.
    fn restart_highlighting(&mut self) {}
}

/// Everything a picker preview asks of a view.
pub(super) trait PreviewView:
    StyledRows + PickerPanel + Fit + LandOnMark + BufferMarks + Highlighting
{
}

impl<T: StyledRows + PickerPanel + Fit + LandOnMark + BufferMarks + Highlighting> PreviewView
    for T
{
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rows(bool);
    impl StyledRows for Rows {
        fn visible_rows_styled(&mut self) -> bool {
            self.0
        }
    }

    #[test]
    fn geometry_waits_past_the_styling_safety_bound() {
        struct Preparing;
        impl StyledRows for Preparing {
            fn geometry_pending(&self) -> bool {
                true
            }
            fn visible_rows_styled(&mut self) -> bool {
                false
            }
        }
        let now = Instant::now();
        let mut since = Some(now - STYLE_HOLD_LIMIT - Duration::from_secs(1));
        assert!(hold_for_styling(&mut Preparing, &mut since, now));
        assert!(since.is_none());
    }

    #[test]
    fn a_frame_is_held_until_rows_are_styled_but_not_past_the_limit() {
        let now = Instant::now();
        let mut since = None;
        assert!(hold_for_styling(&mut Rows(false), &mut since, now));
        assert!(hold_for_styling(
            &mut Rows(false),
            &mut since,
            now + STYLE_HOLD_LIMIT / 2
        ));
        assert!(!hold_for_styling(
            &mut Rows(false),
            &mut since,
            now + STYLE_HOLD_LIMIT
        ));
        assert!(!hold_for_styling(&mut Rows(true), &mut since, now));
        assert_eq!(since, None);
    }
}

/// A literal line laid out for a window. Columns remain in the unwrapped
/// display space, so links and source positions use the same map after reflow.
pub(super) struct LiteralRow {
    pub text: String,
    /// Plain row bytes to local raw-line bytes, proved during projection.
    pub positions: Vec<crate::render::provenance::Run>,
    pub columns: std::ops::Range<usize>,
    pub continued: bool,
    pub characters: std::ops::Range<usize>,
}

pub(super) struct LiteralLine {
    pub rows: Vec<LiteralRow>,
    pub plain: String,
    source_ends: Vec<usize>,
}

/// Sequential evidence over byte-preserving sanitation. A C1 character may
/// become two ASCII characters; both pieces retain its complete raw endpoints.
struct LiteralEvidence<'a> {
    raw: &'a str,
    display: &'a str,
    raw_chars: std::str::CharIndices<'a>,
    current: Option<(usize, char)>,
    at: usize,
    valid: bool,
}

impl<'a> LiteralEvidence<'a> {
    fn new((raw, display): (&'a str, &'a str)) -> Self {
        let trim = |text: &'a str| {
            text.strip_suffix('\n')
                .map_or(text, |text| text.strip_suffix('\r').unwrap_or(text))
        };
        let raw = trim(raw);
        let display = trim(display);
        Self {
            raw,
            display,
            raw_chars: raw.char_indices(),
            current: None,
            at: 0,
            valid: raw.len() == display.len(),
        }
    }
    fn complete(&self) -> bool {
        self.valid && self.at == self.display.len()
    }

    fn record(
        &mut self,
        ch: char,
        rendered: std::ops::Range<usize>,
        expanded: bool,
        output: &mut Vec<crate::render::provenance::Run>,
    ) {
        if !self.valid {
            return;
        }
        if self
            .display
            .get(self.at..)
            .and_then(|text| text.chars().next())
            != Some(ch)
        {
            self.valid = false;
            return;
        }
        while self
            .current
            .is_none_or(|(start, ch)| start + ch.len_utf8() <= self.at)
        {
            self.current = self.raw_chars.next();
            if self.current.is_none() {
                self.valid = false;
                return;
            }
        }
        let (start, raw_ch) = self.current.expect("raw character covers display byte");
        let end = start + raw_ch.len_utf8();
        if raw_ch != ch {
            let changed = crate::input_safety::unsafe_control(self.raw.as_bytes(), start);
            let proved = match changed {
                1 | 2 => ch == '?',
                3 => ch == '\u{fffd}' && self.at == start,
                _ => false,
            };
            if !proved {
                self.valid = false;
                return;
            }
        }
        let copied = !expanded && start == self.at && raw_ch == ch;
        self.at += ch.len_utf8();
        if self.at > end {
            self.valid = false;
            return;
        }
        crate::render::provenance::push(
            output,
            crate::render::provenance::Run {
                kind: if copied {
                    crate::render::provenance::Kind::Copied
                } else {
                    crate::render::provenance::Kind::Replacement
                },
                rendered,
                source: start..end,
            },
        );
    }
}

impl LiteralLine {
    pub(super) fn project(styled: &str, width: usize) -> Self {
        Self::project_inner::<false, false>(styled, width, None, &mut || Ok(()))
            .expect("unchecked literal projection")
    }

    /// Styling may insert SGR, but every visible byte must still match the
    /// canonical byte-preserving display line. Transformed labels stay gaps.
    pub(super) fn project_with_source(
        styled: &str,
        width: usize,
        raw: &str,
        display: &str,
    ) -> Self {
        Self::project_inner::<false, true>(styled, width, Some((raw, display)), &mut || Ok(()))
            .expect("unchecked literal projection")
    }

    pub(super) fn project_with_source_checked(
        styled: &str,
        width: usize,
        raw: &str,
        display: &str,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        Self::project_inner::<true, true>(styled, width, Some((raw, display)), &mut check)
    }

    fn project_inner<const CHECKED: bool, const MAPPED: bool>(
        styled: &str,
        width: usize,
        source: Option<(&str, &str)>,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        use unicode_width::UnicodeWidthChar;
        struct Glyph {
            bytes: std::ops::Range<usize>,
            plain: std::ops::Range<usize>,
            characters: usize,
            column: usize,
            width: usize,
        }
        let mut text = String::with_capacity(styled.len());
        let mut plain = String::with_capacity(styled.len());
        let mut positions = Vec::new();
        let mut evidence = source.map(LiteralEvidence::new);
        let mut plain_byte = 0;
        let mut glyphs: Vec<Glyph> = Vec::new();
        let mut chars = styled
            .trim_end_matches(['\r', '\n'])
            .char_indices()
            .peekable();
        let mut column = 0;
        let mut pending = 0;
        let mut previous = ' ';
        let mut checkpoint = 0;
        if CHECKED {
            check()?;
        }
        while let Some((at, ch)) = chars.next() {
            if CHECKED && at >= checkpoint {
                check()?;
                checkpoint = at.saturating_add(8192);
            }
            if ch == '\x1b' {
                let mut end = at + 1;
                for (index, code) in chars.by_ref() {
                    if CHECKED && index >= checkpoint {
                        check()?;
                        checkpoint = index.saturating_add(8192);
                    }
                    end = index + code.len_utf8();
                    if code.is_ascii_alphabetic() {
                        break;
                    }
                }
                if styled[at..end].starts_with("\x1b[") && styled[at..end].ends_with('m') {
                    text.push_str(&styled[at..end]);
                }
                continue;
            }
            if ch == '\t' {
                let start = plain_byte;
                for _ in 0..8 - column % 8 {
                    text.push(' ');
                    plain.push(' ');
                    plain_byte += 1;
                    glyphs.push(Glyph {
                        bytes: pending..text.len(),
                        plain: plain_byte - 1..plain_byte,
                        characters: 1,
                        column,
                        width: 1,
                    });
                    pending = text.len();
                    column += 1;
                }
                if MAPPED {
                    evidence.as_mut().expect("mapped source evidence").record(
                        ch,
                        start..plain_byte,
                        true,
                        &mut positions,
                    );
                }
                previous = ' ';
                continue;
            }
            if ch.is_control() {
                if MAPPED {
                    evidence.as_mut().expect("mapped source evidence").valid = false;
                }
                continue;
            }
            text.push(ch);
            plain.push(ch);
            let start = plain_byte;
            plain_byte += ch.len_utf8();
            if MAPPED {
                evidence.as_mut().expect("mapped source evidence").record(
                    ch,
                    start..plain_byte,
                    false,
                    &mut positions,
                );
            }
            let joined =
                ch.width().unwrap_or(0) == 0 || crate::render::continues_glyph(previous, ch);
            previous = ch;
            if joined {
                if let Some(last) = glyphs.last_mut() {
                    last.bytes.end = text.len();
                    last.plain.end = plain_byte;
                    last.characters += 1;
                    let new_width = crate::render::visible_width(&text[last.bytes.clone()]);
                    column = column - last.width + new_width;
                    last.width = new_width;
                    pending = text.len();
                    continue;
                }
            }
            let size = ch.width().unwrap_or(0);
            glyphs.push(Glyph {
                bytes: pending..text.len(),
                plain: start..plain_byte,
                characters: 1,
                column,
                width: size,
            });
            pending = text.len();
            column += size;
        }
        if let Some(last) = glyphs.last_mut() {
            last.bytes.end = text.len();
        }
        if evidence
            .as_ref()
            .is_none_or(|evidence| !evidence.complete())
        {
            positions.clear();
        }
        let mut result = Self {
            rows: Vec::new(),
            plain,
            source_ends: Vec::new(),
        };
        let mut character = 0;
        let mut first = 0;
        let mut state = super::canvas::SgrState::default();
        while first < glyphs.len() {
            if CHECKED {
                check()?;
            }
            let start_column = glyphs[first].column;
            let remaining = column - start_column;
            let continued = remaining > width;
            let limit = if continued {
                width.saturating_sub(1)
            } else {
                width
            }
            .max(1);
            let mut end = first;
            while end < glyphs.len()
                && glyphs[end].column + glyphs[end].width - start_column <= limit
            {
                if CHECKED && end % 4096 == 0 {
                    check()?;
                }
                end += 1;
            }
            // A glyph wider than the body still consumes one source glyph.
            let oversized = end == first;
            if oversized {
                end += 1;
            }
            let bytes = glyphs[first].bytes.start..glyphs[end - 1].bytes.end;
            let mut row = String::with_capacity(state.prefix().len() + bytes.len() + 4);
            row.push_str(state.prefix());
            if oversized {
                row.push('�');
            } else {
                row.push_str(&text[bytes.clone()]);
            }
            row.push_str("\x1b[0m");
            // Carry SGR state across rows; the canvas starts each write plain.
            state.update_text(&text[bytes]);
            let character_end = character
                + glyphs[first..end]
                    .iter()
                    .map(|glyph| glyph.characters)
                    .sum::<usize>();
            let window = glyphs[first].plain.start..glyphs[end - 1].plain.end;
            let mut row_positions = Vec::new();
            if oversized {
                if let Some(evidence) = &evidence {
                    if evidence.complete() {
                        let first_run =
                            positions.partition_point(|run| run.rendered.end <= window.start);
                        let overlapping = positions[first_run..]
                            .iter()
                            .take_while(|run| run.rendered.start < window.end);
                        let mut span: Option<std::ops::Range<usize>> = None;
                        for run in overlapping {
                            let source = run.source_slice(
                                run.rendered.start.max(window.start)
                                    ..run.rendered.end.min(window.end),
                            );
                            span = Some(span.map_or(source.clone(), |span| {
                                span.start.min(source.start)..span.end.max(source.end)
                            }));
                        }
                        if let Some(source) = span {
                            crate::render::provenance::push(
                                &mut row_positions,
                                crate::render::provenance::Run {
                                    kind: crate::render::provenance::Kind::Replacement,
                                    rendered: 0.."�".len(),
                                    source,
                                },
                            );
                        }
                    }
                }
            } else if MAPPED {
                crate::render::provenance::compose(
                    &mut row_positions,
                    &[crate::render::provenance::Run {
                        kind: crate::render::provenance::Kind::Copied,
                        rendered: 0..window.len(),
                        source: window,
                    }],
                    &positions,
                );
            }
            if MAPPED && evidence.as_ref().is_some_and(LiteralEvidence::complete) {
                result
                    .source_ends
                    .push(row_positions.last().map_or(0, |run| run.source.end));
            }
            result.rows.push(LiteralRow {
                text: row,
                positions: row_positions,
                columns: start_column..glyphs[end - 1].column + glyphs[end - 1].width,
                continued: end < glyphs.len(),
                characters: character..character_end,
            });
            character = character_end;
            first = end;
        }
        if result.rows.is_empty() {
            if evidence.as_ref().is_some_and(LiteralEvidence::complete) {
                positions.push(crate::render::provenance::Run {
                    kind: crate::render::provenance::Kind::Copied,
                    rendered: 0..0,
                    source: 0..0,
                });
            }
            if MAPPED && evidence.as_ref().is_some_and(LiteralEvidence::complete) {
                result.source_ends.push(0);
            }
            result.rows.push(LiteralRow {
                text,
                positions,
                columns: 0..0,
                continued: false,
                characters: 0..0,
            });
        }
        if CHECKED {
            check()?;
        }
        if let Some((raw, _)) = source.filter(|_| MAPPED) {
            result.prove_terminator(raw);
        }
        Ok(result)
    }

    /// Associate an omitted LF or CRLF with the final proved literal boundary.
    /// The raw physical line supplies endings separately from display glyphs.
    fn prove_terminator(&mut self, raw: &str) {
        use crate::render::provenance::{Kind, Run};
        if self.source_ends.len() != self.rows.len() {
            return;
        }
        let Some(body) = raw.strip_suffix('\n') else {
            return;
        };
        let body = body.strip_suffix('\r').unwrap_or(body);
        let Some(row) = self.rows.last_mut().filter(|row| !row.continued) else {
            return;
        };
        let Some(last) = row
            .positions
            .last()
            .filter(|last| last.source.end == body.len())
        else {
            return;
        };
        let rendered = last.rendered.end;
        row.positions.push(Run {
            kind: Kind::Hidden,
            rendered: rendered..rendered,
            source: body.len()..raw.len(),
        });
        if let Some(end) = self.source_ends.last_mut() {
            *end = raw.len();
        }
    }

    /// Resolve against producer records, without scanning literal source text.
    /// Repeated substitution endpoints select the first/last wrapped fragment.
    pub(super) fn row_for_raw_byte(
        &self,
        byte: usize,
        affinity: crate::document::Affinity,
    ) -> Option<usize> {
        use crate::{document::Affinity, render::provenance::Kind};
        let row = match affinity {
            Affinity::Before => self
                .source_ends
                .partition_point(|end| *end <= byte)
                .min(self.rows.len().saturating_sub(1)),
            Affinity::After => self
                .source_ends
                .partition_point(|end| *end < byte)
                .min(self.rows.len().saturating_sub(1)),
        };
        let row = if affinity == Affinity::After && self.source_ends.get(row) == Some(&byte) {
            self.source_ends
                .partition_point(|end| *end <= byte)
                .saturating_sub(1)
        } else {
            row
        };
        self.rows
            .get(row)?
            .positions
            .iter()
            .any(|run| match run.kind {
                Kind::Copied => run.source.start <= byte && byte <= run.source.end,
                Kind::Replacement => match affinity {
                    Affinity::Before => byte == run.source.start,
                    Affinity::After => byte == run.source.end,
                },
                Kind::Hidden => run.source.start <= byte && byte <= run.source.end,
                Kind::Appearance | Kind::Decoration => false,
            })
            .then_some(row)
    }

    /// The visible part of a landing needle in one row, including a needle
    /// that crosses a wrap boundary. Empty needles pulse the complete row.
    pub(super) fn pulse_columns(&self, row: usize, needle: &str) -> Option<(usize, usize)> {
        let row = self.rows.get(row)?;
        if needle.is_empty() {
            return Some((0, row.columns.end - row.columns.start));
        }
        let at = self.plain.find(needle)?;
        let start = crate::render::visible_width(&self.plain[..at]);
        let end = start + crate::render::visible_width(needle);
        let start = start.max(row.columns.start);
        let end = end.min(row.columns.end);
        (start < end).then(|| (start - row.columns.start, end - row.columns.start))
    }

    pub(super) fn row_at_column(&self, column: usize) -> usize {
        self.rows
            .partition_point(|row| row.columns.start <= column)
            .saturating_sub(1)
    }
}

#[cfg(test)]
mod literal_projection_tests {
    use super::*;

    #[test]
    fn literal_positions_prove_wrapped_unicode_tabs_and_sanitized_controls() {
        use crate::render::provenance::Kind;
        let raw = "α界e\u{301}\t\u{80}\u{202e} tail\r";
        let display = crate::input_safety::sanitize_text(std::borrow::Cow::Borrowed(raw));
        let styled = format!("\x1b[1m{display}\x1b[0m");
        for width in [1, 5, 54] {
            let line = LiteralLine::project_with_source(&styled, width, raw, &display);
            assert!(line.rows.iter().all(|row| !row.positions.is_empty()));
            for row in &line.rows {
                let plain = super::super::strip_ansi(&row.text);
                for run in &row.positions {
                    assert!(raw.is_char_boundary(run.source.start));
                    assert!(raw.is_char_boundary(run.source.end));
                    assert!(plain.is_char_boundary(run.rendered.start));
                    assert!(plain.is_char_boundary(run.rendered.end));
                    if run.kind == Kind::Copied {
                        assert_eq!(&plain[run.rendered.clone()], &raw[run.source.clone()]);
                    }
                }
            }
            for ch in ['\t', '\u{80}', '\u{202e}', '\r'] {
                let byte = raw.find(ch).unwrap();
                assert!(line
                    .rows
                    .iter()
                    .flat_map(|row| &row.positions)
                    .any(|run| run.kind == Kind::Replacement
                        && run.source == (byte..byte + ch.len_utf8())));
            }
        }
        // Plain copied text coalesces into one run per output row, not per cell.
        let text = "ordinary literal words";
        let line = LiteralLine::project_with_source(text, 54, text, text);
        assert_eq!(line.rows[0].positions.len(), 1);
    }

    #[test]
    fn literal_evidence_refuses_transformed_labels_and_proves_blank_lines() {
        let raw = "[[file:other][label]]";
        let transformed = LiteralLine::project_with_source("label", 5, raw, raw);
        assert!(transformed.rows.iter().all(|row| row.positions.is_empty()));
        let fabricated = LiteralLine::project_with_source("other", 5, "words", "other");
        assert!(fabricated.rows.iter().all(|row| row.positions.is_empty()));
        let unproved = LiteralLine::project("ordinary", 5);
        assert!(unproved.rows.iter().all(|row| row.positions.is_empty()));
        let blank = LiteralLine::project_with_source("", 5, "\r\n", "\r\n");
        assert_eq!(blank.rows[0].positions[0].source, 0..0);
        assert_eq!(blank.rows[0].positions[0].rendered, 0..0);
    }

    #[test]
    fn literal_checked_projection_cancels_inside_one_long_line() {
        let text = "界".repeat(50_000);
        let mut checks = 0;
        let result = LiteralLine::project_with_source_checked(&text, 54, &text, &text, || {
            checks += 1;
            if checks == 4 {
                Err("cancelled".to_owned())
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(error) if error == "cancelled"));
        assert_eq!(checks, 4);
    }

    #[test]
    fn literal_rows_use_full_final_width_and_reserve_continuations() {
        for (text, expected) in [
            ("", vec![""]),
            ("abcd", vec!["abcd"]),
            ("abcde", vec!["abc", "de"]),
            ("abcdefg", vec!["abc", "defg"]),
            ("abcdefgh", vec!["abc", "def", "gh"]),
        ] {
            let line = LiteralLine::project(text, 4);
            let rows: Vec<_> = line
                .rows
                .iter()
                .map(|row| super::super::strip_ansi(&row.text))
                .collect();
            assert_eq!(rows, expected);
            for (index, row) in line.rows.iter().enumerate() {
                assert_eq!(row.continued, index + 1 < line.rows.len());
            }
        }
    }

    #[test]
    fn literal_rows_keep_tabs_clusters_and_sgr_across_boundaries() {
        let line = LiteralLine::project("\x1b[1ma\t表e\u{301}xy\x1b[0m", 5);
        let plain: String = line
            .rows
            .iter()
            .map(|row| super::super::strip_ansi(&row.text))
            .collect();
        assert_eq!(plain, "a       表e\u{301}xy");
        assert_eq!(line.plain, plain);
        let mut canvas = super::super::canvas::Canvas::new(5, line.rows.len());
        for (index, row) in line.rows.iter().enumerate() {
            canvas.text(index, 0, &row.text, 5);
            assert_eq!(canvas.row(index)[0].attrs, ov_render::Face::BOLD);
        }
        assert!(line
            .rows
            .iter()
            .all(|row| crate::render::visible_width(&row.text) <= 5));
        assert!(!line
            .rows
            .iter()
            .any(|row| super::super::strip_ansi(&row.text).starts_with('\u{301}')));
        assert_eq!(line.row_at_column(4), 1);
        for width in 0..=2 {
            let narrow = LiteralLine::project("表xyz", width);
            assert!(!narrow.rows.is_empty());
            assert!(!narrow.rows.last().unwrap().continued);
        }
        let emoji = LiteralLine::project("abc👩\u{200d}💻def", 5);
        assert!(emoji
            .rows
            .iter()
            .any(|row| row.text.contains("👩\u{200d}💻")));
    }
}
