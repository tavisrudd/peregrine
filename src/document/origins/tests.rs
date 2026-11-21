use super::*;
#[test]
fn eof_origin_coordinates_match_resource_coordinates() {
    for text in ["* H\n", "* H\r\n", "λ\n", ""] {
        let resource = ResourceData::new(text.as_bytes().to_vec(), None);
        let origins = Origins::new(
            "x",
            vec![Run {
                prepared: 0..1,
                source: Arc::new(Snapshot {
                    path: "eof.org".into(),
                    resource: resource.clone(),
                }),
                mapping: Mapping::Anchor { offset: text.len() },
            }],
        )
        .unwrap();
        let origin = origins.resolve(0).unwrap();
        assert_eq!(
            origin.line_column(),
            resource.line_column(text.len()).unwrap()
        );
    }
}

#[test]
fn changed_source_rebase_preserves_unique_unicode_anchors_and_ambiguity() {
    let path = std::path::Path::new("member.org");
    let original = "same\nunique αβ line\nsame\n";
    let source = ResourceData::new(original.as_bytes().to_vec(), None);
    let old = Origins::identity(original, path, source);
    let origin = old.resolve(original.find('β').unwrap()).unwrap();
    let changed = "inserted\nsame\nunique αβ line\nsame\n";
    let new = Origins::identity(
        changed,
        path,
        ResourceData::new(changed.as_bytes().to_vec(), None),
    );
    let permit = crate::worker::WorkerPermit::for_test();
    let (_, scan_allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..32 {
            assert!(
                unique_line(&new.0[0].source.resource, "unique αβ line", true, &permit)
                    .unwrap()
                    .is_some()
            );
        }
    });
    assert_eq!(scan_allocations, 0);
    assert_eq!(
        new.rebase(&origin, &permit).unwrap(),
        Some(changed.find('β').unwrap())
    );
    let repeated = "unique αβ line\nunique αβ line\n";
    let ambiguous = Origins::identity(
        repeated,
        path,
        ResourceData::new(repeated.as_bytes().to_vec(), None),
    );
    assert!(ambiguous.rebase(&origin, &permit).unwrap().is_none());
    assert!(
        new.rebase(&old.resolve(0).unwrap(), &permit)
            .unwrap()
            .is_none()
    );
    // Different characters sharing a final UTF-8 continuation byte must
    // never produce a copied suffix starting inside either character.
    let raw = ResourceData::new("é\n".as_bytes().to_vec(), None);
    let rewritten = Origins::identity("Ω\n", path, raw);
    assert!(matches!(
        rewritten.0[0].mapping,
        Mapping::Substituted { .. }
    ));
    assert_eq!(rewritten.0[1].prepared, "Ω".len().."Ω\n".len());
}

#[test]
fn large_run_lookup_checks_cancellation_without_changing_warm_lookup() {
    let text = "x".repeat(4096);
    let source = Arc::new(Snapshot {
        path: "many-runs.org".into(),
        resource: ResourceData::new(text.as_bytes().to_vec(), None),
    });
    let origins = Origins::new(
        &text,
        (0..text.len())
            .map(|offset| Run {
                prepared: offset..offset + 1,
                source: source.clone(),
                mapping: Mapping::Copied { start: offset },
            })
            .collect(),
    )
    .unwrap();
    let origin = origins.resolve(text.len() - 1).unwrap();
    let mut checkpoints = 0;
    let result = origins.locate_with(&origin, || {
        checkpoints += 1;
        if checkpoints == 512 {
            Err("cancelled".to_owned())
        } else {
            Ok(())
        }
    });
    assert_eq!(result.unwrap_err(), "cancelled");
    assert_eq!(checkpoints, 512);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        assert_eq!(origins.locate(&origin), Some(text.len() - 1));
    });
    assert_eq!(allocations, 0);
    assert_eq!(
        origins
            .rebase(&origin, &crate::worker::WorkerPermit::for_test())
            .unwrap(),
        Some(text.len() - 1)
    );
}

