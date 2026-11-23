use super::*;
use crate::document::mode::ORG_MODE;

fn repeated_fixture(rows: usize) -> (String, Range<usize>) {
    let mut source = String::from(
        "* H\n<<goal>>\n[[goal]] [[goal][described]]\n=[[goal]]= ~[[goal]]~\n\
             #+begin_src text\n[[goal]]\n#+end_src\n",
    );
    for _ in 0..rows {
        source.push_str("See [[goal]] again.\n");
    }
    let start = source.find("<<goal>>").unwrap() + 2;
    (source, start..start + "goal".len())
}

fn found(source: &str, marker: &str) -> Vec<String> {
    let document = OutlineDocument::from_source(&ORG_MODE, source, Path::new("/repo/test.org"));
    let name = source.find(marker).unwrap()
        + if marker.starts_with("<<") {
            2
        } else {
            "\\label{".len()
        };
    let end = name
        + if marker.starts_with("<<") {
            marker.len() - 4
        } else {
            marker.len() - "\\label{".len() - 1
        };
    backlinks(
        &document,
        name..end,
        Path::new("/repo/test.org"),
        &WorkerPermit::for_test(),
    )
    .unwrap()
    .into_iter()
    .map(|range| source[range].to_owned())
    .collect()
}

#[test]
fn exact_anchor_links_skip_other_targets_and_literal_occurrences() {
    let source = "* H\n<<goal>> <<other>>\n[[goal]] [[#goal][here]] [[other]]\n\
                      =[[goal]]= ~[[goal]]~\n#+begin_src text\n[[goal]]\n#+end_src\n\
                      [[file:test.org::#goal][same file]]\n";
    assert_eq!(
        found(source, "<<goal>>"),
        ["goal", "#goal", "file:test.org::#goal"]
    );
}

#[test]
fn backtick_wrapped_brackets_retain_the_renderers_link_fact() {
    // Org's backtick formatter deliberately leaves a bracket link live
    // inside backticks; =...= and ~...~ above are actual literal spans.
    let source = "* H\n<<goal>>\n`[[goal]]`\n";
    assert_eq!(found(source, "<<goal>>"), ["goal"]);
}

#[test]
fn repeated_occurrences_resolve_each_distinct_target_once() {
    let mut source = String::new();
    for _ in 0..256 {
        source.push_str("[[goal]]\n");
    }
    source.push_str("<<goal>>\n");
    let mut resolved = HashMap::new();
    let mut calls = 0;
    let mut resolve = |_: &str| {
        calls += 1;
        true
    };
    for (start, _) in source.match_indices("[[goal]]") {
        assert!(resolves_to_anchor(
            &source,
            start + 2..start + 6,
            "goal",
            &mut resolved,
            &mut resolve,
        ));
    }
    assert_eq!(calls, 1);
    assert_eq!(resolved.len(), 1);
}

#[test]
fn full_backlink_query_allocations_remain_bounded_for_repeated_targets() {
    let permit = WorkerPermit::for_test();
    let measured = |rows| {
        let (source, anchor) = repeated_fixture(rows);
        let path = Path::new("/repo/repeated.org");
        let document = OutlineDocument::from_source(&ORG_MODE, &source, path);
        // Warm parser and allocator initialization outside the count.
        assert_eq!(
            backlinks(&document, anchor.clone(), path, &permit)
                .unwrap()
                .len(),
            rows + 2
        );
        let (matches, allocations) = crate::alloc_count::count_allocations(|| {
            backlinks(&document, anchor, path, &permit).unwrap()
        });
        assert_eq!(matches.len(), rows + 2);
        allocations
    };
    let small = measured(32);
    let large = measured(64);
    assert!(
        small <= 810 && large <= 1331 && large <= small * 3 + 128,
        "backlink query allocations: 32 links {small}, 64 links {large}"
    );
}

/// Cold worker query cost, with the prepared document outside timed rounds.
#[test]
#[ignore]
fn backlink_query_cost() {
    let rows = std::env::var("PERE_BACKLINK_ROWS").map_or(512, |value| value.parse().unwrap());
    let rounds = std::env::var("PERE_BACKLINK_ROUNDS").map_or(10, |value| value.parse().unwrap());
    let (source, anchor) = repeated_fixture(rows);
    let path = Path::new("/repo/repeated.org");
    let document = OutlineDocument::from_source(&ORG_MODE, &source, path);
    let permit = WorkerPermit::for_test();
    let start = std::time::Instant::now();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..rounds {
            assert_eq!(
                backlinks(&document, anchor.clone(), path, &permit)
                    .unwrap()
                    .len(),
                rows + 2
            );
        }
    });
    println!(
        "backlinks {rows} repeated rows x {rounds}: {:.3} ms, {allocations} allocations",
        start.elapsed().as_secs_f64() * 1000.0
    );
}

#[test]
fn equation_label_and_multiline_link_have_one_exact_target() {
    let source = "* Equation\n\\[x=1.\\label{eq:one}\\]\n\
                      [[eq:one][first\nsecond]] and [[#eq:one][third]]\n\
                      #+begin_example\n[[eq:one]]\n#+end_example\n";
    assert_eq!(found(source, "\\label{eq:one}"), ["eq:one", "#eq:one"]);
}

#[test]
fn custom_id_precedes_hash_anchor_and_another_anchor_on_the_same_line() {
    let source = "* H\n:PROPERTIES:\n:CUSTOM_ID: goal\n:END:\n\
                      <<goal>> <<elsewhere>> [[#goal]] [[goal]] [[elsewhere]]\n";
    assert_eq!(found(source, "<<goal>>"), ["goal"]);
}

#[test]
fn invalid_anchor_spans_are_not_link_authority() {
    let source = "* H\n<<goal>> [[goal]]\n";
    let document = OutlineDocument::org(source);
    let permit = WorkerPermit::for_test();
    assert!(backlinks(&document, 0..1, Path::new("test.org"), &permit).is_err());
    assert!(backlinks(&document, 999..1000, Path::new("test.org"), &permit).is_err());
}

#[test]
fn inline_classification_backlink_span_visits_scale_linearly() {
    let path = Path::new("/repo/test.org");
    let permit = WorkerPermit::for_test();
    for kind in ["recognized", "recovered", "urls", "dollars"] {
        let mut visits = Vec::new();
        for count in [32, 64] {
            let line = crate::render::tests::inline_classification::scaling_line(kind, count);
            let source = format!("<<goal>>\n{line}\n");
            let document = OutlineDocument::from_source(&ORG_MODE, &source, path);
            let mut workspace = crate::render::InlineWorkspace::default();
            let results =
                backlinks_classified(&document, 2..6, path, &permit, &mut workspace).unwrap();
            assert!(results.is_empty());
            visits.push(workspace.work.visits);
        }
        assert!(visits[0] > 0, "{kind}: no work observed");
        assert!(visits[1] <= visits[0] * 2 + 8, "{kind}: {visits:?}");
    }
}
