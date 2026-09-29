//! A small Org tree for generated buffers, and its one serializer to Org
//! text. Data that a buffer shows (the `*log*` entries) converts to
//! [`OrgNode`]s; [`write_document`] turns the nodes into Org source for the
//! renderer, and escapes text in one place: control characters are
//! replaced, and a line that Org would read as structure (a heading, a
//! keyword, a drawer) moves into a literal block.

use crate::input_safety::sanitize_label;
use crate::paths::display_home_path;
use std::fmt::Write as _;
use std::path::Path;

/// One heading with its body and subheadings.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct OrgNode {
    /// A TODO-style keyword before the title, such as a log level. It must
    /// be declared on the document's `#+TODO:` line to style as one.
    pub(crate) keyword: Option<&'static str>,
    pub(crate) title: String,
    /// Property drawer entries, hidden unless drawers are shown.
    pub(crate) properties: Vec<(String, String)>,
    pub(crate) body: Vec<OrgBlock>,
    pub(crate) children: Vec<OrgNode>,
}

/// A block of a heading's body.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OrgBlock {
    /// Lines of text; a line Org would parse as structure is shown literally.
    Paragraph(Vec<String>),
    /// Lines shown exactly as they are.
    Example(Vec<String>),
    /// A plain list, one item per string.
    List(Vec<String>),
}

impl OrgNode {
    pub(crate) fn new(keyword: Option<&'static str>, title: impl Into<String>) -> Self {
        Self {
            keyword,
            title: title.into(),
            ..Self::default()
        }
    }
}

/// A place inside a linked file.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FileSpot<'a> {
    Id(&'a str),
}

/// An Org link to `path` (at `spot`), labelled with `label` or the
/// home-relative path, for text inside a node. Following it goes through
/// the viewer's normal link handling. A path or label that the link syntax
/// cannot carry (brackets, a relative or non-UTF-8 path) gives the plain
/// label instead.
pub(crate) fn file_link(path: &Path, spot: Option<FileSpot<'_>>, label: Option<&str>) -> String {
    let shown = label.map_or_else(
        || display_home_path(path),
        |label| sanitize_label(label).into_owned(),
    );
    let Some(target) = path.to_str().filter(|target| {
        path.is_absolute() && !target.contains(['[', ']']) && !target.chars().any(char::is_control)
    }) else {
        return shown;
    };
    if shown.contains(['[', ']']) {
        return shown;
    }
    let mut link = format!("[[file:{target}");
    if let Some(FileSpot::Id(id)) = spot {
        if !id.contains(['[', ']']) && !id.chars().any(char::is_control) {
            let _ = write!(link, "::id:{id}");
        }
    }
    let _ = write!(link, "][{shown}]]");
    link
}

/// The Org text for `nodes` as top-level headings after `header` (keyword
/// lines such as `#+TODO:`).
pub(crate) fn write_document(
    header: &str,
    nodes: impl IntoIterator<Item = OrgNode>,
    capacity: usize,
) -> String {
    let mut out = String::with_capacity(header.len() + capacity);
    out.push_str(header);
    for node in nodes {
        write_node(&mut out, &node, 1);
    }
    out
}

fn write_node(out: &mut String, node: &OrgNode, level: usize) {
    for _ in 0..level {
        out.push('*');
    }
    out.push(' ');
    if let Some(keyword) = node.keyword {
        out.push_str(keyword);
        out.push(' ');
    }
    // A title is one line; later lines of a multi-line title are dropped
    // here, so a caller that has them puts them in the body.
    let title = node.title.lines().next().unwrap_or("");
    out.push_str(&sanitize_label(title));
    out.push('\n');
    if !node.properties.is_empty() {
        out.push_str(":PROPERTIES:\n");
        for (key, value) in &node.properties {
            let key: String = key
                .chars()
                .map(|ch| {
                    if ch.is_whitespace() || ch == ':' {
                        '_'
                    } else {
                        ch
                    }
                })
                .collect();
            let _ = writeln!(out, ":{}: {}", sanitize_label(&key), one_line(value));
        }
        out.push_str(":END:\n");
    }
    for block in &node.body {
        write_block(out, block);
    }
    for child in &node.children {
        write_node(out, child, level + 1);
    }
}

fn write_block(out: &mut String, block: &OrgBlock) {
    match block {
        OrgBlock::Paragraph(lines) => {
            let mut literal = Vec::new();
            for line in lines {
                if structural(line) {
                    literal.push(line.clone());
                    continue;
                }
                if !literal.is_empty() {
                    write_example(out, &literal);
                    literal.clear();
                }
                out.push_str(&sanitize_label(line));
                out.push('\n');
            }
            if !literal.is_empty() {
                write_example(out, &literal);
            }
        }
        OrgBlock::Example(lines) => write_example(out, lines),
        OrgBlock::List(items) => {
            for item in items {
                out.push_str("- ");
                out.push_str(&one_line(item));
                out.push('\n');
            }
        }
    }
}

/// Lines shown as they are, in an example block. Every line is indented,
/// so none can end the block or start a heading.
fn write_example(out: &mut String, lines: &[String]) {
    out.push_str("#+begin_example\n");
    for line in lines {
        out.push_str("  ");
        out.push_str(&sanitize_label(line));
        out.push('\n');
    }
    out.push_str("#+end_example\n");
}

/// A line Org would read as a heading, keyword, block, drawer or table.
fn structural(line: &str) -> bool {
    let trimmed = line.trim_start();
    line.starts_with('*')
        || trimmed.starts_with("#+")
        || trimmed.starts_with(':')
        || trimmed.starts_with('|')
}

fn one_line(text: &str) -> String {
    sanitize_label(&text.replace(['\n', '\r'], " ")).into_owned()
}

#[cfg(test)]
mod tests {
    use super::{file_link, write_document, FileSpot, OrgBlock, OrgNode};
    use std::path::Path;

    #[test]
    fn file_links_carry_the_spot_and_fall_back_to_plain_labels() {
        let path = Path::new("/srv/a b.org");
        assert_eq!(
            file_link(path, None, None),
            "[[file:/srv/a b.org][/srv/a b.org]]"
        );
        assert_eq!(
            file_link(path, Some(FileSpot::Id("x-1")), Some("a")),
            "[[file:/srv/a b.org::id:x-1][a]]"
        );
        assert_eq!(
            file_link(Path::new("/srv/[x].org"), None, None),
            "/srv/[x].org"
        );
        assert_eq!(file_link(Path::new("rel.org"), None, None), "rel.org");
    }

    #[test]
    fn nodes_serialize_with_bodies_and_children_and_escape_structure() {
        let mut node = OrgNode::new(Some("WARN"), "Title\nsecond line dropped");
        node.properties
            .push(("a key".to_owned(), "v\nw".to_owned()));
        node.body.push(OrgBlock::Paragraph(vec![
            "plain".to_owned(),
            "* looks like a heading".to_owned(),
            "#+end_example".to_owned(),
            "after".to_owned(),
        ]));
        node.body.push(OrgBlock::List(vec![
            "one".to_owned(),
            "x\x1b[31m".to_owned(),
        ]));
        node.children.push(OrgNode::new(None, "child"));
        assert_eq!(
            write_document("#+TODO: WARN | DONE\n", [node], 0),
            "#+TODO: WARN | DONE\n\
             * WARN Title\n\
             :PROPERTIES:\n:a_key: v w\n:END:\n\
             plain\n\
             #+begin_example\n  * looks like a heading\n  #+end_example\n#+end_example\n\
             after\n\
             - one\n- x?[31m\n\
             ** child\n"
        );
    }
}
