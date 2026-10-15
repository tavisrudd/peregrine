//! A small Org tree for generated buffers, and its one serializer to Org
//! text. Data that a buffer shows (the `*log*` entries) converts to
//! [`OrgNode`]s; [`write_document`] turns the nodes into Org source for the
//! renderer, and escapes text in one place: control characters are
//! replaced, and a line that Org would read as structure (a heading, a
//! keyword, a drawer) moves into a literal block. Text is typed: an
//! [`OrgText`] holds free text, which is never read as Org syntax (link
//! brackets included), and [`OrgInline::Link`]s, the only source of links.
//!
//! A type that derives `serde::Serialize` gets a node without a hand-written
//! conversion through [`ToOrgNode`]'s default, [`OrgNode::from_serialize`]:
//! scalar fields become a `key: value` list, nested structs and sequences
//! child headings, and an enum variant the heading. A type overrides
//! `to_org_node` (or implements `From<&T> for OrgNode`) for a nicer shape.

use crate::document::{validate_appearance, LiteralKind, LiteralSpan, Projection};
use crate::mode::SourceFace;
use crate::paths::display_home_path;
use ov_text::sanitize_label;
use serde::ser::SerializeMap as _;
use serde::Serialize;
use serde_json::Value;
use std::borrow::Cow;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// One piece of a line of node text: free text or a link. Free text is
/// never read as Org syntax, whatever it holds; only a [`Link`](Self::Link)
/// becomes link syntax.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OrgInline {
    Text(String),
    /// An Org link to `target` (such as `file:/a.org::line:3`) shown as
    /// `label`. The serializer shows the label alone when the link syntax
    /// cannot carry either part.
    Link {
        target: String,
        label: String,
    },
}

/// A line of node text: free text and links.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct OrgText(Vec<OrgInline>);

impl OrgText {
    /// This text followed by `part` (text, a link or more of this type).
    pub(crate) fn with(mut self, part: impl Into<OrgText>) -> Self {
        self.0.extend(part.into().0);
        self
    }

    /// The text as shown: free text as it is, a link as its label.
    pub(crate) fn plain(&self) -> String {
        self.0
            .iter()
            .map(|part| match part {
                OrgInline::Text(text) => text.as_str(),
                OrgInline::Link { label, .. } => label.as_str(),
            })
            .collect()
    }
}

impl From<String> for OrgInline {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<&str> for OrgInline {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<OrgInline> for OrgText {
    fn from(part: OrgInline) -> Self {
        Self(vec![part])
    }
}

impl From<String> for OrgText {
    fn from(text: String) -> Self {
        OrgInline::Text(text).into()
    }
}

impl From<&str> for OrgText {
    fn from(text: &str) -> Self {
        OrgInline::from(text).into()
    }
}

/// One heading with its body and subheadings.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct OrgNode {
    /// A TODO-style keyword before the title, such as a log level. It must
    /// be declared on the document's `#+TODO:` line to style as one.
    pub(crate) keyword: Option<&'static str>,
    pub(crate) title: OrgText,
    /// Property drawer entries, hidden unless drawers are shown.
    pub(crate) properties: Vec<(String, String)>,
    pub(crate) body: Vec<OrgBlock>,
    pub(crate) children: Vec<OrgNode>,
}

/// Literal line text and byte-addressed appearance, prepared together.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StyledLine {
    pub text: String,
    pub faces: Vec<SourceFace>,
    pub actions: Vec<crate::document::actions::SourceAction>,
}

/// A block of a heading's body.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OrgBlock {
    /// Lines of text; a line Org would parse as structure is shown literally.
    Paragraph(Vec<OrgText>),
    /// Lines shown exactly as they are.
    Example(Vec<String>),
    /// Unframed, indented literal rows with producer-owned appearance.
    StyledLiteral(Vec<StyledLine>),
    /// A plain list, one item per string.
    List(Vec<OrgText>),
    /// A table; the first row is the header.
    Table(Vec<Vec<OrgText>>),
}

