//! `*selections*`: the session's selections as a generated buffer, one row
//! per selection in selection order (kind, path relative to the session's
//! directory, `:line:column` for a position, and the context captured with
//! it). A row whose target changed on disk since it was selected shows `!`,
//! judged per file on the generating worker. The rows are made again only
//! when the collection's revision changes ([`Generator::version`]) or the
//! buffer is shown again; nothing here runs per frame.
//!
//! Each row is an action span ([`ActionId`] = its index) whose provider,
//! [`Rows`], keeps the targets the text was made from, so the mode's
//! commands act on the row point is on even while a newer text is being
//! made.

use super::{SelectionDetails, SelectionSnapshot};
use crate::document::actions::{ActionDocument, ActionId, ActionProvider, SourceAction};
use crate::document::prepared_text::{Projection, SourceFace};
use crate::mode::{Generator, SessionData, Special};
use crate::org_node::{OrgBlock, OrgText, StyledLine};
use crate::selection::{Candidate, CandidateId, Target};
use crate::worker::WorkerPermit;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The marker a row whose target changed on disk starts with.
pub(crate) const STALE: char = '!';

/// One selection as `*selections*` lists it.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub(crate) id: CandidateId,
    pub(crate) target: Target,
    /// The one-based line and column of a position, when it was captured.
    pub(crate) line_column: Option<(usize, usize)>,
    /// The target changed or went away since it was selected.
    pub(crate) stale: bool,
    /// The Org link to the target (`file:PATH`, with `::line:N` for a
    /// position), which the link preview shows for the row; `None` when
    /// the link syntax cannot carry the path.
    pub(crate) link: Option<String>,
}

/// The Org link target for `target` at `line`: the file or directory, or
/// the position's file at its line.
fn link(target: &Target, line: Option<usize>) -> Option<String> {
    let spot = line.map(crate::org_node::FileSpot::Line);
    match crate::org_node::file_link(target.path(), spot, None) {
        crate::org_node::OrgInline::Link { target, .. } => Some(target),
        crate::org_node::OrgInline::Text(_) => None,
    }
}

/// What a row's file is now, read once per file.
enum Now {
    Missing,
    File(crate::resource::FileStamp),
    Directory,
}

fn now(path: &Path) -> Now {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => Now::Directory,
        Ok(metadata) => Now::File(crate::resource::FileStamp::from_metadata(&metadata)),
        Err(_) => Now::Missing,
    }
}

/// Whether `target` no longer names what was selected: a position whose
/// file's stamp changed, a file or directory that is gone or changed kind.
fn stale(target: &Target, now: &Now) -> bool {
    match (target, now) {
        (Target::Location { hint, .. }, Now::File(stamp)) => *stamp != hint.stamp,
        (Target::File(_), Now::File(_)) | (Target::Directory(_), Now::Directory) => false,
        _ => true,
    }
}

/// `path` as a row shows it: relative to `root` when it is below it.
fn shown_path(path: &Path, root: Option<&Path>) -> String {
    match root.and_then(|root| path.strip_prefix(root).ok()) {
        Some(relative) if relative.as_os_str().is_empty() => ".".to_owned(),
        Some(relative) => pere_text::sanitize_label_owned(relative.display().to_string()),
        None => crate::paths::display_home_path(path),
    }
}

/// The row of `member` and its text with faces: `[!] kind path[:L:C]  context`.
fn row(
    member: &Candidate,
    details: &SelectionDetails,
    root: Option<&Path>,
    stale: bool,
    id: ActionId,
) -> (Row, StyledLine) {
    let captured = &details.captured;
    let mut text = String::with_capacity(64);
    let mut faces = Vec::with_capacity(3);
    text.push(if stale { STALE } else { ' ' });
    if stale {
        faces.push(face(0, 1, crate::faces::LOG_ERROR));
    }
    text.push(' ');
    let kind = match member.target {
        Target::File(_) => "file",
        Target::Directory(_) => "dir ",
        Target::Location { .. } => "pos ",
    };
    let start = text.len();
    text.push_str(kind);
    faces.push(face(start, text.len(), crate::faces::ORG_COMMENT));
    text.push(' ');
    let start = text.len();
    text.push_str(&shown_path(member.target.path(), root));
    if matches!(member.target, Target::Directory(_)) && !text.ends_with('/') {
        text.push('/');
    }
    faces.push(face(start, text.len(), crate::faces::LINK));
    let line_column = match &member.target {
        Target::Location { hint, .. } => {
            use std::fmt::Write as _;
            match captured.line_column {
                Some((line, column)) => {
                    let _ = write!(text, ":{line}:{column}");
                    if !captured.context.is_empty() {
                        text.push_str("  ");
                        text.push_str(&captured.context);
                    }
                }
                None => {
                    let _ = write!(text, " (byte {})", hint.byte);
                }
            }
            captured.line_column
        }
        Target::File(_) | Target::Directory(_) => None,
    };
    let end = text.len();
    let line = StyledLine {
        text,
        faces,
        actions: vec![SourceAction {
            start: 0,
            end,
            id,
            hover: false,
        }],
    };
    (
        Row {
            id: member.id.clone(),
            target: member.target.clone(),
            link: link(&member.target, line_column.map(|(line, _)| line)),
            line_column,
            stale,
        },
        line,
    )
}

