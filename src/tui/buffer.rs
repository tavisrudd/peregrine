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

use super::entry_view::EntryWindow;
use super::header_line::HeaderAccess;
use super::keymap::Mode;
use super::line_wrap::LineWrapOwner;
use super::link_activation::{LinkActivation, LinkOrigin};
use super::mark_ring::MarkRing;
use super::message_log::{Echo, EchoKind};
use super::navigation::BufferKey;
use super::{FileMark, Mark};
use super::{
    visibility_dispatch::FoldDepth,
    window::{WindowPaint, WindowRef},
};
use crate::document::mode::runtime;
use crate::glyph_width::continues_glyph;
use crate::glyph_width::visible_width;
use crate::position::Affinity;
use crate::provenance::{self, Kind, Run};
use crate::resource::ResourceData;
use pere_core::mode::MajorMode;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use std::time::{Duration, Instant};

/// Links at point, supplied by the buffer's displayed rows.
/// A buffer without links leaves the context-sensitive Enter command idle.
pub(super) struct SelectedLink {
    pub(super) anchor: bool,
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
    pub(super) echo: &'a mut Option<Echo>,
}

/// A painted link without an owned target. Anchors prepend `#`, and a card
/// ID becomes its card file ([`crate::render::card_link_target`]), only when
/// a changed hover needs an echo, so unchanged pointer motion stays
/// allocation-free.
pub(super) struct HoverFact<'a> {
    pub(super) span: (usize, usize, usize),
    pub(super) target: &'a str,
    pub(super) anchor: bool,
    /// A card ID on a card row: `target` is the ID.
    pub(super) card: bool,
}

impl HoverFact<'_> {
    fn matches_echo(&self, echo: &str) -> bool {
        let echo = if self.anchor {
            echo.strip_prefix('#')
        } else if self.card {
            echo.strip_prefix(crate::render::CARD_LINK_PREFIX)
                .and_then(|id| id.strip_suffix(crate::render::CARD_LINK_SUFFIX))
        } else {
            Some(echo)
        };
        echo == Some(self.target)
    }

    pub(super) fn target_text(&self) -> String {
        if self.card {
            return crate::render::card_link_target(self.target);
        }
        let mut target = String::with_capacity(self.target.len() + usize::from(self.anchor));
        if self.anchor {
            target.push('#');
        }
        target.push_str(self.target);
        target
    }
}

/// A body miss replaces echo in document windows, while source windows leave
/// an unrelated echo alone when no link had been hovered.
pub(super) enum HoverMiss {
    ReplaceEcho,
    OnlyWhenHovered,
}

impl HoverState<'_> {
    /// One update for every displayed body or candidate link. The target is
    /// materialized only when the span or actual transient target changes.
    pub(super) fn update(&mut self, fact: Option<HoverFact<'_>>, miss: HoverMiss) -> bool {
        let Some(fact) = fact else {
            if matches!(miss, HoverMiss::OnlyWhenHovered) && self.link.is_none() {
                return false;
            }
            let changed = self.link.is_some() || self.echo.is_some();
            *self.link = None;
            *self.echo = None;
            return changed;
        };
        if *self.link == Some(fact.span)
            && self.echo.as_ref().is_some_and(|echo| {
                echo.kind() == super::message_log::EchoKind::Transient && fact.matches_echo(echo)
            })
        {
            return false;
        }
        *self.link = Some(fact.span);
        *self.echo = Some(super::message_log::Echo::transient(fact.target_text()));
        true
    }

    /// Leaving source body geometry drops its link span and clears only an
    /// echo still owned by that target; a later message keeps its authority.
    pub(super) fn leave(&mut self, target_still_echoed: bool) -> bool {
        if self.link.take().is_none() {
            return false;
        }
        if target_still_echoed {
            *self.echo = None;
        }
        true
    }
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
    /// Drop any additional surface's hover, returning whether it changed.
    fn clear_additional_link_hover(&mut self) -> bool {
        false
    }
    /// Drop the hover (the link's and a header segment's) and its echoed
    /// target; true when either hover was shown.
    fn clear_link_hover(&mut self) -> bool {
        let additional = self.clear_additional_link_hover();
        let HoverState { link, header, echo } = self.hover_state();
        if !additional && link.is_none() && !header.has_hover() {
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
    /// Revalidate the hovered surface after scrolling; views without a
    /// retained pointer witness retire the hover instead.
    fn revalidate_link_hover(&mut self, tree: Option<bool>) -> bool {
        tree != Some(true) && self.clear_link_hover()
    }
    /// The hovered link's target while it is echoed.
    fn link_hover_echo(&self) -> Option<&str>;
    /// The hovered link in an accepted auxiliary provider, if any.
    fn auxiliary_hover_title(&self) -> Option<super::hover_title::Source<'_>> {
        None
    }
    /// The displayed hover's immutable origin for optional shared metadata.
    fn hover_title(&self) -> Option<super::hover_title::Source<'_>> {
        None
    }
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

/// A borrowed displayed link fact. Reading an unchanged selection allocates nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PreviewLink<'a> {
    pub target: &'a str,
    pub anchor: bool,
    /// A card ID on a card row: `target` is the ID, and the link goes to
    /// that card's file ([`crate::render::card_link_target`]).
    pub card: bool,
    pub prepared_offset: usize,
    /// The target text belongs to the rendered link, not to a source range
    /// at `prepared_offset`, so that offset alone cannot identify the link.
    pub owned: bool,
    /// Contents columns needed to retain this displayed link on its row.
    pub minimum_columns: usize,
}

/// Select the link holding point's displayed glyph, then a link containing
/// the boundary or its source position. The two spans may use different bytes.
pub(super) fn link_at_position<T>(
    links: &[T],
    boundary: Option<usize>,
    source: usize,
    after: bool,
    spans: impl Fn(&T) -> ((usize, usize), (usize, usize)),
) -> Option<&T> {
    links
        .iter()
        .find(|link| {
            let (shown, _) = spans(link);
            boundary.is_some_and(|byte| {
                if after {
                    shown.0 < byte && byte <= shown.1
                } else {
                    shown.0 <= byte && byte < shown.1
                }
            })
        })
        .or_else(|| {
            links.iter().find(|link| {
                let (shown, target) = spans(link);
                boundary.is_some_and(|byte| shown.0 <= byte && byte < shown.1)
                    || !after && target.0 <= source && source < target.1
            })
        })
}

pub(super) trait LineLinks {
    fn link_origin(
        &self,
        visited: &Path,
        key: BufferKey,
        window: WindowRef,
        activation: LinkActivation,
    ) -> LinkOrigin;

    fn anchor_supported(&self) -> bool {
        false
    }
    fn supports_link_preview(&self) -> bool {
        false
    }
    fn preview_link(&self, _hover: bool) -> Option<PreviewLink<'_>> {
        None
    }
    fn hovered_preview_link(&self) -> Option<PreviewLink<'_>> {
        None
    }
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

/// A link fact proved by the last presented allocation. Frame routing checks
/// this before a modified press may select a parked window.
pub(super) trait PresentedLinks {
    fn presented_link(
        &self,
        mouse: crossterm::event::MouseEvent,
        layout: super::window::FrameLayout,
        target: super::window::MouseTarget,
    ) -> Option<SelectedLink>;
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
    /// Scalar source support; neither query formats a mark or scans line text.
    fn link_supported(&self) -> bool {
        false
    }
    fn editor_supported(&self) -> bool {
        false
    }
    /// The physical file, line and column an external editor opens for
    /// point; `None` when point has no source file position.
    fn editor_location(&self) -> Option<super::external::editor::Request> {
        None
    }
    fn point_place(&self) -> Option<PointPlace> {
        None
    }
}

/// The styling and geometry facts observed under one owner admission.
#[derive(Clone, Copy)]
pub(super) struct RowReadiness {
    pub styled: bool,
    pub geometry_pending: bool,
}

