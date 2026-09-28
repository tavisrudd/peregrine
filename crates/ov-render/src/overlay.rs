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

/// One priority-ordered stream. Ranges within a stream may touch but not
/// overlap; overlapping effects belong to separate layers.
#[derive(Clone, Copy, Debug)]
pub struct OverlayLayer<'a> {
    pub priority: u16,
    pub spans: &'a [OverlaySpan],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlanError {
    SegmentTooLarge,
    PriorityOrder { layer: usize },
    InvalidSpan { layer: usize, span: usize },
    OverlappingSpans { layer: usize, span: usize },
    InvalidStyleMask { layer: usize, span: usize },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaintError {
    InvalidRange,
    NeedOutput { needed: usize, available: usize },
    NeedCursors { needed: usize, available: usize },
    MissingFace { cell: usize, face: u16 },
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
        let mut last_priority = 0;
        for (layer_index, layer) in layers.iter().enumerate() {
            if layer_index > 0 && layer.priority < last_priority {
                return Err(PlanError::PriorityOrder { layer: layer_index });
            }
            last_priority = layer.priority;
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
                let face = self.faces.get(input.face as usize).copied().ok_or(
                    PaintError::MissingFace {
                        cell: cell_index,
                        face: input.face,
                    },
                )?;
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
mod tests {
    use super::*;
    use crate::GlyphArenaId;

    fn cells(count: usize) -> Vec<BaseCell> {
        (0..count)
            .map(|i| BaseCell {
                glyph: i as u32,
                arena: GlyphArenaId::from_parts(1, 1),
                face: 0,
                flags: 0,
            })
            .collect()
    }

    #[test]
    fn background_highlight_preserves_syntax_foreground() {
        let base = cells(6);
        let faces = [Face {
            fg: 11,
            bg: 1,
            attrs: 3,
        }];
        let search = [OverlaySpan {
            start: 1,
            end: 5,
            style: StylePatch::background(7),
        }];
        let pulse = [OverlaySpan {
            start: 3,
            end: 4,
            style: StylePatch::foreground(15),
        }];
        let layers = [
            OverlayLayer {
                priority: 10,
                spans: &search,
            },
            OverlayLayer {
                priority: 20,
                spans: &pulse,
            },
        ];
        let plan = PaintPlan::new(&base, &faces, &layers).unwrap();
        let mut cursors = [0; 2];
        let mut output = [StyledCell::default(); 6];
        plan.paint(0..6, &mut cursors, &mut output).unwrap();
        assert_eq!(output[0].fg, 11);
        assert_eq!(output[0].bg, 1);
        assert_eq!(output[2].fg, 11);
        assert_eq!(output[2].bg, 7);
        assert_eq!(output[3].fg, 15);
        assert_eq!(output[3].bg, 7);
        assert_eq!(output[3].attrs, 3);
        assert_eq!(output[5].bg, 1);
    }

    #[test]
    fn deep_range_seeks_past_offscreen_matches() {
        let base = cells(10_000);
        let faces = [Face {
            fg: 1,
            bg: 2,
            attrs: 0,
        }];
        let spans: Vec<_> = (0..5_000)
            .map(|i| OverlaySpan {
                start: (i * 2) as u32,
                end: (i * 2 + 1) as u32,
                style: StylePatch::background(9),
            })
            .collect();
        let layers = [OverlayLayer {
            priority: 1,
            spans: &spans,
        }];
        let plan = PaintPlan::new(&base, &faces, &layers).unwrap();
        let mut cursors = [0];
        let mut output = [StyledCell::default(); 2];
        plan.paint(9_998..10_000, &mut cursors, &mut output)
            .unwrap();
        assert_eq!(output[0].bg, 9);
        assert_eq!(output[1].bg, 2);
        assert_eq!(output[0].glyph, 9_998);
    }

    #[test]
    fn priority_changes_only_named_attribute_bits() {
        let base = cells(1);
        let faces = [Face {
            fg: 3,
            bg: 4,
            attrs: 0b0010,
        }];
        let low = [OverlaySpan {
            start: 0,
            end: 1,
            style: StylePatch::attributes(0b0100, 0),
        }];
        let high = [OverlaySpan {
            start: 0,
            end: 1,
            style: StylePatch::attributes(0b1000, 0b0010),
        }];
        let layers = [
            OverlayLayer {
                priority: 1,
                spans: &low,
            },
            OverlayLayer {
                priority: 2,
                spans: &high,
            },
        ];
        let plan = PaintPlan::new(&base, &faces, &layers).unwrap();
        let mut cursors = [0; 2];
        let mut output = [StyledCell::default()];
        plan.paint(0..1, &mut cursors, &mut output).unwrap();
        assert_eq!(output[0].attrs, 0b1100);
        assert_eq!(output[0].fg, 3);
        assert_eq!(output[0].bg, 4);
    }

    #[test]
    fn capacity_error_keeps_caller_output_untouched() {
        let base = cells(3);
        let faces = [Face::default()];
        let layers = [OverlayLayer {
            priority: 1,
            spans: &[],
        }];
        let plan = PaintPlan::new(&base, &faces, &layers).unwrap();
        let mut output = [StyledCell {
            glyph: 42,
            ..StyledCell::default()
        }];
        let mut cursors = [0];
        assert_eq!(
            plan.paint(0..3, &mut cursors, &mut output),
            Err(PaintError::NeedOutput {
                needed: 3,
                available: 1
            })
        );
        assert_eq!(output[0].glyph, 42);
    }

    #[test]
    fn rejects_unsorted_overlapping_layer() {
        let base = cells(4);
        let faces = [Face::default()];
        let spans = [
            OverlaySpan {
                start: 0,
                end: 3,
                style: StylePatch::default(),
            },
            OverlaySpan {
                start: 2,
                end: 4,
                style: StylePatch::default(),
            },
        ];
        let layers = [OverlayLayer {
            priority: 1,
            spans: &spans,
        }];
        assert!(matches!(
            PaintPlan::new(&base, &faces, &layers),
            Err(PlanError::OverlappingSpans { .. })
        ));
    }
}
