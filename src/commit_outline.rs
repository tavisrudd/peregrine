//! The outline of a commit view: Summary, Stats and Files, with a file per
//! changed path and a hunk per file section. The commit mode answers the
//! [`Symbols`] question with this parser, so the tree view, `M-t` and the
//! header work on a commit as on source.
//!
//! The text is `git show --stat --patch`, either as git prints it or as
//! `delta` renders it with its escapes removed. Delta rows are told apart
//! from git's by the first diff line: git's start with `diff --`. One pass
//! over the lines, no regular expressions.
//!
//! ```text
//! Summary: subject           header, meta lines and message
//! Stats: 4 files changed...  the diffstat
//! Files
//!   src/main.rs              one per file, `old → new` for a rename
//!     1254: struct Cli {     one per hunk, as delta labels it
//! ```

use crate::mode::Symbols;
use crate::source_outline::Symbol;

/// The commit mode's symbol outline.
pub(crate) struct CommitOutline;

impl Symbols for CommitOutline {
    fn symbols(&self, source: &[u8]) -> Vec<Symbol> {
        outline(&String::from_utf8_lossy(source))
    }
}

fn outline(text: &str) -> Vec<Symbol> {
    let lines: Vec<&str> = text.lines().collect();
    let mut symbols = Vec::new();
    if lines.is_empty() {
        return symbols;
    }
    // Header: meta lines up to the first blank, then the message, whose
    // lines git indents by four spaces. A merge has a blank line before its
    // stat; the others have `---`.
    let mut after = 1;
    while after < lines.len() && !lines[after].is_empty() {
        after += 1;
    }
    let mut subject = "";
    while after < lines.len()
        && (lines[after].trim().is_empty() || lines[after].starts_with("    "))
    {
        if subject.is_empty() {
            subject = lines[after].trim();
        }
        after += 1;
    }
    let subject = if subject.is_empty() {
        lines[0].strip_prefix("commit ").unwrap_or(lines[0]).trim()
    } else {
        subject
    };
    symbols.push(symbol(1, 0, format!("Summary: {subject}"), "Summary", ""));
    if lines.get(after) == Some(&"---") {
        after += 1;
    }
    let stat_start = after;
    while after < lines.len() && is_stat_line(lines[after]) {
        after += 1;
    }
    if after > stat_start {
        let label = match lines[after - 1].trim() {
            total if total.contains(" changed") => format!("Stats: {total}"),
            _ => "Stats".to_owned(),
        };
        symbols.push(symbol(stat_start + 1, 0, label, "Stats", ""));
    }
    let first_diff = lines[after..]
        .iter()
        .position(|line| !line.trim().is_empty())
        .map(|offset| after + offset);
    let files = match first_diff {
        Some(at) if lines[at].starts_with("diff --") => plain_files(&lines, after),
        Some(_) => delta_files(&lines, after),
        None => Vec::new(),
    };
    if let Some(first) = files.first() {
        symbols.push(symbol(first.line, 0, "Files".to_owned(), "Files", ""));
        symbols.extend(files);
    }
    close_ranges(&mut symbols, lines.len());
    symbols
}

fn symbol(line: usize, depth: usize, label: String, name: &str, qualified: &str) -> Symbol {
    Symbol {
        line,
        end_line: line,
        depth,
        qualified: if qualified.is_empty() {
            label.clone()
        } else {
            qualified.to_owned()
        },
        label,
        name: name.to_owned(),
        ..Symbol::default()
    }
}

/// A diffstat row (`" path | 3 ++-"`) or its total (`" 2 files changed"`).
fn is_stat_line(line: &str) -> bool {
    line.starts_with(' ')
        && !line.starts_with("    ")
        && (line.contains(" | ") || line.contains(" changed"))
}