impl RowReadiness {
    pub fn combine(&mut self, other: Self) {
        self.styled &= other.styled;
        self.geometry_pending |= other.geometry_pending;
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

    /// Poll styling before reading geometry, with one owner admission.
    fn row_readiness(&mut self) -> RowReadiness {
        let styled = self.visible_rows_styled();
        RowReadiness {
            styled,
            geometry_pending: self.geometry_pending(),
        }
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
    let readiness = view.row_readiness();
    if readiness.geometry_pending {
        *since = None;
        return true;
    }
    if readiness.styled {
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
    /// Suppress companions and reclaim the header row while previewing.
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
    /// The local projection/chrome layout used to resolve frame panel intent.
    fn frame_layout(&self) -> super::window::FrameLayout;
    fn fitted(&self) -> (usize, usize);
    fn fit(&mut self, width: usize, height: usize);
}

/// A mode-owned visibility transaction. The preview controller only carries it.
pub(super) type MarkVisibility = Box<dyn std::any::Any + Send>;

/// Whether mark placement is an intentional jump or a passive restoration.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MarkLanding {
    Jump,
    Restore,
}

/// Putting point on a saved mark.
pub(super) trait LandOnMark {
    fn land_local_mark(&mut self, _mark: &Mark) -> bool {
        false
    }
    /// Puts point on `mark` and shows it; `false` when this view does not
    /// hold the marked line, such as a view of part of a file.
    fn land_on_mark(&mut self, _mark: &FileMark) -> bool {
        false
    }
    /// Preview a position while preserving which window has focus.
    fn preview_mark(&mut self, mark: &FileMark) -> bool {
        self.land_on_mark(mark)
    }
    /// Capture visibility before a local preview landing, if this mode needs it.
    fn capture_mark_visibility(&mut self) -> Option<MarkVisibility> {
        None
    }
    /// Accumulate only changes made since the captured landing began.
    fn record_mark_visibility(
        &mut self,
        _before: MarkVisibility,
        _undo: &mut Option<MarkVisibility>,
    ) {
    }
    /// Undo attributable visibility changes; dropping the token accepts them.
    fn undo_mark_visibility(&mut self, _undo: MarkVisibility) {}
    /// Restore a saved viewport without revealing an already visible target.
    /// A fresh jump may reveal its target even when its heading is visible.
    fn restore_on_mark(&mut self, mark: &FileMark) -> bool {
        self.land_on_mark(mark)
    }
}

/// Current mark and older local history, independent of global history.
pub(super) trait BufferMarks: CommandEffects {
    /// The local positions, oldest first, current mark last.
    fn own_marks(&self) -> Vec<Mark> {
        self.region_marks()
            .map_or_else(Vec::new, MarkRing::snapshot)
    }
    #[cfg(test)]
    fn clear_marks(&mut self) {
        if let Some(marks) = self.region_marks() {
            marks.clear();
        }
    }
}

/// Background highlighting that a buffer off screen does not keep.
pub(super) trait Highlighting {
    /// Stops highlighting and drops highlighted rows, for a buried buffer.
    fn pause_highlighting(&mut self) {}
    /// Starts highlighting again for a buffer about to be shown.
    fn restart_highlighting(&mut self) {}
}

/// The buffer-owned echo slot, shared by commands and tree search.
pub(super) trait EchoOwner {
    fn echo_slot(&mut self) -> &mut Option<Echo>;

    fn set_echo(&mut self, echo: Option<Echo>) {
        *self.echo_slot() = echo;
    }
}

/// Borrowed facts of the selected buffer interpretation.
pub(super) trait BufferFacts {
    fn major_mode(&self) -> &'static MajorMode;
    fn resource(&self) -> &Arc<ResourceData>;
}

/// Shared mode-provider lifecycle for either buffer interpretation owner.
/// The owner lends its exact runtime; Runtime keeps activation and cancellation policy.
pub(super) trait ModeRuntimeOwner {
    fn mode_runtime(&self) -> &runtime::Runtime;

    fn suspend_runtime(&self) {
        self.mode_runtime().suspend();
    }

    fn resume_runtime(&self) {
        self.mode_runtime().activate();
    }

    fn retire_runtime(&self) {
        self.mode_runtime().suspend();
    }
}

/// The interpretation runtime is a buffer fact; demand changes use one shared
/// lifecycle for provisional preview providers.
pub(super) trait PreviewDemand: Highlighting {
    fn preview_runtime(&self) -> &runtime::Runtime;
    fn suspend_preview_work(&mut self) {
        self.preview_runtime().suspend();
        self.pause_highlighting();
    }
    fn resume_preview_work(&mut self) {
        self.preview_runtime().activate();
        self.restart_highlighting();
    }
}

/// Foreground result preparation, excluding unrelated background discovery.
pub(super) trait InteractionReadiness {
    /// Foreground command/query execution, independent of layout and styling.
    fn interaction_task_pending(&self) -> bool {
        false
    }
    fn interaction_pending(&self) -> bool {
        false
    }
}

/// Shared state must still match the view used by an accepted frame.
pub(super) trait SharedFreshness {
    fn shared_fresh(&self) -> bool {
        true
    }
}

/// Capture a worker-built facade of the same buffer interpretation.
pub(super) trait WindowRestore {
    fn capture_return_window(&mut self) -> super::navigation::WindowPreparation;
}

/// Optional tree-label publication owned by the displayed window.
pub(super) trait TreeLabelReadiness {
    fn tree_label_result_ready(&self) -> bool {
        false
    }
    fn poll_tree_labels(&mut self) -> bool {
        false
    }
}

/// Everything a picker preview asks of a view.
pub(super) trait PreviewView:
    WindowRestore
    + TreeLabelReadiness
    + LinkHover
    + StyledRows
    + InteractionReadiness
    + SharedFreshness
    + super::modeline::ModelineData
    + super::point_information::PointInformation
    + PickerPanel
    + Fit
    + LandOnMark
    + BufferMarks
    + PreviewDemand
    + super::window::WindowInput
    + super::preview_point::PreviewPoint
{
}

impl<
    T: WindowRestore
        + TreeLabelReadiness
        + LinkHover
        + StyledRows
        + InteractionReadiness
        + SharedFreshness
        + super::modeline::ModelineData
        + super::point_information::PointInformation
        + PickerPanel
        + Fit
        + LandOnMark
        + BufferMarks
        + PreviewDemand
        + super::window::WindowInput
        + super::preview_point::PreviewPoint,
> PreviewView for T
{
}

#[cfg(test)]
mod tests;

pub(super) const NO_OUTLINE: &str = "No outline for this file";

/// Writes the outline notice into the view's echo slot; false when there is none.
pub(super) fn outline_notice(message: Option<String>, echo: &mut Option<Echo>) -> bool {
    let Some(message) = message else {
        return false;
    };
    *echo = Some(message.into());
    true
}

/// Parked windows only; selected callers must use their dirty-bit admissions.
pub(super) trait ViewWork {
    /// Poll parked work without selected-window dirty-bit admissions.
    fn poll_background(&mut self, interval: Duration) -> bool;
    /// Check parked work; Buffer adds the document's partial-stage check.
    fn waiting_background(&self, accept_provisional: bool) -> bool;
}

/// Optional embedded-code and staged document work, admitted by the frame.
pub(super) trait EmbeddedCodeWork {
    fn stage_requested(&self, include_drop: bool) -> bool;
    fn geometry_hold(&self) -> bool;
    fn code_waiting(&self) -> bool;
    fn code_or_search_pending(&self) -> bool;
    fn prefetch_code_row(&mut self) -> bool;
}

/// What a view's body mouse handler did: whether the window repaints and
/// whether a pressed point may become its cursor stop.
pub(super) struct BodyMouse {
    pub(super) redraw: bool,
    pub(super) stop: bool,
}

/// Capabilities used by the selected-window event loop.
pub(super) trait SelectedView:
    WindowPaint
    + ViewWork
    + PreviewView
    + EchoOwner
    + BufferFacts
    + ModeRuntimeOwner
    + HeaderAccess
    + super::motion::PointMotion
    + super::motion::CursorWindow
    + super::window::CompanionView
    + PresentedLinks
    + LineLinks
    + StorePoint
    + super::selectable::Selectable
    + super::PositionData
    + CommandEffects
    + FoldDepth
{
    fn echo_message(&self) -> Option<(&str, EchoKind)>;

    /// The entry controller owned by this view, if it has one.
    fn entry_window(&mut self) -> Option<&mut EntryWindow> {
        None
    }

    /// Optional buffer-local literal wrapping policy; rendered documents have none.
    fn line_wrap_owner(&mut self) -> Option<&mut dyn LineWrapOwner> {
        None
    }

    fn embedded_code_work(&mut self) -> Option<&mut dyn EmbeddedCodeWork> {
        None
    }
    fn outline_unavailable(&self) -> Option<&str>;
    fn claim_diagnostics(&self) -> Option<&[String]>;
    fn scroll_body_enabled(&self) -> bool;
    /// Bind this view to the spelling its window visits.
    fn visit_as(&mut self, visit: &Path);
    /// Whether this window is narrowed; partial zoom belongs to navigation.
    fn window_narrowed(&self, partial_zoom: bool) -> bool;
    fn selected_input_mode(&self) -> Option<Mode>;
    /// The window keymap mode, including tree and entry focus.
    fn window_key_mode(&self) -> Option<Mode> {
        self.selected_input_mode()
    }
    fn selected_search_command(
        &mut self,
        command: Option<super::keymap::Command>,
        key: Option<crossterm::event::KeyEvent>,
        paste: Option<&str>,
    ) -> bool;
    fn selected_named_command(&mut self, command: super::keymap::Command) -> bool;
    /// The prepared action at a presented source byte, by producer id.
    fn prepared_action_id(&self, _byte: usize) -> Option<u32> {
        None
    }
    /// The named command a button action at `byte` runs.
    fn prepared_button(
        &self,
        _byte: usize,
        _registry: &super::keymap::registry::Registry,
    ) -> Option<super::keymap::Command> {
        None
    }
    /// Open the inspection of the action at `byte`; true when it shows.
    fn inspect_action_at(&mut self, _byte: usize) -> bool {
        false
    }
    /// A preview replaces the window's body, so presses there are its own.
    fn viewport_preview_shown(&self) -> bool {
        false
    }
    fn explicit_preview(&self) -> bool {
        false
    }
    fn close_explicit_preview(&mut self) -> bool {
        false
    }
    /// A press is a position too: the hover follows it before a link opens.
    fn press_hover(
        &mut self,
        mouse: crossterm::event::MouseEvent,
        layout: super::window::FrameLayout,
        target: super::window::MouseTarget,
    ) {
        self.hover_link(mouse, layout, target);
    }
    /// The view's own handling of a body mouse event that the shared path
    /// (prepared actions, preview closing, links) left alone.
    fn body_mouse(
        &mut self,
        mouse: crossterm::event::MouseEvent,
        layout: super::window::FrameLayout,
        target: super::window::MouseTarget,
        point: Option<super::motion::VisualPoint>,
    ) -> BodyMouse;
    fn link_flash(&self) -> &Option<super::pulse::LinkPulse>;
    fn link_flash_mut(&mut self) -> &mut Option<super::pulse::LinkPulse>;
    fn link_flash_deadline(&self) -> Option<Instant> {
        self.link_flash()
            .as_ref()
            .map(super::pulse::LinkPulse::next_deadline)
    }
    fn expire_link_flash(&mut self, now: Instant) -> bool {
        super::pulse::tick(self.link_flash_mut(), now)
    }
}

/// Read-only command capture and scalar operations on the existing window.
/// The shared executor owns ordering, validation, cancellation and publication.
pub(super) trait CommandEffects {
    /// Rendered text for an already captured region, through the shared collector.
    fn command_region_text(
        &mut self,
        _range: Range<usize>,
        _visible: bool,
    ) -> Result<String, String> {
        Err("This buffer has no rendered text".to_owned())
    }

    /// Shared buffer mark authority; entry-only windows have no text mark.
    fn region_marks(&self) -> Option<&MarkRing<Mark>> {
        None
    }
    #[cfg(all(feature = "ext", test))]
    fn command_fold_keys(&self) -> Vec<usize>;
    #[cfg(feature = "ext")]
    fn command_outline_generation(&self) -> u64 {
        0
    }
    #[cfg(feature = "ext")]
    fn command_witness(
        &self,
        _buffer: super::buffer_store::BufferId,
    ) -> Option<super::cell_map::Witness> {
        None
    }

    /// The source text and point a native command body reads, borrowed:
    /// the text, point's byte in it, and whether point sits after that byte.
    fn command_source(&self) -> Option<(&str, usize, bool)> {
        None
    }

    /// Accessible source boundaries, in the same coordinates as command point.
    fn command_accessible_range(&self) -> Option<Range<usize>> {
        self.command_source().map(|(text, _, _)| 0..text.len())
    }

    fn command_accepts_byte(&self, _byte: usize) -> bool {
        false
    }

    #[cfg(feature = "ext")]
    fn command_input(&self, _ticket: u64, _prefix: i32) -> Result<CommandInput, &'static str> {
        Err("This buffer has no command source snapshot")
    }

    fn command_mark(&self) -> Option<Mark> {
        None
    }

    fn push_mark_if_point_changed(&mut self, before: Option<Mark>) {
        if let Some(before) = before
            && self
                .command_mark()
                .is_some_and(|after| !after.same_location(&before))
        {
            self.push_mark(before);
        }
    }

    fn push_mark(&mut self, mark: Mark) {
        if let Some(marks) = self.region_marks() {
            marks.insert(mark);
        }
    }

    fn command_move(&mut self, _byte: usize, _after: bool) {}

    fn command_folds(&mut self, _assignments: &[pere_core::command_effect::FoldAssignment]) {}

    #[cfg(feature = "ext")]
    fn command_stage(
        &mut self,
        _effects: std::sync::Arc<pere_core::command_effect::Effects>,
    ) -> Option<super::preparation::StageSlot> {
        None
    }

    #[cfg(feature = "ext")]
    fn command_poll_stage(
        &mut self,
        _stage: &mut Option<super::preparation::StageSlot>,
    ) -> super::preparation::StageStep {
        super::preparation::StageStep::Failed
    }

    /// Called only on an entirely validated batch, or a private worker facade.
    /// Marks are returned for publication after the candidate is installed.
    fn command_apply(&mut self, effects: &pere_core::command_effect::Effects) -> Vec<Mark> {
        use pere_core::command_effect::Effect;
        let mut marks = Vec::new();
        for effect in &effects.effects {
            match *effect {
                Effect::MovePoint {
                    byte,
                    after,
                    push_mark,
                } => {
                    if push_mark && let Some(mark) = self.command_mark() {
                        marks.push(mark);
                    }
                    self.command_move(byte as usize, after);
                }
                Effect::SetFolds { first, count } => {
                    self.command_folds(&effects.folds[first as usize..(first + count) as usize]);
                }
                Effect::Message { .. } => {}
            }
        }
        marks
    }
}

#[cfg(feature = "ext")]
pub(super) type CommandInput = Box<
    dyn FnOnce(&crate::worker::WorkerPermit) -> Result<crate::ext::command::Snapshot, String>
        + Send,
>;

/// A literal line laid out for a window. Columns remain in the unwrapped
/// display space, so links and source positions use the same map after reflow.
pub(super) struct LiteralRow {
    pub text: String,
    /// Plain row bytes to local raw-line bytes, proved during projection.
    pub positions: Vec<provenance::Run>,
    pub columns: std::ops::Range<usize>,
    pub continued: bool,
    /// Synthetic continuation padding; excluded from source and byte ranges.
    pub indent: usize,
    /// Global byte range in the projected line's plain text.
    pub plain_bytes: std::ops::Range<usize>,
    pub characters: std::ops::Range<usize>,
    /// Plain-to-canvas byte projection after ANSI and producer-hidden text
    /// are removed. Tabs retain one canvas byte while occupying plain cells.
    pub plain_canvas: Vec<PlainCanvasSpan>,
}

impl LiteralRow {
    /// Map an unwrapped display column into the padded row's canvas space.
    pub(super) fn local_column(&self, column: usize) -> usize {
        self.indent + column.saturating_sub(self.columns.start)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PlainCanvasSpan {
    pub plain: std::ops::Range<usize>,
    pub canvas: std::ops::Range<usize>,
}

impl PlainCanvasSpan {
    fn canvas_boundary(&self, byte: usize, after: bool) -> usize {
        if self.plain.len() == self.canvas.len() {
            self.canvas.start + byte.saturating_sub(self.plain.start)
        } else if after {
            self.canvas.end
        } else {
            self.canvas.start
        }
    }
}

fn plain_canvas_spans(
    glyphs: impl Iterator<Item = (std::ops::Range<usize>, std::ops::Range<usize>)>,
) -> Vec<PlainCanvasSpan> {
    let mut spans = Vec::new();
    plain_canvas_spans_into(&mut spans, glyphs);
    spans
}

/// Append the merged spans to `spans`, which the caller owns and may reuse.
fn plain_canvas_spans_into(
    spans: &mut Vec<PlainCanvasSpan>,
    glyphs: impl Iterator<Item = (std::ops::Range<usize>, std::ops::Range<usize>)>,
) {
    for (plain, canvas) in glyphs {
        if let Some(last) = spans.last_mut() {
            // Expanded tab cells share one byte in the clipped canvas input.
            if last.plain.end == plain.start && last.canvas == canvas {
                last.plain.end = plain.end;
                continue;
            }
            if last.plain.end == plain.start
                && last.canvas.end == canvas.start
                && last.plain.len() == last.canvas.len()
                && plain.len() == canvas.len()
            {
                last.plain.end = plain.end;
                last.canvas.end = canvas.end;
                continue;
            }
        }
        spans.push(PlainCanvasSpan { plain, canvas });
    }
}

/// Associate an omitted LF or CRLF with the final proved literal boundary.
/// The raw physical line supplies endings separately from display glyphs.
/// It runs on the last row's runs before they are copied out, so that copy
/// is exact and never grows afterwards.
fn prove_terminator(raw: &str, positions: &mut Vec<provenance::Run>, source_end: &mut usize) {
    let Some(body) = raw.strip_suffix('\n') else {
        return;
    };
    let body = body.trim_suffix('\r');
    let Some(last) = positions
        .last()
        .filter(|last| last.source.end == body.len())
    else {
        return;
    };
    let rendered = last.rendered.end;
    positions.push(Run {
        kind: Kind::Hidden,
        rendered: rendered..rendered,
        source: body.len()..raw.len(),
    });
    *source_end = raw.len();
}

/// Temporary geometry for one horizontal viewport and its adjacent chunks.
/// No buffer projection retains these per-glyph preparation records.
struct SliceBacking {
    text: String,
    glyphs: Vec<LiteralGlyph>,
    positions: Vec<provenance::Run>,
    states: Vec<(usize, String)>,
}

struct LiteralGlyph {
    bytes: std::ops::Range<usize>,
    plain: std::ops::Range<usize>,
    canvas: std::ops::Range<usize>,
    characters: usize,
    column: usize,
    width: usize,
}

pub(super) struct LiteralLine {
    pub rows: Vec<LiteralRow>,
    pub plain: String,
    pub(super) source_ends: Vec<usize>,
    /// Boxed so the common line, which never slices, carries one pointer.
    slice_backing: Option<Box<SliceBacking>>,
}

#[derive(Default)]
struct PlainBuilder {
    plain: String,
    column: usize,
    previous: char,
    last_start: usize,
    last_width: usize,
}

impl PlainBuilder {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            plain: String::with_capacity(capacity),
            previous: ' ',
            ..Self::default()
        }
    }

