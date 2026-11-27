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
    App,
    buffer::{self, PointHeading, PointPlace},
    kill::{CopyContext, CopyKind},
};
use crate::document::OrgCapabilities as _;
use crate::mode::ModeCapabilities as _;
use pere_core::mode::MajorMode;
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
    /// Asks of the origin `editor_location` opens, so `M-x` lists
    /// `open-in-editor` exactly where `M-RET` would start the editor.
    fn editor_supported(&self) -> bool {
        self.editor_origin().is_some_and(|origin| {
            super::external::editor_source_supported(&origin.source.path, &origin.source.resource)
        })
    }
    /// The physical origin of point, through member and copied text; text
    /// from a resource with no physical file has no location.
    fn editor_location(&self) -> Option<super::external::editor::Request> {
        let origin = self
            .editor_origin()
            .filter(|origin| origin.source.resource.has_physical_origin())?;
        let (line, column) = origin.line_column();
        Some(super::external::editor::Request {
            path: origin.source.path.clone(),
            line,
            column,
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
                let offset = mark.heading_offset?.checked_sub(self.source_byte_base())?;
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
    let path = crate::paths::absolute_from_working_directory(&place.path);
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
/// escape that `pere` reads, so a bracket would end the target early.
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
/// spaces. Org link syntax has no escape that `pere` reads, so the search is
/// one run of the line between brackets, which `pere` and Emacs both still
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
mod tests;
