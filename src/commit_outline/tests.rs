use super::*;
use crate::test_fixtures::fixture;

fn shape(text: &[u8]) -> Vec<(usize, usize, usize, String)> {
    CommitOutline
        .symbols(text)
        .unwrap()
        .into_iter()
        .map(|symbol| (symbol.depth, symbol.line, symbol.end_line, symbol.label))
        .collect()
}

fn labels(text: &[u8]) -> Vec<String> {
    shape(text)
        .into_iter()
        .map(|(depth, _, _, label)| format!("{}{label}", "  ".repeat(depth)))
        .collect()
}

#[test]
fn a_real_commit_has_the_same_outline_in_plain_and_delta_text() {
    let want = [
        "Summary: C76: one directory link error for the follow and read paths",
        "Stats: 2 files changed, 14 insertions(+), 11 deletions(-)",
        "Files",
        "  src/tui.rs",
        "    7309: fn historical_file_exists(path: &Path, revision: &str) -> bool {",
        "    7334: fn file_link_bytes(link: &FileLink) -> io::Result<Vec<u8>> {",
        "  src/tui/navigation.rs",
        "    16:",
        "    1025: impl Navigation {",
        "    1623: mod tests {",
    ];
    for text in [
        fixture!("tests/fixtures/commit/real.plain.txt").1,
        fixture!("tests/fixtures/commit/real.delta.txt").1,
    ] {
        assert_eq!(labels(text), want);
    }
}

#[test]
fn lines_are_one_based_and_ranges_tile_the_buffer() {
    let plain = fixture!("tests/fixtures/commit/real.plain.txt").1;
    let symbols = shape(plain);
    let total = String::from_utf8_lossy(plain).lines().count();
    assert_eq!(symbols[0].1, 1);
    assert_eq!(symbols[1].1, symbols[0].2 + 1);
    assert_eq!(symbols[2].1, symbols[1].2 + 1);
    assert_eq!(symbols.last().unwrap().2, total);
    let plain_text = String::from_utf8_lossy(plain);
    let text: Vec<&str> = plain_text.lines().collect();
    assert!(text[symbols[2].1 - 1].starts_with("diff --git a/src/tui.rs"));
    assert!(text[symbols[4].1 - 1].starts_with("@@ -7309,6 +7309,15 @@"));
    let delta = shape(fixture!("tests/fixtures/commit/real.delta.txt").1);
    let text: Vec<String> =
        String::from_utf8_lossy(fixture!("tests/fixtures/commit/real.delta.txt").1)
            .lines()
            .map(str::to_owned)
            .collect();
    assert_eq!(text[delta[3].1 - 1], "src/tui.rs");
    assert!(text[delta[4].1].starts_with("7309: fn historical"));
}

#[test]
fn commit_outline_starts_point_at_their_lines() {
    let source = fixture!("tests/fixtures/commit/real.plain.txt").1;
    let symbols = CommitOutline.symbols(source).unwrap();
    let files = &symbols[2];
    let first_file = &symbols[3];
    assert_eq!(files.start_byte, first_file.start_byte);
    assert!(files.end_line > files.line && first_file.end_line > first_file.line);
    for symbol in symbols {
        let line_start = source
            .split_inclusive(|byte| *byte == b'\n')
            .take(symbol.line - 1)
            .map(<[u8]>::len)
            .sum::<usize>();
        assert_eq!(symbol.start_byte, line_start);
    }
}

#[test]
fn commit_outline_offsets_use_raw_patch_bytes() {
    let source = b"commit abc\n\n    subject\n\n---\n a | 2 +-\n 1 file changed\n\ndiff --git a/a b/a\n@@ -1 +1 @@\n-caf\xe9\n+new\n@@ -4 +4 @@\n-old\n+new\n";
    let symbols = CommitOutline.symbols(source).unwrap();
    let last = symbols.last().unwrap();
    assert_eq!(
        &source[last.start_byte..last.start_byte + 11],
        b"@@ -4 +4 @@"
    );
}

#[test]
fn qualified_names_join_file_and_hunk() {
    let symbols = CommitOutline
        .symbols(fixture!("tests/fixtures/commit/real.plain.txt").1)
        .unwrap();
    assert_eq!(symbols[3].qualified, "Files / src/tui.rs");
    assert_eq!(
        symbols[4].qualified,
        "Files / src/tui.rs / 7309: fn historical_file_exists(path: &Path, revision: &str) -> bool {"
    );
    assert_eq!(symbols[4].name, "7309");
}

