use super::*;

fn starts(source: &str, block: Option<usize>) -> Vec<&str> {
    let nesting = rust(source.as_bytes()).unwrap();
    nesting
        .starts_in(block)
        .iter()
        .map(|start| source[*start..].lines().next().unwrap().trim())
        .collect()
}

#[test]
fn parent_lookup_steps_are_linear_in_delimiters_on_both_axes() {
    fn steps(parentheses: usize, siblings: usize) -> usize {
        let source = format!(
            "{{{}{}{}}}",
            "(".repeat(parentheses),
            "{},".repeat(siblings),
            ")".repeat(parentheses)
        );
        let mut steps = 0;
        let nesting = rust_scanning(source.as_bytes(), || steps += 1).unwrap();
        assert_eq!(nesting.blocks.len(), siblings + 1);
        assert_eq!(nesting.blocks[0].parent, None);
        assert!(
            nesting.blocks[1..]
                .iter()
                .all(|block| block.parent == Some(0))
        );
        assert!(
            steps <= 2 * (parentheses + siblings + 1),
            "P={parentheses}, B={siblings}, parent steps={steps}"
        );
        steps
    }
    for size in [16, 32, 64, 128, 256] {
        assert_eq!(steps(size, 128), 129);
        assert_eq!(steps(128, size), size + 1);
    }
}

#[test]
fn parent_brace_restores_across_mixed_delimiters_and_sibling_blocks() {
    let source = "fn outer() {
 let tuple = ([{ fn first() {} }, { fn second() {} }]);
}
fn after() {}
";
    let nesting = rust(source.as_bytes()).unwrap();
    let parents: Vec<_> = nesting.blocks.iter().map(|block| block.parent).collect();
    assert_eq!(parents, [None, Some(0), Some(1), Some(0), Some(3), None]);
    assert_eq!(nesting.enclosing(source.find("first").unwrap()), [0, 1]);
    assert_eq!(nesting.enclosing(source.find("second").unwrap()), [0, 3]);
    assert!(nesting.enclosing(source.find("after").unwrap()).is_empty());
    assert_eq!(starts(source, None), ["fn outer() {", "fn after() {}"]);
}

#[test]
fn malformed_delimiters_discard_partial_nesting() {
    for source in ["}", "{)", "({)}", "{(}", "[{]", "([{}"] {
        assert!(rust(source.as_bytes()).is_none(), "{source}");
    }
}

#[test]
fn item_starts_follow_item_ends_outside_strings_and_comments() {
    let source = "use a;\n/* { */\nfn f() {\n    let s = r#\"\n}\nfn fake() {}\n\"#;\n    let c = '{';\n    g('a', b'}', \"}\\\"\")\n        .h();\n}\nimpl<'a> X<'a> {\n    fn m() {}\n}\n";
    assert_eq!(
        starts(source, None),
        ["use a;", "/* { */", "fn f() {", "impl<'a> X<'a> {"]
    );
    assert_eq!(
        starts(source, Some(0)),
        ["let s = r#\"", "let c = '{';", "g('a', b'}', \"}\\\"\")"]
    );
    assert_eq!(starts(source, Some(1)), ["fn m() {}"]);
}

#[test]
fn unbalanced_or_unterminated_sources_have_no_nesting() {
    for source in ["fn f() {", "fn f() }", "fn f() { \"x }", "/* /* */"] {
        assert!(rust(source.as_bytes()).is_none(), "{source}");
    }
}

#[test]
fn where_clauses_and_continuations_do_not_start_items() {
    let source = "fn f<T>()\nwhere\n    T: X,\n{\n    let a = b\n        - c;\n}\n";
    assert_eq!(starts(source, None), ["fn f<T>()"]);
    assert_eq!(starts(source, Some(0)), ["let a = b"]);
}