#[test]
fn worker_line_scans_stop_after_cancellation_even_with_long_equal_lines() {
    use std::sync::mpsc;
    let value = "α".repeat(4 * 1024 * 1024);
    let resource = ResourceData::new(value.as_bytes().to_vec(), None);
    let (started, start_rx) = mpsc::channel();
    let (completed, complete_rx) = mpsc::channel();
    let job = crate::worker::WorkerJob::spawn("Origin cancellation", move |permit| {
        // First finish one real long-line scan; cancellation then races the
        // next scan's bounded byte checks, never input construction.
        assert!(unique_line(&resource, &value, true, permit)?.is_some());
        started.send(()).unwrap();
        let outcome = loop {
            if let Err(error) = unique_line(&resource, &value, true, permit) {
                break error;
            }
        };
        completed.send(outcome.clone()).unwrap();
        Err::<(), _>(outcome)
    });
    start_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    drop(job);
    assert_eq!(
        complete_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap(),
        "cancelled"
    );
}

#[test]
fn rewritten_lines_share_one_snapshot_with_bounded_cold_allocations() {
    fn measured(lines: usize) -> (Origins, u64) {
        let raw = "# Heading α\n".repeat(lines);
        let text = "* Heading α\n".repeat(lines);
        let resource = ResourceData::new(raw.into_bytes(), None);
        crate::alloc_count::count_allocations(|| {
            Origins::identity(
                &text,
                std::path::Path::new("shared/long/member/path/document.md"),
                resource,
            )
        })
    }
    let (small, small_allocations) = measured(16);
    let (large, large_allocations) = measured(1024);
    assert_eq!(large.0.len(), 2048);
    assert!(
        large
            .0
            .iter()
            .all(|run| Arc::ptr_eq(&run.source, &large.0[0].source))
    );
    assert!(
        large_allocations <= small_allocations + 6,
        "snapshot construction allocated per line: {small_allocations} -> {large_allocations}"
    );
    assert!(large_allocations <= 20);
    let (_, warm_allocations) = crate::alloc_count::count_allocations(|| {
        for run in large.0.iter() {
            let origin = large.resolve(run.prepared.start).unwrap();
            assert!(origin.line_column().0 > 0);
        }
        assert!(small.locate(&small.resolve(0).unwrap()).is_some());
    });
    assert_eq!(warm_allocations, 0);
    let raw = "ordinary identity line\n".repeat(1024);
    let resource = ResourceData::new(raw.as_bytes().to_vec(), None);
    let (identity, allocations) = crate::alloc_count::count_allocations(|| {
        Origins::identity(&raw, std::path::Path::new("identity.org"), resource)
    });
    assert_eq!(identity.0.len(), 1);
    assert!(allocations <= 4);
}

#[test]
fn copied_and_generated_origins_reject_gaps_repeats_and_old_snapshots() {
    let resource = ResourceData::new("α first\nβ second\n".as_bytes().to_vec(), None);
    let source = Arc::new(Snapshot {
        path: "members/a.org".into(),
        resource: resource.clone(),
    });
    let text = "prefix\nα first\nβ second\n";
    let origins = Origins::new(
        text,
        vec![Run {
            prepared: 7..text.len(),
            source: source.clone(),
            mapping: Mapping::Copied { start: 0 },
        }],
    )
    .unwrap();
    assert!(origins.resolve(0).is_none());
    assert!(origins.resolve(text.len()).is_none());
    assert!(origins.resolve(8).is_none());
    let origin = origins.resolve(10).unwrap();
    assert_eq!(origin.line_column(), (1, 3));
    assert_eq!(origins.locate(&origin), Some(10));
    let changed = Origins::identity(
        resource.text().unwrap(),
        Path::new("members/a.org"),
        ResourceData::new(resource.bytes.to_vec(), None),
    );
    assert!(changed.locate(&origin).is_none());
    let repeated = Origins::new(
        "α first\nα first\n",
        vec![
            Run {
                prepared: 0..9,
                source: source.clone(),
                mapping: Mapping::Copied { start: 0 },
            },
            Run {
                prepared: 9..18,
                source,
                mapping: Mapping::Copied { start: 0 },
            },
        ],
    )
    .unwrap();
    assert!(repeated.locate(&origin).is_none());
    let empty = Arc::new(Snapshot {
        path: "empty.org".into(),
        resource: ResourceData::new(Vec::new(), None),
    });
    let anchor = Origins::new(
        "generated",
        vec![Run {
            prepared: 0..9,
            source: empty,
            mapping: Mapping::Anchor { offset: 0 },
        }],
    )
    .unwrap();
    assert_eq!(anchor.resolve(0).unwrap().line_column(), (1, 1));
    assert!(anchor.validate("short").is_err());
}
use std::path::Path;

