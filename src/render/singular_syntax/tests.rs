use super::*;
use syntect::parsing::{ParseState, ScopeStack};

/// Each token of `lines` with the last scope the Singular syntax gives it.
fn tokens(lines: &[&str]) -> Vec<(String, String)> {
    let set = singular_syntax_set();
    let syntax = set.find_syntax_by_token("sing").expect("singular syntax");
    let mut state = ParseState::new(syntax);
    let mut stack = ScopeStack::new();
    let mut out = Vec::new();
    for line in lines {
        let ops = state.parse_line(line, &set).unwrap();
        let mut at = 0;
        let mut bounds: Vec<_> = ops.iter().map(|(i, op)| (*i, Some(op))).collect();
        bounds.push((line.len(), None));
        for (end, op) in bounds {
            if end > at {
                let name = stack
                    .as_slice()
                    .last()
                    .map_or_else(String::new, ToString::to_string);
                out.push((line[at..end].to_owned(), name));
                at = end;
            }
            if let Some(op) = op {
                stack.apply(op).unwrap();
            }
        }
    }
    out
}

fn scope_of(tokens: &[(String, String)], text: &str) -> String {
    tokens
        .iter()
        .find(|(token, _)| token == text)
        .unwrap_or_else(|| panic!("no token {text:?} in {tokens:?}"))
        .1
        .clone()
}

#[test]
fn keywords_types_proc_names_and_terms_get_their_scopes() {
    let found = tokens(&[
        "proc square(int n) {",
        "  ring r = 0,(x,y),dp;",
        "  poly f = 3x2y + x(1);",
        "  if (n) { return(f); } // done",
    ]);
    assert_eq!(scope_of(&found, "proc"), "storage.type.function.singular");
    assert_eq!(scope_of(&found, "square"), "entity.name.function.singular");
    assert_eq!(scope_of(&found, "int"), "storage.type.singular");
    assert_eq!(scope_of(&found, "ring"), "storage.type.singular");
    assert_eq!(scope_of(&found, "poly"), "storage.type.singular");
    assert_eq!(scope_of(&found, "if"), "keyword.control.singular");
    assert_eq!(
        scope_of(&found, "3x2y"),
        "constant.numeric.polynomial.singular"
    );
    assert_eq!(scope_of(&found, "x(1)"), "variable.other.indexed.singular");
    assert_eq!(
        scope_of(&found, "// done"),
        "comment.line.double-slash.singular"
    );
}

#[test]
fn block_comments_and_strings_span_lines() {
    let found = tokens(&["/* a", "ring */ ring r;", "string s = \"a\\\"b", "ring\";"]);
    assert_eq!(scope_of(&found, "ring "), "comment.block.singular");
    let rings: Vec<_> = found.iter().filter(|(text, _)| text == "ring").collect();
    assert_eq!(rings[0].1, "storage.type.singular");
    assert!(
        found
            .iter()
            .any(|(text, scope)| text == "ring" && scope == "string.quoted.double.singular")
    );
}