    fn push_tab(&mut self) -> (std::ops::Range<usize>, usize) {
        let start = self.plain.len();
        let column = self.column;
        let spaces = pere_text::tab_width(self.column);
        self.plain.extend(std::iter::repeat_n(' ', spaces));
        self.column += spaces;
        self.previous = ' ';
        self.last_start = self.plain.len().saturating_sub(1);
        self.last_width = 1;
        (start..self.plain.len(), column)
    }

    fn push_char(&mut self, ch: char) -> Option<(std::ops::Range<usize>, usize, bool)> {
        if ch.is_control() {
            return None;
        }
        let start = self.plain.len();
        let column = self.column;
        self.plain.push(ch);
        let width = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        let joined = width == 0 || continues_glyph(self.previous, ch);
        let has_previous = self.last_start < start;
        if joined && has_previous {
            self.column = self.column.saturating_sub(self.last_width)
                + visible_width(&self.plain[self.last_start..]);
            self.last_width = visible_width(&self.plain[self.last_start..]);
        } else {
            self.last_start = start;
            self.last_width = width;
            self.column += width;
        }
        self.previous = ch;
        Some((start..self.plain.len(), column, joined && has_previous))
    }
}

/// Reusable line measurement storage. It retains no source authority or rows.
#[derive(Default)]
pub(super) struct LiteralMeasureScratch {
    text: String,
    plain: PlainBuilder,
    glyphs: Vec<LiteralGlyph>,
    opportunities: Vec<super::line_layout::BreakOpportunity>,
}
impl LiteralMeasureScratch {
    fn reset(&mut self, bytes: usize) {
        self.text.clear();
        self.text.reserve(bytes);
        self.plain.plain.clear();
        self.plain.plain.reserve(bytes);
        self.plain.column = 0;
        self.plain.previous = ' ';
        self.plain.last_start = 0;
        self.plain.last_width = 0;
        self.glyphs.clear();
        self.opportunities.clear();
    }
}

/// Worker-owned reusable preparation storage. Results own their rows and never
/// borrow this workspace, so cancellation or the next line can safely reuse it.
#[derive(Default)]
struct LiteralProjectScratch {
    measure: LiteralMeasureScratch,
    positions: Vec<provenance::Run>,
    /// Per-line builders, copied out at exact length so a retained line holds
    /// no spare capacity; they keep their storage from line to line.
    rows: Vec<LiteralRow>,
    row_positions: Vec<provenance::Run>,
    canvas: Vec<PlainCanvasSpan>,
    source_ends: Vec<usize>,
}

#[derive(Clone, Copy)]
struct LiteralLayout<'a> {
    width: usize,
    options: super::line_layout::WrapOptions,
    wrapper: &'a dyn super::line_layout::LineWrapper,
    retain_slicing: bool,
}

