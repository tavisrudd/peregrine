use super::*;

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

#[test]
fn flat_and_reopened_table_fixtures_preserve_all_symbol_facts() {
    let flat = "[a]\nx = 1\n[b]\ny = 2\n";
    assert_eq!(
        toml(tree(flat).root_node(), flat.as_bytes()),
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
        toml(tree(nested).root_node(), nested.as_bytes()),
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
        toml(tree(distinct).root_node(), distinct.as_bytes()),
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
        toml(tree(source).root_node(), source.as_bytes()),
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