/// Each symbol ends before the next one of its depth or above, the last at
/// the end of the buffer, so ranges tile the text.
fn close_ranges(symbols: &mut [Symbol], total: usize) {
    let mut open: Vec<usize> = Vec::new();
    for index in 0..symbols.len() {
        let (line, depth) = (symbols[index].line, symbols[index].depth);
        while let Some(&top) = open.last() {
            if symbols[top].depth < depth {
                break;
            }
            symbols[top].end_line = line.saturating_sub(1).max(symbols[top].line);
            open.pop();
        }
        open.push(index);
    }
    for index in open {
        symbols[index].end_line = total.max(symbols[index].line);
    }
}

/// A file symbol; its `qualified` name, like every outline's, is the labels
/// of its ancestors and its own joined by ` / `, which the symbol picker
/// shows and searches.
fn file_symbol(line: usize, label: String, name: &str) -> Symbol {
    let qualified = format!("Files / {label}");
    symbol(line, 1, label, name, &qualified)
}

fn hunk_symbol(line: usize, file: &Symbol, start: &str, context: &str) -> Symbol {
    let label = if context.is_empty() {
        format!("{start}:")
    } else {
        format!("{start}: {context}")
    };
    let qualified = format!("{} / {label}", file.qualified);
    symbol(line, 2, label, start, &qualified)
}

/// Files and hunks of git's own patch text.
fn plain_files(lines: &[&str], from: usize) -> Vec<Symbol> {
    let mut files: Vec<Symbol> = Vec::new();
    let mut old_path = "";
    for (index, line) in lines.iter().enumerate().skip(from) {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let path = same_path(rest);
            files.push(file_symbol(index + 1, path.to_owned(), path));
        } else if let Some(rest) = line
            .strip_prefix("diff --cc ")
            .or_else(|| line.strip_prefix("diff --combined "))
        {
            files.push(file_symbol(index + 1, rest.to_owned(), rest));
        } else if let Some(from) = line
            .strip_prefix("rename from ")
            .or_else(|| line.strip_prefix("copy from "))
        {
            old_path = from;
        } else if let Some(to) = line
            .strip_prefix("rename to ")
            .or_else(|| line.strip_prefix("copy to "))
        {
            if let Some(file) = files.last_mut() {
                *file = file_symbol(file.line, format!("{old_path} → {to}"), to);
            }
        } else if line.starts_with("@@") {
            if let Some((start, context)) = parse_hunk_header(line) {
                if let Some(file) = files.iter().rev().find(|symbol| symbol.depth == 1) {
                    let hunk = hunk_symbol(index + 1, file, start, context);
                    files.push(hunk);
                }
            }
        }
    }
    files
}

/// The path of `a/P b/P`, which is what `diff --git` prints for a file that
/// is not renamed: the two halves are equal, so the length settles a path
/// that holds spaces. A rename's header falls back to its new side, and its
/// `rename to` line then replaces the label.
fn same_path(rest: &str) -> &str {
    if let Some(half) = rest.len().checked_sub(5).map(|length| length / 2) {
        if let (Some(old), Some(new)) = (rest.get(2..2 + half), rest.get(half + 5..)) {
            if rest.starts_with("a/") && rest[2 + half..].starts_with(" b/") && old == new {
                return old;
            }
        }
    }
    rest.rfind(" b/").map_or(rest, |at| &rest[at + 3..])
}

/// The new start line and context text of `@@ -a,b +c,d @@ context` (or a
/// combined diff's `@@@ -a,b -a,b +c,d @@@ context`).
fn parse_hunk_header(line: &str) -> Option<(&str, &str)> {
    let close = line.find(" @@")?;
    let start = line[..close].rsplit(' ').next()?.strip_prefix('+')?;
    let start = start.split(',').next()?;
    let context = line[close + 1..].trim_start_matches('@').trim();
    Some((start, context))
}

