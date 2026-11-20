use pere_lang::outline::data::*;
use pere_syntax::outline::Symbol;

fn tree(source: &str) -> tree_sitter::Tree {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_toml_ng::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(source, None).unwrap();
    assert!(!tree.root_node().has_error());
    tree
}

fn expected(
    label: &str,
    name: &str,
    parent: &str,
    aliases: &[&str],
    depth: usize,
    lines: std::ops::RangeInclusive<usize>,
) -> Symbol {
    Symbol {
        label: label.to_owned(),
        name: name.to_owned(),
        qualified: if parent.is_empty() {
            label.to_owned()
        } else {
            format!("{parent} / {label}")
        },
        aliases: aliases.iter().map(|alias| (*alias).to_owned()).collect(),
        depth,
        line: *lines.start(),
        end_line: *lines.end(),
        ..Default::default()
    }
}

#[test]
fn flat_table_parent_work_grows_linearly() {
    for count in [16, 32, 64, 128, 256] {
        let source: String = (0..count)
            .map(|index| format!("[table{index}]\n"))
            .collect();
        let tree = tree(&source);
        let mut steps = 0;
        let symbols = toml_scanning(tree.root_node(), source.as_bytes(), || steps += 1);
        assert_eq!(symbols.len(), count);
        assert!(symbols.iter().all(|symbol| symbol.depth == 0));
        assert!(
            steps <= 2 * count,
            "tables={count}, parent operations={steps}"
        );
        assert_eq!(steps, count);

        // A fixed child must still find the earliest flat table without
        // walking past all the unrelated tables declared after it.
        let source = source + "[table0.child]\n";
        let parsed = self::tree(&source);
        let mut steps = 0;
        let symbols = toml_scanning(parsed.root_node(), source.as_bytes(), || steps += 1);
        assert_eq!(steps, count + 2);
        assert_eq!(symbols[count].qualified, "table table0 / table child");
        assert_eq!(symbols[0].end_line, count + 1);
    }
}

fn toml_facts(source: &str) -> Vec<Symbol> {
    let mut symbols = toml(tree(source).root_node(), source.as_bytes());
    for symbol in &mut symbols {
        let line_start: usize = source
            .split_inclusive('\n')
            .take(symbol.line - 1)
            .map(str::len)
            .sum();
        assert_eq!(symbol.start_byte, line_start);
        symbol.start_byte = 0;
    }
    symbols
}

#[test]
fn flat_and_reopened_table_fixtures_preserve_all_symbol_facts() {
    let flat = "[a]\nx = 1\n[b]\ny = 2\n";
    assert_eq!(
        toml_facts(flat),
        [
            expected("table a", "a", "", &[], 0, 1..=2),
            expected("x", "x", "table a", &[], 1, 2..=2),
            expected("table b", "b", "", &[], 0, 3..=4),
            expected("y", "y", "table b", &[], 1, 4..=4),
        ]
    );
    let nested =
        "[a.b]\nv = 1\n[a]\nroot = 2\n[a.b.c]\nleaf = 3\n[other]\nkey = 4\n[a.d]\nlast = 5\n";
    assert_eq!(
        toml_facts(nested),
        [
            expected("table a.b", "a.b", "", &[], 0, 1..=2),
            expected("v", "v", "table a.b", &[], 1, 2..=2),
            expected("table a", "a", "", &[], 0, 3..=10),
            expected("root", "root", "table a", &[], 1, 4..=4),
            expected("table b.c", "b.c", "table a", &[], 1, 5..=6),
            expected("leaf", "leaf", "table a / table b.c", &[], 2, 6..=6),
            expected("table other", "other", "", &[], 0, 7..=8),
            expected("key", "key", "table other", &[], 1, 8..=8),
            expected("table d", "d", "table a", &[], 1, 9..=10),
            expected("last", "last", "table a / table d", &[], 2, 10..=10),
        ]
    );
}

