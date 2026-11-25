//! The frame canvas: every row of a frame as `pere_render` cells.
//!
//! Every view, menu and panel draws into one `Canvas`; the presenter diffs
//! it against what the terminal last showed and encodes only the changed
//! cells. Styled text (the renderer's rows, bat and delta output, and UI
//! labels built from `faces`) is decoded once, when it is written: SGR
//! sequences set the cell style, every other escape sequence and control
//! character is dropped, tabs expand to four-column stops, and a wide glyph
//! takes a lead cell and a continuation cell. Row effects (the current line,
//! search matches, link hover, the landing pulse, picker backgrounds) are
//! style patches over cell ranges, applied after the text is written.

use super::cell_map::{RegionPaint, Snapshot};
use super::search_ui::{match_patch, patch_byte_span};
#[cfg(test)]
use super::window::FrameLayout;
use crate::faces::FaceSpec;
use crate::glyph_width::GlyphAdvance;
use crate::glyph_width::GlyphColumns;
use crate::position::Affinity;
use crate::provenance::{self, Kind};

use pere_render::{Face, GlyphArenaId, StyledCell, WindowSurface};
use pere_text::escape_end;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;
use unicode_width::UnicodeWidthChar;

/// Cell flag: `glyph` is a byte offset into the canvas cluster arena, and
/// the arena handle's slot holds the cluster's byte length. A cluster is a
/// base character followed by zero-width characters (combining marks,
/// variation selectors, joiners).
pub(super) const CLUSTER: u16 = 1;

/// The terminal's own default colour.
pub(super) const DEFAULT_COLOR: u16 = Face::DEFAULT_COLOR;

/// A truecolour palette value; indexed colours are the bare index.
const RGB_TAG: u32 = 1 << 24;

/// Cluster bytes kept per cell; further zero-width characters are dropped.
const MAX_CLUSTER_BYTES: usize = 32;

/// Cluster arena bytes kept before `Canvas::begin_frame` resets it.
const CLUSTER_ARENA_RESET_AT: usize = 64 * 1024;

const BLANK: StyledCell = StyledCell {
    glyph: b' ' as u32,
    arena: GlyphArenaId::from_parts(0, 0),
    fg: DEFAULT_COLOR,
    bg: DEFAULT_COLOR,
    attrs: 0,
    flags: 0,
};

/// A cell's colours and attributes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Style {
    pub fg: u16,
    pub bg: u16,
    pub attrs: u16,
}

impl Style {
    pub(super) const PLAIN: Self = Self {
        fg: DEFAULT_COLOR,
        bg: DEFAULT_COLOR,
        attrs: 0,
    };

    pub(super) fn of(cell: &StyledCell) -> Self {
        Self {
            fg: cell.fg,
            bg: cell.bg,
            attrs: cell.attrs,
        }
    }
}

/// Multiplicative hash for the palette's `u32` keys.
#[derive(Default)]
struct ColorHasher(u64);

impl Hasher for ColorHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
        }
    }

    fn write_u32(&mut self, value: u32) {
        self.0 = u64::from(value).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

/// Terminal colours by compact ID, so a cell stays sixteen bytes. IDs are
/// stable until the palette is reset between frames; the reset bumps
/// `generation`, and the presenter then repaints every cell.
#[derive(Default)]
pub(super) struct Palette {
    values: Vec<u32>,
    ids: HashMap<u32, u16, BuildHasherDefault<ColorHasher>>,
    generation: u64,
}

impl Palette {
    /// Colours kept before `Canvas::begin_frame` resets the palette. A
    /// frame cannot add more than one colour per channel of each cell.
    const RESET_AT: usize = 30_000;

    pub(super) fn rgb(&mut self, [red, green, blue]: [u8; 3]) -> u16 {
        self.id(RGB_TAG | u32::from(red) << 16 | u32::from(green) << 8 | u32::from(blue))
    }

    pub(super) fn indexed(&mut self, index: u8) -> u16 {
        self.id(u32::from(index))
    }

    fn id(&mut self, value: u32) -> u16 {
        if let Some(&id) = self.ids.get(&value) {
            return id;
        }
        let Ok(id) = u16::try_from(self.values.len()) else {
            return DEFAULT_COLOR;
        };
        if id == DEFAULT_COLOR {
            return DEFAULT_COLOR;
        }
        self.values.push(value);
        self.ids.insert(value, id);
        id
    }

    /// The truecolour value of `id`, if it is one.
    pub(super) fn rgb_of(&self, id: u16) -> Option<[u8; 3]> {
        let value = *self.values.get(usize::from(id))?;
        (value & RGB_TAG != 0).then_some([(value >> 16) as u8, (value >> 8) as u8, value as u8])
    }

    /// An indexed terminal colour, without exposing the palette's storage.
    pub(super) fn indexed_of(&self, id: u16) -> Option<u8> {
        let value = *self.values.get(usize::from(id))?;
        (value & RGB_TAG == 0).then_some(value as u8)
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    fn reset_if_full(&mut self) {
        if self.values.len() > Self::RESET_AT {
            self.values.clear();
            self.ids.clear();
            self.generation += 1;
        }
    }

    /// Append the SGR parameters that select `id` on `channel` (38 or 48).
    fn write_color(&self, out: &mut Vec<u8>, channel: u8, id: u16) {
        let Some(&value) = self.values.get(usize::from(id)) else {
            return;
        };
        out.push(b';');
        push_decimal(out, u32::from(channel));
        if value & RGB_TAG != 0 {
            out.extend_from_slice(b";2;");
            push_decimal(out, (value >> 16) & 0xFF);
            out.push(b';');
            push_decimal(out, (value >> 8) & 0xFF);
            out.push(b';');
            push_decimal(out, value & 0xFF);
        } else {
            out.extend_from_slice(b";5;");
            push_decimal(out, value);
        }
    }
}

pub(super) fn push_decimal(out: &mut Vec<u8>, value: u32) {
    let mut buffer = core::fmt::NumBuffer::new();
    out.extend_from_slice(value.format_into(&mut buffer).as_bytes());
}

fn write_rgb(out: &mut Vec<u8>, channel: u8, rgb: [u8; 3]) {
    out.extend_from_slice(b"\x1b[");
    push_decimal(out, u32::from(channel));
    out.extend_from_slice(b";2");
    for value in rgb {
        out.push(b';');
        push_decimal(out, u32::from(value));
    }
    out.push(b'm');
}

/// Where one character of the last `Canvas::text` call landed.
#[derive(Clone, Copy)]
struct CharColumns {
    /// Byte offset in `Canvas::plain`.
    byte: u32,
    start: u16,
    end: u16,
}

/// Colours and attributes a patch sets over a cell range. `None` keeps the
/// cell's own channel; `attrs` are added.
#[derive(Clone, Copy, Default)]
pub(super) struct Patch {
    pub fg: Option<[u8; 3]>,
    pub bg: Option<[u8; 3]>,
    pub attrs: u16,
}

impl Patch {
    #[cfg(test)]
    pub(super) const fn background(rgb: [u8; 3]) -> Self {
        Self {
            fg: None,
            bg: Some(rgb),
            attrs: 0,
        }
    }

    /// Every channel of `face` that it sets.
    pub(super) const fn face(face: &FaceSpec) -> Self {
        Self {
            fg: face.fg,
            bg: face.bg,
            attrs: face.attrs,
        }
    }
}

/// A point projected into one row of the current, validated window snapshot.
/// The canvas resolves its byte boundary while capturing painted glyphs.
pub(super) struct CursorRequest {
    pub witness: super::cell_map::Witness,
    pub row: usize,
    pub boundary: CursorBoundary,
    pub point: super::cell_map::Hit,
}

pub(super) enum CursorBoundary {
    Source {
        byte: usize,
        affinity: Affinity,
    },
    /// A producer-proven visible proxy for hidden source syntax.
    Display(usize),
    /// A source-backed cell retained by the window for this exact projection.
    Cell(usize),
}

pub(super) struct Canvas {
    pub(super) region_paint: Option<(RegionPaint, Patch)>,
    pending_region: Option<RegionPaint>,
    accepted_region: Option<RegionPaint>,
    region_changed: bool,
    /// Optional draw-local attribute suppression, inherited by nested regions.
    suppressed_attrs: u16,
    pub(super) positions: super::cell_map::PresentedCells,
    pub(super) source_search: Option<std::sync::Arc<super::search_ui::SourceHighlights>>,
    /// Cursor placement belongs to this complete pending frame, not the terminal.
    cursor: Option<(usize, usize)>,
    accepted_layout: Option<super::window::FrameLayout>,
    next_layout: Option<super::window::FrameLayout>,
    accepted_leaves: Vec<(super::window::WindowId, Rect)>,
    next_leaves: Vec<(super::window::WindowId, Rect)>,
    accepted_peers: Vec<super::window::FrameLayout>,
    next_peers: Vec<super::window::FrameLayout>,
    accepted_dividers: Vec<(Rect, u64)>,
    next_dividers: Vec<(Rect, u64)>,
    divider_revision: u64,
    layout_changed: bool,
    gap_shape: Vec<Rect>,
    gap_dimensions: (usize, usize),
    gaps: Vec<pere_render::Rect>,
    pub(super) hot_line: Option<super::window::MouseTarget>,
    cursor_request: Option<CursorRequest>,
    cursor_point: Option<super::cell_map::Hit>,
    surface: WindowSurface,
    /// Every distinct cluster drawn since the arena was last reset, each
    /// stored once, so the same cluster keeps the same offset from frame
    /// to frame and an unchanged cell compares equal.
    clusters: String,
    cluster_index: HashMap<u64, u32, BuildHasherDefault<ColorHasher>>,
    /// Bumped when the arena is reset; old offsets then mean nothing.
    cluster_generation: u64,
    /// The cluster being written and its cell, until the text ends or the
    /// next cluster starts.
    building: String,
    building_at: Option<(usize, usize)>,
    cluster_rows: Vec<bool>,
    cluster_columns: Vec<u64>,
    pub(super) palette: Palette,
    /// The plain text of the last `text` call, up to where it was clipped,
    /// with the columns of each of its characters.
    plain: String,
    columns: Vec<CharColumns>,
    remap: Vec<u16>,
    /// Which rows of the selected window's body this frame paints.
    body: BodyDamage,
    kept_bodies: Vec<(KeptBody, Option<super::cell_map::Witness>)>,
    kept_chrome: Vec<Rect>,
    revoked_regions: Vec<Rect>,
    protected_bodies: Vec<(Rect, bool)>,
    /// A layout change left an accepted region unprotected this frame, so a
    /// matching accepted record no longer proves its cells were kept.
    protection_dropped: bool,
    pending_layout: Option<super::window::FrameLayout>,
    /// The surface itself is reusable only after a successful publication.
    surface_accepted: bool,
    protected_body: Option<Rect>,
    body_clear_pending: bool,
    painted_rows: Vec<bool>,
    damage: Vec<pere_render::Rect>,
    /// Rows the minibuffer input drawn this frame wraps to, before the
    /// frame's height cap; zero when no prompt was drawn (C1149).
    minibuffer_rows: usize,
    /// Actual compose_once calls, without instrumenting release workloads.
    #[cfg(test)]
    pub(super) composition_passes: usize,
    /// Private cursor replays that kept any accepted body rows.
    #[cfg(test)]
    pub(super) replay_kept: usize,
}

/// One composed frame, compared by tests of kept body rows.
#[cfg(test)]
pub(super) struct FrameImage {
    pub(super) cells: Vec<StyledCell>,
    pub(super) clusters: Vec<bool>,
    pub(super) cursor: Option<(usize, usize)>,
    pub(super) cursor_point: Option<super::cell_map::Hit>,
    pub(super) proofs: Vec<Option<super::cell_map::Proof>>,
}

/// The selected window's body rows a frame keeps from the presented image
/// instead of painting them (C755). Planned once per frame from the
/// window's [`super::cell_map::PaintRecord`]; reset by `begin_frame`.
#[derive(Clone, Copy, Default)]
struct BodyDamage {
    /// Nothing outside the window draws over its body this frame, so its
    /// cells are a record's to describe.
    permitted: bool,
    /// The pending frame protects the accepted surface's size, layout and
    /// cell identities, so untouched rows can stay in place.
    presented: bool,
    kept: Option<KeptBody>,
    /// The window's own painter is running: only it skips kept rows.
    painting: bool,
    /// The window's paint changed while it painted, so kept rows would mix
    /// two states; the frame must be composed again in full.
    broken: bool,
    record_index: Option<usize>,
    #[cfg(test)]
    overlap_admitted: bool,
}

#[derive(Clone, Copy)]
struct KeptBody {
    body: Rect,
    /// Frame rows painted again: point's old and new rows and the cursor's.
    painted: [Option<usize>; 3],
    overlap: Option<super::cell_map::BodyOverlap>,
}

impl KeptBody {
    fn paints(&self, y: usize) -> bool {
        self.painted.contains(&Some(y))
            || self
                .overlap
                .is_some_and(|overlap| y < overlap.current || y >= overlap.current + overlap.len)
    }
}

/// Cell compositing shared by full frames and clipped window regions.
pub(super) trait PulseCanvas {
    fn pulse(&mut self, row: usize, from: usize, to: usize, rgb: [u8; 3], strength: f32);
}
impl PulseCanvas for Canvas {
    fn pulse(&mut self, row: usize, from: usize, to: usize, rgb: [u8; 3], strength: f32) {
        Canvas::pulse(self, row, from, to, rgb, strength);
    }
}
impl PulseCanvas for CanvasRegion<'_> {
    fn pulse(&mut self, row: usize, from: usize, to: usize, rgb: [u8; 3], strength: f32) {
        CanvasRegion::pulse(self, row, from, to, rgb, strength);
    }
}

/// The columns one elided text write ends at: `painted` covers every drawn
/// cell, `…` included; `text` stops before the `…` of a cut text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ElidedEnds {
    pub text: usize,
    pub painted: usize,
}
impl ElidedEnds {
    fn fitted(end: usize) -> Self {
        Self {
            text: end,
            painted: end,
        }
    }
    /// `painted` ends just after the `…` written by `elide_text`.
    fn elided(painted: usize) -> Self {
        Self {
            text: painted.saturating_sub(1),
            painted,
        }
    }
}

