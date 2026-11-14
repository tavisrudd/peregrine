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
        assert!(
            conversion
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
                .is_some()
        );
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
    let mut rows = crate::render::WrapArena::<true>::with_theme(crate::tui::faces::current());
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
                    let mut markup = structure.markup(crate::tui::faces::current());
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
                    let operations = conversion
                        .append(&text, &runs, 0..text.len(), &source, 0)
                        .unwrap_or_else(|| {
                            panic!(
                                "unclassified output: {source:?}, color {color}, hidden {hidden}"
                            )
                        });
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
                        assert!(
                            conversion
                                .append(&text, &incomplete, 0..text.len(), &source, 0)
                                .is_none()
                        );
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
    assert!(
        conversion
            .append("first", &[first], 0..5, source, 0)
            .is_some()
    );
    assert!(conversion.append("missing", &[], 0..7, source, 0).is_none());
    conversion.reject();
    assert!(
        conversion
            .append("last", std::slice::from_ref(&last), 0..4, source, 0)
            .is_none()
    );
    let mut authority = Vec::new();
    conversion.positions_window(0..20, 0, &mut authority);
    assert!(authority.is_empty());
    conversion.clear();
    assert!(
        conversion
            .append("last", &[last], 0..4, source, 0)
            .is_some()
    );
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
    assert!(
        runs.iter().any(|run| run.kind == Kind::Copied
            && run.rendered == (12..15)
            && run.source == (12..15))
    );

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
        assert!(
            runs.iter()
                .any(|run| run.kind == Kind::Copied && run.source == (next..next + 3))
        );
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
        assert!(
            conversion
                .append("text", &[run], 0..4, "other", 0)
                .is_none()
        );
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
            let mut markup = structure.markup(crate::tui::faces::current());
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