fn face(start: usize, end: usize, face: crate::faces::FaceId) -> SourceFace {
    SourceFace {
        start,
        end,
        face,
        background: None,
    }
}

/// The rows of `snapshot` in selection order and their text, judging each
/// file on disk once.
pub(crate) fn rows(
    snapshot: &SelectionSnapshot,
    root: Option<&Path>,
    permit: &WorkerPermit,
) -> Result<(Vec<Row>, Vec<StyledLine>), String> {
    let mut files: HashMap<&Path, Now> = HashMap::new();
    let mut rows = Vec::with_capacity(snapshot.members.len());
    let mut lines = Vec::with_capacity(snapshot.members.len());
    for (index, (member, details)) in snapshot.members.iter().zip(&snapshot.details).enumerate() {
        permit.check()?;
        let path = member.target.path();
        let state = files.entry(path).or_insert_with(|| now(path));
        let id = ActionId(u32::try_from(index).map_err(|_| "Too many selections")?);
        let (row, line) = row(member, details, root, stale(&member.target, state), id);
        rows.push(row);
        lines.push(line);
    }
    Ok((rows, lines))
}

/// The targets one text of `*selections*` was made from, by action id.
pub(crate) struct Rows(Vec<Row>);

impl Rows {
    pub(crate) fn get(&self, id: ActionId) -> Option<&Row> {
        self.0.get(id.0 as usize)
    }
}

impl ActionProvider for Rows {
    fn link(&self, action: ActionId) -> Option<&str> {
        self.get(action)?.link.as_deref()
    }

    fn prepare(&self, _action: ActionId, _permit: &WorkerPermit) -> Result<ActionDocument, String> {
        Err("A selection has no inspection".to_owned())
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

/// The text of `*selections*` for `snapshot`.
pub(crate) fn document(
    snapshot: &SelectionSnapshot,
    root: Option<&Path>,
    permit: &WorkerPermit,
) -> Result<Projection<'static>, String> {
    if snapshot.members.is_empty() {
        return Ok(crate::org_node::write_blocks(
            &[OrgBlock::Paragraph(vec![OrgText::from(
                "No selections. S selects point in a file; TAB selects rows in the x d listing.",
            )])],
            128,
        ));
    }
    let (rows, lines) = rows(snapshot, root, permit)?;
    let mut projection =
        crate::org_node::write_blocks(&[OrgBlock::StyledLiteral(lines)], rows.len() * 80);
    projection.actions.provider = Some(Arc::new(Rows(rows)));
    Ok(projection)
}

/// The `*selections*` buffer's special capability: its text is generated
/// from the session's selections.
pub(crate) struct SelectionsBuffer;

/// The capability key the `*selections*` mode's commands ask for: a mode
/// that lists [`SelectionsBuffer`] shows the session's selections as rows.
impl pere_core::capability::Capability for SelectionsBuffer {
    type Value = Self;
}

impl Special for SelectionsBuffer {
    fn buffer_name(&self, _path: &Path) -> Option<String> {
        Some("*selections*".to_owned())
    }

    fn generator(&self) -> Option<&dyn Generator> {
        Some(self)
    }
}

impl Generator for SelectionsBuffer {
    /// The collection's revision, which changes with every selection,
    /// removal and listing refresh; one session per process view.
    fn version(&self, session: &SessionData) -> u64 {
        session
            .selections
            .map_or(0, |snapshot| snapshot.revision.wrapping_add(1))
    }

    fn snapshot(&self, session: &SessionData) -> crate::mode::GeneratedInput {
        let snapshot = session.selections.cloned();
        let root: Option<PathBuf> = session
            .navigation
            .map(|navigation| navigation.directory.clone());
        crate::mode::GeneratedInput::new(None, move |permit| {
            permit.check()?;
            match &snapshot {
                Some(snapshot) => document(snapshot, root.as_deref(), permit),
                None => document(&SelectionSnapshot::empty(), root.as_deref(), permit),
            }
        })
    }
}

impl SelectionSnapshot {
    /// No selections, for a session data without them.
    fn empty() -> Self {
        Self {
            session_id: 0,
            revision: 0,
            members: Vec::new(),
            details: Vec::new(),
            unresolved: Default::default(),
        }
    }
}

#[cfg(test)]
mod tests;
