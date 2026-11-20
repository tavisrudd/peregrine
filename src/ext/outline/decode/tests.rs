use super::*;
use proptest::prelude::*;
fn packed() -> (Vec<u32>, Vec<u8>) {
    (
        vec![
            0x504f5554, 1, 1, 0, 3, 0, 16, 1, 1, 0, 0, 0, 0, 1, 2, 0, 0, 2, 0, 0, 0, 0,
        ],
        b" / ".to_vec(),
    )
}
fn read(words: &[u32], heap: &[u8], source: &[u8]) -> Outcome {
    decode(
        words,
        heap,
        source,
        &WorkerPermit::for_test(),
        qualification::reserve,
    )
}
#[test]
fn ranges_framing_and_utf8_are_checked() {
    let (words, heap) = packed();
    assert_eq!(read(&words, &heap, b"x").unwrap()[0].name, "x");
    for end in 0..words.len() {
        assert!(read(&words[..end], &heap, b"x").is_err());
    }
    for (index, value) in [
        (5, 1),
        (6, 17),
        (7, 0),
        (8, 2),
        (9, 1),
        (10, 2),
        (11, 9),
        (12, u32::MAX),
        (13, u32::MAX),
        (20, u32::MAX),
        (21, u32::MAX),
    ] {
        let mut bad = words.clone();
        bad[index] = value;
        assert!(read(&bad, &heap, b"x").is_err(), "word {index}");
    }
    let mut bad = words.clone();
    bad[12] = 1;
    bad[13] = 0;
    assert!(
        read(&bad, &heap, "表".as_bytes()).is_err(),
        "empty interior UTF-8 boundary"
    );
    assert!(read(&words, &heap, b"\xff").is_err());
}
#[test]
fn guest_line_coordinates_supply_source_byte_offsets() {
    let (mut words, heap) = packed();
    words[7] = 2;
    words[8] = 2;
    words[12] = 3;
    let symbols = read(&words, &heap, "é\nx".as_bytes()).unwrap();
    assert_eq!(symbols[0].start_byte, 3);
}

#[test]
fn guest_same_line_nested_entries_share_the_line_fallback() {
    let (mut words, heap) = packed();
    words[2] = 2;
    words[8] = 2;
    words.extend_from_slice(&[16, 1, 2, 1, 0, 0, 1, 1, 2, 0, 0, 2, 0, 0, 0, 0]);
    let symbols = read(&words, &heap, b"xy\nx").unwrap();
    assert_eq!(
        symbols
            .iter()
            .map(|symbol| symbol.name.as_str())
            .collect::<Vec<_>>(),
        ["x", "y"]
    );
    assert_eq!(symbols[0].start_byte, symbols[1].start_byte);
    assert!(symbols.iter().all(|symbol| symbol.end_line > symbol.line));
}

#[test]
fn metadata_and_strings_are_charged_and_cancellation_is_observed() {
    let mut budget = Budget(24);
    assert!(
        budget.vector::<String>(2).is_err(),
        "empty aliases still cost vector slots"
    );
    let (words, heap) = packed();
    let permit = WorkerPermit::for_test();
    // An expired job is a deterministic cancellation/deadline boundary.
    let bytes = words.clone();
    let result = crate::worker::WorkerJob::spawn_with_deadline(
        "cancel decode",
        std::time::Duration::ZERO,
        move |permit| decode(&bytes, &heap, b"x", permit, qualification::reserve),
    )
    .wait_result();
    assert!(result.is_err());
    assert!(decode(&words, b" / ", b"x", &permit, qualification::reserve).is_ok());
    let mut words = words;
    words[4] = 65;
    assert!(read(&words, &[b'x'; 65], b"x").is_err());
}
#[test]
fn empty_and_nondefault_separators_share_bounded_qualification() {
    let (mut words, _) = packed();
    words[2] = 2;
    words.extend_from_slice(&[16, 1, 1, 1, 0, 0, 0, 1, 2, 0, 0, 2, 0, 0, 0, 0]);
    for sep in ["", "::", " → "] {
        words[4] = sep.len() as u32;
        let symbols = read(&words, sep.as_bytes(), b"x").unwrap();
        assert_eq!(symbols[1].qualified, format!("x{sep}x"));
    }
}
proptest! {
    #[test]
    fn arbitrary_answers_never_panic(words in proptest::collection::vec(any::<u32>(),0..300), heap in proptest::collection::vec(any::<u8>(),0..300), source in proptest::collection::vec(any::<u8>(),0..300)) {
        let _=read(&words,&heap,&source);
    }
    #[test]
    fn every_mutated_valid_answer_is_checked(at in 0usize..22, value in any::<u32>()) {
        let (mut words, heap)=packed();words[at]=value;
        if let Ok(symbols)=read(&words,&heap,b"x") {
            prop_assert_eq!(symbols.len(),1);
            prop_assert_eq!(symbols[0].line,1);
            prop_assert_eq!(symbols[0].end_line,1);
        }
    }
}