#[test]
fn quoted_paths_and_array_elements_preserve_all_symbol_facts() {
    let distinct = "[\"a.b\"]\nquoted = 1\n[a.b]\nnested = 2\n[\"a.b\".child]\nleaf = 3\n[a.b.child]\nleaf = 4\n";
    assert_eq!(
        toml_facts(distinct),
        [
            expected("table a.b", "a.b", "", &[], 0, 1..=6),
            expected("quoted", "quoted", "table a.b", &[], 1, 2..=2),
            expected("table a.b", "a.b", "", &[], 0, 3..=8),
            expected("nested", "nested", "table a.b", &[], 1, 4..=4),
            expected("table child", "child", "table a.b", &[], 1, 5..=6),
            expected("leaf", "leaf", "table a.b / table child", &[], 2, 6..=6),
            expected("table child", "child", "table a.b", &[], 1, 7..=8),
            expected("leaf", "leaf", "table a.b / table child", &[], 2, 8..=8),
        ]
    );
    let source = "[\"host.name\"]\nv = 1\n[\"host.name\".child]\nactive = true\n[[items]]\nname = \"first\"\n[items.sub]\nx = 1\n[[items]]\nname = \"second\"\n[items.sub.deep]\ny = 2\n";
    assert_eq!(
        toml_facts(source),
        [
            expected("table host.name", "host.name", "", &[], 0, 1..=4),
            expected("v", "v", "table host.name", &[], 1, 2..=2),
            expected("table child", "child", "table host.name", &[], 1, 3..=4),
            expected(
                "active",
                "active",
                "table host.name / table child",
                &[],
                2,
                4..=4
            ),
            expected("array items · first", "items", "", &["first"], 0, 5..=8),
            expected("name", "name", "array items · first", &[], 1, 6..=6),
            expected("table sub", "sub", "array items · first", &[], 1, 7..=8),
            expected("x", "x", "array items · first / table sub", &[], 2, 8..=8),
            expected("array items · second", "items", "", &["second"], 0, 9..=12),
            expected("name", "name", "array items · second", &[], 1, 10..=10),
            expected(
                "table sub.deep",
                "sub.deep",
                "array items · second",
                &[],
                1,
                11..=12
            ),
            expected(
                "y",
                "y",
                "array items · second / table sub.deep",
                &[],
                2,
                12..=12
            ),
        ]
    );
}

#[path = "tests/json_reference.rs"]
mod json_reference;

fn json_tree(source: &[u8]) -> tree_sitter::Tree {
    let mut parser = tree_sitter::Parser::new();
    parser
        .set_language(&tree_sitter_json::LANGUAGE.into())
        .unwrap();
    parser.parse(source, None).unwrap()
}

/// The JSON corpus: every JSON file in the repository (the deep-keys
/// fixture among them), a synthetic document like the guest-boundary
/// measurements', and nesting past the depth limit.
fn json_corpus() -> Vec<(String, Vec<u8>)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut documents: Vec<(String, Vec<u8>)> = ignore::Walk::new(root)
        .map(|entry| entry.unwrap().into_path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| (path.display().to_string(), std::fs::read(&path).unwrap()))
        .collect();
    assert!(
        documents
            .iter()
            .any(|(path, _)| path.ends_with("json-deep-keys.json"))
    );
    let synthetic = crate::source_outline::tests::synthetic_json(100_000);
    documents.push(("synthetic".to_owned(), synthetic.into_bytes()));
    let depth = 300;
    documents.push((
        "deep arrays".to_owned(),
        format!("{}{{}}{}", "[".repeat(depth), "]".repeat(depth)).into_bytes(),
    ));
    documents.push((
        "deep objects".to_owned(),
        format!("{}{{}}{}", "{\"k\":".repeat(depth), "}".repeat(depth)).into_bytes(),
    ));
    // Escaped, empty, long and invalid keys and names, raw control
    // characters, comments, a scalar member under a naming key, and a
    // number where a key belongs.
    // `~` stands for a byte that is not UTF-8.
    let odd = format!(
        r#"{{"na\u006de": "x", "a\"b": {{"c\\d": [{{"id": "\u0007"}},
        {{"title": 5, "label": "ok"}}, // note
        {{"key": "~"}}, [[]]]}}, "raw	tab": {{}}, /* c */ "bad~": [], "": {{}}, 1: {{}},
        "\u00e9{long}": {{"name": "long é name{long}"}}}}"#,
        long = "é".repeat(80)
    );
    let odd = odd
        .bytes()
        .map(|byte| if byte == b'~' { 0xff } else { byte })
        .collect();
    documents.push(("odd".to_owned(), odd));
    // A document without errors whose comments follow values, where the
    // walk reads a member's value kind from the member's last byte.
    let comments = br#"{"a": {"name": "n" /* c */, "k": 1 // x
        }, "b": [ {"id": "i"} /* d */ ] // y
        , "c": "s" /* e */, "d": {"title": [] /* f */, "label": "l"}
        /* g */}"#;
    assert!(!json_tree(comments).root_node().has_error());
    documents.push(("comments".to_owned(), comments.to_vec()));
    documents
}

