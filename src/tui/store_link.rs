//! `core/store-link`: the Org link to point, made as Emacs's
//! `org-store-link` makes it, for the clipboard. The buffer on screen
//! answers where point is ([`buffer::StorePoint`]); its major mode answers
//! whether the text is Org, whose headings and IDs a link can name. The
//! link forms, best first:
//!
//! - an Org heading with an `ID`: `[[id:ID][Heading]]`;
//! - an Org heading without one: `[[file:PATH::*Heading][Heading]]`;
//! - anything else: `[[file:PATH::LINE TEXT]]`, point's line as a search;
//! - a file with no usable line: `[[file:PATH]]`.
//!
//! A revision-pinned buffer writes `file-rev:REV:PATH` for `file:PATH`. Such
//! a buffer exists only because the file was missing, and following the link
//! opens the current file again if it returns: the revision is a fallback.

use super::{
    buffer::{self, PointHeading, PointPlace},
    kill::{CopyContext, CopyKind},
    App,
};
use crate::mode::MajorMode;
use std::{path::Path, sync::Arc};

impl buffer::StorePoint for App {
    fn link_supported(&self) -> bool {
        self.source_origin(self.cursor).is_some_and(|origin| {
            source_supported(
                self.buffer.major_mode(),
                &origin.source.path,
                &origin.source.resource,
            )
            .is_ok()
        })
    }
    fn editor_supported(&self) -> bool {
        self.source_origin(self.cursor).is_some_and(|origin| {
            super::external::editor_source_supported(&origin.source.path, &origin.source.resource)
        })
    }
    /// Point's line in the file its text came from (an included file's
    /// for included text), and, in the buffer's own text, the outline
    /// heading containing point. Both are read at the cursor's row, the
    /// line the current-line highlight shows: with the tree focused, that
    /// is the selected heading the contents follow, while the window's
    /// exact point stays where the tree was summoned.
    fn point_place(&self) -> Option<PointPlace> {
        let origin = self.source_origin(self.cursor)?;
        let own = Arc::ptr_eq(
            &origin.source.resource,
            self.buffer.prepared_document().resource(),
        );
        let heading = own
            .then(|| self.mark_at(self.cursor, self.top))
            .flatten()
            .and_then(|mark| {
                let offset = mark.heading_offset?.checked_sub(self.source_byte_base)?;
                let index = self.outline.partition_point(|item| item.offset < offset);
                let item = self.outline[index..]
                    .iter()
                    .take_while(|item| item.offset == offset)
                    .find(|item| !item.preamble)?;
                Some(PointHeading {
                    title: item.segments.last()?.1.clone(),
                    id: item.id.clone(),
                })
            });
        Some(PointPlace {
            path: origin.source.path.clone(),
            line: origin.line_column().0,
            resource: origin.source.resource.clone(),
            heading,
        })
    }
}

/// Shared known source validation, without clipboard or filesystem effects.
pub(super) fn source_supported(
    mode: &'static MajorMode,
    path: &Path,
    resource: &crate::resource::ResourceData,
) -> Result<(), &'static str> {
    if mode.is_special() || crate::paths::is_stdin_buffer(path) || !resource.has_physical_origin() {
        return Err("This buffer has no file to link to");
    }
    if path.to_string_lossy().chars().any(char::is_control) {
        return Err("The file name has control characters: no link stored");
    }
    Ok(())
}

/// The link to `place` in a buffer of `mode`, with the context the copy
/// keeps, or why there is none.
pub(super) fn store_link(
    mode: &'static MajorMode,
    place: Option<PointPlace>,
) -> Result<(String, CopyContext), &'static str> {
    if mode.is_special() {
        return Err("This buffer has no file to link to");
    }
    let place = place.ok_or("Point has no file position yet")?;
    source_supported(mode, &place.path, &place.resource)?;
    let path = std::path::absolute(&place.path).unwrap_or_else(|_| place.path.clone());
    let path = super::normalize_path(&path);
    if path.to_string_lossy().chars().any(char::is_control) {
        return Err("The file name has control characters: no link stored");
    }
    let revision = place.resource.revision.clone();
    let heading = place.heading.filter(|_| mode.org_source());
    let context = place
        .resource
        .text()
        .ok()
        .and_then(|text| line_context(text, &place.resource.line_starts, place.line));
    let link = format_link(
        &file_target(&path, revision.as_deref()),
        heading.as_ref(),
        context.as_deref(),
    );
    Ok((
        link,
        CopyContext {
            kind: CopyKind::Link,
            path: Some(path),
            revision,
            buffer_name: None,
            mode,
            line: Some(place.line),
            heading,
        },
    ))
}