/// The row operations shared window behaviours need. Full-frame callers and
/// clipped windows use the same highlight and tree implementations.
pub(super) trait RowCanvas {
    fn clear_row(&mut self, y: usize);
    fn text_face(&mut self, y: usize, x: usize, text: &str, max: usize, face: &FaceSpec) -> usize;
    fn text_mapped_elided(&mut self, y: usize, x: usize, text: &str, max: usize) -> usize;
    fn text_mapped_elided_ends(&mut self, y: usize, x: usize, text: &str, max: usize)
    -> ElidedEnds;
    fn palette_rgb(&mut self, rgb: [u8; 3]) -> u16;
    fn set_style(&mut self, y: usize, from: usize, to: usize, style: Style);
    fn text_mapped(&mut self, y: usize, x: usize, text: &str, max: usize) -> usize;
    fn mapped_plain_len(&self) -> usize;
    fn byte_columns(&self, from: usize, to: usize) -> Option<(usize, usize)>;
    fn patch(&mut self, y: usize, from: usize, to: usize, patch: Patch);
    fn patch_chars(&mut self, y: usize, ranges: &[(usize, usize)], patch: Patch);
    fn fill_background(&mut self, y: usize, from: usize, to: usize, rgb: [u8; 3]);
}

macro_rules! row_canvas {
    ($target:ty) => {
        impl RowCanvas for $target {
            fn clear_row(&mut self, y: usize) {
                self.clear_row(y);
            }
            fn text_face(
                &mut self,
                y: usize,
                x: usize,
                text: &str,
                max: usize,
                face: &FaceSpec,
            ) -> usize {
                self.text_face(y, x, text, max, face)
            }
            fn text_mapped_elided(&mut self, y: usize, x: usize, text: &str, max: usize) -> usize {
                self.text_mapped_elided(y, x, text, max)
            }
            fn text_mapped_elided_ends(
                &mut self,
                y: usize,
                x: usize,
                text: &str,
                max: usize,
            ) -> ElidedEnds {
                self.text_mapped_elided_ends(y, x, text, max)
            }
            fn palette_rgb(&mut self, rgb: [u8; 3]) -> u16 {
                self.palette_rgb(rgb)
            }
            fn set_style(&mut self, y: usize, from: usize, to: usize, style: Style) {
                self.set_style(y, from, to, style);
            }
            fn text_mapped(&mut self, y: usize, x: usize, text: &str, max: usize) -> usize {
                self.text_mapped(y, x, text, max)
            }
            fn mapped_plain_len(&self) -> usize {
                self.plain().len()
            }
            fn byte_columns(&self, from: usize, to: usize) -> Option<(usize, usize)> {
                self.byte_columns(from, to)
            }
            fn patch(&mut self, y: usize, from: usize, to: usize, patch: Patch) {
                self.patch(y, from, to, patch);
            }
            fn patch_chars(&mut self, y: usize, ranges: &[(usize, usize)], patch: Patch) {
                self.patch_chars(y, ranges, patch);
            }
            fn fill_background(&mut self, y: usize, from: usize, to: usize, rgb: [u8; 3]) {
                self.fill_background(y, from, to, rgb);
            }
        }
    };
}
row_canvas!(Canvas);
row_canvas!(CanvasRegion<'_>);

/// A window rectangle in frame cell coordinates.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Rect {
    /// Whether the two rectangles share a cell.
    pub(super) fn intersects(self, other: Self) -> bool {
        self.width > 0
            && self.height > 0
            && other.width > 0
            && other.height > 0
            && self.x < other.x.saturating_add(other.width)
            && other.x < self.x.saturating_add(self.width)
            && self.y < other.y.saturating_add(other.height)
            && other.y < self.y.saturating_add(self.height)
    }
}

/// The most background swaps one [`CanvasRegion::remap_backgrounds`] takes.
pub(super) const REMAPS: usize = 4;

/// A borrowed canvas with local coordinates and a clipped cell boundary.
/// Text and effects use the frame's decoder, palette and scratch storage.
pub(super) struct CanvasRegion<'a> {
    canvas: &'a mut Canvas,
    rect: Rect,
}

// Some region operations serve future window views and are exercised by tests.
#[allow(dead_code)]
impl CanvasRegion<'_> {
    pub(super) fn width(&self) -> usize {
        self.rect.width
    }
    /// Whether this frame paints local row `y`: false for a region that
    /// keeps its presented cells
    /// ([`Canvas::plan_body`]). A painter skips such a row's cells and cell
    /// proofs, never its other effects.
    pub(super) fn paints(&self, y: usize) -> bool {
        y < self.rect.height
            && self
                .rect
                .y
                .checked_add(y)
                .is_some_and(|row| self.canvas.paints_row(self.rect, row))
    }
    pub(super) fn height(&self) -> usize {
        self.rect.height
    }

    pub(super) fn row(&self, y: usize) -> &[StyledCell] {
        if y >= self.height() {
            return &[];
        }
        &self.canvas.row(self.rect.y + y)[self.rect.x..self.rect.x + self.width()]
    }

    pub(super) fn glyph<'a>(
        &'a self,
        cell: &StyledCell,
        scratch: &'a mut [u8; 4],
    ) -> Option<&'a str> {
        self.canvas.glyph(cell, scratch)
    }

    fn write_text(
        &mut self,
        y: usize,
        x: usize,
        text: &str,
        max: usize,
        mapped: bool,
    ) -> (usize, bool) {
        if !self.paints(y) || y >= self.height() || x >= self.width() || max == 0 {
            self.canvas.plain.clear();
            self.canvas.columns.clear();
            return (x, false);
        }
        let origin = self.rect.x;
        let right = origin + self.width();
        let result = self.canvas.write_text_in(
            self.rect.y + y,
            origin + x,
            text,
            max,
            mapped,
            origin..right,
        );
        (result.0 - origin, result.1)
    }

    pub(super) fn text(&mut self, y: usize, x: usize, text: &str, max: usize) -> usize {
        self.write_text(y, x, text, max, false).0
    }

    /// The style `patch` gives a freshly written cell; resolve it once
    /// outside a loop of [`CanvasRegion::fill_glyph`] calls.
    pub(super) fn patched_style(&mut self, patch: Patch) -> Style {
        self.canvas.patched_style(patch)
    }

    /// Fill `n` cells from column `x` of row `y` with the one-column glyph
    /// `ch` in `style`, clipped to the region.
    pub(super) fn fill_glyph(&mut self, y: usize, x: usize, n: usize, ch: char, style: Style) {
        if !self.paints(y) || y >= self.height() || x >= self.width() || n == 0 {
            self.canvas.plain.clear();
            self.canvas.columns.clear();
            return;
        }
        let origin = self.rect.x;
        let right = origin + self.width();
        self.canvas
            .fill_glyph_in(self.rect.y + y, origin + x, n, ch, style, origin..right);
    }

    pub(super) fn text_mapped(&mut self, y: usize, x: usize, text: &str, max: usize) -> usize {
        self.write_text(y, x, text, max, true).0
    }

    pub(super) fn text_mapped_elided(
        &mut self,
        y: usize,
        x: usize,
        text: &str,
        max: usize,
    ) -> usize {
        self.text_mapped_elided_ends(y, x, text, max).painted
    }

    pub(super) fn text_mapped_elided_ends(
        &mut self,
        y: usize,
        x: usize,
        text: &str,
        max: usize,
    ) -> ElidedEnds {
        let (column, cut) = self.write_text(y, x, text, max, true);
        if !cut || column == x {
            return ElidedEnds::fitted(column);
        }
        let origin = self.rect.x;
        ElidedEnds::elided(
            self.canvas.elide_text(
                self.rect.y + y,
                origin + x,
                origin + column,
                origin + x.saturating_add(max).min(self.width()),
            ) - origin,
        )
    }

    pub(super) fn style_of(&mut self, face: &FaceSpec) -> Style {
        self.canvas.style_of(face)
    }

    pub(super) fn palette_rgb(&mut self, rgb: [u8; 3]) -> u16 {
        self.canvas.palette.rgb(rgb)
    }

    pub(super) fn text_styled(
        &mut self,
        y: usize,
        x: usize,
        text: &str,
        max: usize,
        style: Style,
    ) -> usize {
        let end = self.text_mapped(y, x, text, max);
        self.set_style(y, x, end, style);
        end
    }

    pub(super) fn text_face(
        &mut self,
        y: usize,
        x: usize,
        text: &str,
        max: usize,
        face: &FaceSpec,
    ) -> usize {
        let style = self.style_of(face);
        self.text_styled(y, x, text, max, style)
    }

    pub(super) fn plain(&self) -> &str {
        self.canvas.plain()
    }
    pub(super) fn capture_positions(
        &mut self,
        row: usize,
        witness: &super::cell_map::Witness,
        fill: impl FnOnce(&mut Vec<provenance::Run>),
    ) {
        self.canvas
            .capture_positions(self.rect.y + row, witness, fill);
    }

    pub(super) fn capture_search(
        &mut self,
        row: usize,
        snapshot: &super::cell_map::Snapshot,
        fill: impl FnOnce(&mut Vec<provenance::Run>),
    ) {
        self.canvas
            .capture_search(self.rect.y + row, snapshot, fill);
    }

    pub(super) fn capture_correspondence(
        &mut self,
        row: usize,
        witness: Option<&super::cell_map::Witness>,
        snapshot: &super::cell_map::Snapshot,
        fill: impl FnOnce(&mut Vec<provenance::Run>),
    ) {
        if let Some(witness) = witness {
            self.capture_positions(row, witness, fill);
        } else {
            self.capture_search(row, snapshot, fill);
        }
    }

    fn local_columns(&self, columns: Option<(usize, usize)>) -> Option<(usize, usize)> {
        let (from, to) = columns?;
        let origin = self.rect.x;
        let right = origin + self.width();
        (from >= origin && from <= to && to <= right).then(|| (from - origin, to - origin))
    }

    pub(super) fn char_columns(&self, from: usize, to: usize) -> Option<(usize, usize)> {
        self.local_columns(self.canvas.char_columns(from, to))
    }

    pub(super) fn byte_columns(&self, from: usize, to: usize) -> Option<(usize, usize)> {
        self.local_columns(self.canvas.byte_columns(from, to))
    }

    pub(super) fn pulse_columns(&self, needle: &str) -> Option<(usize, usize)> {
        self.local_columns(self.canvas.pulse_columns(needle))
    }

    pub(super) fn pulse_columns_at(
        &self,
        needle: &str,
        at: Option<usize>,
    ) -> Option<(usize, usize)> {
        self.local_columns(self.canvas.pulse_columns_at(needle, at))
    }

    fn range(&self, y: usize, from: usize, to: usize) -> Option<(usize, usize, usize)> {
        let to = to.min(self.width());
        if !self.paints(y) || y >= self.height() || from >= to {
            return None;
        }
        Some((self.rect.y + y, self.rect.x + from, self.rect.x + to))
    }

    pub(super) fn set_style(&mut self, y: usize, from: usize, to: usize, style: Style) {
        if let Some((y, from, to)) = self.range(y, from, to) {
            self.canvas.set_style(y, from, to, style);
        }
    }

    pub(super) fn patch(&mut self, y: usize, from: usize, to: usize, patch: Patch) {
        if let Some((y, from, to)) = self.range(y, from, to) {
            self.canvas.patch(y, from, to, patch);
        }
    }

    pub(super) fn patch_chars(&mut self, y: usize, ranges: &[(usize, usize)], patch: Patch) {
        if self.paints(y) && y < self.height() {
            let bounds = self.rect.x..self.rect.x + self.width();
            self.canvas
                .patch_chars_in(self.rect.y + y, ranges, patch, bounds);
        }
    }

    pub(super) fn fill_background(&mut self, y: usize, from: usize, to: usize, rgb: [u8; 3]) {
        if let Some((y, from, to)) = self.range(y, from, to) {
            self.canvas.fill_background(y, from, to, rgb);
        }
    }

    pub(super) fn pulse(&mut self, y: usize, from: usize, to: usize, rgb: [u8; 3], strength: f32) {
        if let Some((y, from, to)) = self.range(y, from, to) {
            self.canvas.pulse(y, from, to, rgb, strength);
        }
    }

    /// Swap backgrounds over every cell of the region, as Emacs's face
    /// remapping swaps a face's background in one window: a cell whose
    /// background is the first colour of an entry of `remaps` (`None`, the
    /// terminal's default) takes the second; every other cell keeps its
    /// own. Up to [`REMAPS`] entries; the first that matches wins.
    pub(super) fn remap_backgrounds(&mut self, remaps: &[(Option<[u8; 3]>, [u8; 3])]) {
        let mut ids = [(DEFAULT_COLOR, DEFAULT_COLOR); REMAPS];
        for (slot, &(from, to)) in ids.iter_mut().zip(remaps) {
            *slot = (
                from.map_or(DEFAULT_COLOR, |rgb| self.canvas.palette.rgb(rgb)),
                self.canvas.palette.rgb(to),
            );
        }
        let ids = &ids[..remaps.len().min(REMAPS)];
        let (left, right) = (self.rect.x, self.rect.x + self.rect.width);
        for y in self.rect.y..self.rect.y + self.rect.height {
            if !self.canvas.paints_row(self.rect, y) {
                continue;
            }
            for cell in &mut self.canvas.row_mut(y)[left..right] {
                if let Some(&(_, to)) = ids.iter().find(|(from, _)| *from == cell.bg) {
                    cell.bg = to;
                }
            }
        }
    }

    pub(super) fn clear_row(&mut self, y: usize) {
        if !self.paints(y) || y >= self.height() {
            return;
        }
        let y = self.rect.y + y;
        let from = self.rect.x;
        let to = from + self.width();
        self.canvas.clear_row_in(y, from..to);
    }
}