/// One preparation job's fixed line policy and reusable transient storage.
/// Returned lines have no borrow of this owner or source authority of their own
/// beyond the producer runs validated by the shared projector.
pub(super) struct LiteralProjector {
    layout: LiteralLayout<'static>,
    scratch: LiteralProjectScratch,
}

impl LiteralProjector {
    pub(super) fn new(
        width: usize,
        options: super::line_layout::WrapOptions,
        wrapped: bool,
    ) -> Self {
        let options = if wrapped {
            options
        } else {
            super::line_layout::WrapOptions::CHARACTER
        };
        Self {
            layout: LiteralLayout {
                width: if wrapped { width } else { 128 },
                options,
                wrapper: options.wrapper(),
                retain_slicing: false,
            },
            scratch: LiteralProjectScratch::default(),
        }
    }

    pub(super) fn project_source_checked(
        &mut self,
        styled: &str,
        source: LiteralSource<'_>,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<LiteralLine, String> {
        LiteralLine::project_with_scratch::<true, true>(
            styled,
            Some(source),
            self.layout,
            &mut self.scratch,
            &mut check,
        )
    }
}

fn measure_literal<'a, const CHECKED: bool, const MAPPED: bool, const HIDDEN: bool>(
    styled: &str,
    source: Option<LiteralSource<'a>>,
    scratch: &mut LiteralMeasureScratch,
    positions: &mut Vec<provenance::Run>,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<Option<LiteralEvidence<'a>>, String> {
    scratch.reset(styled.len());
    let LiteralMeasureScratch {
        text,
        plain,
        glyphs,
        opportunities,
    } = scratch;
    let mut evidence = source
        .map(|source| LiteralEvidence::new(source, check))
        .transpose()?;
    let mut canvas_bytes = 0;
    let mut chars = styled
        .trim_end_matches(['\r', '\n'])
        .char_indices()
        .peekable();
    let mut pending = 0;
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
            let (span, column) = plain.push_tab();
            let canvas = canvas_bytes..canvas_bytes + 1;
            canvas_bytes += 1;
            for byte in span.clone() {
                text.push(' ');
                glyphs.push(LiteralGlyph {
                    bytes: pending..text.len(),
                    plain: byte..byte + 1,
                    canvas: canvas.clone(),
                    characters: 1,
                    column: column + byte - span.start,
                    width: 1,
                });
                pending = text.len();
            }
            if MAPPED {
                evidence
                    .as_mut()
                    .expect("mapped source evidence")
                    .record::<HIDDEN>(ch, span, true, positions, check)?;
            }
            continue;
        }
        if ch.is_control() {
            if MAPPED {
                evidence.as_mut().expect("mapped source evidence").valid = false;
            }
            continue;
        }
        text.push(ch);
        let (span, column, joined) = plain.push_char(ch).expect("visible character");
        let canvas_start = canvas_bytes;
        canvas_bytes += ch.len_utf8();
        if MAPPED {
            evidence
                .as_mut()
                .expect("mapped source evidence")
                .record::<HIDDEN>(ch, span.clone(), false, positions, check)?;
        }
        if joined && let Some(last) = glyphs.last_mut() {
            last.bytes.end = text.len();
            last.plain.end = span.end;
            last.canvas.end = canvas_bytes;
            last.characters += 1;
            let new_width = visible_width(&text[last.bytes.clone()]);
            last.width = new_width;
            pending = text.len();
            continue;
        }
        let size = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        glyphs.push(LiteralGlyph {
            bytes: pending..text.len(),
            plain: span,
            canvas: canvas_start..canvas_bytes,
            characters: 1,
            column,
            width: size,
        });
        pending = text.len();
    }
    if let Some(last) = glyphs.last_mut() {
        last.bytes.end = text.len();
    }
    if HIDDEN && let Some(evidence) = evidence.as_mut() {
        evidence.skip_hidden(plain.plain.len(), positions, check)?;
    }
    if evidence
        .as_ref()
        .is_none_or(|evidence| !evidence.complete())
    {
        positions.clear();
    }
    let mut seen_word = false;
    opportunities.reserve(glyphs.len());
    for (index, glyph) in glyphs.iter().enumerate() {
        if CHECKED && index % 4096 == 0 {
            check()?;
        }
        let whitespace = plain.plain[glyph.plain.clone()]
            .chars()
            .all(char::is_whitespace);
        let word_end = whitespace && seen_word;
        seen_word |= !whitespace;
        opportunities.push(super::line_layout::BreakOpportunity {
            word_end,
            byte_end: glyph.plain.end,
        });
    }
    Ok(evidence)
}

