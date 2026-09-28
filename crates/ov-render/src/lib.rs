//! Allocation-free visible-cell painting primitives for `ov`.
//!
//! This crate owns no document parser, terminal writer, or global UI state.
//! Callers prepare a bounded window segment, sorted overlay layers, output
//! cells, and cursor scratch before entering the paint path.

#![forbid(unsafe_code)]

mod cell;
pub mod legacy;
mod overlay;
mod scratch;
mod surface;
mod theme;

pub use cell::{BaseCell, Face, GlyphArenaId, StylePatch, StyledCell};
pub use overlay::{OverlayLayer, OverlaySpan, PaintError, PaintPlan, PlanError};
pub use scratch::PaintScratch;
pub use surface::{DiffRun, DiffRuns, FrameComposer, Rect, SurfaceError, WindowSurface};
pub use theme::{NameCatalog, Rgb, ThemeError, ThemePalette};
