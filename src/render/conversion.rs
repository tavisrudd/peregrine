//! Width-independent operations emitted by the existing inline converters.
//! Copied bytes remain source ranges; only converted values and decorations
//! occupy the value arena. No operation retains a rendered byte position.

use super::provenance::{self, Kind, Run};
use std::{
    collections::HashMap,
    ops::Range,
    sync::{Arc, Mutex},
};

/// Preserve the producer's correspondence occurrences when packing converted
/// glyph slices. A hidden start or replacement prevents joining the preceding
/// copy; otherwise adjacent copies share one placement without changing replay.
pub(super) fn push_emission_slice(output: &mut Vec<Run>, copy: Run, proof: &[Run]) {
    let merge = !copy.rendered.is_empty()
        && !proof.iter().any(|run| {
            run.kind == Kind::Replacement
                || run.kind == Kind::Hidden && run.rendered.start == copy.rendered.start
        });
    if merge {
        provenance::push(output, copy);
    } else {
        output.push(copy);
    }
}

#[cfg(test)]
mod positions;
#[cfg(test)]
pub(super) use positions::RawBoundary;
#[cfg(test)]
pub(super) use positions::{RowAuthority, SourceBoundary};

fn appearance_only(mut text: &str) -> bool {
    while !text.is_empty() {
        let Some(rest) = text.strip_prefix("\x1b[") else {
            return false;
        };
        let Some(end) = rest.find('m') else {
            return false;
        };
        if !rest[..end]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b';' | b':'))
        {
            return false;
        }
        text = &rest[end + 1..];
    }
    true
}