/// `file:PATH`, or `file-rev:REV:PATH` for a pinned revision, with the
/// path under the home directory written from `~/`, as Emacs abbreviates
/// a file name.
fn file_target(path: &Path, revision: Option<&str>) -> String {
    let path = crate::paths::home_relative_path(path);
    match revision {
        Some(revision) => format!("file-rev:{revision}:{path}"),
        None => format!("file:{path}"),
    }
}

/// The link from `file` (a [`file_target`]) to the heading at point when
/// there is one, else to point's line `context`.
fn format_link(file: &str, heading: Option<&PointHeading>, context: Option<&str>) -> String {
    if let Some(heading) = heading {
        let title = crate::org_scan::normalize_heading(&heading.title);
        if !title.is_empty() {
            let description = link_description(&title);
            if let Some(id) = heading.id.as_deref().filter(|id| link_safe(id)) {
                return format!("[[id:{id}][{description}]]");
            }
            if link_safe(&title) {
                return format!("[[{file}::*{title}][{description}]]");
            }
        }
    }
    match context {
        Some(context) => format!("[[{file}::{context}]]"),
        None => format!("[[{file}]]"),
    }
}

/// `text` as a link's description, as Emacs's `org-link-make-string`
/// writes one: a zero-width space after a `]` that a `]` follows or that
/// ends the text, so the description cannot close the link early.
fn link_description(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 3);
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        out.push(ch);
        if ch == ']' && chars.peek().is_none_or(|next| *next == ']') {
            out.push('\u{200B}');
        }
    }
    out
}

/// Whether `text` can stand in a link's target: Org's link syntax has no
/// escape that `ov` reads, so a bracket would end the target early.
fn link_safe(text: &str) -> bool {
    !text.contains(['[', ']'])
}

/// The search text for one-based line `line` of `text`: the line as a
/// link names it (see [`line_search`]), or, when that is empty, the
/// nearest line above that gives one.
fn line_context(text: &str, line_starts: &[usize], line: usize) -> Option<String> {
    (1..=line.min(line_starts.len())).rev().find_map(|line| {
        let start = line_starts[line - 1];
        let end = line_starts.get(line).copied().unwrap_or(text.len());
        line_search(text.get(start..end)?)
    })
}

/// A line of text as a link's search names it. Control characters become
/// spaces. Org link syntax has no escape that `ov` reads, so the search is
/// one run of the line between brackets, which `ov` and Emacs both still
/// find in the line: the longest run left once each is cut as Emacs cuts
/// context (surrounding whitespace, enclosing parentheses and a leading run
/// of `#` or `*`, which would make the search a code reference, custom ID or
/// heading) and passes [`plain_search`]. A line with no such run gives
/// `None`.
fn line_search(line: &str) -> Option<String> {
    let line: String = line
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    line.split(['[', ']'])
        .map(context_run)
        .filter(|run| plain_search(run))
        .fold(None, |best: Option<&str>, run| match best {
            Some(best) if best.len() >= run.len() => Some(best),
            _ => Some(run),
        })
        .map(str::to_owned)
}

/// `run` without what Emacs's context leaves out: surrounding whitespace,
/// enclosing parentheses and a leading run of `#` or `*`, repeatedly.
fn context_run(run: &str) -> &str {
    let mut text = run.trim();
    loop {
        if let Some(inner) = text
            .strip_prefix('(')
            .and_then(|text| text.strip_suffix(')'))
        {
            text = inner.trim();
        } else if text.starts_with(['#', '*']) {
            text = text.trim_start_matches(['#', '*']).trim_start();
        } else {
            return text;
        }
    }
}