impl Default for Canvas {
    fn default() -> Self {
        Self::new(0, 0)
    }
}

impl Canvas {
    /// Scope an attribute policy to a draw without revisiting painted cells.
    /// Restores the previous policy for both successful and failed draws.
    pub(super) fn without_attributes<R>(
        &mut self,
        attrs: u16,
        draw: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let previous = self.suppressed_attrs;
        self.suppressed_attrs |= attrs;
        let result = draw(self);
        self.suppressed_attrs = previous;
        result
    }

    pub(super) fn palette_rgb(&mut self, rgb: [u8; 3]) -> u16 {
        self.palette.rgb(rgb)
    }

    pub(super) fn new(width: usize, height: usize) -> Self {
        let mut canvas = Self {
            suppressed_attrs: 0,
            positions: Default::default(),
            source_search: None,
            region_paint: None,
            pending_region: None,
            accepted_region: None,
            region_changed: false,
            cursor: None,
            hot_line: None,
            accepted_layout: None,
            next_layout: None,
            accepted_leaves: Vec::new(),
            next_leaves: Vec::new(),
            accepted_peers: Vec::new(),
            next_peers: Vec::new(),
            accepted_dividers: Vec::new(),
            next_dividers: Vec::new(),
            divider_revision: 0,
            layout_changed: false,
            gap_shape: Vec::new(),
            gap_dimensions: (0, 0),
            gaps: Vec::new(),
            cursor_request: None,
            cursor_point: None,
            surface: WindowSurface::new(0, 0).expect("empty surface"),
            clusters: String::new(),
            cluster_index: HashMap::default(),
            cluster_generation: 0,
            building: String::new(),
            building_at: None,
            cluster_rows: Vec::new(),
            cluster_columns: Vec::new(),
            palette: Palette::default(),
            plain: String::new(),
            columns: Vec::new(),
            remap: Vec::new(),
            body: BodyDamage::default(),
            kept_bodies: Vec::new(),
            kept_chrome: Vec::new(),
            revoked_regions: Vec::new(),
            protected_bodies: Vec::new(),
            protection_dropped: false,
            pending_layout: None,
            surface_accepted: false,
            protected_body: None,
            body_clear_pending: false,
            painted_rows: Vec::new(),
            damage: Vec::new(),
            minibuffer_rows: 0,
            #[cfg(test)]
            composition_passes: 0,
            #[cfg(test)]
            replay_kept: 0,
        };
        canvas.begin_frame(width, height);
        canvas
    }