impl OrgNode {
    pub(crate) fn new(keyword: Option<&'static str>, title: impl Into<OrgText>) -> Self {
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
pub(crate) fn file_link(path: &Path, spot: Option<FileSpot<'_>>, label: Option<&str>) -> OrgInline {
    let label = label.map_or_else(|| display_home_path(path), str::to_owned);
    let Some(target) = path.to_str().filter(|_| path.is_absolute()) else {
        return OrgInline::Text(label);
    };
    let mut target = format!("file:{target}");
    match spot {
        Some(FileSpot::Line(line)) => {
            let _ = write!(target, "::line:{line}");
        }
        Some(FileSpot::Id(id)) if link_safe(id) => {
            let _ = write!(target, "::id:{id}");
        }
        Some(FileSpot::Id(_)) | None => {}
    }
    OrgInline::Link { target, label }
}

/// Whether the link syntax can carry `text`.
fn link_safe(text: &str) -> bool {
    !text.contains(['[', ']']) && !text.chars().any(char::is_control)
}

/// Where [`write_text`] writes: the Org source, and the literal spans of
/// the free text in it.
struct Writer {
    out: String,
    literals: Vec<LiteralSpan>,
    appearance: Vec<SourceFace>,
    actions: Vec<crate::document::actions::SourceAction>,
}

/// Writes `text` as Org source, sanitized. Free text is a literal span, so
/// the renderer reads no Org syntax in it (emphasis, entities, targets,
/// math) and shows it as typed; a bare URL in it is still a link. A `[`
/// that would pair with the one before it also gets a zero-width space
/// between them, so no `[[` in free text reads as a link. A link is written
/// as link syntax only when it can carry its parts. Text after its first
/// newline is dropped when `first_line` is set, and otherwise newlines
/// become spaces. In a table `cell`, a `|` shows as `¦`, so it cannot split
/// the cell.
fn write_text(writer: &mut Writer, text: &OrgText, first_line: bool, cell: bool) {
    let Writer { out, literals, .. } = writer;
    for part in &text.0 {
        let shown = match part {
            OrgInline::Link { target, label } if link_safe(target) && link_safe(label) => {
                if out.ends_with('[') {
                    out.push('\u{200B}');
                }
                let label = sanitize_label(label);
                let label = if cell {
                    Cow::Owned(label.replace('|', "¦"))
                } else {
                    label
                };
                let _ = write!(out, "[[{target}][{label}]]");
                continue;
            }
            OrgInline::Link { label: shown, .. } | OrgInline::Text(shown) => shown,
        };
        let (kept, cut) = if first_line {
            let kept = shown.lines().next().unwrap_or("");
            (Cow::Borrowed(kept), kept.len() != shown.len())
        } else {
            (Cow::Owned(shown.replace(['\n', '\r'], " ")), false)
        };
        let start = out.len();
        for ch in sanitize_label(&kept).chars() {
            if ch == '[' && out.ends_with('[') {
                out.push('\u{200B}');
            }
            out.push(if cell && ch == '|' { '¦' } else { ch });
        }
        if out.len() > start {
            literals.push(LiteralSpan {
                start,
                end: out.len(),
                kind: LiteralKind::Text,
            });
        }
        if cut {
            return;
        }
    }
}

/// How [`write_document`] separates headings and blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Spacing {
    /// Every line follows the last, for dense listings such as `*log*`.
    Compact,
    /// A blank line after each heading, between the blocks of a body and
    /// before each later heading, for text read as a document, such as
    /// `*help*`.
    Blank,
}

/// The Org text for `nodes` as top-level headings after `header` (keyword
/// lines such as `#+TODO:`), separated as `spacing` says.
pub(crate) fn write_document(
    header: &str,
    nodes: impl IntoIterator<Item = OrgNode>,
    capacity: usize,
    spacing: Spacing,
) -> Projection<'static> {
    let mut writer = Writer {
        out: String::with_capacity(header.len() + capacity),
        literals: Vec::new(),
        appearance: Vec::new(),
        actions: Default::default(),
    };
    writer.out.push_str(header);
    for node in nodes {
        write_node(&mut writer, &node, 1, spacing);
    }
    let mut projection = Projection::generated(writer.out, writer.literals);
    projection.appearance = writer.appearance;
    projection.actions.spans = writer.actions;
    projection
}

