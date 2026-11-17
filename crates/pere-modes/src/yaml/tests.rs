use super::*;

fn regions(source: &str) -> Vec<EmbeddedRegion> {
    embedded_regions(source.as_bytes(), &mut || false).unwrap()
}

#[test]
fn finds_literal_shell_python_and_plain_bodies_without_folded_or_flow_examples() {
    let source = "run: |\n  #!/bin/bash\n  echo hi\n\
                      script: |-\n  def main():\n    print(1)\n\
                      prose: |\n  a single word\n\
                      folded: >\n  run: |\n    echo this is still folded\n\
                      items: [\n  run: |\n]\n\
                      message: \"first line\n  run: |\nsecond line\"\n\
                      'quoted:key': |2+ # note\n  export X=1\n";
    let found = regions(source);
    assert_eq!(found.len(), 4);
    assert_eq!(found[0].lines, 1..3);
    assert_eq!(found[0].indent, 2);
    assert_eq!(found[0].syntax, Some("sh"));
    assert_eq!(found[1].syntax, Some("Python"));
    assert_eq!(found[2].syntax, None);
    assert_eq!(found[3].syntax, Some("sh"));
}

#[test]
fn conflicting_clues_do_not_choose_a_grammar() {
    let source = "mixed: |\n  echo hello\n  def main():\n    pass\n";
    let found = regions(source);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].syntax, None);
}

#[test]
fn multiline_quoted_sequence_cannot_supply_a_fake_nested_header() {
    let source = "- \"first\n  run: |\n    echo hi\n  last\"\nreal: |\n  echo yes\n";
    let found = regions(source);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].lines, 5..6);
    assert_eq!(found[0].syntax, Some("sh"));
}

#[test]
fn root_and_sequence_literal_indicators_keep_their_body_indentation() {
    let root = regions("|\n  echo root\n");
    assert_eq!(root.len(), 1);
    assert_eq!(root[0].lines, 1..2);
    assert_eq!(root[0].indent, 2);
    assert_eq!(root[0].syntax, Some("sh"));

    let sequence = regions("- |\n  print(1)\n- run: |2\n    echo nested\n");
    assert_eq!(sequence.len(), 2);
    assert_eq!(sequence[0].lines, 1..2);
    assert_eq!(sequence[0].indent, 2);
    assert_eq!(sequence[0].syntax, Some("Python"));
    assert_eq!(sequence[1].lines, 3..4);
    assert_eq!(sequence[1].indent, 4);
    assert_eq!(sequence[1].syntax, Some("sh"));
}

#[test]
fn unicode_plain_mapping_key_can_start_a_literal_body() {
    let found = regions("部署: |\n  echo ready\n");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].lines, 1..2);
    assert_eq!(found[0].syntax, Some("sh"));
}

#[test]
fn spaced_plain_mapping_key_can_start_a_literal_body() {
    let found = regions("run script: |\n  def main():\n    pass\n");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].lines, 1..3);
    assert_eq!(found[0].syntax, Some("Python"));
    assert!(regions("[run, script]: |\n  echo false\n").is_empty());
    assert!(regions("run # comment: |\n  echo false\n").is_empty());
}

#[test]
fn ordinary_prose_that_starts_with_python_words_stays_plain() {
    let found = regions("prose: |\n  import duties are expensive\n  def things could happen\n");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].syntax, None);
}

#[test]
fn a_utf8_bom_keeps_physical_line_ranges() {
    let found = regions("\u{feff}run: |\n  echo hello\n");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].lines, 1..2);
    assert_eq!(found[0].syntax, Some("sh"));
}

#[test]
fn cancellation_interrupts_an_oversized_line() {
    let mut source = b"run: |\n  ".to_vec();
    source.extend(vec![b'x'; 32 * 1024]);
    let mut checks = 0;
    assert!(
        embedded_regions(&source, &mut || {
            checks += 1;
            checks == 2
        })
        .is_none()
    );
    assert_eq!(checks, 2);
}