struct LiteralBreak {
    first: usize,
    end: usize,
    indent: usize,
    oversized: bool,
}

/// The one measured break policy for literal rows.
struct LiteralBreaks<'a> {
    glyphs: &'a [LiteralGlyph],
    plain: &'a str,
    opportunities: &'a [super::line_layout::BreakOpportunity],
    width: usize,
    columns: usize,
    continuation_indent: usize,
    first: usize,
    wrapper: &'a dyn super::line_layout::LineWrapper,
}
impl<'a> LiteralBreaks<'a> {
    fn new(
        glyphs: &'a [LiteralGlyph],
        plain: &'a str,
        opportunities: &'a [super::line_layout::BreakOpportunity],
        width: usize,
        columns: usize,
        options: super::line_layout::WrapOptions,
        wrapper: &'a dyn super::line_layout::LineWrapper,
    ) -> Self {
        let leading = plain.chars().take_while(|ch| *ch == ' ').count();
        Self {
            glyphs,
            plain,
            opportunities,
            width,
            columns,
            continuation_indent: options.continuation_indent(leading, width),
            first: 0,
            wrapper,
        }
    }
    fn next<const CHECKED: bool>(
        &mut self,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Option<LiteralBreak>, String> {
        let first = self.first;
        if first >= self.glyphs.len() {
            return Ok(None);
        }
        if CHECKED {
            check()?;
        }
        let start_column = self.glyphs[first].column;
        let indent = if first == 0 {
            0
        } else {
            self.continuation_indent
        };
        let available = self.width.saturating_sub(indent);
        let continued = self.columns - start_column > available;
        let limit = if continued {
            available.saturating_sub(1)
        } else {
            available
        }
        .max(1);
        let mut end = first;
        while end < self.glyphs.len()
            && self.glyphs[end].column + self.glyphs[end].width - start_column <= limit
        {
            if CHECKED && end.is_multiple_of(4096) {
                check()?;
            }
            end += 1;
        }
        let oversized = end == first;
        if oversized {
            end += 1;
        } else if continued {
            end = self
                .wrapper
                .break_at(self.plain, self.opportunities, first, end)
                .clamp(first + 1, end);
        }
        self.first = end;
        Ok(Some(LiteralBreak {
            first,
            end,
            indent,
            oversized,
        }))
    }
}

impl LiteralLine {
    pub(super) fn row(&self, part: usize) -> Option<&LiteralRow> {
        self.rows.get(part)
    }

    /// Plain displayed text shared by wrapped and clipped literal producers.
    /// It applies the same ANSI, tab, control and Unicode-width rules as the
    /// row projector without allocating wrap geometry or source runs.
    pub(super) fn plain_text(styled: &str) -> String {
        let styled = styled.trim_end_matches(['\r', '\n']);
        let mut builder = PlainBuilder::with_capacity(styled.len());
        let mut at = 0usize;
        while at < styled.len() {
            let ch = styled[at..].chars().next().unwrap();
            if ch == '\x1b' {
                let end = pere_text::escape_end(styled.as_bytes(), at);
                at = end.max(at + ch.len_utf8());
                continue;
            }
            at += ch.len_utf8();
            if ch == '\t' {
                builder.push_tab();
                continue;
            }
            builder.push_char(ch);
        }
        builder.plain
    }

    /// Map a projected byte boundary to source only when a visible producer
    /// run proves it. Hidden syntax never supplies a landing point.
    pub(super) fn source_boundary(&self, byte: usize, affinity: Affinity) -> Option<usize> {
        if !self.plain.is_char_boundary(byte) {
            return None;
        }
        let row_index = match affinity {
            Affinity::Before => self
                .rows
                .partition_point(|row| row.plain_bytes.end <= byte)
                .min(self.rows.len().saturating_sub(1)),
            Affinity::After => self
                .rows
                .partition_point(|row| row.plain_bytes.start < byte)
                .saturating_sub(1),
        };
        let row = self.row(row_index)?;
        let rendered = byte.checked_sub(row.plain_bytes.start)?;
        let usable = |run: &&provenance::Run| {
            run.kind != Kind::Hidden
                && run.kind != Kind::Appearance
                && run.kind != Kind::Decoration
                && !run.rendered.is_empty()
        };
        let edge = row.positions.iter().find(|run| {
            usable(run)
                && match affinity {
                    Affinity::Before => run.rendered.start == rendered,
                    Affinity::After => run.rendered.end == rendered,
                }
        });
        let containing = row.positions.iter().find(|run| {
            usable(run) && run.rendered.start < rendered && rendered < run.rendered.end
        });
        let run = edge.or(containing).or_else(|| {
            row.positions.iter().find(|run| {
                run.kind == Kind::Copied
                    && run.rendered.is_empty()
                    && run.source.is_empty()
                    && run.rendered.start == rendered
            })
        })?;
        Some(run.boundary(rendered, affinity == Affinity::After))
    }

    pub(super) fn canvas_span_for_plain(&self, start: usize, end: usize) -> Option<(usize, usize)> {
        if start >= end || !self.plain.is_char_boundary(start) || !self.plain.is_char_boundary(end)
        {
            return None;
        }
        let map_boundary = |byte, after: bool| {
            let row = if after {
                self.rows
                    .partition_point(|row| row.plain_bytes.start < byte)
                    .checked_sub(1)?
            } else {
                self.rows.partition_point(|row| row.plain_bytes.end <= byte)
            };
            let row = self.row(row)?;
            let span = if after {
                row.plain_canvas
                    .partition_point(|span| span.plain.start < byte)
                    .checked_sub(1)?
            } else {
                row.plain_canvas
                    .partition_point(|span| span.plain.end <= byte)
            };
            row.plain_canvas
                .get(span)
                .map(|span| span.canvas_boundary(byte, after))
        };
        Some((map_boundary(start, false)?, map_boundary(end, true)?))
    }