/// Whether following `text` as a link's search looks for the text itself,
/// rather than reading it as a line number (`7`, `line: 7`), an Org ID, a
/// target (`<<name>>`) or a regular expression (`/.../`).
fn plain_search(text: &str) -> bool {
    !(text.is_empty()
        || text.bytes().all(|byte| byte.is_ascii_digit())
        || text.starts_with("line:")
        || text.starts_with("id:")
        || text.starts_with("<<")
        || text.len() > 1 && text.starts_with('/') && text.ends_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    fn heading(title: &str, id: Option<&str>) -> PointHeading {
        PointHeading {
            title: title.to_owned(),
            id: id.map(str::to_owned),
        }
    }

    fn context(text: &str, line: usize) -> Option<String> {
        let mut starts = vec![0];
        starts.extend(
            text.bytes()
                .enumerate()
                .filter(|(at, byte)| *byte == b'\n' && at + 1 < text.len())
                .map(|(at, _)| at + 1),
        );
        line_context(text, &starts, line)
    }

    #[test]
    fn a_heading_with_an_id_links_by_id() {
        assert_eq!(
            format_link(
                "file:~/n.org",
                Some(&heading("Plan the  work [1/3]", Some("org:abc"))),
                Some("ignored")
            ),
            "[[id:org:abc][Plan the work]]"
        );
    }

    #[test]
    fn a_description_never_closes_its_link_early() {
        assert_eq!(
            format_link("file:/a.org", Some(&heading("Arrays [i]", Some("x"))), None),
            "[[id:x][Arrays [i]\u{200B}]]"
        );
        assert_eq!(link_description("a]]b"), "a]\u{200B}]b");
        assert_eq!(link_description("a]b"), "a]b");
        let link = format_link("file:/a.org", Some(&heading("Arrays [i]", Some("x"))), None);
        let close = crate::render::org_link_close(&link[2..]).unwrap() + 2;
        assert_eq!(close + 2, link.len());
    }

    #[test]
    fn a_heading_without_an_id_links_by_its_text() {
        assert_eq!(
            format_link(
                "file:~/n.org",
                Some(&heading("Plan [50%] work", None)),
                Some("x")
            ),
            "[[file:~/n.org::*Plan work][Plan work]]"
        );
        assert_eq!(
            format_link(
                "file-rev:abc1234:~/n.org",
                Some(&heading("Plan", None)),
                None
            ),
            "[[file-rev:abc1234:~/n.org::*Plan][Plan]]"
        );
    }

    #[test]
    fn a_heading_whose_text_has_brackets_links_by_line() {
        assert_eq!(
            format_link(
                "file:/n.org",
                Some(&heading("Use a[0]", None)),
                Some("body text")
            ),
            "[[file:/n.org::body text]]"
        );
        assert_eq!(
            format_link("file:/n.org", Some(&heading("[2/2]", None)), Some("body")),
            "[[file:/n.org::body]]"
        );
    }

    #[test]
    fn text_links_name_the_line_or_only_the_file() {
        assert_eq!(
            format_link("file:~/src/a.rs", None, Some("fn main() {")),
            "[[file:~/src/a.rs::fn main() {]]"
        );
        assert_eq!(format_link("file:/a.rs", None, None), "[[file:/a.rs]]");
    }

    #[test]
    fn line_search_trims_like_emacs_context() {
        assert_eq!(
            line_search("    let x = 1;  \n").as_deref(),
            Some("let x = 1;")
        );
        assert_eq!(
            line_search("#+title: Notes").as_deref(),
            Some("+title: Notes")
        );
        assert_eq!(
            line_search("** not a heading").as_deref(),
            Some("not a heading")
        );
        assert_eq!(line_search("(ref)").as_deref(), Some("ref"));
        assert_eq!(
            line_search("#[derive(Debug)]").as_deref(),
            Some("derive(Debug)")
        );
        assert_eq!(
            line_search("let v = a[i] + longer_name;").as_deref(),
            Some("+ longer_name;")
        );
        assert_eq!(line_search("a\tb\u{1b}c").as_deref(), Some("a b c"));
        assert_eq!(line_search("   "), None);
        assert_eq!(line_search("42"), None);
        assert_eq!(line_search("line:7"), None);
        assert_eq!(line_search("//"), None);
        assert_eq!(line_search("// a comment").as_deref(), Some("// a comment"));
    }

    /// Lines whose bracket runs would read as another kind of search.
    const SPECIAL_LINES: &[(&str, Option<&str>)] = &[
        ("- [[id:org:abc][Short]]", Some("Short")),
        ("[1] * bullet-ish", Some("bullet-ish")),
        ("line: 7 items", None),
        ("    line: usize,", None),
        ("[x] (foo)", Some("foo")),
        ("[zq] 42", Some("zq")),
        ("[[*Hq]]", Some("Hq")),
        ("[[#cz]]", Some("cz")),
        ("<<target>> [nv]", Some("nv")),
    ];

    #[test]
    fn line_search_cuts_each_bracket_run_before_choosing_one() {
        for (line, search) in SPECIAL_LINES {
            assert_eq!(line_search(line).as_deref(), *search, "{line:?}");
        }
    }

    #[test]
    fn stored_line_links_land_on_their_line() {
        let mut text = String::from("* Top\nopening words\n");
        for (line, _) in SPECIAL_LINES {
            text.push_str(line);
            text.push('\n');
        }
        let mut starts = vec![0];
        starts.extend(
            text.bytes()
                .enumerate()
                .filter(|(at, byte)| *byte == b'\n' && at + 1 < text.len())
                .map(|(at, _)| at + 1),
        );
        let lines: Vec<&str> = text.lines().collect();
        for line in 2..=lines.len() {
            let search = line_context(&text, &starts, line).unwrap();
            // The line the search names: point's, or the nearest above
            // with a usable search.
            let named = (1..=line)
                .rev()
                .find(|at| line_search(lines[at - 1]).is_some())
                .unwrap();
            let landed = |target: io::Result<_>| match target {
                Ok(crate::navigation_target::InitialTarget::Jump(
                    crate::navigation_target::JumpTarget::Line(at),
                )) => at,
                _ => panic!("{search:?} did not land on a line"),
            };
            let org = super::super::org_file_search_target(
                &text,
                Path::new("/tmp/round-trip.org"),
                &search,
            );
            assert_eq!(landed(org), named, "Org search {search:?}");
            let plain = super::super::search_line_in_bytes(text.as_bytes(), &search).unwrap();
            assert_eq!(plain, named, "source search {search:?}");
        }
    }

    #[test]
    fn an_empty_line_names_the_nearest_line_above() {
        let text = "first\n\n  second\n\n   \n";
        assert_eq!(context(text, 1).as_deref(), Some("first"));
        assert_eq!(context(text, 2).as_deref(), Some("first"));
        assert_eq!(context(text, 5).as_deref(), Some("second"));
        assert_eq!(context("\n\nx", 2), None);
        assert_eq!(context("", 1), None);
    }

    #[test]
    fn file_targets_abbreviate_home_and_name_a_revision() {
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let path = Path::new(&home).join("src/a.rs");
        assert_eq!(file_target(&path, None), "file:~/src/a.rs");
        assert_eq!(
            file_target(&path, Some("abc1234")),
            "file-rev:abc1234:~/src/a.rs"
        );
        assert_eq!(
            file_target(Path::new("/etc/hosts"), None),
            "file:/etc/hosts"
        );
    }

    /// The link `c` stores with point on the first row showing `text`.
    fn link_at(app: &mut App, text: &str) -> String {
        let row = (0..app.view.row_count())
            .find(|row| app.view.plain_row(*row).contains(text))
            .unwrap_or_else(|| panic!("no row shows {text:?}"));
        app.set_point_row(row);
        store_link(
            app.buffer.major_mode(),
            buffer::StorePoint::point_place(app),
        )
        .unwrap()
        .0
    }

    #[test]
    fn org_point_names_its_heading_and_markdown_its_line() {
        let source = "#+title: T\nIntro line\n* TODO [#A] Own  [1/2] :tag:\n:PROPERTIES:\n:ID: org:own\n:END:\nOwn body\n\n* Plain *bold* [[https://x.org][site]]\nPlain body\n";
        let path = Path::new("/tmp/store-link-test.org");
        let mut app = App::new(source, path, 80, 24);
        assert_eq!(link_at(&mut app, "Own body"), "[[id:org:own][Own]]");
        assert_eq!(link_at(&mut app, "Own"), "[[id:org:own][Own]]");
        assert_eq!(
            link_at(&mut app, "Plain body"),
            "[[file:/tmp/store-link-test.org::*Plain bold site][Plain bold site]]"
        );
        assert_eq!(
            link_at(&mut app, "Intro line"),
            "[[file:/tmp/store-link-test.org::Intro line]]"
        );

        let markdown = "# Top\n\nSome *text* here\n";
        let mut app = App::new(markdown, Path::new("/tmp/store-link-test.md"), 80, 24);
        assert_eq!(
            link_at(&mut app, "Some"),
            "[[file:/tmp/store-link-test.md::Some *text* here]]"
        );
    }

    #[test]
    fn a_stored_heading_link_finds_its_heading() {
        let source = "* Intro\n* Plan  the work [1/3]\nbody\n";
        let path = Path::new("/tmp/store-link-follow.org");
        let mut app = App::new(source, path, 80, 24);
        let link = link_at(&mut app, "body");
        assert_eq!(
            link,
            "[[file:/tmp/store-link-follow.org::*Plan the work][Plan the work]]"
        );
        let search = link
            .trim_start_matches("[[file:/tmp/store-link-follow.org::")
            .split("][")
            .next()
            .unwrap();
        assert!(matches!(
            super::super::internal_link(source, path, search).unwrap(),
            Some(super::super::InternalLink::Here(
                crate::navigation_target::InitialTarget::Jump(
                    crate::navigation_target::JumpTarget::Line(2)
                )
            ))
        ));
    }

    #[test]
    fn heading_searches_with_and_without_a_star_ignore_cookies_and_spacing() {
        let source = "* Intro\n* Plan  the work [1/3]\nbody\n";
        let path = Path::new("/tmp/store-link-fuzzy.org");
        for search in ["*Plan the work", "Plan the work", "Plan   the  work"] {
            assert!(
                matches!(
                    super::super::internal_link(source, path, search).unwrap(),
                    Some(super::super::InternalLink::Here(
                        crate::navigation_target::InitialTarget::Jump(
                            crate::navigation_target::JumpTarget::Line(2)
                        )
                    ))
                ),
                "{search:?}"
            );
        }
        assert!(super::super::internal_link(source, path, "[1/3]")
            .unwrap()
            .is_none());
    }

    #[test]
    fn store_link_refuses_a_file_name_with_control_characters() {
        let place = |name: &str| {
            let path = std::path::PathBuf::from(name);
            PointPlace {
                resource: crate::resource::ResourceData::from_file(b"text\n".to_vec(), None, &path),
                path,
                line: 1,
                heading: None,
            }
        };
        assert_eq!(
            store_link(
                &crate::mode::TEXT_MODE,
                Some(place("/tmp/f\x1b[7mname.txt"))
            )
            .err(),
            Some("The file name has control characters: no link stored")
        );
        assert_eq!(
            store_link(&crate::mode::TEXT_MODE, Some(place("/tmp/plain.txt")))
                .unwrap()
                .0,
            "[[file:/tmp/plain.txt::text]]"
        );
    }

    #[test]
    fn store_link_refuses_buffers_without_a_file() {
        assert_eq!(
            store_link(&crate::mode::LOG_MODE, None).err(),
            Some("This buffer has no file to link to")
        );
        assert_eq!(
            store_link(&crate::mode::ORG_MODE, None).err(),
            Some("Point has no file position yet")
        );
    }
}