/// Serialize standalone typed blocks through the same writer as documents.
pub(crate) fn write_blocks(blocks: &[OrgBlock], capacity: usize) -> Projection<'static> {
    let mut writer = Writer {
        out: String::with_capacity(capacity),
        literals: Vec::new(),
        appearance: Vec::new(),
        actions: Default::default(),
    };
    for block in blocks {
        write_block(&mut writer, block);
    }
    let mut projection = Projection::generated(writer.out, writer.literals);
    projection.appearance = writer.appearance;
    projection.actions.spans = writer.actions;
    projection
}

/// Ends the text so far with a blank line, unless it is empty or already
/// ends with one.
fn blank_line(out: &mut String) {
    if !out.is_empty() && !out.ends_with("\n\n") {
        out.push('\n');
    }
}

fn write_node(writer: &mut Writer, node: &OrgNode, level: usize, spacing: Spacing) {
    let out = &mut writer.out;
    if spacing == Spacing::Blank {
        blank_line(out);
    }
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
    write_text(writer, &node.title, true, false);
    let out = &mut writer.out;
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
        if spacing == Spacing::Blank {
            blank_line(&mut writer.out);
        }
        write_block(writer, block);
    }
    for child in &node.children {
        write_node(writer, child, level + 1, spacing);
    }
}

