//! A small Org tree for generated buffers, and its one serializer to Org
//! text. Data that a buffer shows (the `*log*` entries) converts to
//! [`OrgNode`]s; [`write_document`] turns the nodes into Org source for the
//! renderer, and escapes text in one place: control characters are
//! replaced, and a line that Org would read as structure (a heading, a
//! keyword, a drawer) moves into a literal block.
//!
//! A type that derives `serde::Serialize` gets a node without a hand-written
//! conversion through [`ToOrgNode`]'s default, [`OrgNode::from_serialize`]:
//! scalar fields become a `key: value` list, nested structs and sequences
//! child headings, and an enum variant the heading. A type overrides
//! `to_org_node` (or implements `From<&T> for OrgNode`) for a nicer shape.

use crate::input_safety::sanitize_label;
use crate::paths::display_home_path;
use serde::ser::SerializeMap as _;
use serde::Serialize;
use serde_json::Value;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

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
    /// A table; the first row is the header.
    Table(Vec<Vec<String>>),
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
    Line(usize),
    Id(&'a str),
}

/// An Org link to `path` (at `spot`), labelled with `label` or the
/// home-relative path, for text inside a node. Following it goes through
/// the viewer's normal link handling. A path or label that the link syntax
/// cannot carry (brackets, a relative or non-UTF-8 path) gives the plain
/// label instead.
pub(crate) fn file_link(path: &Path, spot: Option<FileSpot<'_>>, label: Option<&str>) -> String {
    let shown = strip_marks(&label.map_or_else(
        || display_home_path(path),
        |label| sanitize_label(label).into_owned(),
    ));
    let Some(target) = path.to_str().filter(|target| {
        path.is_absolute()
            && !target.contains(['[', ']', LINK_OPEN, LINK_CLOSE])
            && !target.chars().any(char::is_control)
    }) else {
        return shown;
    };
    if shown.contains(['[', ']']) {
        return shown;
    }
    let mut link = format!("{LINK_OPEN}file:{target}");
    match spot {
        Some(FileSpot::Line(line)) => {
            let _ = write!(link, "::line:{line}");
        }
        Some(FileSpot::Id(id)) => {
            if !id.contains(['[', ']']) && !id.chars().any(char::is_control) {
                let _ = write!(link, "::id:{id}");
            }
        }
        None => {}
    }
    let _ = write!(link, "][{shown}{LINK_CLOSE}");
    link
}

/// Private-use marks that [`file_link`] puts where a link's `[[` and `]]`
/// go. Every other `[[` in node text is free text, and [`org_text`] breaks
/// it so it shows literally; the marks become the link brackets there. Text
/// that comes from outside must not carry the marks (the message log
/// replaces them on entry).
pub(crate) const LINK_OPEN: char = '\u{E000}';
pub(crate) const LINK_CLOSE: char = '\u{E001}';

/// `text` with the link marks replaced, for text from outside.
pub(crate) fn strip_marks(text: &str) -> String {
    text.replace([LINK_OPEN, LINK_CLOSE], "?")
}

/// One line of node text as Org source: sanitized, with link syntax in free
/// text broken by a zero-width space (the renderer does not read `[\u{200B}[`
/// as a link and shows the two brackets), and the [`file_link`] marks turned
/// into real link brackets.
fn org_text(text: &str) -> String {
    let clean = sanitize_label(text);
    let mut out = String::with_capacity(clean.len());
    let mut rest: &str = &clean;
    while let Some(at) = rest.find("[[") {
        out.push_str(&rest[..at + 1]);
        out.push('\u{200B}');
        rest = &rest[at + 1..];
    }
    out.push_str(rest);
    out.replace(LINK_OPEN, "[[").replace(LINK_CLOSE, "]]")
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
    out.push_str(&org_text(title));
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
                out.push_str(&org_text(line));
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
                out.push_str(&org_text(&item.replace(['\n', '\r'], " ")));
                out.push('\n');
            }
        }
        OrgBlock::Table(rows) => {
            for (index, row) in rows.iter().enumerate() {
                out.push('|');
                for cell in row {
                    out.push(' ');
                    out.push_str(&org_text(&cell.replace(['\n', '\r'], " ")).replace('|', "¦"));
                    out.push_str(" |");
                }
                out.push('\n');
                if index == 0 && rows.len() > 1 {
                    out.push_str("|-\n");
                }
            }
        }
    }
}

