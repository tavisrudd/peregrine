use super::*;
use crate::alloc_count::count_allocations;
use std::hint::black_box;

#[test]
fn repeated_classified_chrome_uses_one_run_without_temporary_values() {
    let mut text = String::with_capacity(128);
    let mut runs = Vec::with_capacity(4);
    let (_, allocations) = count_allocations(|| {
        decoration_spaces_if::<true>(&mut text, &mut runs, 3);
        decoration_repeat_if::<true>(&mut text, &mut runs, "─", 7);
    });
    assert_eq!(allocations, 0);
    assert_eq!(text, "   ───────");
    assert_eq!(runs.len(), 2);
    assert!(
        runs.iter()
            .all(|run| run.kind == Kind::Decoration && run.source.is_empty())
    );
    decoration_repeat_if::<true>(&mut text, &mut runs, "", 8);
    decoration_spaces_if::<true>(&mut text, &mut runs, 0);
    assert_eq!(runs.len(), 2);
}

#[test]
fn c307_replacement_composes_only_syntax_boundaries() {
    let source = Run {
        kind: Kind::Replacement,
        rendered: 0..6,
        source: 12..20,
    };
    let copy = Run {
        kind: Kind::Copied,
        rendered: 4..7,
        source: 2..5,
    };
    let mut output = Vec::new();
    compose(&mut output, &[copy], &[source]);
    assert_eq!(
        output,
        vec![Run {
            kind: Kind::Replacement,
            rendered: 4..7,
            source: 12..20
        }]
    );
    let run = &output[0];
    assert_eq!(run.boundary(5, false), 12);
    assert_eq!(run.boundary(5, true), 20);
    let (_, allocations) = count_allocations(|| {
        for _ in 0..1024 {
            black_box(run.boundary(5, false));
            black_box(run.boundary(6, true));
        }
    });
    assert_eq!(allocations, 0);
}