#[test]
fn sanitized_control_in_an_ordinary_line_names_its_own_column() {
    let path = Path::new("controls.org");
    for (raw, shown, control) in [
        ("ab\u{1}cd\nnext\n", "ab?cd\nnext\n", 2),
        ("# α\u{85}β\n", "* α??β\n", 4),
        ("x\u{202e}y\n", "x\u{FFFD}y\n", 1),
    ] {
        let resource = ResourceData::new(raw.as_bytes().to_vec(), None);
        let origins = Origins::identity(shown, path, resource);
        assert!(!origins.is_copied(control, false), "{raw:?}");
        let origin = origins.resolve(control).expect("control has an origin");
        assert_eq!(origin.offset, control, "{raw:?}");
        assert_eq!(origin.line_column().0, 1);
        let column = raw[..control].chars().count() + 1;
        assert_eq!(origin.line_column().1, column, "{raw:?}");
    }
}

#[test]
fn substitutions_keep_exact_source_boundaries_and_reverse_lookup() {
    let raw = "## Heading\n* item\n";
    let projected = "** Heading\n- item\n";
    let origins = Origins::identity(
        projected,
        Path::new("example.md"),
        ResourceData::new(raw.as_bytes().to_vec(), None),
    );
    for offset in [0, 1, raw.find('*').unwrap()] {
        let origin = origins.resolve(offset).unwrap();
        assert_eq!(origin.offset, offset);
        assert!(origins.is_copied(offset, false));
        assert_eq!(origins.locate(&origin), Some(offset));
    }
    for boundary in [2, raw.find('*').unwrap() + 1] {
        assert_eq!(origins.before_boundary(boundary).unwrap().offset, boundary);
    }
    let unicode = Origins::identity(
        "Ω\n",
        Path::new("unicode.md"),
        ResourceData::new("é\n".as_bytes().to_vec(), None),
    );
    assert!(unicode.resolve(1).is_none());
}

#[test]
fn substitution_reverse_lookup_rejects_a_non_boundary() {
    let raw = "ab\n";
    let origins = Origins::identity(
        "é\n",
        Path::new("unicode.md"),
        ResourceData::new(raw.as_bytes().to_vec(), None),
    );
    let source = origins.0[0].source.clone();
    let invalid = Run {
        prepared: 0.."é".len(),
        source: source.clone(),
        mapping: Mapping::Substituted { start: 0 },
    };
    assert!(Origins::new("é\n", vec![invalid]).is_err());
    let interior = Origin { source, offset: 1 };
    assert!(origins.locate(&interior).is_none());

    let unicode = Origins::identity(
        "Ω\n",
        Path::new("unicode.md"),
        ResourceData::new("é\n".as_bytes().to_vec(), None),
    );
    let invalid_source = Origin {
        source: unicode.0[0].source.clone(),
        offset: 1,
    };
    assert!(unicode.locate(&invalid_source).is_none());
}

#[test]
fn invalid_producer_spans_fall_back_to_identity() {
    let path = std::path::Path::new("README.md");
    let source = ResourceData::new(b"abc\n".to_vec(), None);
    let origins = Origins::identity_with_spans(
        "abc\n",
        path,
        source,
        &[(0..2, Mapping::Copied { start: 1 })],
    );
    assert_eq!(origins.resolve(0).unwrap().offset, 0);
    assert!(origins.is_copied(0, false));
}

#[test]
fn reverse_lookup_prefers_the_unique_highest_rank() {
    let resource = ResourceData::new(b"a".to_vec(), None);
    let source = Arc::new(Snapshot {
        path: "README.md".into(),
        resource,
    });
    let origins = Origins::new(
        "aaa",
        vec![
            Run {
                prepared: 0..1,
                source: source.clone(),
                mapping: Mapping::Marker {
                    start: 0,
                    line_start: None,
                },
            },
            Run {
                prepared: 1..2,
                source: source.clone(),
                mapping: Mapping::Anchor { offset: 0 },
            },
            Run {
                prepared: 2..3,
                source: source.clone(),
                mapping: Mapping::Copied { start: 0 },
            },
        ],
    )
    .unwrap();
    assert_eq!(origins.locate(&Origin { source, offset: 0 }), Some(2));
}
