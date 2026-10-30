use std::ops::Range;

use crate::{BaseCell, Face, StylePatch, StyledCell};

/// A range in display-cell coordinates relative to one prepared segment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(C)]
pub struct OverlaySpan {
    pub start: u32,
    pub end: u32,
    pub style: StylePatch,
}

/// One overlay stream. Ranges within a stream may touch but not overlap;
/// overlapping effects belong to separate layers. A plan applies its layers
/// in slice order, so a later layer wins any channel it shares with an
/// earlier one: the slice order is the priority.
#[derive(Clone, Copy, Debug)]
pub struct OverlayLayer<'a> {
    pub spans: &'a [OverlaySpan],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlanError {
    SegmentTooLarge,
    /// A base cell names a face the plan's face table does not have.
    MissingFace {
        cell: usize,
        face: u16,
    },
    InvalidSpan {
        layer: usize,
        span: usize,
    },
    OverlappingSpans {
        layer: usize,
        span: usize,
    },
    InvalidStyleMask {
        layer: usize,
        span: usize,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaintError {
    InvalidRange,
    NeedOutput { needed: usize, available: usize },
    NeedCursors { needed: usize, available: usize },
}

/// Validated, borrowed paint inputs. Construct this from prepared visible
/// segment data, not from an entire document's unfiltered match list.
pub struct PaintPlan<'a> {
    base: &'a [BaseCell],
    faces: &'a [Face],
    layers: &'a [OverlayLayer<'a>],
}

impl<'a> PaintPlan<'a> {
    /// Validate ordering once during preparation, outside the cell loop.
    pub fn new(
        base: &'a [BaseCell],
        faces: &'a [Face],
        layers: &'a [OverlayLayer<'a>],
    ) -> Result<Self, PlanError> {
        if u32::try_from(base.len()).is_err() {
            return Err(PlanError::SegmentTooLarge);
        }
        // Checking faces here, not while painting, means a bad face ID can
        // never leave the caller's output half-written.
        if let Some(cell) = base
            .iter()
            .position(|cell| cell.face as usize >= faces.len())
        {
            return Err(PlanError::MissingFace {
                cell,
                face: base[cell].face,
            });
        }
        for (layer_index, layer) in layers.iter().enumerate() {
            let mut last_end = 0;
            for (span_index, span) in layer.spans.iter().enumerate() {
                if span.start >= span.end || span.end as usize > base.len() {
                    return Err(PlanError::InvalidSpan {
                        layer: layer_index,
                        span: span_index,
                    });
                }
                if span_index > 0 && span.start < last_end {
                    return Err(PlanError::OverlappingSpans {
                        layer: layer_index,
                        span: span_index,
                    });
                }
                if span.style.mask & !StylePatch::COLORS != 0
                    || span.style.attrs_set & span.style.attrs_clear != 0
                {
                    return Err(PlanError::InvalidStyleMask {
                        layer: layer_index,
                        span: span_index,
                    });
                }
                last_end = span.end;
            }
        }
        Ok(Self {
            base,
            faces,
            layers,
        })
    }

    /// Paint one dirty cell range into caller-owned output and cursor scratch.
    /// This makes a single sequential cell pass. Layer work happens only at
    /// span boundaries, so a dense selection does not re-scan layers per cell.
    pub fn paint(
        &self,
        range: Range<usize>,
        cursors: &mut [usize],
        output: &mut [StyledCell],
    ) -> Result<(), PaintError> {
        if range.start > range.end || range.end > self.base.len() {
            return Err(PaintError::InvalidRange);
        }
        let needed = range.end - range.start;
        if output.len() < needed {
            return Err(PaintError::NeedOutput {
                needed,
                available: output.len(),
            });
        }
        if cursors.len() < self.layers.len() {
            return Err(PaintError::NeedCursors {
                needed: self.layers.len(),
                available: cursors.len(),
            });
        }
        let layers = self.layers;
        for (cursor, layer) in cursors.iter_mut().zip(layers) {
            *cursor = layer
                .spans
                .partition_point(|span| span.end <= range.start as u32);
        }

        let mut position = range.start;
        while position < range.end {
            let mut boundary = range.end;
            let mut patch = StylePatch::default();
            for (cursor, layer) in cursors.iter_mut().zip(layers) {
                while *cursor < layer.spans.len() && layer.spans[*cursor].end as usize <= position {
                    *cursor += 1;
                }
                if let Some(span) = layer.spans.get(*cursor) {
                    if span.start as usize <= position {
                        patch.merge(span.style);
                        boundary = boundary.min(span.end as usize);
                    } else {
                        boundary = boundary.min(span.start as usize);
                    }
                }
            }
            for cell_index in position..boundary {
                let input = self.base[cell_index];
                // `new` checked every face ID against this table.
                let face = self.faces[input.face as usize];
                let style = patch.apply(face);
                output[cell_index - range.start] = StyledCell {
                    glyph: input.glyph,
                    arena: input.arena,
                    fg: style.fg,
                    bg: style.bg,
                    attrs: style.attrs,
                    flags: input.flags,
                };
            }
            position = boundary;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