/// The cursor walk lists exactly what the node-API walk listed, symbol for
/// symbol, on every document of the corpus whole and cut at many points:
/// a cut leaves unterminated strings and containers, so the cut documents
/// exercise tree-sitter's error recovery (ERROR and MISSING nodes, pairs
/// without values, an ERROR root).
#[test]
fn json_cursor_walk_matches_the_node_walk_on_the_corpus_whole_and_cut() {
    let mut cases = 0;
    let mut symbols = 0;
    for (path, source) in json_corpus() {
        let step = (source.len() / 64).max(1);
        let cuts = (1..source.len()).step_by(step).chain([source.len()]);
        for end in cuts {
            let text = &source[..end];
            let tree = json_tree(text);
            let walked = json(tree.root_node(), text);
            let reference = json_reference::json(tree.root_node(), text);
            assert!(
                walked == reference,
                "{path} cut at {end}: {} symbols against {}",
                walked.len(),
                reference.len()
            );
            cases += 1;
            symbols += walked.len();
        }
    }
    // Not vacuous: many cut documents, most with entries.
    assert!(cases > 1000, "{cases} cases");
    assert!(symbols > 100_000, "{symbols} symbols");
}

/// The walk allocates only its entries' own strings (label, name and
/// qualified name; a named array entry also its position and alias list)
/// and a few growing lists: no list or cursor per container and no decoded
/// copy of a key without escapes. The node walk made several more per entry.
#[test]
fn json_walk_allocates_only_the_entries() {
    let source = crate::source_outline::tests::synthetic_json(100_000);
    let tree = json_tree(source.as_bytes());
    let root = tree.root_node();
    let (symbols, allocations) =
        crate::alloc_count::count_allocations(|| json(root, source.as_bytes()));
    let named = symbols
        .iter()
        .filter(|symbol| !symbol.aliases.is_empty())
        .count();
    let entries = 3 * symbols.len() + 3 * named;
    assert!(symbols.len() > 2000, "{} entries", symbols.len());
    assert!(
        allocations <= entries as u64 + 64,
        "{allocations} allocations for {} entries ({named} named)",
        symbols.len()
    );
    let (_, reference) =
        crate::alloc_count::count_allocations(|| json_reference::json(root, source.as_bytes()));
    assert!(
        reference > allocations * 3 / 2,
        "{reference} against {allocations}"
    );
}

/// Outline time of the cursor walk against the node-API walk over trees
/// parsed beforehand, as the guest-boundary measurements timed the
/// built-in: 99 KB (the Nu grammar's node types) and synthetic 1 MB and
/// 4 MB documents. Each round runs the node walk twice (the A/A null) and
/// the cursor walk once, in an order that turns every round. Run in
/// release, pinned:
/// `PERE_JSON_ROUNDS=31 cargo test --release json_walk_timing -- --ignored --nocapture`
#[test]
#[ignore = "measurement"]
fn json_walk_timing() {
    use std::time::Instant;
    let rounds: usize = std::env::var("PERE_JSON_ROUNDS")
        .ok()
        .and_then(|rounds| rounds.parse().ok())
        .unwrap_or(15);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let inputs = [
        (
            "99 KB",
            std::fs::read(root.join("vendor/tree-sitter-nu/src/node-types.json")).unwrap(),
        ),
        (
            "1 MB",
            crate::source_outline::tests::synthetic_json(1_000_000).into_bytes(),
        ),
        (
            "4 MB",
            crate::source_outline::tests::synthetic_json(4_000_000).into_bytes(),
        ),
    ];
    let median = |times: &mut Vec<f64>| {
        times.sort_by(f64::total_cmp);
        times[times.len() / 2]
    };
    for (name, source) in &inputs {
        let tree = json_tree(source);
        let root = tree.root_node();
        assert!(json(root, source) == json_reference::json(root, source));
        // Node walk, node walk again, cursor walk: microseconds per run.
        let mut times = [Vec::new(), Vec::new(), Vec::new()];
        let mut ratio = [Vec::new(), Vec::new()];
        for round in 0..rounds {
            let mut order = [0, 1, 2];
            order.rotate_left(round % 3);
            if round % 2 == 1 {
                order.reverse();
            }
            let mut this = [0.0; 3];
            for arm in order {
                let start = Instant::now();
                let symbols = if arm == 2 {
                    json(root, source)
                } else {
                    json_reference::json(root, source)
                };
                this[arm] = start.elapsed().as_secs_f64() * 1e6;
                drop(std::hint::black_box(symbols));
            }
            for arm in 0..3 {
                times[arm].push(this[arm]);
            }
            ratio[0].push(this[1] / this[0]);
            ratio[1].push(this[2] / this[0]);
        }
        let [node, again, cursor] = &mut times;
        println!(
            "{name}: node walk {:.0} µs, cursor walk {:.0} µs; per round A/A {:.3}, cursor/node {:.3} (node again {:.0} µs)",
            median(node),
            median(cursor),
            median(&mut ratio[0]),
            median(&mut ratio[1]),
            median(again),
        );
    }
}