    /// Borrow a rectangle, intersected with the frame. Every coordinate
    /// and returned text column is local to the resulting region. The last
    /// text map shares the canvas scratch lifetime, just as Canvas::text does.
    // The frame layout adopts regions in C249.
    #[allow(dead_code)]
    pub(super) fn region(&mut self, rect: Rect) -> CanvasRegion<'_> {
        let x = rect.x.min(self.width());
        let y = rect.y.min(self.height());
        let rect = Rect {
            x,
            y,
            width: rect.width.min(self.width() - x),
            height: rect.height.min(self.height() - y),
        };
        CanvasRegion { canvas: self, rect }
    }

    /// Full frames clear the complete surface; kept frames use the retained
    /// entry point below and clear only the columns that will be repainted.
    pub(super) fn begin_frame(&mut self, width: usize, height: usize) {
        self.start_frame(width, height);
        self.surface.cells_mut().fill(BLANK);
        self.cluster_rows.fill(false);
        self.cluster_columns.fill(0);
        self.damage_all();
    }

    fn start_frame(&mut self, width: usize, height: usize) {
        self.positions.begin(width, height);
        self.region_paint = None;
        self.pending_region = None;
        self.region_changed = false;
        self.damage.clear();
        let required =
            height.saturating_mul(self.positions.accepted_paints().len().saturating_add(1));
        if self.damage.capacity() < required {
            self.damage.reserve(required);
        }
        self.body = BodyDamage::default();
        self.kept_bodies.clear();
        self.kept_chrome.clear();
        self.revoked_regions.clear();
        self.protected_bodies.clear();
        self.protection_dropped = false;
        self.pending_layout = None;
        self.cursor = None;
        self.cursor_request = None;
        self.cursor_point = None;
        if self.surface.width() != width || self.surface.height() != height {
            self.surface = WindowSurface::new(width, height)
                .unwrap_or_else(|_| WindowSurface::new(0, 0).expect("empty surface"));
            self.cluster_rows.resize(self.surface.height(), false);
            self.cluster_rows.truncate(self.surface.height());
            self.cluster_columns
                .resize(self.surface.width().div_ceil(64) * self.surface.height(), 0);
            self.cluster_columns.fill(0);
        }
        if self.clusters.len() > CLUSTER_ARENA_RESET_AT {
            self.clusters.clear();
            self.cluster_index.clear();
            self.cluster_generation += 1;
        }
        self.building_at = None;
        self.palette.reset_if_full();
        self.plain.clear();
        self.columns.clear();
        self.surface_accepted = false;
        self.protected_body = None;
        self.body_clear_pending = false;
        self.painted_rows.resize(self.height(), true);
        self.painted_rows.fill(true);
        self.minibuffer_rows = 0;
    }

    /// A minibuffer prompt drawn this frame wraps to `rows` rows.
    pub(super) fn want_minibuffer_rows(&mut self, rows: usize) {
        self.minibuffer_rows = self.minibuffer_rows.max(rows);
    }

    /// Rows this frame's minibuffer input wraps to, zero without a prompt.
    pub(super) fn minibuffer_rows(&self) -> usize {
        self.minibuffer_rows
    }

    /// Protect accepted regions until their producers plan this frame.
    /// Clear only gaps; a changed region clears its own columns when planned.
    pub(super) fn begin_retained_frame(
        &mut self,
        width: usize,
        height: usize,
        layout: super::window::FrameLayout,
        presented: bool,
    ) {
        let reusable =
            presented && self.surface_accepted && self.width() == width && self.height() == height;
        let generation = self.generation();
        self.start_frame(width, height);
        self.pending_layout = Some(layout);
        if !reusable || generation != self.generation() {
            self.surface.cells_mut().fill(BLANK);
            self.cluster_rows.fill(false);
            self.cluster_columns.fill(0);
            self.damage_all();
            return;
        }
        for record in self.positions.accepted_paints() {
            if self.layout_changed && !self.region_still_allocated(record, &layout) {
                self.protection_dropped = true;
                continue;
            }
            let rect = record.rect();
            if rect.width != 0 && rect.height != 0 {
                self.protected_bodies.push((rect, false));
            }
        }
        self.body_clear_pending = !self.protected_bodies.is_empty();
        self.painted_rows.fill(false);
        let dimensions = (self.width(), self.height());
        let shape_changed = self.gap_dimensions != dimensions
            || self.gap_shape.len() != self.protected_bodies.len()
            || self
                .gap_shape
                .iter()
                .zip(&self.protected_bodies)
                .any(|(old, (rect, _))| old != rect);
        if shape_changed {
            self.gap_dimensions = dimensions;
            self.gap_shape.clear();
            self.gap_shape
                .extend(self.protected_bodies.iter().map(|(rect, _)| *rect));
            self.gaps.clear();
            // This row index is rebuilt only when producer geometry changes.
            for y in 0..self.height() {
                let mut x = 0;
                while x < self.width() {
                    let next = self
                        .gap_shape
                        .iter()
                        .filter(|rect| {
                            y >= rect.y
                                && y < rect.y.saturating_add(rect.height)
                                && rect.x.saturating_add(rect.width) > x
                        })
                        .min_by_key(|rect| rect.x)
                        .copied();
                    let right = next.map_or(self.width(), |rect| rect.x.min(self.width()));
                    if x < right {
                        self.gaps.push(pere_render::Rect::new(x, y, right - x, 1));
                    }
                    x = next.map_or(self.width(), |rect| {
                        rect.x.saturating_add(rect.width).min(self.width())
                    });
                }
            }
        }
        for index in 0..self.gaps.len() {
            let rect = self.gaps[index];
            self.damage_span(rect.y, rect.x, rect.x + rect.width);
            self.row_mut(rect.y)[rect.x..rect.x + rect.width].fill(BLANK);
            self.clear_cluster_columns(rect.y, rect.x..rect.x + rect.width);
        }
    }

    #[cfg(test)]
    pub(super) fn begin_retained(&mut self, size: (usize, usize), layout: FrameLayout, kept: bool) {
        self.plan_layout(layout, &[(layout.window, layout.rects.total)], &[], &[]);
        self.begin_retained_frame(size.0, size.1, layout, kept);
        self.permit_kept_body(kept);
    }

    /// Retire only regions whose owning allocation changed. The whole-frame
    /// equality is a fast path, never a reason to invalidate unrelated owners.
    pub(super) fn plan_layout(
        &mut self,
        layout: super::window::FrameLayout,
        leaves: &[(super::window::WindowId, Rect)],
        peers: &[super::window::FrameLayout],
        dividers: &[Rect],
    ) {
        let same = self.accepted_layout == Some(layout)
            && self.accepted_leaves == leaves
            && self.accepted_peers == peers;
        self.layout_changed = !same;
        self.next_dividers.clear();
        if same {
            self.next_dividers
                .extend_from_slice(&self.accepted_dividers);
        } else {
            for &divider in dividers {
                let old = self
                    .accepted_dividers
                    .iter()
                    .find(|(rect, _)| *rect == divider);
                let old_headers = || {
                    Self::divider_headers(
                        self.accepted_layout.as_ref(),
                        &self.accepted_peers,
                        divider,
                    )
                };
                let new_headers = || Self::divider_headers(Some(&layout), peers, divider);
                let unchanged = old.is_some()
                    && self.accepted_layout.is_some_and(|previous| {
                        previous.panel.prompt == layout.panel.prompt
                            && previous.panel.candidates == layout.panel.candidates
                            && previous.echo == layout.echo
                            && previous.prefix_menu == layout.prefix_menu
                    })
                    && old_headers().count() == new_headers().count()
                    && old_headers().all(|header| new_headers().any(|next| header == next));
                let revision = if unchanged {
                    old.expect("unchanged divider").1
                } else {
                    self.divider_revision = self.divider_revision.wrapping_add(1);
                    self.divider_revision
                };
                self.next_dividers.push((divider, revision));
            }
        }
        self.next_peers.clear();
        self.next_peers.extend_from_slice(peers);
        self.next_layout = Some(layout);
        self.next_leaves.clear();
        self.next_leaves.extend_from_slice(leaves);
    }

    /// Frame split borders depend on adjacent header backgrounds, not focus.
    /// Compare exact patches only when layouts change; keep the revision in
    /// the ordinary accepted paint record rather than hashing geometry.
    fn divider_headers<'a>(
        layout: Option<&'a super::window::FrameLayout>,
        peers: &'a [super::window::FrameLayout],
        divider: Rect,
    ) -> impl Iterator<Item = Rect> + 'a {
        layout
            .into_iter()
            .chain(peers)
            .filter_map(move |layout| super::window::divider_header_patch(layout, divider))
    }

    /// Whether the retained frame kept `rect`'s cells from the accepted image.
    /// A matching accepted record alone is no proof: a region the new layout
    /// no longer allocates to its owner (a link preview's, whose layout is
    /// not its window's) was cleared as a gap. Only a frame whose layout
    /// change dropped such a region pays for the scan.
    fn protects(&self, rect: Rect) -> bool {
        !self.protection_dropped
            || self
                .protected_bodies
                .iter()
                .any(|(protected, _)| *protected == rect)
    }

    /// Later frame layers cannot lend their overpainted pixels to a window.
    fn frame_covers(layout: &super::window::FrameLayout, rect: Rect, echo: bool) -> bool {
        [
            echo.then_some(layout.echo),
            Some(layout.panel.prompt),
            Some(layout.panel.candidates),
            layout.prefix_menu,
            layout.link_preview,
        ]
        .into_iter()
        .flatten()
        .any(|cover| cover.intersects(rect))
    }

    fn region_still_allocated(
        &self,
        record: &super::cell_map::PaintRecord,
        selected: &super::window::FrameLayout,
    ) -> bool {
        use super::cell_map::{Paint, PaintRole};
        let current =
            if record.layout.frame == selected.frame && record.layout.window == selected.window {
                Some(selected)
            } else {
                self.next_peers.iter().find(|peer| {
                    peer.frame == record.layout.frame && peer.window == record.layout.window
                })
            };
        match &record.paint {
            Paint::Body(_) => current == Some(&record.layout),
            Paint::Chrome {
                role: PaintRole::Echo,
                rect,
                ..
            } => *rect == selected.echo,
            Paint::Chrome {
                role: PaintRole::Divider,
                rect,
                ..
            } => {
                self.next_dividers
                    .iter()
                    .any(|(current, _)| current == rect)
                    || current.is_some_and(|layout| layout.divider == Some(*rect))
            }
            Paint::Chrome { role, rect, .. } => current.is_some_and(|layout| match role {
                PaintRole::Header => {
                    *rect == layout.rects.header
                        || layout.companion.is_some_and(|tree| *rect == tree.header)
                }
                PaintRole::Modeline => *rect == layout.rects.modeline,
                PaintRole::Tree => {
                    (layout.tree && *rect == layout.rects.body)
                        || layout.companion.is_some_and(|tree| *rect == tree.body)
                }
                PaintRole::Echo | PaintRole::Divider => unreachable!(),
            }),
        }
    }

    /// Accept only the already-composed surface, together with its existing
    /// paint records. An abandoned draft or failed write cannot authorize reuse.
    pub(super) fn accept_surface(&mut self) {
        self.surface_accepted = true;
        if self.region_changed {
            self.accept_region_paint();
        }
        std::mem::swap(&mut self.accepted_dividers, &mut self.next_dividers);
        std::mem::swap(&mut self.accepted_peers, &mut self.next_peers);
        self.accepted_layout = self.next_layout;
        std::mem::swap(&mut self.accepted_leaves, &mut self.next_leaves);
    }

    #[cfg(test)]
    pub(super) fn verified_surface(&mut self) {
        self.surface_accepted = true;
    }

    fn accept_region_paint(&mut self) {
        self.accepted_region = self.pending_region.take();
        self.region_changed = false;
    }

    pub(super) fn damage(&self) -> &[pere_render::Rect] {
        &self.damage
    }
    pub(super) fn damage_capacity(&self) -> usize {
        self.damage.capacity().max(1)
    }

    fn damage_all(&mut self) {
        self.damage.clear();
        for y in 0..self.height() {
            if self.width() != 0 {
                self.damage
                    .push(pere_render::Rect::new(0, y, self.width(), 1));
            }
        }
    }

    fn damage_span(&mut self, y: usize, from: usize, to: usize) {
        if from >= to {
            return;
        }
        let mut span = pere_render::Rect::new(from, y, to - from, 1);
        let at = self
            .damage
            .partition_point(|old| old.y < y || (old.y == y && old.x + old.width < from));
        while self
            .damage
            .get(at)
            .is_some_and(|old| old.y == y && old.x <= span.x + span.width)
        {
            let old = self.damage.remove(at);
            let end = (span.x + span.width).max(old.x + old.width);
            span.x = span.x.min(old.x);
            span.width = end - span.x;
        }
        self.damage.insert(at, span);
    }

    #[cfg(test)]
    pub(super) fn painted_rows(&self) -> &[bool] {
        &self.painted_rows
    }

    pub(super) fn surface(&self) -> &WindowSurface {
        debug_assert!(
            !self.body_clear_pending,
            "an unplanned protected body must be cleared before staging"
        );
        &self.surface
    }

    /// Changes when colour or cluster IDs start meaning other values; the
    /// presenter then repaints every cell.
    pub(super) fn generation(&self) -> u64 {
        self.palette.generation() + self.cluster_generation
    }

    pub(super) fn width(&self) -> usize {
        self.surface.width()
    }

    pub(super) fn height(&self) -> usize {
        self.surface.height()
    }

    /// Nothing outside the selected window draws over its body this frame,
    /// so the window records its body paint; with `presented`, the presenter
    /// holds the accepted image these cells' identities belong to, so a
    /// protected surface may keep presented body rows.
    pub(super) fn permit_kept_body(&mut self, presented: bool) {
        self.body.permitted = true;
        self.body.presented = presented && !self.protected_bodies.is_empty();
    }

    /// Plan the selected window's body before its painter runs. `paint` is
    /// the window's [`super::cell_map::BodyPaint`] and point's body row, or
    /// `None` when the window cannot vouch for its rows. When the record
    /// equals the accepted frame's, rows other than point's old and new rows
    /// and the cursor's row keep their presented cells. A proved viewport
    /// overlap shifts those cells and repaints exposed or effect-damaged rows;
    /// other changes paint every row. Acceptance follows the frame's flush.
    pub(super) fn plan_body(
        &mut self,
        layout: super::window::FrameLayout,
        paint: Option<(super::cell_map::BodyPaint, Option<usize>)>,
    ) {
        self.protected_body = Some(layout.rects.body);
        self.plan_body_record(layout, paint);
        self.clear_planned_body();
    }

    /// A producer with no reusable region proof must cover its whole allocation.
    pub(super) fn plan_full_window(&mut self, rect: Rect) {
        self.revoked_regions.push(rect);
        self.kept_chrome.retain(|kept| !kept.intersects(rect));
        self.kept_bodies
            .retain(|(kept, _)| !kept.body.intersects(rect));
        for (protected, planned) in &mut self.protected_bodies {
            if rect.intersects(*protected) {
                *planned = true;
            }
        }
        self.body_clear_pending = self.protected_bodies.iter().any(|(_, planned)| !planned);
        for y in rect.y..rect.y.saturating_add(rect.height).min(self.height()) {
            let end = rect.x.saturating_add(rect.width).min(self.width());
            self.damage_span(y, rect.x.min(end), end);
            self.row_mut(y)[rect.x.min(end)..end].fill(BLANK);
            self.clear_cluster_columns(y, rect.x.min(end)..end);
        }
    }

    /// Region changes revoke body reuse through the existing rectangle planner.
    /// Only a successfully presented surface accepts the staged region.
    #[inline]
    pub(super) fn set_region_paint(&mut self, region: Option<(RegionPaint, Patch)>) {
        if region.is_some() || self.accepted_region.is_some() {
            self.update_region_paint(region);
        }
    }

    fn update_region_paint(&mut self, region: Option<(RegionPaint, Patch)>) {
        let next = region.as_ref().map(|(region, _)| region);
        if next != self.accepted_region.as_ref() {
            let previous = self
                .accepted_region
                .as_ref()
                .map(|region| region.witness.body);
            if let Some(previous) = previous {
                self.plan_full_window(previous);
            }
            if let Some(next) = next
                && Some(next.witness.body) != previous
            {
                self.plan_full_window(next.witness.body);
            }
            self.pending_region = next.cloned();
            self.region_changed = true;
        }
        self.region_paint = region;
    }

    /// The same accepted-record list authorizes chrome and body retention.
    pub(super) fn plan_chrome(
        &mut self,
        layout: super::window::FrameLayout,
        role: super::cell_map::PaintRole,
        rect: Rect,
        revision: Option<u64>,
    ) -> bool {
        self.plan_chrome_identity(
            layout,
            role,
            rect,
            revision.map(super::cell_map::ChromePaint::Revision),
        )
    }

    pub(super) fn plan_owned_chrome(
        &mut self,
        layout: super::window::FrameLayout,
        role: super::cell_map::PaintRole,
        rect: Rect,
        paint: Option<(super::cell_map::PaintOwner, u64)>,
    ) -> bool {
        self.plan_chrome_identity(
            layout,
            role,
            rect,
            paint.map(|(owner, revision)| super::cell_map::ChromePaint::Producer {
                owner,
                revision,
            }),
        )
    }

    pub(super) fn plan_tree(
        &mut self,
        layout: super::window::FrameLayout,
        paint: Option<super::cell_map::BodyPaint>,
    ) -> bool {
        self.plan_chrome_identity(
            layout,
            super::cell_map::PaintRole::Tree,
            layout.rects.body,
            paint.map(super::cell_map::ChromePaint::Pane),
        )
    }

    pub(super) fn plan_echo(
        &mut self,
        rect: Rect,
        texts: [Option<&str>; 6],
        options: super::cell_map::TextOptions,
        faces: [Option<crate::faces::FaceId>; 2],
        animated: bool,
    ) -> bool {
        let layout = self.pending_layout.unwrap_or_else(|| {
            super::window::FrameLayout::in_rect(
                super::window::FrameId(0),
                super::window::WindowId::FIRST,
                Rect {
                    x: 0,
                    y: 0,
                    width: self.width(),
                    height: self.height(),
                },
                super::window::PanelRequest::default(),
                0,
            )
        });
        let identity = (!animated && self.body.permitted && rect.width > 0 && rect.height > 0)
            .then(|| {
                super::cell_map::ChromePaint::Text(self.positions.text_paint(texts, options, faces))
            });
        self.plan_chrome_identity(layout, super::cell_map::PaintRole::Echo, rect, identity)
    }

    fn plan_chrome_identity(
        &mut self,
        layout: super::window::FrameLayout,
        role: super::cell_map::PaintRole,
        rect: Rect,
        identity: Option<super::cell_map::ChromePaint>,
    ) -> bool {
        if rect.width == 0 || rect.height == 0 {
            return false;
        }
        for (protected, planned) in &mut self.protected_bodies {
            if *protected == rect {
                *planned = true;
            }
        }
        self.body_clear_pending = self.protected_bodies.iter().any(|(_, planned)| !planned);
        let frame_divider = (role == super::cell_map::PaintRole::Divider)
            .then(|| {
                self.next_dividers
                    .iter()
                    .find(|(current, _)| *current == rect)
            })
            .flatten();
        let identity = match (frame_divider, identity) {
            (Some((_, revision)), Some(super::cell_map::ChromePaint::Revision(hot))) => {
                Some(super::cell_map::ChromePaint::FrameDivider {
                    revision: *revision,
                    hot: hot != 0,
                })
            }
            (_, identity) => identity,
        };
        let record = identity
            .filter(|_| {
                self.body.permitted
                    && !Self::frame_covers(&layout, rect, role != super::cell_map::PaintRole::Echo)
            })
            .map(|identity| super::cell_map::PaintRecord {
                paint: super::cell_map::Paint::Chrome {
                    owner: if role == super::cell_map::PaintRole::Echo || frame_divider.is_some() {
                        super::cell_map::PaintScope::Frame(layout.frame)
                    } else {
                        super::cell_map::PaintScope::Window(super::window::WindowRef {
                            frame: layout.frame,
                            window: layout.window,
                        })
                    },
                    role,
                    rect,
                    identity,
                },
                layout,
                theme: crate::faces::generation(),
                generation: self.generation(),
                point_row: None,
                chrome_hot: role == super::cell_map::PaintRole::Modeline
                    && self.hot_line
                        == Some(super::window::MouseTarget::HorizontalLine(layout.window)),
            });
        let keep = self.body.presented
            && self.protects(rect)
            && !self
                .revoked_regions
                .iter()
                .any(|revoked| revoked.intersects(rect))
            && record.as_ref().is_some_and(|record| {
                self.positions
                    .reusable(record, super::cell_map::ViewportTop::Exact)
                    .is_some()
            });
        if let Some(record) = record {
            self.positions.record_paint(record);
        }
        if keep {
            self.kept_chrome.push(rect);
        } else {
            for y in rect.y..rect.y.saturating_add(rect.height).min(self.height()) {
                let end = rect.x.saturating_add(rect.width).min(self.width());
                self.damage_span(y, rect.x.min(end), end);
                self.row_mut(y)[rect.x.min(end)..end].fill(BLANK);
                self.clear_cluster_columns(y, rect.x.min(end)..end);
            }
        }
        !keep
    }

    /// Normal painters must plan before drawing. In release builds, an
    /// omitted plan clears the protected rows and requests a full recompose
    /// as a last resort; this also discards anything that painter just drew.
    pub(super) fn finish_body_plan(&mut self) -> bool {
        let unplanned = self.protected_bodies.iter().any(|(_, planned)| !planned);

        self.body_clear_pending = false;
        unplanned
    }

    fn clear_planned_body(&mut self) {
        let Some(body) = self.protected_body.take() else {
            return;
        };
        for (rect, planned) in &mut self.protected_bodies {
            if *rect == body {
                *planned = true;
            }
        }
        self.body_clear_pending = self.protected_bodies.iter().any(|(_, planned)| !planned);
        let end = body.y.saturating_add(body.height).min(self.height());
        if let Some(kept) = self.body.kept {
            if kept.overlap.is_some() {
                for y in body.y..end {
                    if kept.paints(y) {
                        self.clear_body_row(body, y);
                    }
                }
                return;
            }
            // Cursor-only changes name at most three rows. Entirely kept
            // peers need no row walk, regardless of their height.
            let mut rows = kept.painted;
            rows.sort_unstable();
            let mut previous = None;
            for y in rows.into_iter().flatten() {
                if previous != Some(y) && y >= body.y && y < end {
                    self.clear_body_row(body, y);
                }
                previous = Some(y);
            }
        } else {
            for y in body.y..end {
                self.clear_body_row(body, y);
            }
        }
    }

    fn clear_body_row(&mut self, body: Rect, y: usize) {
        let columns = body.x.min(self.width())..body.x.saturating_add(body.width).min(self.width());
        self.damage_span(y, columns.start, columns.end);
        self.row_mut(y)[columns.clone()].fill(BLANK);
        self.clear_cluster_columns(y, columns);
    }

    fn shift_body(&mut self, body: Rect, overlap: super::cell_map::BodyOverlap) {
        if overlap.current < overlap.accepted {
            for offset in 0..overlap.len {
                self.shift_body_row(body, overlap.accepted + offset, overlap.current + offset);
            }
        } else {
            for offset in (0..overlap.len).rev() {
                self.shift_body_row(body, overlap.accepted + offset, overlap.current + offset);
            }
        }
    }

    fn shift_body_row(&mut self, body: Rect, source: usize, destination: usize) {
        let width = self.width();
        let first = source * width + body.x;
        let target = destination * width + body.x;
        self.surface
            .cells_mut()
            .copy_within(first..first + body.width, target);
        let words = width.div_ceil(64);
        let end = body.x + body.width;
        for word in body.x / 64..end.div_ceil(64) {
            let from = body.x.max(word * 64) % 64;
            let to = end.min((word + 1) * 64) - word * 64;
            let mask = (u64::MAX << from) & (u64::MAX >> (64 - to));
            let source_bits = self.cluster_columns[source * words + word] & mask;
            let destination_bits = &mut self.cluster_columns[destination * words + word];
            *destination_bits = (*destination_bits & !mask) | source_bits;
        }
        self.cluster_rows[destination] = self.cluster_columns
            [destination * words..(destination + 1) * words]
            .iter()
            .any(|word| *word != 0);
        self.damage_span(destination, body.x, end);
    }

    fn plan_body_record(
        &mut self,
        layout: super::window::FrameLayout,
        paint: Option<(super::cell_map::BodyPaint, Option<usize>)>,
    ) {
        self.body.kept = None;
        self.body.painting = false;
        self.body.record_index = None;
        #[cfg(test)]
        {
            self.body.overlap_admitted = false;
        }
        // A frame whose other layers may cover the body leaves no record.
        let Some((paint, point_row)) = paint.filter(|_| self.body.permitted) else {
            return;
        };
        let body = layout.rects.body;
        let record = super::cell_map::PaintRecord {
            paint: super::cell_map::Paint::Body(paint),
            layout,
            theme: crate::faces::generation(),
            generation: self.generation(),
            point_row: point_row.map(|row| body.y + row),
            chrome_hot: false,
        };
        // Frame rows drawn after the window (echo, prompt, candidates,
        // prefix menu, link preview) must not cover the kept body.
        if Self::frame_covers(&layout, body, true) || body.width == 0 {
            return;
        }
        let accepted = self
            .positions
            .reusable(&record, super::cell_map::ViewportTop::Exact)
            .map(|accepted| (accepted, None))
            .or_else(|| {
                self.positions
                    .reusable(&record, super::cell_map::ViewportTop::Ignore)
                    .and_then(|accepted| {
                        super::cell_map::BodyOverlap::between(accepted, &record)
                            .map(|overlap| (accepted, Some(overlap)))
                    })
            })
            .filter(|_| {
                self.body.presented
                    && self.protects(body)
                    && !self
                        .revoked_regions
                        .iter()
                        .any(|rect| rect.intersects(body))
            })
            .and_then(|(accepted, overlap)| {
                let old = accepted.body()?.witness.proven();
                let new = record.body()?.witness.proven();
                if overlap.is_some()
                    && (old.is_none()
                        || new.is_none()
                        || body
                            .x
                            .checked_add(body.width)
                            .is_none_or(|end| end > self.width())
                        || body
                            .y
                            .checked_add(body.height)
                            .is_none_or(|end| end > self.height()))
                {
                    return None;
                }
                Some((
                    accepted.point_row,
                    accepted.body()?.decoration,
                    old,
                    new,
                    overlap,
                ))
            });
        if let Some((old_point, old_decoration, old_witness, new_witness, overlap)) = accepted {
            #[cfg(test)]
            {
                self.body.overlap_admitted = overlap.is_some();
            }
            let old_point = overlap.map_or(old_point, |overlap| {
                old_point.and_then(|row| overlap.map_row(row))
            });
            self.body.kept = Some(KeptBody {
                body,
                overlap,
                painted: if overlap.is_none()
                    && (!layout.active || !layout.input_active || self.cursor.is_some())
                    && old_point == record.point_row
                    && Some(old_decoration) == record.body().map(|paint| paint.decoration)
                {
                    [None; 3]
                } else {
                    [
                        old_point,
                        record.point_row,
                        self.cursor_request
                            .as_ref()
                            .filter(|request| {
                                request.witness.window
                                    == record.body().expect("body record").witness.window
                            })
                            .map(|request| request.row),
                    ]
                },
            });
            self.body.painting = true;
            if let (Some(overlap), Some(old), Some(new)) = (overlap, old_witness, new_witness) {
                self.positions.keep_region(
                    &new,
                    self.body.kept.expect("planned").painted,
                    Some((&old, overlap)),
                );
                self.shift_body(body, overlap);
            }
        }
        self.body.record_index = Some(self.positions.record_paint(record));
    }

    pub(super) fn body_needs_paint(&self) -> bool {
        self.body
            .kept
            .is_none_or(|kept| kept.overlap.is_some() || kept.painted.iter().any(Option::is_some))
    }

    /// The selected window's painter finished; `paint` is its body paint
    /// now. A painter may prepare each row it paints (a source line styled
    /// on first display), so a frame that painted every row records the
    /// paint it ended with. A frame that kept rows under a paint that then
    /// changed must be composed again in full, and one that can no longer
    /// vouch for its rows leaves no record.
    pub(super) fn end_body_paint(
        &mut self,
        paint: Option<(super::cell_map::BodyPaint, Option<usize>)>,
    ) {
        self.body.painting = false;
        let Some(index) = self.body.record_index else {
            return;
        };
        let Some(record) = self.positions.pending_paint_at(index) else {
            return;
        };
        match paint {
            Some((paint, _)) if record.body() == Some(&paint) => {}
            Some((paint, _)) if self.body.kept.is_none() => {
                self.positions.update_paint(index, paint);
            }
            _ => {
                self.positions.discard_paint(index);
                self.body.record_index = None;
                self.body.broken |= self.body.kept.is_some();
            }
        }
        self.finish_body_record();
    }

    /// No producer painter ran after planning this wholly retained body.
    /// Its recorded identity still describes the same cells.
    pub(super) fn end_kept_body_paint(&mut self) {
        debug_assert!(!self.body_needs_paint());
        self.finish_body_record();
    }

    fn finish_body_record(&mut self) {
        self.body.painting = false;
        if let Some(index) = self.body.record_index
            && let Some((kept, record)) = self.body.kept.zip(self.positions.pending_paint_at(index))
        {
            self.kept_bodies
                .push((kept, record.body().expect("body record").witness.proven()));
        }
    }

    /// Whether this frame kept rows under a paint that changed while it
    /// was drawn; see [`Canvas::end_body_paint`].
    pub(super) fn kept_body_broken(&self) -> bool {
        self.body.broken
    }

    /// Whether this frame keeps any presented body rows.
    pub(super) fn keeps_body(&self) -> bool {
        !self.kept_bodies.is_empty()
    }

    /// The composed frame's cells, cluster rows, cursor and pending cell
    /// proofs, to compare a frame that kept rows with a full repaint.
    #[cfg(test)]
    pub(super) fn image(&self) -> FrameImage {
        FrameImage {
            cells: self.surface.cells().to_vec(),
            clusters: self.cluster_rows.clone(),
            cursor: self.cursor,
            cursor_point: self.cursor_point,
            proofs: self.positions.proofs(false),
        }
    }

    /// Assert this canvas's frame equals `other`, naming the first
    /// difference with its row as the terminal would receive it.
    #[cfg(test)]
    pub(super) fn assert_image(&self, other: &FrameImage, context: &str) {
        let width = self.width().max(1);
        let image = self.image();
        if let Some(index) = (0..image.cells.len().max(other.cells.len()))
            .find(|index| image.cells.get(*index) != other.cells.get(*index))
        {
            let y = index / width;
            panic!(
                "{context}: cell ({}, {y}) differs: {:?} != {:?}\nrow now: {:?}",
                index % width,
                image.cells.get(index),
                other.cells.get(index),
                self.row_ansi(y)
            );
        }
        assert_eq!(image.clusters, other.clusters, "{context}: cluster rows");
        assert_eq!(image.cursor, other.cursor, "{context}: cursor");
        assert_eq!(
            image.cursor_point, other.cursor_point,
            "{context}: cursor point"
        );
        if let Some(index) = (0..image.proofs.len().max(other.proofs.len()))
            .find(|index| image.proofs.get(*index) != other.proofs.get(*index))
        {
            panic!(
                "{context}: cell proof ({}, {}) differs",
                index % width,
                index / width
            );
        }
    }

    /// Whether a painter drawing `rect` paints frame row `y` this frame.
    fn paints_row(&self, rect: Rect, y: usize) -> bool {
        // Body and chrome allocations are disjoint. While its producer
        // runs, this body's own damage decides without scanning peers.
        if let Some(kept) = self
            .body
            .kept
            .filter(|kept| self.body.painting && kept.body == rect)
        {
            debug_assert!(
                self.kept_chrome.iter().all(|chrome| {
                    chrome.width == 0
                        || chrome.height == 0
                        || rect.width == 0
                        || rect.height == 0
                        || chrome.x.saturating_add(chrome.width) <= rect.x
                        || rect.x.saturating_add(rect.width) <= chrome.x
                        || chrome.y.saturating_add(chrome.height) <= rect.y
                        || rect.y.saturating_add(rect.height) <= chrome.y
                }),
                "body and chrome allocations must be disjoint"
            );
            return kept.paints(y);
        }
        if self.kept_chrome.iter().any(|kept| {
            kept.x <= rect.x
                && kept.y <= y
                && kept.x.saturating_add(kept.width) >= rect.x.saturating_add(rect.width)
                && y < kept.y.saturating_add(kept.height)
        }) {
            return false;
        }
        self.kept_bodies
            .iter()
            .find(|(kept, _)| kept.body == rect)
            .is_none_or(|(kept, _)| kept.paints(y))
    }

    /// Whether the shared paint admission approved an overlapping body.
    #[cfg(test)]
    pub(super) fn body_overlap_admitted(&self) -> bool {
        self.body.overlap_admitted
    }

    pub(super) fn body_shifted(&self) -> bool {
        self.body.kept.is_some_and(|kept| kept.overlap.is_some())
    }

    /// Map a retained body row from the accepted frame to this frame.
    pub(super) fn shifted_body_row(&self, row: usize) -> Option<usize> {
        let kept = self.body.kept?;
        let overlap = kept.overlap?;
        let destination = overlap.map_row(row)?;
        (!kept.paints(destination)).then_some(destination)
    }

    /// A single fully bounded, full-width retained body eligible for terminal movement.
    pub(super) fn terminal_scroll(&self) -> Option<(Rect, super::cell_map::BodyOverlap)> {
        let mut eligible = self.kept_bodies.iter().filter_map(|(kept, _)| {
            let overlap = kept.overlap?;
            (kept.body.x == 0
                && kept.body.width == self.width()
                && kept.body.y.checked_add(kept.body.height)? <= self.height())
            .then_some((kept.body, overlap))
        });
        let scroll = eligible.next()?;
        eligible.next().is_none().then_some(scroll)
    }

    /// Keep row-owned proofs by reference. Only a physical row painted by
    /// another window needs a merge with its newly staged proof columns.
    pub(super) fn keep_presented_body(&mut self) {
        for (kept, witness) in &self.kept_bodies {
            if let Some(witness) = witness
                && kept.overlap.is_none()
            {
                self.positions.keep_region(witness, kept.painted, None);
            }
        }
    }

    pub(super) fn cursor(&self) -> Option<(usize, usize)> {
        self.cursor
    }

    /// Use frame coordinates from a validated window projection, including
    /// individual cells within a wide glyph or expanded tab.
    pub(super) fn set_cursor(&mut self, cursor: Option<(usize, usize)>) {
        self.cursor = cursor.and_then(|(column, row)| {
            if row >= self.height() || column >= self.width() {
                return None;
            }
            Some((column, row))
        });
    }

    pub(super) fn cursor_point(&self) -> Option<super::cell_map::Hit> {
        self.cursor_point
    }

    pub(super) fn request_cursor(&mut self, request: Option<CursorRequest>) {
        self.cursor_point = request.as_ref().map(|request| request.point);
        self.cursor = request.as_ref().and_then(|request| {
            self.positions
                .accepted_cursor(&request.witness, request.point)
                .filter(|(_, row)| *row == request.row)
        });
        self.cursor_request = request;
    }

    fn capture_cursor(
        request: Option<&CursorRequest>,
        row: usize,
        witness: &super::cell_map::Witness,
        columns: std::ops::Range<usize>,
        bytes: std::ops::Range<usize>,
        run: &provenance::Run,
        plain_len: usize,
    ) -> Option<(usize, usize)> {
        let request = request?;
        let final_boundary = bytes.end == plain_len;
        let column = match request.boundary {
            CursorBoundary::Cell(column)
                if columns.contains(&column)
                    && request.point.byte == run.boundary(bytes.start, false)
                    && request.point.affinity == Affinity::Before =>
            {
                column
            }
            CursorBoundary::Cell(column)
                if final_boundary
                    && column == columns.end
                    && request.point.byte == run.boundary(bytes.end, true)
                    && request.point.affinity == Affinity::After =>
            {
                column
            }
            CursorBoundary::Display(byte) if bytes.contains(&byte) => columns.start,
            CursorBoundary::Display(byte) if byte == bytes.end && final_boundary => columns.end,
            CursorBoundary::Source { byte, .. } if run.kind == Kind::Copied => {
                let before = run.boundary(bytes.start, false);
                let after = run.boundary(bytes.end, true);
                if (before..after).contains(&byte) {
                    columns.start
                } else if byte == after && final_boundary {
                    columns.end
                } else {
                    return None;
                }
            }
            CursorBoundary::Source {
                byte,
                affinity: Affinity::Before,
            } if byte == run.source.start && bytes.start == run.rendered.start => columns.start,
            CursorBoundary::Source {
                byte,
                affinity: Affinity::After,
            } if byte == run.source.end && bytes.end == run.rendered.end => columns.end,
            _ => return None,
        };
        let body = witness.body;
        (row >= body.y
            && row < body.y.saturating_add(body.height)
            && column >= body.x
            && column < body.x.saturating_add(body.width))
        .then_some((column, row))
    }

    fn erase_cursor(&mut self, row: usize, columns: std::ops::Range<usize>) {
        if self
            .cursor
            .is_some_and(|(column, y)| y == row && columns.contains(&column))
        {
            self.cursor = None;
        }
    }

    pub(super) fn row(&self, y: usize) -> &[StyledCell] {
        let width = self.width();
        &self.surface.cells()[y * width..(y + 1) * width]
    }

    fn row_mut(&mut self, y: usize) -> &mut [StyledCell] {
        self.painted_rows[y] = true;
        let width = self.width();
        &mut self.surface.cells_mut()[y * width..(y + 1) * width]
    }

    /// Whether row `y` holds a cluster, whose width a terminal may count
    /// differently from `unicode-width`.
    pub(super) fn has_cluster(&self, y: usize) -> bool {
        self.cluster_rows.get(y).copied().unwrap_or(false)
    }

    /// The text of `cell`, or `None` for a continuation cell.
    pub(super) fn glyph<'a>(
        &'a self,
        cell: &StyledCell,
        scratch: &'a mut [u8; 4],
    ) -> Option<&'a str> {
        if cell.is_wide_continuation() {
            return None;
        }
        if cell.flags & StyledCell::ERASED != 0 {
            return Some(" ");
        }
        if cell.flags & CLUSTER != 0 {
            let start = cell.glyph as usize;
            let end = start + usize::from(cell.arena.slot());
            return Some(self.clusters.get(start..end).unwrap_or(" "));
        }
        if cell.glyph == 0 {
            return Some(" ");
        }
        Some(
            char::from_u32(cell.glyph)
                .unwrap_or(' ')
                .encode_utf8(scratch),
        )
    }

    /// Write styled text at column `x` of row `y`, at most `max` columns
    /// wide and never past the right edge. Returns the column after the
    /// last cell written. The text starts in the plain style; SGR sequences
    /// change it. It records no character map: use `text_mapped` when
    /// patches or the pulse need to find characters of this text.
    pub(super) fn text(&mut self, y: usize, x: usize, styled: &str, max: usize) -> usize {
        self.write_text(y, x, styled, max, false).0
    }

    /// `text`, recording `plain` and the columns of each character for
    /// `patch_chars`, `char_columns`, `byte_columns` and `pulse_columns`.
    pub(super) fn text_mapped(&mut self, y: usize, x: usize, styled: &str, max: usize) -> usize {
        self.write_text(y, x, styled, max, true).0
    }

    /// `text_mapped`, except that text which does not fit ends with `…` in
    /// the last of the `max` columns, in the style of the glyph it replaces.
    /// `plain` and the column map stop before the ellipsis.
    pub(super) fn text_mapped_elided(
        &mut self,
        y: usize,
        x: usize,
        styled: &str,
        max: usize,
    ) -> usize {
        self.text_mapped_elided_ends(y, x, styled, max).painted
    }

    /// `text_mapped_elided`, also reporting where the text stops: before
    /// the `…` when the text was cut, so pointer targets end there.
    pub(super) fn text_mapped_elided_ends(
        &mut self,
        y: usize,
        x: usize,
        styled: &str,
        max: usize,
    ) -> ElidedEnds {
        let (column, cut) = self.write_text(y, x, styled, max, true);
        if !cut || column == x {
            return ElidedEnds::fitted(column);
        }
        let limit = x.saturating_add(max).min(self.width());
        ElidedEnds::elided(self.elide_text(y, x, column, limit))
    }

    fn elide_text(&mut self, y: usize, x: usize, column: usize, limit: usize) -> usize {
        let mut at = column;
        if column >= limit {
            // Make room by dropping the last glyph.
            at = column - 1;
            if self.row(y)[at].is_wide_continuation() && at > x {
                at -= 1;
            }
        }
        let style = Style::of(&self.row(y)[at.min(column - 1)]);
        let row = self.row_mut(y);
        for cell in &mut row[at..column] {
            *cell = cell.erased();
        }
        row[at] = styled_cell('…' as u32, style, 0);
        while let Some(last) = self.columns.last() {
            if usize::from(last.start) < at {
                break;
            }
            self.plain.truncate(last.byte as usize);
            self.columns.pop();
        }
        at + 1
    }

    fn write_text(
        &mut self,
        y: usize,
        x: usize,
        styled: &str,
        max: usize,
        mapped: bool,
    ) -> (usize, bool) {
        self.write_text_in(y, x, styled, max, mapped, 0..self.width())
    }

    fn write_text_in(
        &mut self,
        y: usize,
        x: usize,
        styled: &str,
        max: usize,
        mapped: bool,
        bounds: std::ops::Range<usize>,
    ) -> (usize, bool) {
        self.plain.clear();
        self.columns.clear();
        // A row's span ends at its region: a window whose `max` reaches past
        // its own columns must not erase a neighbour's cell proofs or cursor.
        let limit = x.saturating_add(max).min(bounds.end).max(x);
        self.positions.erase(y, x..limit);
        self.erase_cursor(y, x..limit);
        let width = self.width();
        if y >= self.height() || x >= width || x >= bounds.end || max == 0 {
            return (x, false);
        }
        let mut cut = false;
        if x > bounds.start {
            self.erase_cut_lead(y, x);
        }
        let bytes = styled.as_bytes();
        let mut style = Style::PLAIN;
        let mut column = x;
        let mut geometry = GlyphColumns::new(x);
        let mut index = 0;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte == 0x1B {
                let end = escape_end(bytes, index);
                if let Some(params) = sgr_params(&bytes[index..end]) {
                    apply_sgr(params, &mut style, &mut self.palette);
                    style.attrs &= !self.suppressed_attrs;
                }
                index = end;
                continue;
            }
            if !mapped && geometry.allows_ascii_run() && (b' '..=b'~').contains(&byte) {
                // Printable ASCII: one cell per byte until anything else.
                let run = bytes[index..]
                    .iter()
                    .take(limit - column)
                    .take_while(|byte| (b' '..=b'~').contains(*byte))
                    .count();
                if run == 0 {
                    cut = true;
                    break;
                }
                let row = self.row_mut(y);
                for (cell, byte) in row[column..column + run]
                    .iter_mut()
                    .zip(&bytes[index..index + run])
                {
                    *cell = styled_cell(u32::from(*byte), style, 0);
                }
                geometry.ascii_run(run, bytes[index + run - 1]);
                column = geometry.column();
                index += run;
                continue;
            }
            let ch = if byte < 0x80 {
                byte as char
            } else {
                styled[index..].chars().next().unwrap_or('\u{FFFD}')
            };
            let next = index + ch.len_utf8();
            if ch == '\n' {
                break;
            }
            if mapped {
                self.columns.push(CharColumns {
                    byte: self.plain.len() as u32,
                    start: column as u16,
                    end: column as u16,
                });
                self.plain.push(ch);
            }
            index = next;
            if ch == '\t' {
                let spaces = pere_text::tab_width(column - x).min(limit - column);
                for cell in &mut self.row_mut(y)[column..column + spaces] {
                    *cell = styled_cell(b' ' as u32, style, 0);
                }
                geometry.tab(limit);
                column = geometry.column();
                if mapped {
                    self.columns.last_mut().unwrap().end = column as u16;
                }
                if column == limit {
                    cut = index < bytes.len() && bytes[index] != b'\n';
                    break;
                }
                continue;
            }
            match geometry.push(ch) {
                GlyphAdvance::Ignore => continue,
                GlyphAdvance::Append { start: at, widened } => {
                    if widened {
                        if geometry.column() > limit {
                            let row = self.row_mut(y);
                            row[at] = styled_cell(b' ' as u32, Style::of(&row[at]), 0);
                            self.building_at = None;
                            cut = true;
                            break;
                        }
                        let row = self.row_mut(y);
                        row[at].flags |= StyledCell::WIDE_LEAD;
                        row[column] =
                            styled_cell(0, Style::of(&row[at]), StyledCell::WIDE_CONTINUATION);
                        column = geometry.column();
                        if mapped {
                            for entry in self.columns.iter_mut().rev().take(2) {
                                entry.end = column as u16;
                            }
                        }
                    }
                    self.append_to_cluster(y, at, ch);
                }
                GlyphAdvance::Cell { start, width: size } => {
                    if geometry.column() > limit {
                        if mapped {
                            self.columns.pop();
                            self.plain.truncate(self.plain.len() - ch.len_utf8());
                        }
                        cut = true;
                        break;
                    }
                    let row = self.row_mut(y);
                    if size == 2 {
                        row[start] = styled_cell(ch as u32, style, StyledCell::WIDE_LEAD);
                        row[start + 1] = styled_cell(0, style, StyledCell::WIDE_CONTINUATION);
                    } else {
                        row[start] = styled_cell(ch as u32, style, 0);
                    }
                    column = geometry.column();
                    if mapped {
                        self.columns.last_mut().unwrap().end = column as u16;
                    }
                }
            }
        }
        self.finish_cluster();
        if column < bounds.end {
            self.erase_cut_continuation(y, column);
        }
        (column, cut)
    }

    /// Write `text` in one style, as `text_mapped` does for unstyled text.
    pub(super) fn text_styled(
        &mut self,
        y: usize,
        x: usize,
        text: &str,
        max: usize,
        style: Style,
    ) -> usize {
        let end = self.write_text(y, x, text, max, true).0;
        self.set_style(y, x, end, style);
        end
    }

    /// Write `text` in `face`.
    pub(super) fn text_face(
        &mut self,
        y: usize,
        x: usize,
        text: &str,
        max: usize,
        face: &FaceSpec,
    ) -> usize {
        let style = self.style_of(face);
        self.text_styled(y, x, text, max, style)
    }

    /// The canvas style of `face`.
    pub(super) fn style_of(&mut self, face: &FaceSpec) -> Style {
        Style {
            fg: face.fg.map_or(DEFAULT_COLOR, |rgb| self.palette.rgb(rgb)),
            bg: face.bg.map_or(DEFAULT_COLOR, |rgb| self.palette.rgb(rgb)),
            attrs: face.attrs,
        }
    }

    /// The style of a plain cell with `patch` laid over it, as `patch`
    /// would leave a cell just written by `text`.
    pub(super) fn patched_style(&mut self, patch: Patch) -> Style {
        Style {
            fg: patch.fg.map_or(DEFAULT_COLOR, |rgb| self.palette.rgb(rgb)),
            bg: patch.bg.map_or(DEFAULT_COLOR, |rgb| self.palette.rgb(rgb)),
            attrs: patch.attrs & !self.suppressed_attrs,
        }
    }

    /// Write the one-column glyph `ch` into `n` cells from column `x` of row
    /// `y` in `style`, never past `bounds`: what `n` one-cell `text` writes
    /// followed by a patch leave, without parsing text or resolving colours
    /// per cell. Borders use it on every frame.
    fn fill_glyph_in(
        &mut self,
        y: usize,
        x: usize,
        n: usize,
        ch: char,
        style: Style,
        bounds: std::ops::Range<usize>,
    ) {
        debug_assert_eq!(ch.width(), Some(1), "{ch:?} is one column wide");
        self.plain.clear();
        self.columns.clear();
        let limit = x.saturating_add(n).min(bounds.end).max(x);
        self.positions.erase(y, x..limit);
        self.erase_cursor(y, x..limit);
        let width = self.width();
        if y >= self.height() || x >= width || x >= bounds.end || n == 0 {
            return;
        }
        if x > bounds.start {
            self.erase_cut_lead(y, x);
        }
        let limit = limit.min(width);
        for cell in &mut self.row_mut(y)[x..limit] {
            *cell = styled_cell(ch as u32, style, 0);
        }
        if limit < bounds.end {
            self.erase_cut_continuation(y, limit);
        }
    }

    /// A wide glyph whose continuation is at `x` loses its lead to a write
    /// starting there; blank the lead, as a terminal does.
    fn erase_cut_lead(&mut self, y: usize, x: usize) {
        if x > 0 && x < self.width() && self.row(y)[x].is_wide_continuation() {
            let row = self.row_mut(y);
            row[x - 1] = row[x - 1].erased();
        }
    }

    /// A write ending at `x` over a wide glyph's lead leaves its
    /// continuation alone; blank it.
    fn erase_cut_continuation(&mut self, y: usize, x: usize) {
        if x < self.width() && self.row(y)[x].is_wide_continuation() {
            let row = self.row_mut(y);
            row[x] = row[x].erased();
        }
    }

    fn append_to_cluster(&mut self, y: usize, at: usize, ch: char) {
        if self.building_at != Some((y, at)) {
            self.finish_cluster();
            self.building.clear();
            let cell = self.row(y)[at];
            if cell.flags & CLUSTER != 0 {
                let start = cell.glyph as usize;
                let end = start + usize::from(cell.arena.slot());
                self.building
                    .push_str(self.clusters.get(start..end).unwrap_or(" "));
            } else {
                self.building
                    .push(char::from_u32(cell.glyph).unwrap_or(' '));
            }
            self.building_at = Some((y, at));
        }
        if self.building.len() + ch.len_utf8() <= MAX_CLUSTER_BYTES {
            self.building.push(ch);
        }
    }

    /// Store the cluster being written in the arena and point its cell at it.
    fn finish_cluster(&mut self) {
        let Some((y, at)) = self.building_at.take() else {
            return;
        };
        let text = std::mem::take(&mut self.building);
        let offset = self.intern_cluster(&text);
        let cell = &mut self.row_mut(y)[at];
        cell.glyph = offset;
        cell.flags |= CLUSTER;
        cell.arena = GlyphArenaId::from_parts(text.len() as u16, 0);
        self.cluster_rows[y] = true;
        let words = self.width().div_ceil(64);
        self.cluster_columns[y * words + at / 64] |= 1 << (at % 64);
        self.building = text;
    }

    /// The arena offset of `text`, which the arena stores once.
    fn intern_cluster(&mut self, text: &str) -> u32 {
        let mut hasher = ColorHasher::default();
        hasher.write(text.as_bytes());
        let key = hasher.finish();
        if let Some(&offset) = self.cluster_index.get(&key) {
            let start = offset as usize;
            if self.clusters.get(start..start + text.len()) == Some(text) {
                return offset;
            }
        }
        let offset = self.clusters.len() as u32;
        self.clusters.push_str(text);
        self.cluster_index.entry(key).or_insert(offset);
        offset
    }

    pub(super) fn capture_positions(
        &mut self,
        row: usize,
        witness: &super::cell_map::Witness,
        fill: impl FnOnce(&mut Vec<provenance::Run>),
    ) {
        let mut runs = std::mem::take(&mut self.positions.scratch);
        runs.clear();
        fill(&mut runs);
        let owner = self.positions.owner(witness);
        let mut group: Option<(usize, usize, usize, usize)> = None;
        let mut cursor = None;
        // Snapshot and row applicability are constant for this capture.
        let request = self
            .cursor_request
            .as_ref()
            .filter(|request| request.row == row && request.witness == *witness);
        let plain_len = self.plain.len();
        let mut capture = |start, end, from, to| {
            if let Some(run) = super::cell_map::correspondence_run(&runs, from..to) {
                self.positions.glyph(
                    owner,
                    row,
                    start..end,
                    run.boundary(from, false),
                    run.boundary(to, true),
                    self.plain[from..to]
                        .chars()
                        .any(|ch| ch.is_alphanumeric() || ch == '_'),
                );
                if to == plain_len {
                    self.positions.boundary_with_affinities(
                        owner,
                        row,
                        end,
                        super::cell_map::Hit {
                            byte: run.boundary(to, true),
                            affinity: Affinity::After,
                        },
                        run.kind == provenance::Kind::Copied,
                    );
                }
                cursor = cursor.or_else(|| {
                    Self::capture_cursor(
                        request,
                        row,
                        witness,
                        start..end,
                        from..to,
                        run,
                        plain_len,
                    )
                });
            }
        };
        // Glyph geometry is already produced by the one text decoder.
        // A cluster can combine several character records into one cell span.
        for (index, character) in self.columns.iter().enumerate() {
            let from = character.byte as usize;
            let to = self
                .columns
                .get(index + 1)
                .map_or(self.plain.len(), |next| next.byte as usize);
            let start = usize::from(character.start);
            let end = usize::from(character.end);
            if let Some((_, last_end, _, last_byte)) = group
                .as_mut()
                .filter(|(_, last_end, _, _)| start < *last_end || start == end)
            {
                *last_end = (*last_end).max(end);
                *last_byte = to;
                continue;
            }
            if let Some((start, end, from, to)) = group.take() {
                capture(start, end, from, to);
            }
            group = (start < end).then_some((start, end, from, to));
        }
        if let Some((start, end, from, to)) = group {
            capture(start, end, from, to);
        }
        // Omitted source bytes have no painted hit, but a producer may prove
        // their exact displayed boundary (for example a stripped CRLF). Use
        // the existing decoder geometry, never an inferred source column.
        if cursor.is_none()
            && let Some(request) = request
            && let CursorBoundary::Source { byte, .. } = request.boundary
        {
            let boundary = runs.iter().find_map(|run| {
                (run.kind == provenance::Kind::Hidden
                    && run.rendered.is_empty()
                    && run.source.start <= byte
                    && byte <= run.source.end
                    && run.rendered.start <= plain_len)
                    .then_some(run.rendered.start)
            });
            let column = boundary.and_then(|boundary| {
                if boundary == plain_len {
                    Some(
                        self.columns
                            .last()
                            .map_or(witness.body.x, |character| usize::from(character.end)),
                    )
                } else {
                    let index = self
                        .columns
                        .partition_point(|character| (character.byte as usize) < boundary);
                    self.columns
                        .get(index)
                        .filter(|character| character.byte as usize == boundary)
                        .map(|character| usize::from(character.start))
                }
            });
            if let Some(column) = column.filter(|column| {
                row >= witness.body.y
                    && row < witness.body.y.saturating_add(witness.body.height)
                    && *column >= witness.body.x
                    && *column < witness.body.x.saturating_add(witness.body.width)
            }) {
                cursor = Some((column, row));
            }
        }
        // Empty content may be surrounded by a block border or indentation.
        // Its producer proves the position within that decorated row; the
        // decoder supplies geometry, exactly as for nonempty content.
        for run in runs.iter().filter(|run| {
            run.kind == provenance::Kind::Copied
                && run.rendered.is_empty()
                && run.source.is_empty()
                && run.rendered.start <= plain_len
        }) {
            let boundary = run.rendered.start;
            let column = if boundary == plain_len {
                self.columns
                    .last()
                    .map_or(witness.body.x, |character| usize::from(character.end))
            } else {
                let index = self
                    .columns
                    .partition_point(|character| (character.byte as usize) < boundary);
                let Some(character) = self.columns.get(index) else {
                    continue;
                };
                if character.byte as usize != boundary {
                    continue;
                }
                usize::from(character.start)
            };
            if column < witness.body.x
                || column >= witness.body.x.saturating_add(witness.body.width)
            {
                continue;
            }
            let hit = super::cell_map::Hit {
                byte: run.source.start,
                affinity: Affinity::Before,
            };
            self.positions.boundary(owner, row, column, hit);
            if cursor.is_none()
                && let Some(request) = request
            {
                let proved = match request.boundary {
                    CursorBoundary::Source { byte, .. } => byte == hit.byte,
                    CursorBoundary::Display(byte) => byte == boundary,
                    CursorBoundary::Cell(target) => target == column && request.point == hit,
                };
                if proved {
                    cursor = Some((column, row));
                }
            }
        }
        if self.region_paint.is_some() || self.source_search.is_some() {
            let region = self
                .region_paint
                .as_ref()
                .filter(|(region, _)| region.witness == *witness)
                .cloned();
            self.paint_source_effects(row, &witness.snapshot, &runs, region.as_ref());
        }
        self.positions.scratch = runs;
        if let Some(cursor) = cursor {
            self.set_cursor(Some(cursor));
            self.cursor_request = None;
        }
    }

    /// Search painting consumes producer correspondence without publishing pointer authority.
    pub(super) fn capture_search(
        &mut self,
        row: usize,
        snapshot: &super::cell_map::Snapshot,
        fill: impl FnOnce(&mut Vec<provenance::Run>),
    ) {
        if self.source_search.is_none() {
            return;
        }
        let mut runs = std::mem::take(&mut self.positions.scratch);
        runs.clear();
        fill(&mut runs);
        self.paint_source_effects(row, snapshot, &runs, None);
        self.positions.scratch = runs;
    }

    fn paint_source_effects(
        &mut self,
        row: usize,
        snapshot: &Snapshot,
        runs: &[provenance::Run],
        region: Option<&(RegionPaint, Patch)>,
    ) {
        let search = self.source_search.clone();
        if region.is_none() && search.is_none() {
            return;
        }
        let region_row_end = region.map(|_| {
            runs.iter()
                .filter(|run| !run.rendered.is_empty())
                .map(|run| run.rendered.end)
                .max()
                .unwrap_or(0)
        });
        for run in runs {
            if !matches!(run.kind, Kind::Copied | Kind::Replacement) {
                continue;
            }
            if let Some((region, patch)) = region {
                let start = run.source.start.max(region.bytes.start);
                let end = run.source.end.min(region.bytes.end);
                if start < end {
                    let rendered = if run.kind == Kind::Copied {
                        run.rendered.start + start - run.source.start
                            ..run.rendered.start + end - run.source.start
                    } else {
                        run.rendered.clone()
                    };
                    patch_byte_span(self, row, rendered.start, rendered.end, *patch);
                }
                // A filled row may contain later physical lines. Only its
                // last visible run can extend a proved newline to the edge.
                let byte = run.source.end;
                let newline = snapshot.text(byte..byte.saturating_add(1)) == Some("\n")
                    || snapshot.text(byte..byte.saturating_add(2)) == Some("\r\n");
                if run.kind == Kind::Copied
                    && newline
                    && region.bytes.contains(&byte)
                    && Some(run.rendered.end) == region_row_end
                    && run.rendered.end <= self.plain.len()
                {
                    let column = self
                        .byte_columns(run.rendered.end, run.rendered.end + 1)
                        .map(|(from, _)| from)
                        .unwrap_or_else(|| {
                            self.columns
                                .last()
                                .map_or(region.witness.body.x, |ch| usize::from(ch.end))
                        });
                    self.patch(
                        row,
                        column,
                        region.witness.body.x + region.witness.body.width,
                        *patch,
                    );
                }
            }
            let Some(search) = search.as_ref().filter(|_| !run.rendered.is_empty()) else {
                continue;
            };
            let Some((resource, source)) = snapshot.copied_range(run.source.clone()) else {
                continue;
            };
            if !Arc::ptr_eq(resource, &search.resource) {
                continue;
            }
            let first = search.spans.partition_point(|span| span.1 <= source.start);
            for &(start, end, current) in &search.spans[first..] {
                if start >= source.end {
                    break;
                }
                let (from, to) = if run.kind == Kind::Copied {
                    (
                        run.rendered.start + start.max(source.start) - source.start,
                        run.rendered.start + end.min(source.end) - source.start,
                    )
                } else {
                    (run.rendered.start, run.rendered.end)
                };
                patch_byte_span(self, row, from, to, match_patch(current));
            }
        }
    }

    /// The plain text of the last `text` call, up to where it was clipped.
    pub(super) fn plain(&self) -> &str {
        &self.plain
    }

    /// The columns covered by characters `from..to` of the last `text`
    /// call, or `None` when none of them was written.
    pub(super) fn char_columns(&self, from: usize, to: usize) -> Option<(usize, usize)> {
        let first = self.columns.get(from)?;
        let last = self
            .columns
            .get(to.min(self.columns.len()).checked_sub(1)?)?;
        (to > from).then_some((usize::from(first.start), usize::from(last.end)))
    }

    /// The columns covered by bytes `from..to` of `plain`.
    pub(super) fn byte_columns(&self, from: usize, to: usize) -> Option<(usize, usize)> {
        let first = self
            .columns
            .partition_point(|char| (char.byte as usize) < from);
        let end = self
            .columns
            .partition_point(|char| (char.byte as usize) < to);
        self.char_columns(first, end)
    }

    /// Blank row `y` as `begin_frame` does: no text, the terminal's
    /// default colours and no attributes, so a row drawn over what another
    /// view left there shows none of it.
    pub(super) fn clear_row(&mut self, y: usize) {
        self.clear_row_in(y, 0..self.width());
    }

    fn clear_row_in(&mut self, y: usize, bounds: std::ops::Range<usize>) {
        self.positions.erase(y, bounds.clone());
        self.erase_cursor(y, bounds.clone());
        if y >= self.height() {
            return;
        }
        if self
            .building_at
            .is_some_and(|(row, x)| row == y && bounds.contains(&x))
        {
            self.building_at = None;
        }
        self.row_mut(y)[bounds.clone()].fill(BLANK);
        self.clear_cluster_columns(y, bounds);
    }

    /// One bit per cluster-bearing cell lets a partial clear retire its
    /// cluster flag without inspecting a kept neighbour's cells.
    fn clear_cluster_columns(&mut self, y: usize, bounds: std::ops::Range<usize>) {
        let words = self.width().div_ceil(64);
        let row = &mut self.cluster_columns[y * words..(y + 1) * words];
        let mut left = bounds.start;
        while left < bounds.end {
            let end = bounds.end.min((left / 64 + 1) * 64);
            let low = u64::MAX << (left % 64);
            let high = u64::MAX >> (63 - (end - 1) % 64);
            row[left / 64] &= !(low & high);
            left = end;
        }
        self.cluster_rows[y] = row.iter().any(|word| *word != 0);
    }

    /// Give columns `from..to` of row `y` exactly `style`.
    pub(super) fn set_style(&mut self, y: usize, from: usize, to: usize, mut style: Style) {
        if y >= self.height() {
            return;
        }
        let to = to.min(self.width());
        style.attrs &= !self.suppressed_attrs;
        for cell in &mut self.row_mut(y)[from.min(to)..to] {
            cell.fg = style.fg;
            cell.bg = style.bg;
            cell.attrs = style.attrs;
        }
    }

    /// Apply `patch` to columns `from..to` of row `y`.
    pub(super) fn patch(&mut self, y: usize, from: usize, to: usize, patch: Patch) {
        if y >= self.height() {
            return;
        }
        let to = to.min(self.width());
        if from >= to {
            return;
        }
        let fg = patch.fg.map(|rgb| self.palette.rgb(rgb));
        let bg = patch.bg.map(|rgb| self.palette.rgb(rgb));
        let attrs = patch.attrs & !self.suppressed_attrs;
        for cell in &mut self.row_mut(y)[from..to] {
            if let Some(fg) = fg {
                cell.fg = fg;
            }
            if let Some(bg) = bg {
                cell.bg = bg;
            }
            cell.attrs |= attrs;
        }
    }

    /// Apply `patch` to each range of characters of the last `text` call.
    /// Ranges are character offsets into `plain`, end exclusive.
    pub(super) fn patch_chars(&mut self, y: usize, ranges: &[(usize, usize)], patch: Patch) {
        self.patch_chars_in(y, ranges, patch, 0..self.width());
    }

    fn patch_chars_in(
        &mut self,
        y: usize,
        ranges: &[(usize, usize)],
        patch: Patch,
        bounds: std::ops::Range<usize>,
    ) {
        for &(from, to) in ranges {
            if let Some((start, end)) = self.char_columns(from, to) {
                self.patch(y, start.max(bounds.start), end.min(bounds.end), patch);
            }
        }
    }

    /// Fill the ordinary background under overlays. The draw-local region
    /// is an underlay too; search and other nondefault backgrounds survive.
    pub(super) fn fill_background(&mut self, y: usize, from: usize, to: usize, rgb: [u8; 3]) {
        if y >= self.height() {
            return;
        }
        let bg = self.palette.rgb(rgb);
        if let Some(rgb) = self.region_paint.as_ref().and_then(|(_, patch)| patch.bg) {
            let underlay = self.palette.rgb(rgb);
            self.fill_backgrounds(y, from, to, [DEFAULT_COLOR, underlay], bg);
        } else {
            self.fill_backgrounds(y, from, to, [DEFAULT_COLOR], bg);
        }
    }

    // Preserve the original cell loop for the default-only specialization.
    #[inline(always)]
    fn fill_backgrounds<const N: usize>(
        &mut self,
        y: usize,
        from: usize,
        to: usize,
        backgrounds: [u16; N],
        bg: u16,
    ) {
        let to = to.min(self.width());
        for cell in &mut self.row_mut(y)[from.min(to)..to] {
            if backgrounds.contains(&cell.bg) {
                cell.bg = bg;
            }
        }
    }

    /// Paint the landing pulse's background over columns `from..to`, and
    /// lighten a blue truecolour foreground by `strength`, so a link stays
    /// readable on the pulse.
    pub(super) fn pulse(&mut self, y: usize, from: usize, to: usize, rgb: [u8; 3], strength: f32) {
        if y >= self.height() {
            return;
        }
        let to = to.min(self.width());
        let bg = self.palette.rgb(rgb);
        for column in from.min(to)..to {
            let cell = self.row(y)[column];
            let fg = self
                .palette
                .rgb_of(cell.fg)
                .and_then(|fg| pulse_foreground(fg, strength))
                .map(|fg| self.palette.rgb(fg));
            let cell = &mut self.row_mut(y)[column];
            cell.bg = bg;
            if let Some(fg) = fg {
                cell.fg = fg;
            }
        }
    }

    /// The columns the landing pulse covers in the last `text` call: the
    /// first occurrence of `needle`, or the text without surrounding blanks
    /// when `needle` is empty.
    pub(super) fn pulse_columns(&self, needle: &str) -> Option<(usize, usize)> {
        self.pulse_columns_at(needle, None)
    }

    /// [`Canvas::pulse_columns`] for the occurrence of `needle` starting at
    /// character `at` of the text, when it is there; otherwise the first.
    pub(super) fn pulse_columns_at(
        &self,
        needle: &str,
        at: Option<usize>,
    ) -> Option<(usize, usize)> {
        if let Some(start) = needle_at(&self.plain, needle, at) {
            return self.byte_columns(start, start + needle.len());
        }
        if needle.is_empty() {
            let trimmed = self.plain.trim_end();
            let content = trimmed.trim_start();
            if content.is_empty() {
                return None;
            }
            let start = trimmed.len() - content.len();
            self.byte_columns(start, trimmed.len())
        } else {
            let start = self.plain.find(needle)?;
            self.byte_columns(start, start + needle.len())
        }
    }

    /// Copy `other`, a canvas of the same size, into this one: cells,
    /// clusters and colours.
    pub(super) fn copy_from(&mut self, other: &Canvas) {
        self.painted_rows.fill(true);
        if other.width() != self.width() || other.height() != self.height() {
            return;
        }
        self.remap.clear();
        self.remap.resize(other.palette.values.len(), DEFAULT_COLOR);
        for (id, value) in other.palette.values.iter().enumerate() {
            self.remap[id] = self.palette.id(*value);
        }
        let remap = &self.remap;
        let map = |id: u16| remap.get(usize::from(id)).copied().unwrap_or(DEFAULT_COLOR);
        let allowed_attrs = !self.suppressed_attrs;
        for (target, source) in self
            .surface
            .cells_mut()
            .iter_mut()
            .zip(other.surface.cells())
        {
            *target = StyledCell {
                fg: map(source.fg),
                bg: map(source.bg),
                attrs: source.attrs & allowed_attrs,
                ..*source
            };
        }
        for (index, source) in other.surface.cells().iter().enumerate() {
            if source.flags & CLUSTER != 0 {
                let start = source.glyph as usize;
                let end = start + usize::from(source.arena.slot());
                let offset = self.intern_cluster(other.clusters.get(start..end).unwrap_or(" "));
                self.surface.cells_mut()[index].glyph = offset;
            }
        }
        self.cluster_rows.copy_from_slice(&other.cluster_rows);
        self.cluster_columns.copy_from_slice(&other.cluster_columns);
    }

    /// Append `cells` of this canvas to `out` as terminal output: SGR when
    /// the style changes, then each glyph. `current` is the style the
    /// terminal has, `None` when unknown.
    #[inline(always)] // Keep the ordinary encoder identical across diagnostic instantiations.
    pub(super) fn encode(
        &self,
        cells: &[StyledCell],
        current: &mut Option<Style>,
        out: &mut Vec<u8>,
    ) {
        let mut scratch = [0; 4];
        for cell in cells {
            let style = Style::of(cell);
            if *current != Some(style) {
                self.write_style(style, out);
                *current = Some(style);
            }
            if cell.flags == 0 && (u32::from(b' ')..0x7F).contains(&cell.glyph) {
                out.push(cell.glyph as u8);
            } else if let Some(glyph) = self.glyph(cell, &mut scratch) {
                out.extend_from_slice(glyph.as_bytes());
            }
        }
    }

    #[inline(always)] // Do not charge ordinary cells for diagnostic style sharing.
    fn write_style(&self, style: Style, out: &mut Vec<u8>) {
        out.extend_from_slice(b"\x1b[0");
        if style.fg != DEFAULT_COLOR {
            self.palette.write_color(out, 38, style.fg);
        }
        for (bit, code) in ATTRIBUTE_CODES {
            if style.attrs & bit != 0 {
                out.push(b';');
                push_decimal(out, u32::from(code));
            }
        }
        if style.bg != DEFAULT_COLOR {
            self.palette.write_color(out, 48, style.bg);
        }
        out.push(b'm');
    }

    /// Encode a temporary presentation background without changing cells,
    /// palette identities, damage, or correspondence proofs.
    pub(super) fn encode_background(
        &self,
        cell: &StyledCell,
        background: Option<[u8; 3]>,
        out: &mut Vec<u8>,
    ) {
        self.write_style(Style::of(cell), out);
        if let Some(background) = background {
            Self::encode_background_override(background, cell.attrs & Face::REVERSE != 0, out);
        }
        let mut scratch = [0; 4];
        if let Some(glyph) = self.glyph(cell, &mut scratch) {
            out.extend_from_slice(glyph.as_bytes());
        }
    }

    /// Write only the physical background override between an already
    /// encoded normal style and its glyph. Reverse video swaps channels.
    pub(super) fn encode_background_override(
        background: [u8; 3],
        reversed: bool,
        out: &mut Vec<u8>,
    ) {
        write_rgb(out, if reversed { 38 } else { 48 }, background);
    }

    /// Row `y` as its glyphs, without styles.
    #[cfg(test)]
    pub(super) fn row_text(&self, y: usize) -> String {
        let mut scratch = [0; 4];
        let mut text = String::new();
        for cell in self.row(y) {
            if let Some(glyph) = self.glyph(cell, &mut scratch) {
                text.push_str(glyph);
            }
        }
        text
    }

    /// Row `y` encoded as the terminal receives it, ending with a reset.
    #[cfg(test)]
    pub(super) fn row_ansi(&self, y: usize) -> String {
        let mut out = Vec::new();
        let mut current = Some(Style::PLAIN);
        self.encode(self.row(y), &mut current, &mut out);
        out.extend_from_slice(b"\x1b[0m");
        String::from_utf8(out).unwrap()
    }

    /// Every row, each after a cursor move to its start.
    #[cfg(test)]
    pub(super) fn ansi(&self) -> String {
        (0..self.height())
            .map(|y| format!("\x1b[{};1H{}", y + 1, self.row_ansi(y)))
            .collect()
    }

    /// Every row's text, one line each.
    #[cfg(test)]
    pub(super) fn text_rows(&self) -> Vec<String> {
        (0..self.height()).map(|y| self.row_text(y)).collect()
    }
}

