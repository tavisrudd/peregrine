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

use crate::document::literals::{LiteralKind, LiteralSpan};
use crate::document::prepared_text::SourceFace;
use crate::document::{prepared_text::Projection, validate_appearance};
use crate::paths::display_home_path;
use pere_text::sanitize_label;
use serde::Serialize;
use serde::ser::SerializeMap as _;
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
    /// A table whose first column lists keys: written after
    /// [`crate::render::KEY_COLUMN_ATTRIBUTE`], so on narrow frames the
    /// keys yield their width to the text they describe.
    KeyTable(Vec<Vec<OrgText>>),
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
/// cannot carry (brackets, `::`, a relative or non-UTF-8 path) gives the plain
/// label instead.
pub(crate) fn file_link(path: &Path, spot: Option<FileSpot<'_>>, label: Option<&str>) -> OrgInline {
    let label = label.map_or_else(|| display_home_path(path), str::to_owned);
    let Some(target) = path
        .to_str()
        .filter(|name| path.is_absolute() && crate::file_link::filename_representable(name))
    else {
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
        OrgBlock::KeyTable(rows) => {
            writer.out.push_str(crate::render::KEY_COLUMN_ATTRIBUTE);
            writer.out.push('\n');
            write_table(writer, rows);
        }
        OrgBlock::Table(rows) => write_table(writer, rows),
    }
}

/// `rows` as an Org table; the first row is the header.
fn write_table(writer: &mut Writer, rows: &[Vec<OrgText>]) {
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

/// Lines shown as they are, in an example block, using Org comma quoting.
fn write_example(out: &mut String, lines: &[String]) {
    out.push_str("#+begin_example\n");
    for line in lines {
        out.push_str("  ");
        let line = sanitize_label(line);
        let indent = line.len() - line.trim_start().len();
        let (leading, rest) = line.split_at(indent);
        out.push_str(leading);
        let unquoted = rest.trim_start_matches(',');
        if unquoted.starts_with('*') || unquoted.starts_with("#+") {
            out.push(',');
        }
        out.push_str(rest);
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
mod tests;