#[test]
fn alias_amplification_is_bounded_before_materialization() {
    let (mut words, heap) = packed();
    // Many references to a single 1 KiB source range would copy megabytes
    // from a small answer without aggregate accounting.
    let count = 4096;
    words[6] = (16 + 3 * count) as u32;
    words[20] = count as u32;
    for _ in 0..count {
        words.extend_from_slice(&[0, 0, 1024]);
    }
    let error = read(&words, &heap, &[b'x'; 1024]).unwrap_err();
    assert!(error.contains("budget"), "{error}");
    // Empty aliases remain valid, but have metadata cost. No per-alias
    // String allocation is needed, and the answer remains linear in bytes.
    for triple in words[22..].as_chunks_mut::<3>().0 {
        triple[2] = 0;
    }
    let (answer, allocations) = crate::alloc_count::count_allocations(|| read(&words, &heap, b"x"));
    assert_eq!(answer.unwrap()[0].aliases.len(), count);
    assert!(
        allocations < 20,
        "{allocations} allocations for empty aliases"
    );
}

#[test]
fn invalid_span_metadata_and_parent_extents_are_refused() {
    let (mut words, heap) = packed();
    words[6] = 19;
    words[21] = 1;
    words.extend_from_slice(&[0x00, 0x02, 0x00]);
    assert!(read(&words, &heap, b"x").is_err());
    words[23] = 1;
    words[24] = 2;
    assert!(read(&words, &heap, b"x").is_err());
    let (mut words, heap) = packed();
    words[2] = 2;
    words.extend_from_slice(&[16, 1, 2, 1, 0, 0, 0, 1, 2, 0, 0, 2, 0, 0, 0, 0]);
    assert!(read(&words, &heap, b"x\nx").is_err());
}

#[test]
fn generic_alias_scope_and_semantic_spans_survive_decoding() {
    let words = [
        0x504f5554, 1, 1, 0, 3, 0, 22, 1, 1, 0, 0, 0, 0, 3, 2, 0, 0, 0, 4, 3, 1, 1, 0x01, 0x03,
        0x03, 0x00, 0x03, 0x01,
    ];
    let symbols = read(&words, b" / alt", b"foo bar").unwrap();
    let symbol = &symbols[0];
    assert_eq!(symbol.scope.as_deref(), Some("bar"));
    assert_eq!(symbol.aliases, ["alt"]);
    assert_eq!(symbol.name, "foo");
    assert_eq!(
        symbol.label_spans,
        [LabelSpan {
            bytes: 0..3,
            role: LabelRole::Name
        }]
    );
    assert_eq!(symbol.qualified_spans, symbol.label_spans);
    let (mut words, heap) = packed();
    words[13] = 1025;
    assert!(
        read(&words, &heap, &[b'x'; 1025]).is_err(),
        "names exceed the string cap"
    );
}

#[test]
fn empty_input_and_virtual_trailing_lines_cannot_own_entries() {
    let (mut words, heap) = packed();
    words[13] = 0;
    assert!(read(&words, &heap, b"").is_err());
    let (mut words, heap) = packed();
    words[7] = 2;
    words[8] = 2;
    assert!(read(&words, &heap, b"x\n").is_err());
}

proptest! {
    #[test]
    fn line_bounds_match_the_existing_resource_index(newlines in proptest::collection::vec(any::<bool>(),0..64), line in 0u32..70) {
        let source: Vec<u8> = newlines.into_iter().map(|newline| if newline {b'\n'} else {b'x'}).collect();
        let (mut words, heap)=packed();
        words[7]=line; words[8]=line; words[13]=0;
        let expected=line>=1 && line as usize<=crate::resource::line_starts(&source).len();
        prop_assert_eq!(read(&words,&heap,&source).is_ok(),expected);
    }
}
