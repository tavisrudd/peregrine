use super::*;
use crate::file_link::org_link_close;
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
    let close = org_link_close(&link[2..]).unwrap() + 2;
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
        let org =
            super::super::org_file_search_target(&text, Path::new("/tmp/round-trip.org"), &search);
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
    assert!(
        super::super::internal_link(source, path, "[1/3]")
            .unwrap()
            .is_none()
    );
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
            &pere_syntax::prog::TEXT_MODE,
            Some(place("/tmp/f\x1b[7mname.txt"))
        )
        .err(),
        Some("The file name has control characters: no link stored")
    );
    assert_eq!(
        store_link(&pere_syntax::prog::TEXT_MODE, Some(place("/tmp/plain.txt")))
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
        store_link(&crate::document::mode::ORG_MODE, None).err(),
        Some("Point has no file position yet")
    );
}
