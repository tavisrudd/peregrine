use super::*;

/// A module of `items` three-line functions, then a top-level function.
fn long_module(items: usize) -> (Vec<u8>, Vec<usize>) {
    let mut source = String::from("use std::fmt;\n\nmod tests {\n");
    for item in 0..items {
        source.push_str(&format!(
            "    fn t{item}() {{\n        let x = {item};\n    }}\n"
        ));
    }
    source.push_str("}\n\nfn after() {}\n");
    let source = source.into_bytes();
    let starts = crate::resource::line_starts(&source);
    (source, starts)
}

fn rust_parser() -> Parser {
    let mut parser = Parser::new();
    parser
        .set_language(&pere_lang::modes::RUST_COLOUR.grammar.language())
        .unwrap();
    parser
}

#[test]
fn the_end_of_a_long_module_does_not_grow_the_window() {
    let (source, starts) = long_module(3000);
    let lines = starts.len();
    // The rows hold the module's closing brace: the window opened
    // inside the module, and only that brace is an error.
    let rows = lines - 100..lines;
    let window = partial(
        &mut rust_parser(),
        &source,
        &starts,
        rows.start,
        rows.end,
        WindowRule::GROW,
    )
    .unwrap();
    assert!(window.tree.root_node().has_error());
    assert!(
        window.lines.len() <= LOOKBACK + rows.len(),
        "the window grew to {} lines",
        window.lines.len()
    );
}

#[test]
fn rows_inside_a_long_module_end_the_window_at_an_item() {
    let (source, starts) = long_module(3000);
    let rows = 4000..4128;
    let window = partial(
        &mut rust_parser(),
        &source,
        &starts,
        rows.start,
        rows.end,
        WindowRule::GROW,
    )
    .unwrap();
    // The module does not close within the lookahead, so the window
    // ends after the function the rows end in, and parses cleanly.
    assert!(window.lines.end - rows.end < 4, "{:?}", window.lines);
    let end = starts[window.lines.end] - window.base;
    assert!(!error_before(
        window.tree.root_node(),
        end,
        &source[window.base..]
    ));
    assert!(window.lines.len() <= LOOKBACK + rows.len() + 4);
}

#[test]
fn independent_colourers_share_capture_palette() {
    let source = b"fn first() {}\n";
    let path = std::path::Path::new("first.rs");
    let first = super::super::tests::tree_highlighter(source, path, false);
    let second = super::super::tests::tree_highlighter(source, path, false);
    assert!(Arc::ptr_eq(
        &first.colourer.palette,
        &second.colourer.palette
    ));
}