const ATTRIBUTE_CODES: [(u16, u8); 7] = [
    (Face::BOLD, 1),
    (Face::DIM, 2),
    (Face::ITALIC, 3),
    (Face::UNDERLINE, 4),
    (Face::REVERSE, 7),
    (Face::STRIKE, 9),
    (Face::OVERLINE, 53),
];

const fn styled_cell(glyph: u32, style: Style, flags: u16) -> StyledCell {
    StyledCell {
        glyph,
        arena: GlyphArenaId::from_parts(0, 0),
        fg: style.fg,
        bg: style.bg,
        attrs: style.attrs,
        flags,
    }
}

/// The parameters of an SGR sequence, or `None` for any other escape.
fn sgr_params(sequence: &[u8]) -> Option<&[u8]> {
    let params = sequence.strip_prefix(b"\x1b[")?.strip_suffix(b"m")?;
    params
        .iter()
        .all(|byte| byte.is_ascii_digit() || *byte == b';' || *byte == b':')
        .then_some(params)
}

fn apply_sgr(params: &[u8], style: &mut Style, palette: &mut Palette) {
    let mut values = params
        .split(|byte| *byte == b';' || *byte == b':')
        .map(|digits| {
            digits.iter().fold(0u32, |value, digit| {
                value
                    .saturating_mul(10)
                    .saturating_add(u32::from(digit - b'0'))
            })
        });
    // "\x1b[m" has one empty parameter, which is 0.
    while let Some(code) = values.next() {
        match code {
            0 => *style = Style::PLAIN,
            1 => style.attrs |= Face::BOLD,
            2 => style.attrs |= Face::DIM,
            3 => style.attrs |= Face::ITALIC,
            4 => style.attrs |= Face::UNDERLINE,
            7 => style.attrs |= Face::REVERSE,
            9 => style.attrs |= Face::STRIKE,
            22 => style.attrs &= !(Face::BOLD | Face::DIM),
            23 => style.attrs &= !Face::ITALIC,
            24 => style.attrs &= !Face::UNDERLINE,
            27 => style.attrs &= !Face::REVERSE,
            29 => style.attrs &= !Face::STRIKE,
            53 => style.attrs |= Face::OVERLINE,
            55 => style.attrs &= !Face::OVERLINE,
            30..=37 => style.fg = palette.indexed((code - 30) as u8),
            90..=97 => style.fg = palette.indexed((code - 90 + 8) as u8),
            39 => style.fg = DEFAULT_COLOR,
            40..=47 => style.bg = palette.indexed((code - 40) as u8),
            100..=107 => style.bg = palette.indexed((code - 100 + 8) as u8),
            49 => style.bg = DEFAULT_COLOR,
            38 | 48 => {
                let color = match values.next() {
                    Some(5) => values
                        .next()
                        .map(|index| palette.indexed(index.min(255) as u8)),
                    Some(2) => {
                        let rgb = [values.next(), values.next(), values.next()];
                        match rgb {
                            [Some(red), Some(green), Some(blue)] => Some(palette.rgb([
                                red.min(255) as u8,
                                green.min(255) as u8,
                                blue.min(255) as u8,
                            ])),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some(color) = color {
                    if code == 38 {
                        style.fg = color;
                    } else {
                        style.bg = color;
                    }
                }
            }
            _ => {}
        }
    }
}

/// A blue link foreground lightened towards white by `strength`, or `None`
/// when the colour is not blue enough to need it.
fn pulse_foreground([red, green, blue]: [u8; 3], strength: f32) -> Option<[u8; 3]> {
    if strength <= 0.0 || blue <= red.saturating_add(25) || blue <= green.saturating_add(20) {
        return None;
    }
    let lighten = |original: u8, target: f32| {
        (f32::from(original) + (target - f32::from(original)) * strength).round() as u8
    };
    Some([
        lighten(red, 235.0),
        lighten(green, 242.0),
        lighten(blue, 255.0),
    ])
}

/// SGR state carried when a text adapter hides bytes or divides a line.
/// The canvas resets each write, so adapters replay the active prefix.
#[derive(Default)]
pub(super) struct SgrState(String);

impl SgrState {
    pub(super) fn update(&mut self, sequence: &str) {
        if sequence == "\x1b[0m" || sequence == "\x1b[m" {
            self.0.clear();
        } else {
            self.0.push_str(sequence);
        }
    }

    pub(super) fn update_text(&mut self, mut text: &str) {
        while let Some(at) = text.find("\x1b[") {
            text = &text[at..];
            let Some(end) = text.find('m') else { break };
            self.update(&text[..=end]);
            text = &text[end + 1..];
        }
    }

    pub(super) fn prefix(&self) -> &str {
        &self.0
    }
}

/// The byte offset in `text` of `needle` when it starts at character `at`.
pub(super) fn needle_at(text: &str, needle: &str, at: Option<usize>) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    let (start, _) = text.char_indices().nth(at?)?;
    text[start..].starts_with(needle).then_some(start)
}

#[cfg(test)]
mod tests;
