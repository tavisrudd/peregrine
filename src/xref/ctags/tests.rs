use super::super::Location;
use super::*;
use crate::test_fixtures::FixtureDir;
use pere_syntax::prog::FUNDAMENTAL_MODE;
use std::path::Path;

fn query(root: &Path, name: &str) -> XrefQuery {
    XrefQuery {
        catalog: crate::test_fixtures::catalog(),
        identifier: name.to_owned(),
        origin: root.join("caller.txt"),
        origin_line: 1,
        mode: &FUNDAMENTAL_MODE,
        root: root.to_owned(),
        source: None,
        point: None,
    }
}

fn lookup(root: &Path, name: &str) -> Vec<Location> {
    match Ctags
        .definitions(&query(root, name), &WorkerPermit::for_test())
        .unwrap()
    {
        Answer::Found(found) => found,
        Answer::Pass => Vec::new(),
        answer => panic!("unexpected answer: {answer:?}"),
    }
}

#[test]
fn numeric_and_pattern_addresses_prove_exact_unicode_columns() {
    let fixture = FixtureDir::new(&[
        ("defs.txt", "λ := 0\n  λ := alpha\r\nalpha = 1\n".as_bytes()),
        ("tags", b"alpha\tdefs.txt\t2;\"\tf\nalpha\tdefs.txt\t/^alpha = 1$/;\"\tline:1\nalpha\tdefs.txt\t/^alpha = 1$/;\"\tf\n"),
    ]);
    let found = lookup(fixture.path(), "alpha");
    assert_eq!(found.len(), 2);
    assert_eq!((found[0].line, found[0].column), (2, Some(8)));
    assert_eq!((found[1].line, found[1].column), (3, Some(1)));
    assert_eq!(found[0].snippet, "λ := alpha");
}

#[test]
fn malformed_stale_and_ambiguous_entries_do_not_hide_valid_definitions() {
    let fixture = FixtureDir::new(&[
        ("defs.txt", b"alpha = 1\nalpha = 1\nalphabeta = alpha\nalpha = alpha\nunique alpha\n"),
        ("tags", b"alpha\tdefs.txt\t1;quit\nalpha\tdefs.txt\t/^alpha = 1$/\nalpha\tdefs.txt\t/^alpha/\nalpha\tdefs.txt\t4\nalpha\tdefs.txt\t99\nalpha\tmissing\t1\nalpha\tdefs.txt\t/^unique alpha$/;\"\troles:reference\nalpha\tdefs.txt\t/^unique alpha$/;\"\troles:def\n"),
    ]);
    let found = lookup(fixture.path(), "alpha");
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].line, found[0].column), (5, Some(8)));
    std::fs::write(
        fixture.path().join("tags"),
        b"alpha\tdefs.txt\t/^alpha = 1$/;\"\tline:2\n",
    )
    .unwrap();
    assert_eq!(lookup(fixture.path(), "alpha")[0].line, 2);
}

#[test]
fn escaped_paths_generator_directory_and_literal_prefixes_are_supported() {
    let fixture = FixtureDir::new(&[("sub/a\tb.txt", b"  alpha / path\\value\n")]);
    let index = format!(
        "!_TAG_OUTPUT_MODE\tu-ctags\t//\n!_TAG_PROC_CWD\t{}\t//\nalpha\ta\\tb.txt\t/^  alpha \\/ path\\\\value/;\"\tf\n",
        fixture.path().join("sub").display()
    );
    std::fs::write(fixture.path().join("tags"), index).unwrap();
    let found = lookup(fixture.path(), "alpha");
    assert_eq!(found.len(), 1);
    assert!(found[0].path.ends_with("a\tb.txt"));
    assert_eq!(found[0].column, Some(3));
    for pattern in [
        "1;quit",
        "/alpha/",
        "/^alpha\\+/",
        "/^alpha/;1",
        "0",
        "99999999999999999999999999999",
    ] {
        assert!(address(pattern).is_none(), "{pattern}");
    }
}

#[test]
fn file_replacement_is_read_fresh_and_cancelled_workers_cannot_answer() {
    let fixture = FixtureDir::new(&[("defs.txt", b"alpha\n"), ("tags", b"alpha\tdefs.txt\t1\n")]);
    assert_eq!(lookup(fixture.path(), "alpha").len(), 1);
    std::fs::write(fixture.path().join("new"), b"other\n").unwrap();
    std::fs::rename(fixture.path().join("new"), fixture.path().join("defs.txt")).unwrap();
    assert!(lookup(fixture.path(), "alpha").is_empty());
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let query = query(fixture.path(), "alpha");
    let job = crate::worker::WorkerJob::spawn_service("Cancelled tags fixture", move |permit| {
        ready_tx.send(()).unwrap();
        resume_rx.recv().unwrap();
        result_tx.send(Ctags.definitions(&query, permit)).unwrap();
        Ok(())
    });
    ready_rx.recv().unwrap();
    drop(job);
    resume_tx.send(()).unwrap();
    assert_eq!(result_rx.recv().unwrap(), Err("cancelled".to_owned()));
}