/// A paragraph separator follows an already admitted physical fragment.
#[derive(Clone, Copy)]
pub(super) struct ParagraphJoin {
    pub previous_source_end: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Operation {
    Copy(Range<usize>),
    Converted {
        source: Range<usize>,
        value: Range<usize>,
    },
    Hidden(Range<usize>),
    Decoration(Range<usize>),
    Appearance(Range<usize>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_edges_select_occurrences_without_changing_visible_operations() {
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            41,
            Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        let proof = [
            Run {
                kind: Kind::Hidden,
                rendered: 0..0,
                source: 0..1,
            },
            Run {
                kind: Kind::Copied,
                rendered: 0..1,
                source: 1..2,
            },
            Run {
                kind: Kind::Hidden,
                rendered: 1..1,
                source: 2..3,
            },
            Run {
                kind: Kind::Copied,
                rendered: 1..2,
                source: 3..4,
            },
            Run {
                kind: Kind::Hidden,
                rendered: 2..2,
                source: 4..5,
            },
        ];
        assert!(joined.admit_fragment("ab", &proof, "*a*b*", 0));
        let copies = [Run {
            kind: Kind::Copied,
            rendered: 0..2,
            source: 0..2,
        }];
        let mut local = Layout::default();
        let checkpoint = local.checkpoint();
        joined.capture_window_edges::<false>(&copies, 0..2, 10, &mut local, HiddenEdges::NEITHER);
        local.register_since(10..12, checkpoint, true);
        let mut replay = Vec::new();
        assert!(local.replay_window(10..12, &mut replay));
        assert_eq!(
            replay
                .iter()
                .filter(|r| r.kind == Kind::Hidden)
                .map(|r| r.source.clone())
                .collect::<Vec<_>>(),
            std::iter::once(2..3).collect::<Vec<_>>()
        );
        assert_eq!(replay.iter().filter(|r| r.kind == Kind::Copied).count(), 2);
        // Query clipping exposes an interior hidden operation, rather than
        // applying the original placement exclusion to the new query endpoint.
        replay.clear();
        local.positions_window(11..11, &mut replay);
        assert_eq!(
            replay,
            [Run {
                kind: Kind::Hidden,
                rendered: 11..11,
                source: 2..3
            }]
        );
        let mut final_layout = Layout::default();
        let final_checkpoint = final_layout.checkpoint();
        assert!(final_layout.transfer_window(&local, 10..12, 20));
        final_layout.register_since(20..22, final_checkpoint, true);
        replay.clear();
        assert!(final_layout.replay_window(20..22, &mut replay));
        assert_eq!(
            replay
                .iter()
                .filter(|r| r.kind == Kind::Hidden)
                .map(|r| r.source.clone())
                .collect::<Vec<_>>(),
            std::iter::once(2..3).collect::<Vec<_>>()
        );
        final_layout.rollback(final_checkpoint);
        assert!(final_layout.placements.is_empty());
        assert!(final_layout.rows.is_empty());
        local.trim(11);
        replay.clear();
        local.positions_window(10..11, &mut replay);
        assert_eq!(
            replay.last().unwrap(),
            &Run {
                kind: Kind::Hidden,
                rendered: 11..11,
                source: 2..3
            }
        );

        // A hidden-only occurrence requires both endpoint bits; no clipped
        // nonempty Copy is promoted to a visible blank proof.
        for (edges, count) in [
            (HiddenEdges::BOTH, 1),
            (HiddenEdges::START, 0),
            (HiddenEdges::END, 0),
            (HiddenEdges::NEITHER, 0),
        ] {
            let mut layout = Layout::default();
            joined.capture_window_edges::<true>(&copies, 1..1, 30, &mut layout, edges);
            replay.clear();
            layout.positions_window(30..30, &mut replay);
            assert_eq!(replay.len(), count);
            assert!(replay.iter().all(|run| run.kind == Kind::Hidden));
        }
        let mut blank = Joined::default();
        blank.configure(
            Some(Arc::new(Facts::default())),
            0,
            Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        assert!(blank.admit_fragment(
            "",
            &[Run {
                kind: Kind::Copied,
                rendered: 0..0,
                source: 0..0
            }],
            "",
            0
        ));
        let mut layout = Layout::default();
        blank.capture_edges(
            &[Run {
                kind: Kind::Copied,
                rendered: 0..0,
                source: 0..0,
            }],
            &mut layout,
            HiddenEdges::NEITHER,
        );
        replay.clear();
        layout.positions_window(0..0, &mut replay);
        assert_eq!(
            replay,
            [Run {
                kind: Kind::Copied,
                rendered: 0..0,
                source: 0..0
            }]
        );

        replay.reserve(16);
        layout.placements.reserve(4);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                replay.clear();
                local.positions_window(10..11, &mut replay);
                layout.clear();
                joined.capture_window_edges::<false>(
                    &copies,
                    0..2,
                    10,
                    &mut layout,
                    HiddenEdges::NEITHER,
                );
            }
        });
        assert_eq!(allocations, 0);

        let mut replaced = Joined::default();
        replaced.configure(
            Some(Arc::new(Facts::default())),
            0,
            Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        assert!(replaced.admit_fragment(
            "◆",
            &[Run {
                kind: Kind::Replacement,
                rendered: 0..3,
                source: 0..1
            }],
            "X",
            0
        ));
        layout.clear();
        replaced.capture_edges(
            &[Run {
                kind: Kind::Copied,
                rendered: 0..3,
                source: 0..3,
            }],
            &mut layout,
            HiddenEdges::NEITHER,
        );
        replay.clear();
        layout.positions_window(0..3, &mut replay);
        assert_eq!(
            replay,
            [Run {
                kind: Kind::Replacement,
                rendered: 0..3,
                source: 0..1
            }]
        );
    }

    #[test]
    fn split_leases_keep_only_requested_hidden_edge_exclusions() {
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            0,
            Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        for (text, source) in [("a", "*a*"), ("b", "*b*")] {
            let mut conversion = Conversion::default();
            assert!(conversion
                .append(
                    text,
                    &[
                        Run {
                            kind: Kind::Hidden,
                            rendered: 0..0,
                            source: 0..1
                        },
                        Run {
                            kind: Kind::Copied,
                            rendered: 0..1,
                            source: 1..2
                        },
                        Run {
                            kind: Kind::Hidden,
                            rendered: 1..1,
                            source: 2..3
                        },
                    ],
                    0..text.len(),
                    source,
                    0
                )
                .is_some());
            joined.admit(&conversion, joined.segments.len());
        }
        let mut layout = Layout::default();
        joined.capture_edges(
            &[Run {
                kind: Kind::Copied,
                rendered: 0..2,
                source: 0..2,
            }],
            &mut layout,
            HiddenEdges::NEITHER,
        );
        assert_eq!(layout.placements.len(), 2);
        assert_eq!(layout.placements[0].hidden_edges.0, HiddenEdges::END.0);
        assert_eq!(layout.placements[1].hidden_edges.0, HiddenEdges::START.0);
        let mut replay = Vec::new();
        layout.positions_window(0..2, &mut replay);
        assert_eq!(replay.iter().filter(|r| r.kind == Kind::Hidden).count(), 2);
    }

    #[test]
    fn hidden_edge_flags_preserve_placement_stride() {
        // Match the previous fields to check actual Rust layout, rather than
        // assuming the enum's representation supplies spare padding.
        struct PreviousPlacement {
            _kind: Kind,
            _rendered: Range<usize>,
            _converted: Range<usize>,
            _segment: Arc<Conversion>,
            _base: usize,
        }
        assert_eq!(
            std::mem::size_of::<Placement>(),
            std::mem::size_of::<PreviousPlacement>()
        );
        assert_eq!(std::mem::size_of::<Placement>(), 56);
    }

    #[test]
    fn endpoint_capture_keeps_only_proved_hidden_boundaries() {
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            0,
            Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        let mut layout = Layout::default();
        assert!(joined.admit_fragment(
            "ab",
            &[Run {
                kind: Kind::Copied,
                rendered: 0..2,
                source: 0..2
            }],
            "ab",
            0
        ));
        joined.capture_window_with::<true>(
            &[Run {
                kind: Kind::Copied,
                rendered: 0..2,
                source: 0..2,
            }],
            0..0,
            0,
            &mut layout,
        );
        assert!(layout.placements.is_empty());
        assert!(joined.admit_fragment(
            "ab",
            &[
                Run {
                    kind: Kind::Copied,
                    rendered: 0..1,
                    source: 0..1
                },
                Run {
                    kind: Kind::Hidden,
                    rendered: 1..1,
                    source: 1..2
                },
                Run {
                    kind: Kind::Copied,
                    rendered: 1..2,
                    source: 2..3
                },
            ],
            "a*b",
            0
        ));
        joined.capture_window_with::<true>(
            &[Run {
                kind: Kind::Copied,
                rendered: 1..2,
                source: 1..2,
            }],
            1..1,
            9,
            &mut layout,
        );
        assert_eq!(layout.placements.len(), 1);
        let mut replay = Vec::new();
        layout.positions_window(9..9, &mut replay);
        assert_eq!(
            replay,
            [Run {
                kind: Kind::Hidden,
                rendered: 9..9,
                source: 1..2
            }]
        );
    }

    #[test]
    fn transfer_preserves_adjacent_blank_row_ownership() {
        let source = "ab";
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            41,
            Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        let mut local = Layout::default();
        for (source_byte, window, rendered) in [(0, 0..1, 1), (1, 1..2, 1)] {
            let proof = [Run {
                kind: Kind::Copied,
                rendered: 0..0,
                source: source_byte..source_byte,
            }];
            assert!(joined.admit_fragment("", &proof, source, 0));
            let checkpoint = local.checkpoint();
            joined.capture(
                &[Run {
                    kind: Kind::Copied,
                    rendered: rendered..rendered,
                    source: 0..0,
                }],
                &mut local,
            );
            local.register_since(window, checkpoint, true);
        }
        let mut output = Layout::default();
        let first = output.checkpoint();
        assert!(output.transfer_window(&local, 0..1, 10));
        output.register_since(10..11, first, true);
        let second = output.checkpoint();
        assert!(output.transfer_window(&local, 1..2, 20));
        output.register_since(20..21, second, true);
        let mut replay = Vec::new();
        assert!(output.replay_window(10..11, &mut replay));
        assert_eq!(
            replay,
            [Run {
                kind: Kind::Copied,
                rendered: 11..11,
                source: 0..0
            }]
        );
        replay.clear();
        assert!(output.replay_window(20..21, &mut replay));
        assert_eq!(
            replay,
            [Run {
                kind: Kind::Copied,
                rendered: 20..20,
                source: 1..1
            }]
        );
        output.rollback(second);
        replay.clear();
        assert!(!output.replay_window(20..21, &mut replay));
        assert!(output.transfer_window(&local, 1..2, 20));
        assert!(!output.transfer_window(&local, 0..2, 0));
        // Failed outer publication cannot remove another retained local row.
        output.rollback(second);
        output.clear();
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..20 {
                output.clear();
                let checkpoint = output.checkpoint();
                assert!(output.transfer_window(&local, 0..1, 10));
                output.register_since(10..11, checkpoint, true);
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn formatted_width_changes_reuse_the_pre_wrap_lease() {
        let source = "many long words that wrap across narrow terminal rows";
        let proof = [Run {
            kind: Kind::Copied,
            rendered: 0..source.len(),
            source: 0..source.len(),
        }];
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            41,
            Policy {
                theme: 0,
                plain: false,
                color: false,
                markers: false,
            },
        );
        let mut layout = Layout::default();
        let mut rows = crate::render::WrapArena::<true>::default();
        let mut text = String::new();
        let mut runs = Vec::new();
        let mut lease = None;
        for width in [100, 54, 18, 100] {
            text.clear();
            runs.clear();
            layout.clear();
            crate::render::push_formatted::<true, true>(
                &mut text,
                &mut rows,
                source,
                width,
                false,
                false,
                "",
                None,
                crate::render::FormattedPlacement::Left,
                Some((
                    source,
                    &proof,
                    &mut runs,
                    Some(crate::render::FormattedRecipe {
                        joined: &mut joined,
                        layout: &mut layout,
                        prefix: 0,
                    }),
                )),
            );
            let first = &layout.placements[0].segment;
            if let Some(previous) = &lease {
                assert!(Arc::ptr_eq(first, previous));
            } else {
                lease = Some(first.clone());
            }
        }
    }

    #[test]
    fn formatted_fragment_identity_excludes_layout_indent_and_survives_policy_change() {
        let source = "words";
        let facts = Arc::new(Facts::default());
        let policy = Policy {
            theme: 1,
            plain: false,
            color: false,
            markers: false,
        };
        let mut joined = Joined::default();
        joined.configure(Some(facts.clone()), 27, policy);
        let proof = [Run {
            kind: Kind::Copied,
            rendered: 0..5,
            source: 0..5,
        }];
        assert!(joined.admit_fragment(source, &proof, source, 0));
        let lease = joined.segments[0].1.clone();
        assert!(!joined.admit_fragment(source, &proof, source, 1));
        assert!(
            joined.segments.is_empty(),
            "bad prefix cannot retain canonical authority"
        );
        let indented = [
            Run {
                kind: Kind::Decoration,
                rendered: 0..3,
                source: 0..0,
            },
            Run {
                kind: Kind::Copied,
                rendered: 3..8,
                source: 0..5,
            },
        ];
        assert!(joined.admit_fragment("   words", &indented, source, 3));
        assert!(Arc::ptr_eq(&lease, &joined.segments[0].1));
        joined.configure(Some(facts), 27, Policy { theme: 2, ..policy });
        assert!(joined.admit_fragment(source, &proof, source, 0));
        assert!(!Arc::ptr_eq(&lease, &joined.segments[0].1));
        let mut replay = String::new();
        lease.write_at(source, 27, 0..lease.operations.len(), &mut replay);
        assert_eq!(replay, source);
    }

    #[test]
    fn layout_decoration_proves_padding_but_not_rejected_content_or_replacements() {
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            0,
            Policy {
                theme: 1,
                plain: false,
                color: false,
                markers: false,
            },
        );
        let mut text = String::from(" ");
        joined.decoration(0..1);
        let proof = [Run {
            kind: Kind::Copied,
            rendered: 0..3,
            source: 0..3,
        }];
        assert!(joined.append("one", "one missing", &proof, 0..3, &mut text, None));
        assert!(!joined.append(" missing", "one missing", &[], 0..8, &mut text, None));
        let copy = [Run {
            kind: Kind::Copied,
            rendered: 0..text.len(),
            source: 0..text.len(),
        }];
        assert!(joined.covers_window(&copy, 0..4));
        assert!(!joined.covers_window(&copy, 0..text.len()));
        assert!(!joined.covers_window(
            &[Run {
                kind: Kind::Replacement,
                rendered: 0..1,
                source: 0..1,
            }],
            0..1,
        ));
    }

    #[test]
    fn blank_recipe_is_row_owned_and_rejected_rows_cannot_restore_it() {
        let source = "  ";
        let mut proof = Vec::new();
        provenance::blank_if::<true>(&mut proof, 0, 0..source.len());
        let mut conversion = Conversion::default();
        assert!(conversion.append("", &proof, 0..0, source, 0).is_some());
        let mut replay = Vec::new();
        conversion.positions_window(0..0, 0, &mut replay);
        assert_eq!(replay, proof);
        conversion.positions_window(1..1, 0, &mut Vec::new());
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            0,
            Policy {
                theme: 1,
                plain: false,
                color: false,
                markers: false,
            },
        );
        joined.admit(&conversion, 0);
        let mut layout = Layout::default();
        let mut text = String::new();
        let mut emitted = Vec::new();
        for offset in [0, 1] {
            let checkpoint = layout.checkpoint();
            joined.capture(
                &[Run {
                    kind: Kind::Copied,
                    rendered: offset..offset,
                    source: 0..0,
                }],
                &mut layout,
            );
            let first = emitted.len();
            let mut row = proof.clone();
            for run in &mut row {
                run.rendered.start += offset;
                run.rendered.end += offset;
            }
            emitted.extend(row);
            provenance::decoration_if::<true>(&mut text, &mut emitted, "\n");
            assert!(layout.publish_row::<false>(
                &text,
                &mut emitted,
                offset..offset + 1,
                first,
                checkpoint,
                source
            ));
        }
        assert_eq!(layout.rows.len(), 2);
        for row in 0..2 {
            replay.clear();
            layout.replay_row(row, &mut replay);
            assert_eq!(
                replay.len(),
                2,
                "adjacent row must not lend its blank anchor"
            );
            assert!(replay.iter().all(|run| run.rendered == (row..row)));
        }
        let checkpoint = layout.checkpoint();
        joined.capture(
            &[Run {
                kind: Kind::Copied,
                rendered: 2..2,
                source: 0..0,
            }],
            &mut layout,
        );
        let first = emitted.len();
        text.push('x'); // Deliberately omit its classification.
        assert!(!layout.publish_row::<false>(&text, &mut emitted, 2..3, first, checkpoint, source));
        assert_eq!(layout.rows.len(), 2);
        assert_eq!(layout.placements.len(), checkpoint.placements);
        layout.shift(7);
        layout.trim(8);
        assert_eq!(layout.rows.len(), 1);
        replay.clear();
        layout.replay_row(0, &mut replay);
        assert!(replay.iter().all(|run| run.rendered == (7..7)));
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                replay.clear();
                layout.replay_row(0, &mut replay);
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn row_admission_preserves_text_and_prior_authority_when_proof_is_missing() {
        let source = "first next";
        let mut text = String::new();
        let mut runs = Vec::new();
        provenance::copy(&mut text, &mut runs, "first", 0);
        provenance::decoration_if::<true>(&mut text, &mut runs, "\n");
        assert!(Conversion::admit_row(
            &text,
            &mut runs,
            0..text.len(),
            0,
            source,
            0,
        ));
        let first = runs.len();
        let start = text.len();
        provenance::appearance_if::<true>(&mut text, &mut runs, "\x1b[32m");
        provenance::copy(&mut text, &mut runs, "next", 6);
        provenance::appearance_if::<true>(&mut text, &mut runs, "\x1b[0m");
        provenance::decoration_if::<true>(&mut text, &mut runs, "\n");
        let displayed = text.clone();
        let admitted = runs.clone();
        assert!(Conversion::admit_row(
            &text,
            &mut runs,
            start..text.len(),
            first,
            source,
            0,
        ));
        for removed in first..admitted.len() {
            let mut omitted = admitted.clone();
            omitted.remove(removed);
            assert!(!Conversion::admit_row(
                &text,
                &mut omitted,
                start..text.len(),
                first,
                source,
                0,
            ));
            assert_eq!(omitted, admitted[..first]);
            assert_eq!(text, displayed);
        }
    }

    #[test]
    fn publication_projects_only_the_admitted_row_after_identical_validation() {
        fn exercise<const KEEP_CLASSIFIED: bool>() {
            let source = "first next";
            let mut text = String::new();
            let mut proof = Vec::new();
            provenance::copy(&mut text, &mut proof, "first", 0);
            provenance::decoration_if::<true>(&mut text, &mut proof, "\n");
            let first = proof.len();
            let start = text.len();
            provenance::appearance_if::<true>(&mut text, &mut proof, "\x1b[32m");
            provenance::hidden_if::<true>(&mut proof, text.len(), 5..6);
            provenance::copy(&mut text, &mut proof, "next", 6);
            provenance::appearance_if::<true>(&mut text, &mut proof, "\x1b[0m");
            provenance::decoration_if::<true>(&mut text, &mut proof, "\n");
            let original = proof.clone();
            let displayed = text.clone();
            assert!(Conversion::publish_row::<KEEP_CLASSIFIED>(
                &text,
                &mut proof,
                start..text.len(),
                first,
                source,
                0,
            ));
            let expected: Vec<_> = original
                .iter()
                .enumerate()
                .filter(|(index, run)| *index < first || KEEP_CLASSIFIED || run.kind.has_source())
                .map(|(_, run)| run.clone())
                .collect();
            assert_eq!(proof, expected);
            assert_eq!(text, displayed);
            for removed in first..original.len() {
                if original[removed].kind == Kind::Hidden {
                    continue;
                }
                let mut incomplete = original.clone();
                incomplete.remove(removed);
                assert!(!Conversion::publish_row::<KEEP_CLASSIFIED>(
                    &text,
                    &mut incomplete,
                    start..text.len(),
                    first,
                    source,
                    0,
                ));
                assert_eq!(incomplete, original[..first]);
                assert_eq!(text, displayed);
            }
        }
        exercise::<false>();
        exercise::<true>();
    }
    use crate::{folds::Folds, render};

    #[test]
    fn canonical_segments_share_section_values_and_expire_old_policy() {
        let policy = Policy {
            theme: 1,
            plain: false,
            color: true,
            markers: false,
        };
        let facts = Facts::default();
        let mut section = Conversion::default();
        section.push(Operation::Copy(0..4));
        section.decoration("!");
        let from_section = facts.intern(&section, 12, policy);
        let whole = section.shifted(12);
        let from_whole = facts.intern(&whole, 0, policy);
        assert!(Arc::ptr_eq(&from_section, &from_whole));
        let mut text = String::new();
        from_section.write_at("word", 12, 0..2, &mut text);
        assert_eq!(text, "word!");
        let mut positions = Vec::new();
        from_section.positions_window(1..3, 0, &mut positions);
        assert_eq!(positions[0].source, 13..15);
        let old = Arc::downgrade(&from_section);
        let changed = facts.intern(&section, 12, Policy { theme: 2, ..policy });
        assert!(!Arc::ptr_eq(&from_section, &changed));
        assert_eq!(facts.segments.lock().unwrap().entries.len(), 1);
        drop(from_section);
        drop(from_whole);
        assert!(old.upgrade().is_none());
    }

    #[test]
    fn generated_inline_classification_rejects_missing_producer_proof() {
        let fragments = [
            "plain 漢字 a\u{301}",
            "*bold /nested/*",
            "[[file:x][long *label*]]",
            "<<anchor>>",
            "\\alpha x_{12}",
            "\\(x\\label{math}\\)",
            "tab\there",
            "",
        ];
        for left in fragments {
            for right in fragments {
                let source = format!("prefix {left} middle {right} suffix");
                let structure = render::visible_source(&source, &Folds::new(), true);
                for color in [false, true] {
                    for hidden in [false, true] {
                        let mut markup = structure.markup();
                        markup.hide_markers = hidden;
                        let mut runs = Vec::new();
                        let text = render::inline_text_mapped::<true>(
                            &source,
                            0,
                            markup,
                            color,
                            &render::StableHashMap::default(),
                            "",
                            (&mut Vec::new(), &mut runs),
                        );
                        let mut conversion = Conversion::default();
                        let operations = conversion.append(&text, &runs, 0..text.len(), &source, 0)
                            .unwrap_or_else(|| panic!("unclassified output: {source:?}, color {color}, hidden {hidden}"));
                        let mut replay = String::new();
                        conversion.write(&source, operations, &mut replay);
                        assert_eq!(replay, text);
                        let before = conversion.clone();
                        for removed in 0..runs.len() {
                            if runs[removed].rendered.is_empty() {
                                continue;
                            }
                            let mut incomplete = runs.clone();
                            incomplete.remove(removed);
                            assert!(conversion
                                .append(&text, &incomplete, 0..text.len(), &source, 0)
                                .is_none());
                            assert!(conversion == before, "rejection must be transactional");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn rejected_accumulator_cannot_shift_later_authority() {
        let source = "firstlast";
        let first = Run {
            kind: Kind::Copied,
            rendered: 0..5,
            source: 0..5,
        };
        let last = Run {
            kind: Kind::Copied,
            rendered: 0..4,
            source: 5..9,
        };
        let mut conversion = Conversion::default();
        assert!(conversion
            .append("first", &[first], 0..5, source, 0)
            .is_some());
        assert!(conversion.append("missing", &[], 0..7, source, 0).is_none());
        conversion.reject();
        assert!(conversion
            .append("last", std::slice::from_ref(&last), 0..4, source, 0)
            .is_none());
        let mut authority = Vec::new();
        conversion.positions_window(0..20, 0, &mut authority);
        assert!(authority.is_empty());
        conversion.clear();
        assert!(conversion
            .append("last", &[last], 0..4, source, 0)
            .is_some());
    }

    #[test]
    fn paragraph_join_replays_source_whitespace_without_extra_text() {
        for separator in ["\n", "\r\n", "  \n"] {
            let source = format!("one{separator}  two");
            let next = 3 + separator.len();
            let mut conversion = Conversion::default();
            let first = Run {
                kind: Kind::Copied,
                rendered: 0..3,
                source: 0..3,
            };
            let second = Run {
                kind: Kind::Copied,
                rendered: 0..5,
                source: next..source.len(),
            };
            let mut text = String::new();
            let ops = conversion
                .append_paragraph("one", &[first], 0..3, &source, 0, None)
                .unwrap();
            conversion.write(&source, ops, &mut text);
            text.push(' ');
            let ops = conversion
                .append_paragraph(
                    "  two",
                    &[second],
                    2..5,
                    &source,
                    0,
                    Some(ParagraphJoin {
                        previous_source_end: Some(3),
                    }),
                )
                .unwrap();
            conversion.write(&source, ops, &mut text);
            assert_eq!(text, "one two");
            let mut runs = Vec::new();
            conversion.positions_window(3..4, 0, &mut runs);
            assert!(runs.iter().any(|run| run.kind == Kind::Replacement
                && run.rendered == (0..1)
                && run.source == (3..next)));
            let (_, allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..32 {
                    runs.clear();
                    conversion.positions_window(3..4, 0, &mut runs);
                }
            });
            assert_eq!(allocations, 0);
        }
    }

    #[test]
    fn paragraph_joins_share_section_recipe_and_concealed_boundaries() {
        let source = "[[x][one]]\n  *two*";
        let first = [
            Run {
                kind: Kind::Hidden,
                rendered: 0..0,
                source: 0..5,
            },
            Run {
                kind: Kind::Copied,
                rendered: 0..3,
                source: 5..8,
            },
            Run {
                kind: Kind::Hidden,
                rendered: 3..3,
                source: 8..10,
            },
        ];
        let second = [
            Run {
                kind: Kind::Hidden,
                rendered: 0..0,
                source: 13..14,
            },
            Run {
                kind: Kind::Copied,
                rendered: 0..3,
                source: 14..17,
            },
            Run {
                kind: Kind::Hidden,
                rendered: 3..3,
                source: 17..18,
            },
        ];
        let mut direct = Conversion::default();
        let mut expected = String::new();
        let ops = direct
            .append_paragraph("one", &first, 0..3, source, 0, None)
            .unwrap();
        direct.write(source, ops, &mut expected);
        expected.push(' ');
        let join = Some(ParagraphJoin {
            previous_source_end: Some(10),
        });
        let ops = direct
            .append_paragraph("two", &second, 0..3, source, 0, join)
            .unwrap();
        direct.write(source, ops, &mut expected);
        assert_eq!(expected, "one two");
        for base in [0, 23] {
            let mut joined = Joined::default();
            joined.configure(
                Some(Arc::new(Facts::default())),
                base,
                Policy {
                    theme: 1,
                    plain: false,
                    color: false,
                    markers: true,
                },
            );
            let mut actual = String::new();
            assert!(joined.append("one", source, &first, 0..3, &mut actual, None));
            actual.push(' ');
            assert!(joined.append("two", source, &second, 0..3, &mut actual, join));
            assert_eq!(actual, expected);
            let mut layout = Layout::default();
            joined.capture(
                &[Run {
                    kind: Kind::Copied,
                    rendered: 0..7,
                    source: 0..7,
                }],
                &mut layout,
            );
            for window in [0..7, 3..4, 4..7] {
                let mut direct_runs = Vec::new();
                direct.positions_window(window.clone(), window.start, &mut direct_runs);
                let mut replay = Vec::new();
                layout.positions_window(window.clone(), &mut replay);
                assert_eq!(
                    replay, direct_runs,
                    "section base {base}, window {window:?}"
                );
            }
        }
    }

    #[test]
    fn joined_rejection_never_proves_a_separator_to_later_content() {
        let source = "one\nmissing\ntwo";
        let first = [Run {
            kind: Kind::Copied,
            rendered: 0..3,
            source: 0..3,
        }];
        let last = [Run {
            kind: Kind::Copied,
            rendered: 0..3,
            source: 12..15,
        }];
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            17,
            Policy {
                theme: 1,
                plain: false,
                color: false,
                markers: true,
            },
        );
        let mut output = String::new();
        assert!(joined.append("one", source, &first, 0..3, &mut output, None));
        output.push(' ');
        assert!(!joined.append(
            "missing",
            source,
            &[],
            0..7,
            &mut output,
            Some(ParagraphJoin {
                previous_source_end: Some(3)
            })
        ));
        output.push(' ');
        assert!(joined.append(
            "two",
            source,
            &last,
            0..3,
            &mut output,
            Some(ParagraphJoin {
                previous_source_end: None
            })
        ));
        assert_eq!(output, "one missing two");
        let copy = Run {
            kind: Kind::Copied,
            rendered: 0..15,
            source: 0..15,
        };
        assert!(!joined.covers_window(std::slice::from_ref(&copy), 0..15));
        assert!(joined.covers_window(std::slice::from_ref(&copy), 0..3));
        assert!(joined.covers_window(std::slice::from_ref(&copy), 12..15));
        let mut layout = Layout::default();
        joined.capture(
            &[Run {
                kind: Kind::Copied,
                rendered: 0..15,
                source: 0..15,
            }],
            &mut layout,
        );
        let mut runs = Vec::new();
        layout.positions_window(3..12, &mut runs);
        assert!(
            runs.is_empty(),
            "rejected content and both separators remain unproved"
        );
        layout.positions_window(12..15, &mut runs);
        assert!(runs.iter().any(|run| run.kind == Kind::Copied
            && run.rendered == (12..15)
            && run.source == (12..15)));

        let mut partial = Layout::default();
        let first = joined.capture(
            &[Run {
                kind: Kind::Copied,
                rendered: 0..3,
                source: 0..3,
            }],
            &mut partial,
        );
        partial.register_row(0..4, first);
        joined.capture(
            &[Run {
                kind: Kind::Copied,
                rendered: 12..15,
                source: 12..15,
            }],
            &mut partial,
        );
        partial.trim(16);
        runs.clear();
        partial.positions_window(12..15, &mut runs);
        assert!(runs.iter().any(|run| run.rendered == (12..15)));
        assert!(!partial.replay_window(4..16, &mut Vec::new()));
    }

    #[test]
    fn unsupported_join_gaps_preserve_output_without_source_authority() {
        for gap in [String::from("omitted"), " ".repeat(4097)] {
            let source = format!("one{gap}two");
            let next = 3 + gap.len();
            let first = [Run {
                kind: Kind::Copied,
                rendered: 0..3,
                source: 0..3,
            }];
            let last = [Run {
                kind: Kind::Copied,
                rendered: 0..3,
                source: next..next + 3,
            }];
            let mut conversion = Conversion::default();
            let mut output = String::new();
            let ops = conversion
                .append_paragraph("one", &first, 0..3, &source, 0, None)
                .unwrap();
            conversion.write(&source, ops, &mut output);
            output.push(' ');
            let ops = conversion
                .append_paragraph(
                    "two",
                    &last,
                    0..3,
                    &source,
                    0,
                    Some(ParagraphJoin {
                        previous_source_end: Some(3),
                    }),
                )
                .unwrap();
            conversion.write(&source, ops, &mut output);
            assert_eq!(output, "one two");
            let mut runs = Vec::new();
            conversion.positions_window(3..4, 0, &mut runs);
            assert!(runs.is_empty());
            conversion.positions_window(4..7, 0, &mut runs);
            assert!(runs
                .iter()
                .any(|run| run.kind == Kind::Copied && run.source == (next..next + 3)));
        }
    }

    #[test]
    fn transformed_layout_whitespace_replays_direct_and_canonical_without_allocations() {
        for whitespace in ["\t", "\u{2003}\u{2003}"] {
            let source = format!("a{whitespace}b");
            let end = 1 + whitespace.len();
            let mut conversion = Conversion::default();
            conversion
                .append(
                    &source,
                    &[Run {
                        kind: Kind::Copied,
                        rendered: 0..source.len(),
                        source: 0..source.len(),
                    }],
                    0..source.len(),
                    &source,
                    0,
                )
                .unwrap();
            let copies = [
                Run {
                    kind: Kind::Copied,
                    rendered: 0..1,
                    source: 0..1,
                },
                Run {
                    kind: Kind::Replacement,
                    rendered: 1..2,
                    source: 1..end,
                },
                Run {
                    kind: Kind::Copied,
                    rendered: 2..3,
                    source: end..end + 1,
                },
            ];
            let mut expected = Vec::new();
            conversion.compose(&copies, &mut expected);
            assert_eq!(
                expected[1],
                Run {
                    kind: Kind::Replacement,
                    rendered: 1..2,
                    source: 1..end
                }
            );
            for base in [0, 19] {
                let mut joined = Joined::default();
                joined.configure(
                    Some(Arc::new(Facts::default())),
                    base,
                    Policy {
                        theme: 1,
                        plain: false,
                        color: false,
                        markers: false,
                    },
                );
                joined.admit(&conversion, 0);
                let mut layout = Layout::default();
                joined.capture(&copies, &mut layout);
                let mut actual = Vec::new();
                layout.positions_window(0..3, &mut actual);
                assert_eq!(actual, expected);
                let mut classified = Vec::new();
                joined.compose_window_classified(&copies, 0..3, 0, &mut classified);
                assert_eq!(classified, expected);
                let mut clipped = Vec::new();
                conversion.compose_window(&copies, 1..2, 0, &mut clipped);
                assert_eq!(
                    clipped,
                    vec![Run {
                        kind: Kind::Replacement,
                        rendered: 0..1,
                        source: 1..end
                    }]
                );
                let mut window_layout = Layout::default();
                joined.capture_window(&copies, 1..2, 0, &mut window_layout);
                actual.clear();
                window_layout.positions_window(0..1, &mut actual);
                assert_eq!(actual, clipped);
                classified.clear();
                joined.compose_window_classified(&copies, 1..2, 0, &mut classified);
                assert_eq!(classified, clipped);

                // Expansion and compression both retain the independent
                // displayed extent, including a clipped interior window.
                let expanded = [Run {
                    kind: Kind::Replacement,
                    rendered: 0..4,
                    source: 1..end,
                }];
                actual.clear();
                conversion.compose_window_classified(&expanded, 1..3, 7, &mut actual);
                classified.clear();
                joined.compose_window_classified(&expanded, 1..3, 7, &mut classified);
                assert_eq!(classified, actual);
                assert_eq!(classified[0].rendered, 7..9);
                assert_eq!(classified[0].source, 1..end);
                actual.reserve(8);
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    for _ in 0..32 {
                        actual.clear();
                        layout.positions_window(0..3, &mut actual);
                    }
                });
                assert_eq!(allocations, 0);
            }
        }
    }

    #[test]
    fn transformed_layout_refuses_chrome_and_cross_segment_source_claims() {
        let mut chrome = Conversion::default();
        chrome.decoration("\t");
        let replacement = [Run {
            kind: Kind::Replacement,
            rendered: 0..1,
            source: 0..1,
        }];
        let mut output = Vec::new();
        chrome.compose(&replacement, &mut output);
        assert!(output.is_empty());
        let mut joined = Joined::default();
        joined.configure(
            Some(Arc::new(Facts::default())),
            0,
            Policy {
                theme: 1,
                plain: false,
                color: false,
                markers: false,
            },
        );
        let mut left = Conversion::default();
        left.push(Operation::Copy(0..1));
        let mut right = Conversion::default();
        right.push(Operation::Copy(1..2));
        joined.admit(&left, 0);
        joined.admit(&right, 1);
        let mut layout = Layout::default();
        joined.capture(
            &[Run {
                kind: Kind::Replacement,
                rendered: 0..1,
                source: 0..2,
            }],
            &mut layout,
        );
        layout.positions_window(0..1, &mut output);
        assert!(output.is_empty());
        joined.compose_window_classified(
            &[Run {
                kind: Kind::Replacement,
                rendered: 0..1,
                source: 0..2,
            }],
            0..1,
            0,
            &mut output,
        );
        assert!(output.is_empty());
    }

    #[test]
    fn false_copy_or_appearance_classification_is_rejected() {
        let mut conversion = Conversion::default();
        for run in [
            Run {
                kind: Kind::Copied,
                rendered: 0..4,
                source: 0..4,
            },
            Run {
                kind: Kind::Appearance,
                rendered: 0..4,
                source: 0..0,
            },
            Run {
                kind: Kind::Replacement,
                rendered: 0..4,
                source: 1..99,
            },
        ] {
            assert!(conversion
                .append("text", &[run], 0..4, "other", 0)
                .is_none());
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(!Conversion::covered("text", &[], &(0..4), "text", 0));
            }
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn converter_operations_preserve_bytes_and_slice_boundaries() {
        let source = "漢字 *marked* [[file:other.org][long label]] \\alpha and x_{12}.";
        let structure = render::visible_source(source, &Folds::new(), true);
        for color in [false, true] {
            for hidden in [false, true] {
                let mut markup = structure.markup();
                markup.hide_markers = hidden;
                let mut original_runs = Vec::new();
                let text = render::inline_text_mapped::<true>(
                    source,
                    0,
                    markup,
                    color,
                    &render::StableHashMap::default(),
                    "",
                    (&mut Vec::new(), &mut original_runs),
                );
                let mut conversion = Conversion::default();
                let operations = conversion
                    .append(&text, &original_runs, 0..text.len(), source, 0)
                    .expect("classified inline output");
                let mut replayed = String::new();
                conversion.write(source, operations, &mut replayed);
                assert_eq!(replayed, text);
                // Every legal byte boundary exercises sliced replacements,
                // omitted delimiters and copied Unicode without parsing again.
                for start in (0..=text.len()).filter(|at| text.is_char_boundary(*at)) {
                    let mut expected = Vec::new();
                    provenance::compose(
                        &mut expected,
                        &[Run {
                            kind: Kind::Copied,
                            rendered: 0..text.len() - start,
                            source: start..text.len(),
                        }],
                        &original_runs,
                    );
                    expected.retain(|run| run.kind.has_source());
                    let mut actual = Vec::new();
                    conversion.positions_window(start..text.len(), 0, &mut actual);
                    assert_eq!(
                        actual, expected,
                        "start {start}, hidden {hidden}, color {color}"
                    );
                }
            }
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Conversion {
    operations: Vec<Operation>,
    starts: Vec<usize>,
    bytes: usize,
    values: String,
    rejected: bool,
}

impl Conversion {
    fn shifted(&self, base: usize) -> Self {
        let mut result = self.clone();
        for operation in &mut result.operations {
            match operation {
                Operation::Copy(source)
                | Operation::Hidden(source)
                | Operation::Converted { source, .. } => {
                    source.start += base;
                    source.end += base;
                }
                Operation::Decoration(_) | Operation::Appearance(_) => {}
            }
        }
        result
    }
    fn same_shift(&self, other: &Self, base: usize) -> bool {
        self.values == other.values
            && self.starts == other.starts
            && self.operations.len() == other.operations.len()
            && self
                .operations
                .iter()
                .zip(&other.operations)
                .all(|(left, right)| {
                    let same = |left: &Range<usize>, right: &Range<usize>| {
                        left.start == right.start + base && left.end == right.end + base
                    };
                    match (left, right) {
                        (Operation::Copy(left), Operation::Copy(right))
                        | (Operation::Hidden(left), Operation::Hidden(right)) => same(left, right),
                        (
                            Operation::Converted {
                                source: left,
                                value: a,
                            },
                            Operation::Converted {
                                source: right,
                                value: b,
                            },
                        ) => same(left, right) && a == b,
                        (Operation::Decoration(left), Operation::Decoration(right))
                        | (Operation::Appearance(left), Operation::Appearance(right)) => {
                            left == right
                        }
                        _ => false,
                    }
                })
    }
    pub(super) fn clear(&mut self) {
        self.operations.clear();
        self.starts.clear();
        self.bytes = 0;
        self.values.clear();
        self.rejected = false;
    }

    /// A legacy fragment failed coverage. Suppress the accumulator's authority
    /// until reset so later accepted fragments cannot slide over rejected bytes.
    pub(super) fn reject(&mut self) {
        self.clear();
        self.rejected = true;
    }

    fn push(&mut self, operation: Operation) {
        self.starts.push(self.bytes);
        self.bytes += match &operation {
            Operation::Copy(source) => source.len(),
            Operation::Converted { value, .. }
            | Operation::Decoration(value)
            | Operation::Appearance(value) => value.len(),
            Operation::Hidden(_) => 0,
        };
        self.operations.push(operation);
    }

    fn value(&mut self, text: &str) -> Range<usize> {
        let start = self.values.len();
        self.values.push_str(text);
        start..self.values.len()
    }

    pub(super) fn decoration(&mut self, text: &str) {
        if !text.is_empty() {
            let value = self.value(text);
            self.push(Operation::Decoration(value));
        }
    }

    /// Reject missing, overlapping or malformed producer coverage before mutation.
    /// Styling is explicit evidence, not a license to infer decoration from gaps.
    fn covered(text: &str, runs: &[Run], slice: &Range<usize>, source: &str, base: usize) -> bool {
        if slice.start > slice.end
            || !text.is_char_boundary(slice.start)
            || !text.is_char_boundary(slice.end)
        {
            return false;
        }
        let mut at = slice.start;
        for run in runs {
            if run.kind.has_source() {
                let Some(start) = run.source.start.checked_sub(base) else {
                    return false;
                };
                let Some(end) = run.source.end.checked_sub(base) else {
                    return false;
                };
                let Some(original) = source.get(start..end) else {
                    return false;
                };
                if run.kind == Kind::Copied && text.get(run.rendered.clone()) != Some(original) {
                    return false;
                }
            }
            if run.rendered.start > run.rendered.end
                || !text.is_char_boundary(run.rendered.start)
                || !text.is_char_boundary(run.rendered.end)
            {
                return false;
            }
            if run.kind == Kind::Appearance && !appearance_only(&text[run.rendered.clone()]) {
                return false;
            }
            if run.kind == Kind::Hidden || run.rendered.is_empty() {
                if !run.rendered.is_empty() {
                    return false;
                }
                continue;
            }
            let start = run.rendered.start.max(slice.start);
            let end = run.rendered.end.min(slice.end);
            if start >= end {
                continue;
            }
            if start != at {
                return false;
            }
            if run.kind == Kind::Copied && run.rendered.len() != run.source.len() {
                return false;
            }
            at = end;
        }
        at == slice.end
    }

    /// Validate emission in its source byte domain without retaining operations.
    pub(super) fn validates(text: &str, runs: &[Run], source: &str, base: usize) -> bool {
        Self::covered(text, runs, &(0..text.len()), source, base)
    }

    pub(super) fn validates_window(
        text: &str,
        runs: &[Run],
        window: Range<usize>,
        source: &str,
        base: usize,
    ) -> bool {
        Self::covered(text, runs, &window, source, base)
    }

    /// Grant row authority only after its complete emission proof validates.
    /// Rejection preserves output bytes and previously admitted rows.
    pub(super) fn admit_row(
        text: &str,
        runs: &mut Vec<Run>,
        window: Range<usize>,
        first_run: usize,
        source: &str,
        base: usize,
    ) -> bool {
        if Self::validates_window(text, &runs[first_run..], window, source, base) {
            true
        } else {
            runs.truncate(first_run);
            false
        }
    }

    /// Full emission proof is required for either output form. Production
    /// retains only source authority after admission; audits can keep all proof.
    pub(super) fn publish_row<const KEEP_CLASSIFIED: bool>(
        text: &str,
        runs: &mut Vec<Run>,
        window: Range<usize>,
        first_run: usize,
        source: &str,
        base: usize,
    ) -> bool {
        if !Self::admit_row(text, runs, window, first_run, source, base) {
            return false;
        }
        if !KEEP_CLASSIFIED {
            // Compact only this row. A whole-output retain per row would
            // revisit earlier proof and make preparation quadratic.
            let mut written = first_run;
            for index in first_run..runs.len() {
                if runs[index].kind.has_source() {
                    if written != index {
                        runs.swap(written, index);
                    }
                    written += 1;
                }
            }
            runs.truncate(written);
        }
        true
    }

    /// Admit completely classified converter output. Failure leaves no operations.
    pub(super) fn append(
        &mut self,
        text: &str,
        runs: &[Run],
        slice: Range<usize>,
        source: &str,
        base: usize,
    ) -> Option<Range<usize>> {
        if self.rejected || !Self::covered(text, runs, &slice, source, base) {
            return None;
        }
        Some(self.append_covered(text, runs, slice))
    }

    fn append_covered(&mut self, text: &str, runs: &[Run], slice: Range<usize>) -> Range<usize> {
        let first = self.operations.len();
        for run in runs {
            if run.kind == Kind::Hidden {
                if slice.start <= run.rendered.start && run.rendered.start <= slice.end {
                    self.push(Operation::Hidden(run.source.clone()));
                }
                continue;
            }
            let start = run.rendered.start.max(slice.start);
            let end = run.rendered.end.min(slice.end);
            if start > end
                || (start == end
                    && !(run.kind == Kind::Copied
                        && run.rendered.is_empty()
                        && slice.start <= run.rendered.start
                        && run.rendered.start <= slice.end))
            {
                continue;
            }
            match run.kind {
                Kind::Copied => self.push(Operation::Copy(run.source_slice(start..end))),
                Kind::Replacement => {
                    let value = self.value(&text[start..end]);
                    self.push(Operation::Converted {
                        source: run.source.clone(),
                        value,
                    });
                }
                Kind::Decoration | Kind::Appearance => {
                    let value = self.value(&text[start..end]);
                    self.push(if run.kind == Kind::Appearance {
                        Operation::Appearance(value)
                    } else {
                        Operation::Decoration(value)
                    });
                }
                Kind::Hidden => unreachable!(),
            }
        }
        first..self.operations.len()
    }

    pub(super) fn append_paragraph(
        &mut self,
        text: &str,
        runs: &[Run],
        slice: Range<usize>,
        source: &str,
        base: usize,
        join: Option<ParagraphJoin>,
    ) -> Option<Range<usize>> {
        if self.rejected || !Self::covered(text, runs, &slice, source, base) {
            return None;
        }
        if let Some(join) = join {
            let next = runs
                .iter()
                .filter(|run| run.kind.has_source())
                .map(|run| run.source.start)
                .min();
            let gap = join.previous_source_end.zip(next).and_then(|(from, to)| {
                let start = from.checked_sub(base)?;
                let end = to.checked_sub(base)?;
                let whitespace = source.get(start..end)?;
                // Bound this preparation-local proof. Oversized or unsupported
                // gaps retain the existing unaddressable separator policy until
                // cancelable layout facts can prove them.
                (!whitespace.is_empty()
                    && whitespace.len() <= 4096
                    && whitespace.chars().all(char::is_whitespace))
                .then_some(from..to)
            });
            if let Some(source) = gap {
                let value = self.value(" ");
                self.push(Operation::Converted { source, value });
            } else {
                self.decoration(" ");
            }
        }
        // The caller already emitted the separator. Replay only the fragment,
        // while retaining the separator in the same conversion operation stream.
        let first = self.operations.len();
        self.hidden_edge(runs, 0..slice.start, true);
        self.append_covered(text, runs, slice.clone());
        self.hidden_edge(runs, slice.end..text.len(), false);
        Some(first..self.operations.len())
    }

    fn hidden_edge(&mut self, runs: &[Run], edge: Range<usize>, leading: bool) {
        for run in runs {
            if run.kind == Kind::Hidden {
                let at = run.rendered.start;
                if (leading && edge.start <= at && at < edge.end)
                    || (!leading && edge.start < at && at <= edge.end)
                {
                    self.push(Operation::Hidden(run.source.clone()));
                }
            } else if run.kind.has_source() {
                let start = run.rendered.start.max(edge.start);
                let end = run.rendered.end.min(edge.end);
                if start < end {
                    self.push(Operation::Hidden(run.source_slice(start..end)));
                }
            }
        }
    }

    /// Emit converted bytes from source-aware operations, without rescanning
    /// the source syntax or retaining copies of its literal text.
    pub(super) fn write(&self, source: &str, operations: Range<usize>, output: &mut String) {
        self.write_at(source, 0, operations, output);
    }

    pub(super) fn write_at(
        &self,
        source: &str,
        base: usize,
        operations: Range<usize>,
        output: &mut String,
    ) {
        for operation in &self.operations[operations] {
            match operation {
                Operation::Copy(range) => {
                    output.push_str(&source[range.start - base..range.end - base])
                }
                Operation::Converted { value, .. }
                | Operation::Decoration(value)
                | Operation::Appearance(value) => {
                    output.push_str(&self.values[value.clone()]);
                }
                Operation::Hidden(_) => {}
            }
        }
    }

    /// Replay only an addressed pre-layout byte slice. The index belongs to
    /// converted values, not to any window width or final rendered rows.
    #[cfg(test)]
    pub(super) fn positions_window(
        &self,
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
    ) {
        self.positions_window_with::<false>(window, destination, output);
    }

    fn positions_window_with<const CLASSIFIED: bool>(
        &self,
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
    ) {
        self.positions_window_edges::<CLASSIFIED>(
            window.clone(),
            destination,
            output,
            &window,
            HiddenEdges::BOTH,
        );
    }

    fn positions_window_edges<const CLASSIFIED: bool>(
        &self,
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
        original: &Range<usize>,
        edges: HiddenEdges,
    ) {
        let first = self
            .starts
            .partition_point(|start| *start < window.start)
            .saturating_sub(1);
        for index in first..self.operations.len() {
            let at = self.starts[index];
            if at > window.end {
                break;
            }
            let (kind, source, length) = match &self.operations[index] {
                Operation::Copy(source) => (Kind::Copied, source, source.len()),
                Operation::Converted { source, value } => (Kind::Replacement, source, value.len()),
                Operation::Hidden(source) => (Kind::Hidden, source, 0),
                Operation::Decoration(value) if CLASSIFIED => {
                    (Kind::Decoration, &(0..0), value.len())
                }
                Operation::Appearance(value) if CLASSIFIED => {
                    (Kind::Appearance, &(0..0), value.len())
                }
                Operation::Decoration(_) | Operation::Appearance(_) => continue,
            };
            if kind == Kind::Hidden {
                if window.start <= at && at <= window.end && edges.admits(at, original) {
                    provenance::hidden_if::<true>(
                        output,
                        destination + at - window.start,
                        source.clone(),
                    );
                }
                continue;
            }
            let start = at.max(window.start);
            let end = (at + length).min(window.end);
            if start > end
                || (start == end
                    && !(kind == Kind::Copied
                        && length == 0
                        && window.start <= at
                        && at <= window.end))
            {
                continue;
            }
            let source = if kind == Kind::Copied {
                source.start + start - at..source.start + end - at
            } else {
                source.clone()
            };
            provenance::push(
                output,
                Run {
                    kind,
                    rendered: destination + start - window.start..destination + end - window.start,
                    source,
                },
            );
        }
    }

    /// Empty slices can retain hidden syntax or an explicit blank anchor, but
    /// clipping a nonempty operation at its endpoint supplies no visible stop.
    fn has_boundary_proof(&self, boundary: usize, edges: HiddenEdges) -> bool {
        let first = self.starts.partition_point(|start| *start < boundary);
        self.operations[first..]
            .iter()
            .zip(&self.starts[first..])
            .take_while(|(_, start)| **start == boundary)
            .any(|(operation, _)| match operation {
                Operation::Hidden(source) => {
                    !source.is_empty() && edges.admits(boundary, &(boundary..boundary))
                }
                Operation::Copy(source) => source.is_empty(),
                _ => false,
            })
    }

    /// Endpoints represented by a wholly source-backed converted byte slice.
    fn represented_source(&self, window: Range<usize>) -> Option<Range<usize>> {
        if window.is_empty() {
            return None;
        }
        let first = self
            .starts
            .partition_point(|start| *start <= window.start)
            .saturating_sub(1);
        let mut at = window.start;
        let mut represented: Option<Range<usize>> = None;
        for index in first..self.operations.len() {
            let start = self.starts[index];
            if start >= window.end {
                break;
            }
            let (source, length, copied) = match &self.operations[index] {
                Operation::Copy(source) => (source, source.len(), true),
                Operation::Converted { source, value } => (source, value.len(), false),
                Operation::Hidden(_) => continue,
                Operation::Decoration(value) | Operation::Appearance(value) => {
                    if start + value.len() > at {
                        return None;
                    } else {
                        continue;
                    }
                }
            };
            let from = start.max(window.start);
            let to = (start + length).min(window.end);
            if from >= to {
                continue;
            }
            if from != at {
                return None;
            }
            let source = if copied {
                source.start + from - start..source.start + to - start
            } else {
                source.clone()
            };
            if let Some(previous) = represented.as_mut() {
                if source.start < previous.end {
                    return None;
                }
                previous.end = source.end;
            } else {
                represented = Some(source);
            }
            at = to;
        }
        (at == window.end).then_some(represented).flatten()
    }

    fn compose_run(&self, copy: &Run, output: &mut Vec<Run>) {
        self.compose_run_with::<false>(copy, output);
    }

    fn compose_run_with<const CLASSIFIED: bool>(&self, copy: &Run, output: &mut Vec<Run>) {
        match copy.kind {
            Kind::Copied => self.positions_window_with::<CLASSIFIED>(
                copy.source.clone(),
                copy.rendered.start,
                output,
            ),
            Kind::Decoration | Kind::Appearance if CLASSIFIED => {
                provenance::push(output, copy.clone())
            }
            Kind::Replacement => {
                if let Some(source) = self.represented_source(copy.source.clone()) {
                    provenance::push(
                        output,
                        Run {
                            kind: Kind::Replacement,
                            rendered: copy.rendered.clone(),
                            source,
                        },
                    );
                }
            }
            _ => {}
        }
    }

    pub(super) fn compose(&self, copies: &[Run], output: &mut Vec<Run>) {
        for copy in copies {
            self.compose_run(copy, output);
        }
    }

    #[cfg(test)]
    pub(super) fn compose_window(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
    ) {
        self.compose_window_with::<false>(copies, window, destination, output);
    }

    pub(super) fn compose_window_classified(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
    ) {
        self.compose_window_with::<true>(copies, window, destination, output);
    }

    fn compose_window_with<const CLASSIFIED: bool>(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
    ) {
        let first = copies.partition_point(|run| run.rendered.end <= window.start);
        for copy in copies[first..]
            .iter()
            .take_while(|run| run.rendered.start < window.end)
        {
            let start = copy.rendered.start.max(window.start);
            let end = copy.rendered.end.min(window.end);
            if start < end {
                self.compose_run_with::<CLASSIFIED>(
                    &Run {
                        kind: copy.kind,
                        rendered: destination + start - window.start
                            ..destination + end - window.start,
                        source: copy.source_slice(start..end),
                    },
                    output,
                );
            }
        }
    }
}

/// Applicability of converter values while style bytes use the current bridge.
/// This is separate from immutable grammar facts and from window-width layout.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Policy {
    pub(crate) theme: u64,
    pub(crate) plain: bool,
    pub(crate) color: bool,
    pub(crate) markers: bool,
}

#[derive(Default)]
struct Segments {
    policy: Option<Policy>,
    entries: HashMap<(usize, usize), Arc<Conversion>>,
}

/// Canonical prepared-document cache. It owns no revision or document handle.
/// Preparation takes immutable segment leases; drawing only reads those leases.
#[derive(Default)]
pub(crate) struct Facts {
    segments: Mutex<Segments>,
}
impl Facts {
    fn intern(&self, conversion: &Conversion, base: usize, policy: Policy) -> Arc<Conversion> {
        let span = conversion
            .operations
            .iter()
            .filter_map(|operation| match operation {
                Operation::Copy(source)
                | Operation::Hidden(source)
                | Operation::Converted { source, .. } => {
                    Some(source.start + base..source.end + base)
                }
                Operation::Decoration(_) | Operation::Appearance(_) => None,
            })
            .fold(None, |span: Option<Range<usize>>, next| {
                Some(span.map_or(next.clone(), |span| {
                    span.start.min(next.start)..span.end.max(next.end)
                }))
            });
        let mut segments = self
            .segments
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if segments.policy != Some(policy) {
            segments.entries.clear();
            segments.policy = Some(policy);
        }
        if let Some(span) = span {
            let key = (span.start, span.end);
            if let Some(existing) = segments
                .entries
                .get(&key)
                .filter(|existing| existing.same_shift(conversion, base))
            {
                return existing.clone();
            }
            let candidate = Arc::new(conversion.shifted(base));
            segments.entries.insert(key, candidate.clone());
            candidate
        } else {
            Arc::new(conversion.shifted(base))
        }
    }
}

/// Preparation-local joining decisions reference canonical conversion values.
/// They do not copy the source operation stream into each window.
#[derive(Default)]
pub(super) struct Joined {
    scratch: Conversion,
    segments: Vec<(usize, Arc<Conversion>)>,
    decorations: Vec<Range<usize>>,
    cache: Option<Arc<Facts>>,
    base: usize,
    policy: Option<Policy>,
}

/// Hidden endpoint occurrence policy; visible operations are unaffected.
#[derive(Clone, Copy)]
pub(super) struct HiddenEdges(u8);
impl HiddenEdges {
    pub(super) const BOTH: Self = Self(3);
    pub(super) const NEITHER: Self = Self(0);
    pub(super) const START: Self = Self(1);
    pub(super) const END: Self = Self(2);
    fn admits(self, at: usize, window: &Range<usize>) -> bool {
        (at != window.start || self.0 & Self::START.0 != 0)
            && (at != window.end || self.0 & Self::END.0 != 0)
    }
    fn clipped(self, original: &Range<usize>, piece: &Range<usize>) -> Self {
        Self(
            (if piece.start == original.start {
                self.0 & Self::START.0
            } else {
                1
            }) | (if piece.end == original.end {
                self.0 & Self::END.0
            } else {
                2
            }),
        )
    }
}

#[derive(Clone)]
struct Placement {
    kind: Kind,
    hidden_edges: HiddenEdges,
    rendered: Range<usize>,
    converted: Range<usize>,
    segment: Arc<Conversion>,
    base: usize,
}

/// Width-dependent copies of immutable converter slices. Source operations
/// remain in the canonical owner; a row replay reads no parser or cache lock.
#[derive(Clone, Copy)]
pub(super) struct Checkpoint {
    placements: usize,
    rows: usize,
}

#[derive(Clone)]
struct RowRecipe {
    rendered: Range<usize>,
    placements: Range<usize>,
}

#[derive(Clone, Default)]
pub(super) struct Layout {
    #[cfg(test)]
    positions: positions::Index,
    placements: Vec<Placement>,
    // Only rows emitted through canonical leases are registered. Missing rows
    // remain unproved; the complete producer map is still the production owner.
    rows: Vec<RowRecipe>,
}
impl Layout {
    pub(super) fn share_capacity(&mut self, other: &mut Self) {
        #[cfg(test)]
        self.positions.share_capacity(&mut other.positions);
        let placements = self.placements.capacity().max(other.placements.capacity());
        self.placements
            .reserve_exact(placements.saturating_sub(self.placements.len()));
        other
            .placements
            .reserve_exact(placements.saturating_sub(other.placements.len()));
        let rows = self.rows.capacity().max(other.rows.capacity());
        self.rows
            .reserve_exact(rows.saturating_sub(self.rows.len()));
        other
            .rows
            .reserve_exact(rows.saturating_sub(other.rows.len()));
    }

    pub(super) fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            placements: self.placements.len(),
            rows: self.rows.len(),
        }
    }

    pub(super) fn rollback(&mut self, checkpoint: Checkpoint) {
        #[cfg(test)]
        self.positions.invalidate();
        self.placements.truncate(checkpoint.placements);
        self.rows.truncate(checkpoint.rows);
    }

    pub(super) fn register_row(&mut self, window: Range<usize>, first: usize) -> usize {
        #[cfg(test)]
        self.positions.invalidate();
        let index = self.rows.len();
        self.rows.push(RowRecipe {
            rendered: window,
            placements: first..self.placements.len(),
        });
        index
    }

    /// Register a locally validated row without admitting source-bearing rows
    /// whose producer did not acquire a canonical lease.
    pub(super) fn register_since(
        &mut self,
        window: Range<usize>,
        checkpoint: Checkpoint,
        source_bearing: bool,
    ) {
        if self.placements.len() > checkpoint.placements || !source_bearing {
            self.register_row(window, checkpoint.placements);
        }
    }

    /// Transfer exactly one admitted local row. Zero-width anchors belong to
    /// its recorded placement range, rather than a neighboring byte window.
    pub(super) fn transfer_window(
        &mut self,
        local: &Self,
        window: Range<usize>,
        destination: usize,
    ) -> bool {
        #[cfg(test)]
        self.positions.invalidate();
        let index = local
            .rows
            .partition_point(|row| row.rendered.start < window.start);
        let Some(row) = local.rows.get(index).filter(|row| row.rendered == window) else {
            return false;
        };
        for piece in &local.placements[row.placements.clone()] {
            self.placements.push(Placement {
                kind: piece.kind,
                hidden_edges: piece.hidden_edges,
                rendered: destination + piece.rendered.start - window.start
                    ..destination + piece.rendered.end - window.start,
                converted: piece.converted.clone(),
                segment: piece.segment.clone(),
                base: piece.base,
            });
        }
        true
    }

    /// Address an actual producer row range. Missing ranges (including title
    /// insertion and unsupported producers) never borrow a neighboring recipe.
    #[cfg(test)]
    pub(super) fn replay_window(&self, window: Range<usize>, output: &mut Vec<Run>) -> bool {
        let row = self
            .rows
            .partition_point(|row| row.rendered.start < window.start);
        let Some(recipe) = self.rows.get(row).filter(|row| row.rendered == window) else {
            return false;
        };
        self.replay(&self.placements[recipe.placements.clone()], window, output);
        true
    }

    #[cfg(test)]
    pub(super) fn has_disjoint_rows(&self) -> bool {
        self.rows
            .iter()
            .all(|row| row.rendered.start < row.rendered.end)
            && self
                .rows
                .windows(2)
                .all(|rows| rows[0].rendered.end <= rows[1].rendered.start)
    }

    #[cfg(test)]
    pub(super) fn replay_row(&self, row: usize, output: &mut Vec<Run>) {
        let recipe = &self.rows[row];
        self.replay(
            &self.placements[recipe.placements.clone()],
            recipe.rendered.clone(),
            output,
        );
    }

    pub(super) fn trim(&mut self, end: usize) {
        #[cfg(test)]
        self.positions.invalidate();
        // Sparse directory entries do not own every valid partial placement.
        // Clip output bounds independently, preserving unproved-row suffixes.
        let retained = self
            .placements
            .partition_point(|piece| piece.rendered.start < end);
        self.placements.truncate(retained);
        for piece in &mut self.placements {
            if piece.rendered.end > end {
                piece.hidden_edges.0 |= 2;
            }
            piece.rendered.end = piece.rendered.end.min(end);
            if piece.kind == Kind::Copied {
                piece.converted.end = piece.converted.start + piece.rendered.len();
            }
        }
        self.rows.retain(|row| row.rendered.start < end);
        for row in &mut self.rows {
            row.rendered.end = row.rendered.end.min(end);
            row.placements.start = row.placements.start.min(retained);
            row.placements.end = row.placements.end.min(retained);
        }
    }

    #[cfg(test)]
    pub(super) fn admit_row(
        &mut self,
        text: &str,
        runs: &mut Vec<Run>,
        window: Range<usize>,
        first_run: usize,
        checkpoint: Checkpoint,
        source: &str,
    ) -> bool {
        self.publish_row::<true>(text, runs, window, first_run, checkpoint, source)
    }

    pub(super) fn publish_row<const KEEP_CLASSIFIED: bool>(
        &mut self,
        text: &str,
        runs: &mut Vec<Run>,
        window: Range<usize>,
        first_run: usize,
        checkpoint: Checkpoint,
        source: &str,
    ) -> bool {
        if Conversion::publish_row::<KEEP_CLASSIFIED>(
            text,
            runs,
            window.clone(),
            first_run,
            source,
            0,
        ) {
            if self.placements.len() > checkpoint.placements
                || !runs[first_run..].iter().any(|run| run.kind.has_source())
            {
                self.register_row(window, checkpoint.placements);
            }
            true
        } else {
            self.rollback(checkpoint);
            false
        }
    }
    pub(super) fn shift(&mut self, bytes: usize) {
        #[cfg(test)]
        self.positions.invalidate();
        for row in &mut self.rows {
            row.rendered.start += bytes;
            row.rendered.end += bytes;
        }
        for piece in &mut self.placements {
            piece.rendered.start += bytes;
            piece.rendered.end += bytes;
        }
    }
    pub(super) fn clear(&mut self) {
        #[cfg(test)]
        self.positions.invalidate();
        self.placements.clear();
        self.rows.clear();
    }
    #[cfg(test)]
    pub(super) fn positions_window(&self, window: Range<usize>, output: &mut Vec<Run>) {
        self.positions_since(0, window, output);
    }
    pub(super) fn positions_since(
        &self,
        first: usize,
        window: Range<usize>,
        output: &mut Vec<Run>,
    ) {
        let first = first.max(
            self.placements
                .partition_point(|piece| piece.rendered.end < window.start),
        );
        self.replay(&self.placements[first..], window, output);
    }
    fn replay(&self, pieces: &[Placement], window: Range<usize>, output: &mut Vec<Run>) {
        for piece in pieces
            .iter()
            .take_while(|piece| piece.rendered.start <= window.end)
        {
            let start = piece.rendered.start.max(window.start);
            let end = piece.rendered.end.min(window.end);
            if start > end {
                continue;
            }
            let first = output.len();
            if piece.kind == Kind::Replacement {
                if start == end {
                    continue;
                }
                piece.segment.compose_run(
                    &Run {
                        kind: Kind::Replacement,
                        rendered: start..end,
                        source: piece.converted.clone(),
                    },
                    output,
                );
            } else {
                let from = piece.converted.start + start - piece.rendered.start;
                let to = piece.converted.start + end - piece.rendered.start;
                piece.segment.positions_window_edges::<false>(
                    from..to,
                    start,
                    output,
                    &piece.converted,
                    piece.hidden_edges,
                );
            }
            for run in &mut output[first..] {
                run.source.start -= piece.base;
                run.source.end -= piece.base;
            }
        }
    }
}
impl Joined {
    /// Layout emits indentation and row separators before converting content.
    /// Record that explicit chrome locally, never as canonical source facts.
    pub(super) fn decoration(&mut self, range: Range<usize>) {
        if self.enabled() && !range.is_empty() {
            self.decorations.push(range);
        }
    }

    /// Converted bytes need an admitted lease or explicitly emitted layout
    /// decoration. A rejected fragment's gap cannot become a proved recipe;
    /// decoration never supplies replacement source authority.
    pub(super) fn covers_window(&self, copies: &[Run], window: Range<usize>) -> bool {
        let first = copies.partition_point(|copy| copy.rendered.end < window.start);
        copies[first..]
            .iter()
            .take_while(|copy| copy.rendered.start <= window.end)
            .all(|copy| {
                if !copy.kind.has_source() {
                    return true;
                }
                let start = copy.rendered.start.max(window.start);
                let end = copy.rendered.end.min(window.end);
                if start > end || (start == end && !copy.rendered.is_empty()) {
                    return true;
                }
                let source = copy.source_slice(start..end);
                let first = self
                    .segments
                    .partition_point(|(start, segment)| *start + segment.bytes < source.start);
                if copy.kind == Kind::Replacement {
                    return self.segments[first..]
                        .iter()
                        .take_while(|(start, _)| *start <= source.start)
                        .any(|(start, segment)| {
                            source.end <= *start + segment.bytes
                                && segment
                                    .represented_source(source.start - start..source.end - start)
                                    .is_some()
                        });
                }
                let mut segment = first;
                let mut decoration = self
                    .decorations
                    .partition_point(|range| range.end < source.start);
                let mut covered = source.start;
                loop {
                    let mut next = covered;
                    while let Some((start, value)) = self
                        .segments
                        .get(segment)
                        .filter(|(start, _)| *start <= covered)
                    {
                        next = next.max(*start + value.bytes);
                        segment += 1;
                    }
                    while let Some(range) = self
                        .decorations
                        .get(decoration)
                        .filter(|range| range.start <= covered)
                    {
                        next = next.max(range.end);
                        decoration += 1;
                    }
                    if next >= source.end {
                        return next > covered || segment > first;
                    }
                    if next == covered {
                        return false;
                    }
                    covered = next;
                }
            })
    }

    pub(super) fn admit(&mut self, conversion: &Conversion, start: usize) -> Arc<Conversion> {
        let segment = self
            .cache
            .as_ref()
            .expect("canonical converter cache")
            .intern(
                conversion,
                self.base,
                self.policy.expect("converter policy"),
            );
        self.segments.push((start, segment.clone()));
        segment
    }
    pub(super) fn compose_window_classified(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        output: &mut Vec<Run>,
    ) {
        let first = copies.partition_point(|run| run.rendered.end <= window.start);
        for copy in copies[first..]
            .iter()
            .take_while(|run| run.rendered.start < window.end)
        {
            let start = copy.rendered.start.max(window.start);
            let end = copy.rendered.end.min(window.end);
            if start >= end {
                continue;
            }
            let clipped = Run {
                kind: copy.kind,
                rendered: destination + start - window.start..destination + end - window.start,
                source: copy.source_slice(start..end),
            };
            if !clipped.kind.has_source() {
                provenance::push(output, clipped);
                continue;
            }
            if clipped.kind == Kind::Replacement {
                // A transformed span must belong wholly to one immutable
                // lease. Its displayed extent need not equal its input bytes.
                let at = self
                    .segments
                    .partition_point(|(start, _)| *start <= clipped.source.start)
                    .saturating_sub(1);
                if let Some((offset, segment)) =
                    self.segments.get(at).filter(|(offset, segment)| {
                        *offset <= clipped.source.start
                            && clipped.source.end <= *offset + segment.bytes
                    })
                {
                    let first = output.len();
                    segment.compose_run_with::<true>(
                        &Run {
                            kind: Kind::Replacement,
                            rendered: clipped.rendered,
                            source: clipped.source.start - offset..clipped.source.end - offset,
                        },
                        output,
                    );
                    for run in &mut output[first..] {
                        if run.kind.has_source() {
                            run.source.start -= self.base;
                            run.source.end -= self.base;
                        }
                    }
                }
                continue;
            }
            let begin = self
                .segments
                .partition_point(|(start, segment)| *start + segment.bytes < clipped.source.start);
            for (offset, segment) in self.segments[begin..]
                .iter()
                .take_while(|(start, _)| *start <= clipped.source.end)
            {
                let from = clipped.source.start.max(*offset);
                let to = clipped.source.end.min(*offset + segment.bytes);
                if from > to {
                    continue;
                }
                let first = output.len();
                segment.compose_run_with::<true>(
                    &Run {
                        kind: clipped.kind,
                        rendered: clipped.rendered.start + from - clipped.source.start
                            ..clipped.rendered.start + to - clipped.source.start,
                        source: from - offset..to - offset,
                    },
                    output,
                );
                for run in &mut output[first..] {
                    if run.kind.has_source() {
                        run.source.start -= self.base;
                        run.source.end -= self.base;
                    }
                }
            }
        }
    }
    pub(super) fn capture_window(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        layout: &mut Layout,
    ) -> usize {
        self.capture_window_with::<false>(copies, window, destination, layout)
    }

    /// Some producers compose touching wrapped-row endpoints inclusively.
    /// Endpoint-only slices replay hidden operations, never a nonempty copy or
    /// replacement as a new visible stop. Explicit empty copied proofs remain
    /// distinct and are retained by the default policy as well.
    pub(super) fn capture_window_with<const ENDPOINTS: bool>(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        layout: &mut Layout,
    ) -> usize {
        self.capture_window_edges::<ENDPOINTS>(
            copies,
            window,
            destination,
            layout,
            HiddenEdges::BOTH,
        )
    }

    pub(super) fn capture_window_edges<const ENDPOINTS: bool>(
        &self,
        copies: &[Run],
        window: Range<usize>,
        destination: usize,
        layout: &mut Layout,
        edges: HiddenEdges,
    ) -> usize {
        let first = layout.placements.len();
        let begin = copies.partition_point(|copy| copy.rendered.end < window.start);
        for copy in copies[begin..]
            .iter()
            .filter(|copy| matches!(copy.kind, Kind::Copied | Kind::Replacement))
            .take_while(|copy| copy.rendered.start <= window.end)
        {
            let start = copy.rendered.start.max(window.start);
            let end = copy.rendered.end.min(window.end);
            if start < end
                || (ENDPOINTS && copy.kind == Kind::Copied && start == end)
                || (copy.rendered.is_empty()
                    && start == end
                    && start >= window.start
                    && start <= window.end)
            {
                self.capture_edges(
                    &[Run {
                        kind: copy.kind,
                        source: copy.source_slice(start..end),
                        rendered: destination + start - window.start
                            ..destination + end - window.start,
                    }],
                    layout,
                    edges.clipped(&window, &(start..end)),
                );
            }
        }
        first
    }
    pub(super) fn enabled(&self) -> bool {
        self.cache.is_some()
    }
    pub(super) fn capture(&self, copies: &[Run], layout: &mut Layout) -> usize {
        self.capture_edges(copies, layout, HiddenEdges::BOTH)
    }
    pub(super) fn capture_edges(
        &self,
        copies: &[Run],
        layout: &mut Layout,
        edges: HiddenEdges,
    ) -> usize {
        #[cfg(test)]
        layout.positions.invalidate();
        let first_placement = layout.placements.len();
        for copy in copies
            .iter()
            .filter(|copy| matches!(copy.kind, Kind::Copied | Kind::Replacement))
        {
            if copy.kind == Kind::Replacement {
                let at = self
                    .segments
                    .partition_point(|(start, _)| *start <= copy.source.start)
                    .saturating_sub(1);
                if let Some((start, segment)) = self.segments.get(at).filter(|(start, segment)| {
                    *start <= copy.source.start && copy.source.end <= *start + segment.bytes
                }) {
                    let converted = copy.source.start - start..copy.source.end - start;
                    if segment.represented_source(converted.clone()).is_some() {
                        layout.placements.push(Placement {
                            kind: Kind::Replacement,
                            hidden_edges: edges,
                            rendered: copy.rendered.clone(),
                            converted,
                            segment: segment.clone(),
                            base: self.base,
                        });
                    }
                }
                continue;
            }
            let first = self
                .segments
                .partition_point(|(start, segment)| *start + segment.bytes < copy.source.start);
            for (start, segment) in self.segments[first..]
                .iter()
                .take_while(|(start, _)| *start <= copy.source.end)
            {
                let from = copy.source.start.max(*start);
                let to = copy.source.end.min(*start + segment.bytes);
                let piece_edges = edges.clipped(&copy.source, &(from..to));
                if from > to
                    || (from == to && !segment.has_boundary_proof(from - start, piece_edges))
                {
                    continue;
                }
                let destination = copy.rendered.start + from - copy.source.start;
                layout.placements.push(Placement {
                    kind: Kind::Copied,
                    hidden_edges: piece_edges,
                    rendered: destination..destination + to - from,
                    converted: from - start..to - start,
                    segment: segment.clone(),
                    base: self.base,
                });
            }
        }
        first_placement
    }
    pub(super) fn configure(&mut self, cache: Option<Arc<Facts>>, base: usize, policy: Policy) {
        self.cache = cache;
        self.base = base;
        self.policy = Some(policy);
    }
    pub(super) fn clear(&mut self) {
        self.scratch.clear();
        self.segments.clear();
        self.decorations.clear();
    }
    /// Admit producer proof in its pre-wrap byte domain. The caller has flushed
    /// paragraph scratch; known leading layout decoration is not lease identity.
    pub(super) fn admit_fragment(
        &mut self,
        text: &str,
        runs: &[Run],
        source: &str,
        prefix: usize,
    ) -> bool {
        self.admit_fragment_at(text, runs, source, 0, prefix)
    }

    /// Physical producer slices retain section-local source coordinates. The
    /// canonical section base is applied only by interning, not validation.
    pub(super) fn admit_fragment_at(
        &mut self,
        text: &str,
        runs: &[Run],
        source: &str,
        source_base: usize,
        prefix: usize,
    ) -> bool {
        self.clear();
        if !Conversion::validates(text, runs, source, source_base)
            || !text.is_char_boundary(prefix)
            || runs.iter().any(|run| {
                run.kind.has_source() && !run.rendered.is_empty() && run.rendered.start < prefix
            })
        {
            return false;
        }
        if !self.enabled() {
            return true;
        }
        self.scratch.hidden_edge(runs, 0..prefix, true);
        self.scratch.append_covered(text, runs, prefix..text.len());
        // Source-free chrome needs no immutable lease. The row publisher can
        // register its explicit decoration proof without allocating an empty
        // canonical conversion on every relayout.
        if self.scratch.operations.iter().all(|operation| {
            matches!(
                operation,
                Operation::Decoration(_) | Operation::Appearance(_)
            )
        }) {
            return true;
        }
        let segment = self.cache.as_ref().expect("enabled facts").intern(
            &self.scratch,
            self.base,
            self.policy.expect("converter policy"),
        );
        self.segments.push((prefix, segment));
        if prefix > 0 {
            self.decorations.push(0..prefix);
        }
        true
    }

    pub(super) fn append(
        &mut self,
        text: &str,
        source: &str,
        runs: &[Run],
        slice: Range<usize>,
        output: &mut String,
        join: Option<ParagraphJoin>,
    ) -> bool {
        self.scratch.clear();
        let Some(operations) =
            self.scratch
                .append_paragraph(text, runs, slice.clone(), source, 0, join)
        else {
            // Legacy producers remain visible, but cannot acquire canonical
            // conversion authority from incomplete classification.
            output.push_str(&text[slice]);
            return false;
        };
        if let Some(cache) = &self.cache {
            let conversion = cache.intern(
                &self.scratch,
                self.base,
                self.policy.expect("configured converter policy"),
            );
            let start = output.len() - usize::from(join.is_some());
            conversion.write_at(source, self.base, operations, output);
            self.segments.push((start, conversion));
        } else {
            self.scratch.write(source, operations, output);
        }
        true
    }
}