    pub(super) fn plain_boundary_for_source(
        &self,
        byte: usize,
        affinity: Affinity,
    ) -> Option<usize> {
        let row = self.rows.get(self.row_for_raw_byte(byte, affinity)?)?;
        let run = match affinity {
            Affinity::Before => row.positions.iter().find(|run| {
                (run.kind == Kind::Copied && run.source.start <= byte && byte < run.source.end)
                    || (run.kind == Kind::Replacement && byte == run.source.start)
            }),
            Affinity::After => row.positions.iter().rev().find(|run| {
                (run.kind == Kind::Copied && run.source.start < byte && byte <= run.source.end)
                    || (run.kind == Kind::Replacement && byte == run.source.end)
            }),
        }?;
        let rendered = match run.kind {
            Kind::Copied => run.rendered.start + byte - run.source.start,
            Kind::Replacement => match affinity {
                Affinity::Before => run.rendered.start,
                Affinity::After => run.rendered.end,
            },
            _ => return None,
        };
        row.plain_bytes.start.checked_add(rendered)
    }
}

/// Sequential evidence over byte-preserving sanitation. A C1 character may
/// become two ASCII characters; both pieces retain its complete raw endpoints.
/// A literal producer's immutable source and explicit byte omissions. Hidden
/// spans are sorted, disjoint scalar boundaries in the byte-preserving display.
#[derive(Clone, Copy)]
pub(super) struct LiteralSource<'a> {
    pub raw: &'a str,
    pub display: &'a str,
    pub hidden: &'a [std::ops::Range<usize>],
}

impl<'a> From<(&'a str, &'a str)> for LiteralSource<'a> {
    fn from((raw, display): (&'a str, &'a str)) -> Self {
        Self {
            raw,
            display,
            hidden: &[],
        }
    }
}

struct LiteralEvidence<'a> {
    raw: &'a str,
    display: &'a str,
    raw_chars: std::str::CharIndices<'a>,
    raw_base: usize,
    hidden: &'a [std::ops::Range<usize>],
    hidden_at: usize,
    current: Option<(usize, char)>,
    at: usize,
    valid: bool,
}

impl<'a> LiteralEvidence<'a> {
    fn new(
        source: LiteralSource<'a>,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        let LiteralSource {
            raw,
            display,
            hidden,
        } = source;
        let trim = |text: &'a str| {
            text.strip_suffix('\n')
                .map_or(text, |text| text.trim_suffix('\r'))
        };
        let raw = trim(raw);
        let display = trim(display);
        let mut end = 0;
        let mut valid = raw.len() == display.len();
        for (index, range) in hidden.iter().enumerate() {
            if index % 4096 == 0 {
                check()?;
            }
            valid &= end <= range.start
                && range.start < range.end
                && range.end <= display.len()
                && raw.is_char_boundary(range.start)
                && raw.is_char_boundary(range.end)
                && display.is_char_boundary(range.start)
                && display.is_char_boundary(range.end);
            end = range.end;
            if !valid {
                break;
            }
        }
        Ok(Self {
            raw,
            display,
            raw_chars: raw.char_indices(),
            raw_base: 0,
            hidden,
            hidden_at: 0,
            current: None,
            at: 0,
            valid,
        })
    }
    fn complete(&self) -> bool {
        self.valid && self.at == self.display.len() && self.hidden_at == self.hidden.len()
    }

    fn skip_hidden(
        &mut self,
        rendered: usize,
        output: &mut Vec<provenance::Run>,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        if !self.valid {
            return Ok(());
        }
        while let Some(range) = self.hidden.get(self.hidden_at) {
            if range.start > self.at {
                break;
            }
            if range.start != self.at {
                self.valid = false;
                return Ok(());
            }
            if self.hidden_at.is_multiple_of(4096) {
                check()?;
            }
            provenance::push(
                output,
                provenance::Run {
                    kind: provenance::Kind::Hidden,
                    rendered: rendered..rendered,
                    source: range.clone(),
                },
            );
            self.at = range.end;
            self.raw_base = range.end;
            self.raw_chars = self.raw[range.end..].char_indices();
            self.current = None;
            self.hidden_at += 1;
        }
        Ok(())
    }

    fn record<const HIDDEN: bool>(
        &mut self,
        ch: char,
        rendered: std::ops::Range<usize>,
        expanded: bool,
        output: &mut Vec<provenance::Run>,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        if HIDDEN {
            self.skip_hidden(rendered.start, output, check)?;
        }
        if !self.valid {
            return Ok(());
        }
        if self
            .display
            .get(self.at..)
            .and_then(|text| text.chars().next())
            != Some(ch)
        {
            self.valid = false;
            return Ok(());
        }
        while self
            .current
            .is_none_or(|(start, ch)| start + ch.len_utf8() <= self.at)
        {
            self.current = self
                .raw_chars
                .next()
                .map(|(at, ch)| (self.raw_base + at, ch));
            if self.current.is_none() {
                self.valid = false;
                return Ok(());
            }
        }
        let (start, raw_ch) = self.current.expect("raw character covers display byte");
        let end = start + raw_ch.len_utf8();
        if raw_ch != ch {
            let changed = pere_text::unsafe_control(self.raw.as_bytes(), start);
            let proved = match changed {
                1 | 2 => ch == '?',
                3 => ch == '\u{fffd}' && self.at == start,
                _ => false,
            };
            if !proved {
                self.valid = false;
                return Ok(());
            }
        }
        let copied = !expanded && start == self.at && raw_ch == ch;
        self.at += ch.len_utf8();
        if self.at > end {
            self.valid = false;
            return Ok(());
        }
        provenance::push(
            output,
            provenance::Run {
                kind: if copied {
                    provenance::Kind::Copied
                } else {
                    provenance::Kind::Replacement
                },
                rendered,
                source: start..end,
            },
        );
        Ok(())
    }
}

impl LiteralLine {
    pub(super) fn project(styled: &str, width: usize) -> Self {
        Self::project_inner::<false, false>(
            styled,
            width,
            None,
            super::line_layout::WrapOptions::CHARACTER,
            super::line_layout::WrapOptions::CHARACTER.wrapper(),
            false,
            &mut || Ok(()),
        )
        .expect("unchecked literal projection")
    }

    /// Styling may insert SGR, but every visible byte must still match the
    /// canonical byte-preserving display line. Transformed labels stay gaps.
    #[cfg(test)]
    pub(super) fn project_with_source(
        styled: &str,
        width: usize,
        raw: &str,
        display: &str,
    ) -> Self {
        Self::project_inner::<false, true>(
            styled,
            width,
            Some((raw, display).into()),
            super::line_layout::WrapOptions::CHARACTER,
            super::line_layout::WrapOptions::CHARACTER.wrapper(),
            false,
            &mut || Ok(()),
        )
        .expect("unchecked literal projection")
    }

    #[cfg(test)]
    pub(super) fn project_with_source_checked(
        styled: &str,
        width: usize,
        raw: &str,
        display: &str,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        Self::project_with_options_checked(
            styled,
            width,
            raw,
            display,
            super::line_layout::WrapOptions::CHARACTER,
            &mut check,
        )
    }

    #[cfg(test)]
    pub(super) fn project_with_options_checked(
        styled: &str,
        width: usize,
        raw: &str,
        display: &str,
        options: super::line_layout::WrapOptions,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        Self::project_source_with_options_checked(
            styled,
            width,
            (raw, display).into(),
            options,
            &mut check,
        )
    }

    /// Test oracle for [`LiteralProjector`], which owns production policy.
    #[cfg(test)]
    pub(super) fn project_source_with_options_checked(
        styled: &str,
        width: usize,
        source: LiteralSource<'_>,
        options: super::line_layout::WrapOptions,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        Self::project_inner::<true, true>(
            styled,
            width,
            Some(source),
            options,
            options.wrapper(),
            false,
            &mut check,
        )
    }

    /// A caller may replace breaking policy without replacing source proof or
    /// projection. The strategy receives only already measured glyph boundaries.
    #[cfg(test)]
    pub(super) fn project_with_wrapper_checked(
        styled: &str,
        width: usize,
        source: (&str, &str),
        options: super::line_layout::WrapOptions,
        wrapper: &dyn super::line_layout::LineWrapper,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        Self::project_inner::<true, true>(
            styled,
            width,
            Some(source.into()),
            options,
            wrapper,
            false,
            &mut check,
        )
    }