/// Files and hunks of delta's rendering: a file is a label row over a rule
/// of `─`, a hunk is a three row box holding `N: context`.
fn delta_files(lines: &[&str], from: usize) -> Vec<Symbol> {
    let mut files: Vec<Symbol> = Vec::new();
    let mut rule_width = 0;
    let mut file: Option<usize> = None;
    let mut index = from;
    while index < lines.len() {
        let line = lines[index];
        if let Some(width) = rule_width_of(line) {
            let labelled = index > from
                && !lines[index - 1].trim().is_empty()
                && index >= from + 2
                && lines[index - 2].trim().is_empty()
                && lines
                    .get(index + 1)
                    .is_none_or(|next| next.trim().is_empty());
            if labelled && (rule_width == 0 || rule_width == width) {
                rule_width = width;
                let (label, name) = delta_file_label(lines[index - 1]);
                file = Some(files.len());
                files.push(file_symbol(index, label, &name));
            }
        } else if let (true, Some(mid), Some(bottom), Some(at)) = (
            line.ends_with('┐') && line.chars().rev().skip(1).all(|ch| ch == '─'),
            lines.get(index + 1),
            lines.get(index + 2),
            file,
        ) {
            if bottom.ends_with('┘') && mid.ends_with('│') {
                if let Some((start, context)) = parse_box_row(mid) {
                    let hunk = hunk_symbol(index + 1, &files[at], start, context);
                    files.push(hunk);
                    index += 2;
                }
            }
        }
        index += 1;
    }
    files
}

/// The width of a row made only of `─`.
fn rule_width_of(line: &str) -> Option<usize> {
    let mut width = 0;
    for ch in line.chars() {
        if ch != '─' {
            return None;
        }
        width += 1;
    }
    (width > 0).then_some(width)
}

/// `1254: struct Cli { │` is the start `1254` and the context `struct Cli {`.
fn parse_box_row(row: &str) -> Option<(&str, &str)> {
    let (start, context) = row.split_once(':')?;
    if start.is_empty() || !start.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((start, context.trim_end_matches('│').trim()))
}

/// The label and path of delta's file row: `added: p`, `removed: p`,
/// `renamed: old ⟶   new`, `p (binary file)` or `p (mode +x)`.
fn delta_file_label(row: &str) -> (String, String) {
    let row = row.trim();
    for prefix in ["renamed: ", "copied: "] {
        if let Some(rest) = row.strip_prefix(prefix) {
            if let Some((old, new)) = rest.split_once('⟶') {
                let (old, new) = (old.trim(), new.trim());
                return (format!("{old} → {new}"), new.to_owned());
            }
        }
    }
    let row = ["added: ", "removed: "]
        .iter()
        .find_map(|prefix| row.strip_prefix(prefix))
        .unwrap_or(row);
    let row = match row.rfind(" (") {
        Some(at) if row.ends_with(" (binary file)") || row[at..].starts_with(" (mode") => {
            &row[..at]
        }
        _ => row,
    };
    (row.to_owned(), row.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::fixture;

    fn shape(text: &[u8]) -> Vec<(usize, usize, usize, String)> {
        CommitOutline
            .symbols(text)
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
    fn qualified_names_join_file_and_hunk() {
        let symbols = CommitOutline.symbols(fixture!("tests/fixtures/commit/real.plain.txt").1);
        assert_eq!(symbols[3].qualified, "Files / src/tui.rs");
        assert_eq!(symbols[4].qualified, "Files / src/tui.rs / 7309: fn historical_file_exists(path: &Path, revision: &str) -> bool {");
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
        let symbols = CommitOutline.symbols(fixture!("tests/fixtures/commit/rename.plain.txt").1);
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
        assert!(CommitOutline.symbols(b"").is_empty());
    }

    #[test]
    fn diff_looking_content_in_delta_rows_is_not_a_file_or_hunk() {
        let mut text =
            String::from_utf8_lossy(fixture!("tests/fixtures/commit/rename.delta.txt").1)
                .into_owned();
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
}