/// A file (and line) in serialized data, which the serde fallback shows as
/// a file link. Serializes as a map with a marker key.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OrgPath {
    pub(crate) path: PathBuf,
    pub(crate) line: Option<usize>,
}

const PATH_MARKER: &str = "$org_path";
const LINE_MARKER: &str = "$org_line";

impl Serialize for OrgPath {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry(PATH_MARKER, &self.path)?;
        map.serialize_entry(LINE_MARKER, &self.line)?;
        map.end()
    }
}

/// Conversion to an [`OrgNode`], by default through the serde fallback.
pub(crate) trait ToOrgNode: Serialize {
    fn to_org_node(&self) -> OrgNode {
        OrgNode::from_serialize(self)
    }
}

impl OrgNode {
    /// The default node for any serializable value: see the module notes.
    pub(crate) fn from_serialize<T: Serialize + ?Sized>(value: &T) -> Self {
        match serde_json::to_value(value) {
            Ok(value) => node_from_value(String::new(), &value),
            Err(error) => Self::new(None, format!("(not shown: {error})")),
        }
    }
}

fn node_from_value(title: String, value: &Value) -> OrgNode {
    if let Some(text) = scalar_text(value) {
        let title = if title.is_empty() {
            text
        } else {
            format!("{title}: {text}")
        };
        return OrgNode::new(None, title);
    }
    let mut node = OrgNode::new(None, title);
    match value {
        Value::Object(map) => {
            // An enum variant with data: `{"Variant": {...}}`.
            let mut fields = map;
            if map.len() == 1 {
                let (variant, inner) = map.iter().next().unwrap();
                if let Value::Object(inner) = inner {
                    node.title = if node.title.is_empty() {
                        field_label(variant)
                    } else {
                        format!("{}: {}", node.title, field_label(variant))
                    };
                    fields = inner;
                }
            }
            let mut items = Vec::new();
            for (key, field) in fields {
                let label = field_label(key);
                if let Some(text) = scalar_text(field).or_else(|| scalar_list(field)) {
                    items.push(format!("{label}: {text}"));
                } else {
                    node.children.push(node_from_value(label, field));
                }
            }
            if !items.is_empty() {
                node.body.push(OrgBlock::List(items));
            }
        }
        Value::Array(values) => {
            for (index, item) in values.iter().enumerate() {
                node.children
                    .push(node_from_value(format!("{}", index + 1), item));
            }
        }
        _ => {}
    }
    node
}

/// A scalar shown inline: text, a number, a duration, a file link.
fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => Some("none".to_owned()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(value) => Some(value.to_string()),
        Value::String(value) => Some(value.clone()),
        Value::Object(map) => {
            if let Some(Value::String(path)) = map.get(PATH_MARKER) {
                let line = map
                    .get(LINE_MARKER)
                    .and_then(Value::as_u64)
                    .map(|line| FileSpot::Line(line as usize));
                return Some(file_link(Path::new(path), line, None));
            }
            // `Duration` serializes as seconds and nanoseconds.
            let secs = map.get("secs").and_then(Value::as_u64);
            let nanos = map.get("nanos").and_then(Value::as_u64);
            match (secs, nanos, map.len()) {
                (Some(secs), Some(nanos), 2) => Some(duration_label(Duration::new(
                    secs,
                    u32::try_from(nanos).unwrap_or(0),
                ))),
                _ => None,
            }
        }
        Value::Array(_) => None,
    }
}

/// A sequence of scalars shown on one line.
fn scalar_list(value: &Value) -> Option<String> {
    let Value::Array(values) = value else {
        return None;
    };
    values
        .iter()
        .map(scalar_text)
        .collect::<Option<Vec<_>>>()
        .map(|texts| texts.join(", "))
}

fn field_label(key: &str) -> String {
    key.replace('_', " ")
}