    /// Prepare source glyphs and bounded style checkpoints for horizontal
    /// slices. The fixed chunk width bounds prefix style replay when panning.
    #[cfg(test)]
    pub(super) fn project_for_slicing_checked(
        styled: &str,
        raw: &str,
        display: &str,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        Self::project_source_for_slicing_checked(styled, (raw, display).into(), &mut check)
    }

    /// Test oracle for [`LiteralProjector`], which owns production policy.
    #[cfg(test)]
    pub(super) fn project_source_for_slicing_checked(
        styled: &str,
        source: LiteralSource<'_>,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        let options = super::line_layout::WrapOptions::CHARACTER;
        Self::project_inner::<true, true>(
            styled,
            128,
            Some(source),
            options,
            options.wrapper(),
            false,
            &mut check,
        )
    }

    fn project_inner<const CHECKED: bool, const MAPPED: bool>(
        styled: &str,
        width: usize,
        source: Option<LiteralSource<'_>>,
        options: super::line_layout::WrapOptions,
        wrapper: &dyn super::line_layout::LineWrapper,
        retain_slicing: bool,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        Self::project_with_scratch::<CHECKED, MAPPED>(
            styled,
            source,
            LiteralLayout {
                width,
                options,
                wrapper,
                retain_slicing,
            },
            &mut LiteralProjectScratch::default(),
            check,
        )
    }

    fn project_with_scratch<const CHECKED: bool, const MAPPED: bool>(
        styled: &str,
        source: Option<LiteralSource<'_>>,
        layout: LiteralLayout<'_>,
        scratch: &mut LiteralProjectScratch,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        if source.is_some_and(|source| !source.hidden.is_empty()) {
            Self::project_inner_policy::<CHECKED, MAPPED, true>(
                styled, source, layout, scratch, check,
            )
        } else {
            Self::project_inner_policy::<CHECKED, MAPPED, false>(
                styled, source, layout, scratch, check,
            )
        }
    }

    fn project_inner_policy<const CHECKED: bool, const MAPPED: bool, const HIDDEN: bool>(
        styled: &str,
        source: Option<LiteralSource<'_>>,
        layout: LiteralLayout<'_>,
        scratch: &mut LiteralProjectScratch,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        let LiteralLayout {
            width,
            options,
            wrapper,
            retain_slicing,
        } = layout;
        scratch.positions.clear();
        let evidence = measure_literal::<CHECKED, MAPPED, HIDDEN>(
            styled,
            source,
            &mut scratch.measure,
            &mut scratch.positions,
            check,
        )?;
        let LiteralProjectScratch {
            measure,
            positions,
            rows,
            row_positions,
            canvas,
            source_ends,
        } = scratch;
        rows.clear();
        source_ends.clear();
        let LiteralMeasureScratch {
            text,
            plain,
            glyphs,
            opportunities,
        } = measure;
        let columns = plain.column;
        let mut result = Self {
            rows: Vec::new(),
            plain: std::mem::take(&mut plain.plain),
            source_ends: Vec::new(),
            slice_backing: None,
        };
        let mut slice_states = Vec::new();
        let mut character = 0;
        let mut state = super::canvas::SgrState::default();
        let mut breaks = LiteralBreaks::new(
            glyphs,
            &result.plain,
            opportunities,
            width,
            columns,
            options,
            wrapper,
        );
        while let Some(LiteralBreak {
            first,
            end,
            indent,
            oversized,
        }) = breaks.next::<CHECKED>(check)?
        {
            if retain_slicing {
                slice_states.push((first, state.prefix().to_owned()));
            }
            let start_column = glyphs[first].column;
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
            row_positions.clear();
            if oversized {
                if let Some(evidence) = &evidence
                    && evidence.complete()
                {
                    let first_run =
                        positions.partition_point(|run| run.rendered.end <= window.start);
                    let overlapping = positions[first_run..]
                        .iter()
                        .take_while(|run| run.rendered.start < window.end);
                    let mut span: Option<std::ops::Range<usize>> = None;
                    for run in overlapping {
                        let source = run.source_slice(
                            run.rendered.start.max(window.start)..run.rendered.end.min(window.end),
                        );
                        span = Some(span.map_or(source.clone(), |span| {
                            span.start.min(source.start)..span.end.max(source.end)
                        }));
                    }
                    if let Some(source) = span {
                        provenance::push(
                            row_positions,
                            provenance::Run {
                                kind: provenance::Kind::Replacement,
                                rendered: 0.."�".len(),
                                source,
                            },
                        );
                    }
                }
            } else if MAPPED {
                provenance::compose(
                    row_positions,
                    &[provenance::Run {
                        kind: provenance::Kind::Copied,
                        rendered: 0..window.len(),
                        source: window,
                    }],
                    positions,
                );
            }
            if MAPPED && evidence.as_ref().is_some_and(LiteralEvidence::complete) {
                source_ends.push(row_positions.last().map_or_default(|run| run.source.end));
            }
            let last_row = end >= glyphs.len();
            if last_row
                && MAPPED
                && let Some(source) = source
                && source_ends.len() == rows.len() + 1
                && let Some(end) = source_ends.last_mut()
            {
                prove_terminator(source.raw, row_positions, end);
            }
            canvas.clear();
            plain_canvas_spans_into(
                canvas,
                glyphs[first..end]
                    .iter()
                    .map(|glyph| (glyph.plain.clone(), glyph.canvas.clone())),
            );
            rows.push(LiteralRow {
                text: row,
                positions: row_positions.clone(),
                columns: start_column..glyphs[end - 1].column + glyphs[end - 1].width,
                continued: end < glyphs.len(),
                indent,
                plain_bytes: glyphs[first].plain.start..glyphs[end - 1].plain.end,
                characters: character..character_end,
                plain_canvas: canvas.clone(),
            });
            character = character_end;
        }
        if rows.is_empty() {
            if evidence
                .as_ref()
                .is_some_and(|evidence| evidence.complete() && evidence.raw.is_empty())
            {
                positions.push(provenance::Run {
                    kind: provenance::Kind::Copied,
                    rendered: 0..0,
                    source: 0..0,
                });
            }
            if MAPPED && evidence.as_ref().is_some_and(LiteralEvidence::complete) {
                source_ends.push(positions.last().map_or_default(|run| run.source.end));
            }
            row_positions.clear();
            row_positions.extend_from_slice(positions);
            if MAPPED
                && let Some(source) = source
                && source_ends.len() == 1
                && let Some(end) = source_ends.last_mut()
            {
                prove_terminator(source.raw, row_positions, end);
            }
            rows.push(LiteralRow {
                text: text.clone(),
                positions: row_positions.clone(),
                columns: 0..0,
                continued: false,
                indent: 0,
                plain_bytes: 0..0,
                characters: 0..0,
                plain_canvas: Vec::new(),
            });
        }
        result.rows.reserve_exact(rows.len());
        for row in rows.drain(..) {
            result.rows.push(row);
        }
        result.source_ends = source_ends.clone();
        if CHECKED {
            check()?;
        }
        if retain_slicing {
            result.slice_backing = Some(Box::new(SliceBacking {
                text: std::mem::take(text),
                glyphs: std::mem::take(glyphs),
                positions: std::mem::take(positions),
                states: slice_states,
            }));
        }
        Ok(result)
    }

    /// Width in the original, unwrapped display-column space.
    pub(super) fn display_columns(&self) -> usize {
        self.rows.last().map_or_default(|row| row.columns.end)
    }

    /// Resolve an exact raw byte through cached producer records and glyph
    /// geometry; no source-line prefix is decoded during cursor reveal.
    pub(super) fn column_for_raw_byte(&self, byte: usize, affinity: Affinity) -> Option<usize> {
        if self
            .rows
            .last()
            .and_then(|row| row.positions.last())
            .is_some_and(|run| {
                run.kind == provenance::Kind::Hidden
                    && run.source.start <= byte
                    && byte <= run.source.end
            })
            || self.rows.last().is_some_and(|row| {
                row.positions.iter().any(|run| {
                    run.kind == provenance::Kind::Copied
                        && run.source.end == byte
                        && run.rendered.end == row.plain_bytes.len()
                })
            })
            || (self.plain.is_empty() && byte == 0 && !self.rows[0].positions.is_empty())
        {
            return Some(self.display_columns());
        }
        let plain = self.plain_boundary_for_source(byte, affinity)?;
        let row = &self.rows[self.row_for_raw_byte(byte, affinity)?];
        let prefix = self.plain.get(row.plain_bytes.start..plain)?;
        Some(row.columns.start + visible_width(prefix))
    }