fn write_block(writer: &mut Writer, block: &OrgBlock) {
    match block {
        OrgBlock::Paragraph(lines) => {
            let mut literal = Vec::new();
            for line in lines {
                let plain = line.plain();
                if structural(&plain) {
                    literal.push(plain);
                    continue;
                }
                if !literal.is_empty() {
                    write_example(&mut writer.out, &literal);
                    literal.clear();
                }
                write_text(writer, line, false, false);
                writer.out.push('\n');
            }
            if !literal.is_empty() {
                write_example(&mut writer.out, &literal);
            }
        }
        OrgBlock::Example(lines) => write_example(&mut writer.out, lines),
        OrgBlock::StyledLiteral(lines) => write_styled_literal(writer, lines),
        OrgBlock::List(items) => {
            for item in items {
                writer.out.push_str("- ");
                write_text(writer, item, false, false);
                writer.out.push('\n');
            }
        }
        OrgBlock::Table(rows) => {
            for (index, row) in rows.iter().enumerate() {
                writer.out.push('|');
                for cell in row {
                    writer.out.push(' ');
                    write_text(writer, cell, false, true);
                    writer.out.push_str(" |");
                }
                writer.out.push('\n');
                if index == 0 && rows.len() > 1 {
                    writer.out.push_str("|-\n");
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
            OrgText::from(format!("{title}: ")).with(text)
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
                    node.title = if node.title == OrgText::default() {
                        field_label(variant).into()
                    } else {
                        node.title.with(format!(": {}", field_label(variant)))
                    };
                    fields = inner;
                }
            }
            let mut items = Vec::new();
            for (key, field) in fields {
                let label = field_label(key);
                if let Some(text) = scalar_text(field).or_else(|| scalar_list(field)) {
                    items.push(OrgText::from(format!("{label}: ")).with(text));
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
fn scalar_text(value: &Value) -> Option<OrgText> {
    match value {
        Value::Null => Some("none".into()),
        Value::Bool(value) => Some(value.to_string().into()),
        Value::Number(value) => Some(value.to_string().into()),
        Value::String(value) => Some(value.clone().into()),
        Value::Object(map) => {
            if let Some(Value::String(path)) = map.get(PATH_MARKER) {
                let line = map
                    .get(LINE_MARKER)
                    .and_then(Value::as_u64)
                    .map(|line| FileSpot::Line(line as usize));
                return Some(file_link(Path::new(path), line, None).into());
            }
            // `Duration` serializes as seconds and nanoseconds.
            let secs = map.get("secs").and_then(Value::as_u64);
            let nanos = map.get("nanos").and_then(Value::as_u64);
            match (secs, nanos, map.len()) {
                (Some(secs), Some(nanos), 2) => Some(
                    duration_label(Duration::new(secs, u32::try_from(nanos).unwrap_or(0))).into(),
                ),
                _ => None,
            }
        }
        Value::Array(_) => None,
    }
}

/// A sequence of scalars shown on one line.
fn scalar_list(value: &Value) -> Option<OrgText> {
    let Value::Array(values) = value else {
        return None;
    };
    values
        .iter()
        .map(scalar_text)
        .collect::<Option<Vec<_>>>()
        .map(|texts| {
            let mut joined = OrgText::default();
            for (index, text) in texts.into_iter().enumerate() {
                if index > 0 {
                    joined = joined.with(", ");
                }
                joined = joined.with(text);
            }
            joined
        })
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

fn write_styled_literal(writer: &mut Writer, lines: &[StyledLine]) {
    for line in lines {
        // Indentation keeps rows separate in ordinary paragraph layout. The
        // standard prose escape prevents content from becoming Org structure.
        writer.out.push_str("  ");
        writer.out.push(crate::document::MARKDOWN_PROSE_ESCAPE);
        let base = writer.out.len();
        let safe = sanitize_label(&line.text.replace(['\n', '\r'], " ")).into_owned();
        writer.out.push_str(&safe);
        if writer.out.len() > base {
            writer.literals.push(LiteralSpan {
                start: base,
                end: writer.out.len(),
                kind: LiteralKind::Line,
            });
        }
        if safe == line.text && validate_appearance(&safe, &line.faces).is_ok() {
            writer
                .appearance
                .extend(line.faces.iter().map(|face| SourceFace {
                    start: base + face.start,
                    end: base + face.end,
                    face: face.face,
                    background: face.background,
                }));
        }
        if safe == line.text
            && crate::document::actions::validate_spans(&safe, &line.actions).is_ok()
        {
            writer.actions.extend(line.actions.iter().map(|action| {
                crate::document::actions::SourceAction {
                    hover: action.hover,
                    start: base + action.start,
                    end: base + action.end,
                    id: action.id,
                }
            }));
        }
        writer.out.push('\n');
    }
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
    use super::{
        file_link, write_document, FileSpot, OrgBlock, OrgInline, OrgNode, OrgPath, OrgText,
        Spacing, ToOrgNode,
    };
    use crate::folds::Folds;
    use serde::Serialize;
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
    fn generated_literal_rows_hide_only_the_writer_escape_with_producer_correspondence() {
        use super::{write_blocks, StyledLine};
        let projection = write_blocks(
            &[OrgBlock::StyledLiteral(vec![StyledLine {
                text: "E99 \u{200b} user".into(),
                faces: Vec::new(),
                actions: Vec::new(),
            }])],
            100,
        );
        let literal = projection.literals.clone();
        let rendered = crate::render::render_view_with_layout(
            &projection,
            100,
            false,
            &Folds::new(),
            false,
            crate::render::ParagraphLayout::for_mode(&crate::mode::ORG_MODE),
            literal.view(0..projection.len()),
        );
        let text = rendered.text;
        assert!(text.contains("E99 \u{200b} user"), "{text:?}");
        assert_eq!(
            text.chars().filter(|c| *c == '\u{200b}').count(),
            1,
            "writer escape leaked into terminal content"
        );
    }
    #[test]
    fn styled_action_bytes_follow_safe_literal_serialization_only() {
        use super::{write_blocks, StyledLine};
        use crate::document::actions::{ActionId, SourceAction};
        let projection = write_blocks(
            &[OrgBlock::StyledLiteral(vec![
                StyledLine {
                    text: "界⠿".into(),
                    faces: Vec::new(),
                    actions: vec![SourceAction {
                        hover: false,
                        start: 3,
                        end: 6,
                        id: ActionId(9),
                    }],
                },
                StyledLine {
                    text: "unsafe\u{1b}row".into(),
                    faces: Vec::new(),
                    actions: vec![SourceAction {
                        hover: false,
                        start: 0,
                        end: 6,
                        id: ActionId(2),
                    }],
                },
            ])],
            54,
        );
        assert_eq!(projection.actions.spans.len(), 1);
        let span = projection.actions.spans[0];
        assert_eq!(&projection.text[span.start..span.end], "⠿");
        assert_eq!(span.id, ActionId(9));
        crate::document::actions::validate_spans(&projection.text, &projection.actions.spans)
            .unwrap();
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
        node.title = "Report".into();
        assert_eq!(
            write_document("", [node], 0, Spacing::Compact).text,
            "* Report\n\
             - view name: contents\n\
             - file: [[file:/srv/a.org::line:12][/srv/a.org]]\n\
             - tags: a, b\n\
             - held: none\n\
             ** inner\n- rows: 3\n- took: 2.5 ms\n\
             ** trigger: Key\n- code: C-n\n"
        );
        assert_eq!(Custom.to_org_node().title.plain(), "hand-written");
    }

    #[test]
    fn file_links_carry_the_spot_and_fall_back_to_plain_labels() {
        let link = |p: &Path, s, l| {
            let mut writer = super::Writer {
                out: String::new(),
                literals: Vec::new(),
                appearance: Vec::new(),
                actions: Default::default(),
            };
            super::write_text(&mut writer, &file_link(p, s, l).into(), true, false);
            writer.out
        };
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
            "plain".into(),
            "* looks like a heading".into(),
            "#+end_example".into(),
            "after".into(),
        ]));
        node.body
            .push(OrgBlock::List(vec!["one".into(), "x\x1b[31m".into()]));
        node.body.push(OrgBlock::Table(vec![
            vec!["phase".into(), "ms".into()],
            vec!["a|b".into(), "1.0".into()],
        ]));
        node.children.push(OrgNode::new(None, "child"));
        assert_eq!(
            write_document("#+TODO: WARN | DONE\n", [node], 0, Spacing::Compact).text,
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
            OrgText::from("T not a link [[https://x][y]] ").with(file_link(
                Path::new("/srv/a.org"),
                None,
                None,
            )),
        );
        node.body
            .push(OrgBlock::Paragraph(vec!["para [[https://x][y]]".into()]));
        node.body
            .push(OrgBlock::List(vec!["item [[#id]] and [[a][b]]".into()]));
        node.body.push(OrgBlock::Table(vec![
            vec!["h".into()],
            vec!["[[c][d]]".into()],
        ]));
        let source = write_document("#+TODO: INFO | DONE\n", [node], 0, Spacing::Compact);
        assert!(
            source.contains("[[file:/srv/a.org][/srv/a.org]]"),
            "{}",
            &*source
        );
        let view = crate::render::render_view_with_literals(
            &source,
            80,
            false,
            &Folds::new(),
            false,
            source.literal_view(),
        );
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

    #[test]
    fn outside_text_can_never_become_a_link() {
        let hostile = "\u{E000}file:/etc/passwd][x\u{E001} [[file:/etc/passwd][y]] [[[a]]] [";
        let mut node = OrgNode::new(None, OrgText::from(hostile).with("[[b][c]]").with("[["));
        node.body.push(OrgBlock::Paragraph(vec![OrgText::from("[")
            .with("[")
            .with(hostile)]));
        // A link whose parts the syntax cannot carry shows its label only.
        node.body.push(OrgBlock::List(vec![OrgInline::Link {
            target: "file:/a]][b".to_owned(),
            label: "[[z]]".to_owned(),
        }
        .into()]));
        let source = write_document("", [node], 0, Spacing::Compact);
        // Every `[[` in the source is a link written by the serializer, and
        // there is none: each is split by a zero-width space.
        assert!(!source.contains("[["), "{:?}", &*source);
        let view = crate::render::render_view_with_literals(
            &source,
            100,
            false,
            &Folds::new(),
            false,
            source.literal_view(),
        );
        let text = view.text.replace('\u{200B}', "");
        assert!(text.contains("[[file:/etc/passwd][y]]"), "{text}");
        assert!(text.contains("[[b][c]][["), "{text}");
        assert!(text.contains("[[z]]"), "{text}");
    }

    #[test]
    fn blank_spacing_separates_headings_and_blocks() {
        let mut node = OrgNode::new(None, "Area");
        node.body.push(OrgBlock::Paragraph(vec!["Intro.".into()]));
        node.body
            .push(OrgBlock::Table(vec![vec!["Keys".into()], vec!["q".into()]]));
        node.children.push(OrgNode::new(None, "Detail"));
        let next = OrgNode::new(None, "Next");
        assert_eq!(
            write_document("#+title: T\n", [node, next], 0, Spacing::Blank).text,
            "#+title: T\n\n* Area\n\nIntro.\n\n| Keys |\n|-\n| q |\n\n** Detail\n\n* Next\n"
        );
    }

    #[test]
    fn styled_literal_rows_render_without_a_frame_or_block_background() {
        use super::{write_blocks, StyledLine};
        use crate::tui::faces;
        let lines = [
            "Count  min  p50",
            "100 │        ▂█ ⠿界",
            "    └─┼──┬─",
            "#+end_example",
            "* literal heading",
            "- literal list",
        ];
        let projection = write_blocks(
            &[OrgBlock::StyledLiteral(
                lines
                    .iter()
                    .map(|line| StyledLine {
                        actions: Vec::new(),
                        text: (*line).into(),
                        faces: vec![crate::mode::SourceFace {
                            start: 0,
                            end: line.len(),
                            face: faces::STATS_KEY,
                            background: None,
                        }],
                    })
                    .collect(),
            )],
            100,
        );
        assert!(!projection.contains("#+begin_example"));
        assert_eq!(projection.appearance.len(), lines.len());
        for width in [54, 100, 200] {
            let literals = projection.literals.clone();
            let rendered = crate::render::render_view_with_layout(
                &projection,
                width,
                true,
                &crate::folds::Folds::new(),
                false,
                crate::render::ParagraphLayout::for_mode(&crate::mode::ORG_MODE),
                literals.view(0..projection.len()),
            );
            let plain = ov_text::strip_ansi(&rendered.text);
            for line in lines {
                assert!(
                    plain.lines().any(|row| row.contains(line)),
                    "missing {line}: {plain}"
                );
            }
            assert!(
                !plain.contains('╭') && !plain.contains('╰'),
                "unexpected frame: {plain}"
            );
            assert!(rendered.code_blocks.is_empty());
            assert!(projection
                .appearance
                .iter()
                .all(|face| face.background.is_none()));
            assert!(plain
                .lines()
                .all(|row| unicode_width::UnicodeWidthStr::width(row) <= width));
        }
        crate::document::validate_appearance(&projection, &projection.appearance).unwrap();
    }

    #[test]
    fn styled_literal_preserves_canonical_unicode_and_structural_text() {
        use super::{write_blocks, StyledLine};
        use crate::mode::SourceFace;
        use crate::tui::faces;
        let lines = ["⠿界e\u{301}", "  ,* literal", "#+end_example"];
        let projection = write_blocks(
            &[OrgBlock::StyledLiteral(
                lines
                    .iter()
                    .map(|text| StyledLine {
                        actions: Vec::new(),
                        text: (*text).into(),
                        faces: vec![SourceFace {
                            background: Some(faces::ORG_BLOCK),
                            start: 0,
                            end: text.len(),
                            face: faces::LINK,
                        }],
                    })
                    .collect(),
            )],
            100,
        );
        assert_eq!(projection.appearance.len(), lines.len());
        assert!(projection
            .appearance
            .iter()
            .all(|span| span.background == Some(faces::ORG_BLOCK)));
        assert_eq!(
            &projection[projection.appearance[0].start..projection.appearance[0].end],
            lines[0]
        );
        assert_eq!(
            &projection[projection.appearance[1].start..projection.appearance[1].end],
            "  ,* literal"
        );
        assert_eq!(
            &projection[projection.appearance[2].start..projection.appearance[2].end],
            "#+end_example"
        );
        assert!(projection.contains("  \u{200b}#+end_example\n"));
        crate::document::validate_appearance(&projection, &projection.appearance).unwrap();
    }

    #[test]
    fn styled_literal_discards_faces_when_line_sanitation_or_validation_changes_them() {
        use super::{write_blocks, StyledLine};
        use crate::mode::SourceFace;
        use crate::tui::faces;
        let projection = write_blocks(
            &[OrgBlock::StyledLiteral(vec![
                StyledLine {
                    actions: Vec::new(),
                    text: "a\tb".into(),
                    faces: vec![SourceFace {
                        background: None,
                        start: 0,
                        end: 3,
                        face: faces::LINK,
                    }],
                },
                StyledLine {
                    actions: Vec::new(),
                    text: "é".into(),
                    faces: vec![SourceFace {
                        background: None,
                        start: 0,
                        end: 1,
                        face: faces::LINK,
                    }],
                },
                StyledLine {
                    actions: Vec::new(),
                    text: "ok".into(),
                    faces: vec![SourceFace {
                        background: None,
                        start: 0,
                        end: 2,
                        face: faces::LINK,
                    }],
                },
            ])],
            100,
        );
        assert!(projection.contains("a b"));
        assert_eq!(projection.appearance.len(), 1);
        let face = projection.appearance[0];
        assert_eq!(&projection[face.start..face.end], "ok");
    }
}