#[test]
fn index_source_and_result_bounds_are_enforced() {
    let fixture = FixtureDir::new(&[("defs.txt", b"alpha\n"), ("tags", b"alpha\tdefs.txt\t1\n")]);
    let index = std::fs::OpenOptions::new()
        .write(true)
        .open(fixture.path().join("tags"))
        .unwrap();
    index.set_len(INDEX_LIMIT as u64 + 1).unwrap();
    assert!(
        Ctags
            .definitions(&query(fixture.path(), "alpha"), &WorkerPermit::for_test())
            .is_err()
    );
    let source = "alpha\n".repeat(100);
    let records = (1..=100)
        .map(|line| format!("alpha\tdefs.txt\t{line}\n"))
        .collect::<String>();
    std::fs::write(fixture.path().join("tags"), records).unwrap();
    std::fs::write(fixture.path().join("defs.txt"), source).unwrap();
    assert_eq!(lookup(fixture.path(), "alpha").len(), RESULT_LIMIT);
    let source = std::fs::OpenOptions::new()
        .write(true)
        .open(fixture.path().join("defs.txt"))
        .unwrap();
    source.set_len(SOURCE_LIMIT as u64 + 1).unwrap();
    assert!(lookup(fixture.path(), "alpha").is_empty());
}

#[test]
fn duplicate_index_records_do_not_crowd_out_a_later_definition() {
    let fixture = FixtureDir::new(&[("defs.txt", b"alpha\nalpha\n"), ("tags", b"")]);
    let mut index = "alpha\tdefs.txt\t1\n".repeat(CANDIDATE_LIMIT * 2);
    index.push_str("alpha\tdefs.txt\t2\n");
    std::fs::write(fixture.path().join("tags"), index).unwrap();
    assert_eq!(lookup(fixture.path(), "alpha").len(), 2);
}

#[test]
fn reference_roles_do_not_consume_the_definition_candidate_budget() {
    let fixture = FixtureDir::new(&[("defs.txt", b"alpha\n"), ("tags", b"")]);
    let mut index = (1..=CANDIDATE_LIMIT + 1)
        .map(|line| format!("alpha\tdefs.txt\t{line};\"\troles:reference\n"))
        .collect::<String>();
    index.push_str("alpha\tdefs.txt\t1;\"\troles:def\n");
    std::fs::write(fixture.path().join("tags"), index).unwrap();
    assert_eq!(lookup(fixture.path(), "alpha").len(), 1);
}

#[test]
fn unmatched_index_rows_do_not_allocate_per_record() {
    let fixture = FixtureDir::new(&[("tags", b"")]);
    let request = query(fixture.path(), "missing");
    let permit = WorkerPermit::for_test();
    let measured = |rows| {
        std::fs::write(
            fixture.path().join("tags"),
            "unrelated\tunused.txt\t1\n".repeat(rows),
        )
        .unwrap();
        let (answer, allocations) =
            crate::alloc_count::count_allocations(|| Ctags.definitions(&request, &permit).unwrap());
        assert_eq!(answer, Answer::Pass);
        allocations
    };
    let small = measured(1000);
    let large = measured(10000);
    assert!(
        large <= small + 12,
        "per-record allocations: {small} -> {large}"
    );
}

/// Fresh index/snapshot lookup cost; setup is outside the timed rounds.
#[test]
#[ignore]
fn ctags_cost() {
    let rows = std::env::var("PERE_CTAGS_ROWS").map_or(10000, |v| v.parse().unwrap());
    let rounds = std::env::var("PERE_CTAGS_ROUNDS").map_or(100, |v| v.parse().unwrap());
    let fixture = FixtureDir::new(&[("defs.txt", b"  alpha\n"), ("tags", b"")]);
    let mut index = "unrelated\tunused.txt\t1\n".repeat(rows);
    index.push_str("alpha\tdefs.txt\t1\n");
    std::fs::write(fixture.path().join("tags"), index).unwrap();
    let request = query(fixture.path(), "alpha");
    let permit = WorkerPermit::for_test();
    let start = std::time::Instant::now();
    for _ in 0..rounds {
        let answer = Ctags.definitions(&request, &permit).unwrap();
        std::assert_matches!(answer, Answer::Found(found) if found.len() == 1 && found[0].column == Some(3)
        );
    }
    println!(
        "ctags {rows} rows x {rounds}: {:.3} ms",
        start.elapsed().as_secs_f64() * 1000.0
    );
}

#[test]
fn only_grammarless_source_modes_offer_index_definitions_and_no_references() {
    assert!(Ctags.applies(&FUNDAMENTAL_MODE));
    assert!(!Ctags.applies(&pere_lang::modes::RUST_MODE));
    assert!(!Ctags.applies(&crate::document::mode::ORG_MODE));
    assert!(super::super::available(
        &FUNDAMENTAL_MODE,
        Search::Definitions
    ));
    assert!(!super::super::available(
        &FUNDAMENTAL_MODE,
        Search::References
    ));
}