#[test]
fn renames_binary_files_and_new_files_show_their_path() {
    let want = [
        "Stats: 4 files changed, 4 insertions(+), 2 deletions(-)",
        "Files",
        "  a.rs",
        "    1:",
        "    9: fn two() {",
        "  added.txt",
        "    1:",
        "  bin.dat",
        "  old.txt → new.txt",
        "    1:",
    ];
    for text in [
        fixture!("tests/fixtures/commit/rename.plain.txt").1,
        fixture!("tests/fixtures/commit/rename.delta.txt").1,
    ] {
        let got = labels(text);
        assert_eq!(got[0], "Summary: Second: rename, binary, edit");
        assert_eq!(got[1..], want);
    }
    let symbols = CommitOutline
        .symbols(fixture!("tests/fixtures/commit/rename.plain.txt").1)
        .unwrap();
    let renamed = symbols
        .iter()
        .find(|symbol| symbol.label.contains('→'))
        .unwrap();
    assert_eq!(renamed.name, "new.txt");
    assert_eq!(renamed.qualified, "Files / old.txt → new.txt");
}

#[test]
fn removed_files_mode_changes_and_spaced_paths() {
    let want = [
        "Stats: 3 files changed, 2 insertions(+), 1 deletion(-)",
        "Files",
        "  a.rs",
        "  added.txt",
        "    0:",
        "  sp ace.txt",
        "    1:",
    ];
    for text in [
        fixture!("tests/fixtures/commit/delete-mode.plain.txt").1,
        fixture!("tests/fixtures/commit/delete-mode.delta.txt").1,
    ] {
        assert_eq!(labels(text)[1..], want);
    }
}

#[test]
fn a_combined_diff_of_a_merge_has_a_file_and_hunk_per_conflict() {
    let want = [
        "Summary: Merge m3 with conflict",
        "Stats: 2 files changed, 2 insertions(+), 2 deletions(-)",
        "Files",
        "  a.rs",
        "    1:",
        "  conf.txt",
        "    1:",
    ];
    for text in [
        fixture!("tests/fixtures/commit/combined.plain.txt").1,
        fixture!("tests/fixtures/commit/combined.delta.txt").1,
    ] {
        assert_eq!(labels(text), want);
    }
}

#[test]
fn a_merge_with_only_a_stat_has_no_files() {
    for text in [
        fixture!("tests/fixtures/commit/merge-stat.plain.txt").1,
        fixture!("tests/fixtures/commit/merge-stat.delta.txt").1,
    ] {
        assert_eq!(
            labels(text),
            [
                "Summary: Merge branch 'side'",
                "Stats: 1 file changed, 1 insertion(+)"
            ]
        );
    }
}

#[test]
fn a_commit_without_a_diff_has_only_its_summary() {
    for text in [
        fixture!("tests/fixtures/commit/empty.plain.txt").1,
        fixture!("tests/fixtures/commit/empty.delta.txt").1,
    ] {
        assert_eq!(shape(text), [(0, 1, 7, "Summary: empty commit".to_owned())]);
    }
    assert!(CommitOutline.symbols(b"").unwrap().is_empty());
}

#[test]
fn diff_looking_content_in_delta_rows_is_not_a_file_or_hunk() {
    let mut text =
        String::from_utf8_lossy(fixture!("tests/fixtures/commit/rename.delta.txt").1).into_owned();
    text.push_str("diff --git a/x b/x\n@@ -1 +1 @@ fake\nrename to y\n");
    assert_eq!(
        labels(text.as_bytes()),
        labels(fixture!("tests/fixtures/commit/rename.delta.txt").1)
    );
}

#[test]
fn hunk_headers_read_the_new_start_and_context() {
    assert_eq!(parse_hunk_header("@@ -1,5 +1,5 @@"), Some(("1", "")));
    assert_eq!(
        parse_hunk_header("@@ -9,5 +12 @@ fn two() {"),
        Some(("12", "fn two() {"))
    );
    assert_eq!(
        parse_hunk_header("@@@ -1,1 -1,1 +3,1 @@@ ctx @@ x"),
        Some(("3", "ctx @@ x"))
    );
    assert_eq!(same_path("a/sp ace.txt b/sp ace.txt"), "sp ace.txt");
    assert_eq!(same_path("a/old b/new"), "new");
}