    /// Materialize one bounded horizontal viewport from prepared geometry.
    /// Partial edge glyphs are omitted, with explicit left padding when a wide
    /// glyph crossed the requested origin. Padding never supplies source proof.
    pub(super) fn slice_columns(&self, from: usize, width: usize) -> LiteralRow {
        let Some(backing) = self.slice_backing.as_ref() else {
            return self.slice_chunks(from, width);
        };
        let first = backing.glyphs.partition_point(|glyph| glyph.column < from);
        let right = from.saturating_add(width);
        let end = backing
            .glyphs
            .partition_point(|glyph| glyph.column.saturating_add(glyph.width) <= right);
        if first >= end {
            let byte = backing
                .glyphs
                .get(first)
                .map_or(self.plain.len(), |glyph| glyph.plain.start);
            return LiteralRow {
                text: String::new(),
                positions: if self.plain.is_empty() {
                    self.rows[0].positions.clone()
                } else {
                    Vec::new()
                },
                columns: from..from,
                continued: from < self.display_columns(),
                indent: 0,
                plain_bytes: byte..byte,
                characters: 0..0,
                plain_canvas: Vec::new(),
            };
        }
        let state_index = backing
            .states
            .partition_point(|(index, _)| *index <= first)
            .saturating_sub(1);
        let (state_first, prefix) = &backing.states[state_index];
        let mut state = super::canvas::SgrState::default();
        state.update_text(prefix);
        state.update_text(
            &backing.text
                [backing.glyphs[*state_first].bytes.start..backing.glyphs[first].bytes.start],
        );
        let bytes = backing.glyphs[first].bytes.start..backing.glyphs[end - 1].bytes.end;
        let mut text = String::with_capacity(state.prefix().len() + bytes.len() + 4);
        text.push_str(state.prefix());
        text.push_str(&backing.text[bytes]);
        text.push_str("\x1b[0m");
        let plain_bytes = backing.glyphs[first].plain.start..backing.glyphs[end - 1].plain.end;
        let first_run = backing
            .positions
            .partition_point(|run| run.rendered.end <= plain_bytes.start);
        let last_run = backing
            .positions
            .partition_point(|run| run.rendered.start < plain_bytes.end);
        let mut positions = Vec::new();
        provenance::compose(
            &mut positions,
            &[provenance::Run {
                kind: provenance::Kind::Copied,
                rendered: 0..plain_bytes.len(),
                source: plain_bytes.clone(),
            }],
            &backing.positions[first_run..last_run],
        );
        if plain_bytes.end == self.plain.len()
            && let Some(terminator) = self
                .rows
                .last()
                .and_then(|row| row.positions.last())
                .filter(|run| run.kind == provenance::Kind::Hidden)
        {
            let mut terminator = terminator.clone();
            terminator.rendered = plain_bytes.len()..plain_bytes.len();
            positions.push(terminator);
        }
        let character = self.rows[state_index].characters.start
            + backing.glyphs[*state_first..first]
                .iter()
                .map(|glyph| glyph.characters)
                .sum::<usize>();
        let character_end = character
            + backing.glyphs[first..end]
                .iter()
                .map(|glyph| glyph.characters)
                .sum::<usize>();
        LiteralRow {
            text,
            positions,
            columns: backing.glyphs[first].column
                ..backing.glyphs[end - 1].column + backing.glyphs[end - 1].width,
            continued: end < backing.glyphs.len(),
            indent: backing.glyphs[first].column.saturating_sub(from),
            plain_bytes,
            characters: character..character_end,
            plain_canvas: plain_canvas_spans(
                backing.glyphs[first..end]
                    .iter()
                    .map(|glyph| (glyph.plain.clone(), glyph.canvas.clone())),
            ),
        }
    }

    /// Existing 128-column chunks bound prefix decoding. Only the chunks
    /// intersecting this viewport acquire a temporary glyph index; the buffer
    /// retains no per-glyph index, duplicate syntax text or duplicate proof.
    fn slice_chunks(&self, from: usize, width: usize) -> LiteralRow {
        let first = self.row_at_column(from);
        let right = from.saturating_add(width);
        let end = self
            .rows
            .partition_point(|row| row.columns.start < right)
            .max(first + 1);
        let chunks = &self.rows[first..end.min(self.rows.len())];
        let origin = chunks[0].columns.start;
        let mut text = String::new();
        let mut positions = Vec::new();
        let mut plain_map = Vec::new();
        let mut shown = 0;
        for row in chunks {
            text.push_str(&row.text);
            let length = pere_text::strip_ansi(&row.text).len();
            for run in &row.positions {
                let mut run = run.clone();
                run.rendered.start += shown;
                run.rendered.end += shown;
                provenance::push(&mut positions, run);
            }
            provenance::push(
                &mut plain_map,
                Run {
                    kind: if length == row.plain_bytes.len() {
                        Kind::Copied
                    } else {
                        Kind::Replacement
                    },
                    rendered: shown..shown + length,
                    source: row.plain_bytes.clone(),
                },
            );
            shown += length;
        }
        let options = super::line_layout::WrapOptions::CHARACTER;
        let temporary = Self::project_inner::<false, false>(
            &text,
            128,
            None,
            options,
            options.wrapper(),
            true,
            &mut || Ok(()),
        )
        .expect("unchecked bounded slice projection");
        let mut row = temporary.slice_columns(from.saturating_sub(origin), width);
        let window = row.plain_bytes.clone();
        provenance::compose(
            &mut row.positions,
            &[Run {
                kind: Kind::Copied,
                rendered: 0..window.len(),
                source: window.clone(),
            }],
            &positions,
        );
        let boundary = |byte: usize, after: bool| {
            let index = if after {
                plain_map
                    .partition_point(|run| run.rendered.start < byte)
                    .saturating_sub(1)
            } else {
                plain_map
                    .partition_point(|run| run.rendered.end <= byte)
                    .min(plain_map.len().saturating_sub(1))
            };
            plain_map
                .get(index)
                .map_or(chunks[0].plain_bytes.start, |run| run.boundary(byte, after))
        };
        row.plain_bytes = boundary(window.start, false)..boundary(window.end, true);
        row.columns.start += origin;
        row.columns.end += origin;
        row.continued = row.columns.end < self.display_columns();
        row.characters.start += chunks[0].characters.start;
        row.characters.end += chunks[0].characters.start;
        // These are original canvas-input byte ranges, independent of padding.
        row.plain_canvas = chunks
            .iter()
            .flat_map(|chunk| chunk.plain_canvas.iter())
            .filter(|span| {
                span.plain.end > row.plain_bytes.start && span.plain.start < row.plain_bytes.end
            })
            .cloned()
            .collect();
        row
    }

    /// Resolve against producer records, without scanning literal source text.
    /// Repeated substitution endpoints select the first/last wrapped fragment.
    pub(super) fn row_for_raw_byte(&self, byte: usize, affinity: Affinity) -> Option<usize> {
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
    /// The occurrence of `needle` starting at character `at` of the line
    /// is used when it is there; otherwise the first.
    pub(super) fn pulse_columns(
        &self,
        row: usize,
        needle: &str,
        at: Option<usize>,
    ) -> Option<(usize, usize)> {
        let row = self.rows.get(row)?;
        if needle.is_empty() {
            return Some((row.indent, row.indent + row.columns.end - row.columns.start));
        }
        let at = super::canvas::needle_at(&self.plain, needle, at)
            .or_else(|| self.plain.find(needle))?;
        let start = visible_width(&self.plain[..at]);
        let end = start + visible_width(needle);
        let start = start.max(row.columns.start);
        let end = end.min(row.columns.end);
        (start < end).then(|| (row.local_column(start), row.local_column(end)))
    }

    pub(super) fn row_at_column(&self, column: usize) -> usize {
        self.rows
            .partition_point(|row| row.columns.start <= column)
            .saturating_sub(1)
    }
}

#[cfg(test)]
mod literal_projection_tests;