/// A duration in milliseconds with one decimal, the log's unit for frames.
pub(crate) fn duration_label(duration: Duration) -> String {
    format!("{:.1} ms", duration.as_secs_f64() * 1000.0)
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
    use super::{file_link, write_document, FileSpot, OrgBlock, OrgNode, OrgPath, ToOrgNode};
    use serde::Serialize;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    #[derive(Serialize)]
    struct Inner {
        rows: u32,
        took: Duration,
    }

    #[derive(Serialize)]
    enum Trigger {
        Key { code: String },
    }

    #[derive(Serialize)]
    struct Report {
        view_name: &'static str,
        file: OrgPath,
        tags: Vec<&'static str>,
        inner: Inner,
        trigger: Trigger,
        held: Option<String>,
    }

    impl ToOrgNode for Report {}

    struct Custom;

    impl Serialize for Custom {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.serialize_str("custom")
        }
    }

    impl ToOrgNode for Custom {
        fn to_org_node(&self) -> OrgNode {
            OrgNode::new(Some("INFO"), "hand-written")
        }
    }

    #[test]
    fn the_serde_fallback_lists_scalars_and_nests_structs_and_an_override_wins() {
        let report = Report {
            view_name: "contents",
            file: OrgPath {
                path: PathBuf::from("/srv/a.org"),
                line: Some(12),
            },
            tags: vec!["a", "b"],
            inner: Inner {
                rows: 3,
                took: Duration::from_micros(2500),
            },
            trigger: Trigger::Key {
                code: "C-n".to_owned(),
            },
            held: None,
        };
        let mut node = report.to_org_node();
        node.title = "Report".to_owned();
        assert_eq!(
            write_document("", [node], 0),
            "* Report\n\
             - view name: contents\n\
             - file: [[file:/srv/a.org::line:12][/srv/a.org]]\n\
             - tags: a, b\n\
             - held: none\n\
             ** inner\n- rows: 3\n- took: 2.5 ms\n\
             ** trigger: Key\n- code: C-n\n"
        );
        assert_eq!(Custom.to_org_node().title, "hand-written");
    }

    #[test]
    fn file_links_carry_the_spot_and_fall_back_to_plain_labels() {
        let link = |p: &Path, s, l| super::org_text(&file_link(p, s, l));
        let path = Path::new("/srv/a b.org");
        assert_eq!(
            link(path, None, None),
            "[[file:/srv/a b.org][/srv/a b.org]]"
        );
        assert_eq!(
            link(path, Some(FileSpot::Id("x-1")), Some("a")),
            "[[file:/srv/a b.org::id:x-1][a]]"
        );
        assert_eq!(link(Path::new("/srv/[x].org"), None, None), "/srv/[x].org");
        assert_eq!(link(Path::new("rel.org"), None, None), "rel.org");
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
        node.body.push(OrgBlock::Table(vec![
            vec!["phase".to_owned(), "ms".to_owned()],
            vec!["a|b".to_owned(), "1.0".to_owned()],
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
             | phase | ms |\n|-\n| a¦b | 1.0 |\n\
             ** child\n"
        );
    }

    #[test]
    fn free_text_shows_link_syntax_literally_and_typed_paths_stay_links() {
        let mut node = OrgNode::new(
            Some("INFO"),
            format!(
                "T not a link [[https://x][y]] {}",
                file_link(Path::new("/srv/a.org"), None, None)
            ),
        );
        node.body.push(OrgBlock::Paragraph(
            vec!["para [[https://x][y]]".to_owned()],
        ));
        node.body
            .push(OrgBlock::List(vec!["item [[#id]] and [[a][b]]".to_owned()]));
        node.body.push(OrgBlock::Table(vec![
            vec!["h".to_owned()],
            vec!["[[c][d]]".to_owned()],
        ]));
        let source = write_document("#+TODO: INFO | DONE\n", [node], 0);
        assert!(
            source.contains("[[file:/srv/a.org][/srv/a.org]]"),
            "{source}"
        );
        let view = crate::render::render_view(&source, 80, false, &HashSet::new(), false);
        let text = view.text;
        for shown in [
            "not a link [[https://x][y]] /srv/a.org",
            "para [[https://x][y]]",
            "item [[#id]] and [[a][b]]",
            "[[c][d]]",
        ] {
            assert!(
                text.replace('\u{200B}', "").contains(shown),
                "{shown}: {text}"
            );
        }
    }
}
