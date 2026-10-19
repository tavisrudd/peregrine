use super::{Children, ContentScope, Facts, QueryFacts};
use crate::{search_pattern::syntax::DirectoryQuery, worker::WorkerPermit};
use std::{collections::VecDeque, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowKind {
    Match,
    Context,
    Root,
    Unlisted(usize),
    Unexplored,
}

#[derive(Debug)]
pub(crate) struct Row {
    /// Real rows identify an immutable facts entry; omission rows never do.
    pub(crate) entry: Option<usize>,
    pub(crate) depth: usize,
    pub(crate) kind: RowKind,
    pub(crate) text: String,
    /// Character offsets in the complete displayed row, as Orderless uses.
    pub(crate) highlights: Vec<(usize, usize)>,
}

#[derive(Debug)]
pub(crate) struct Summary {
    pub(crate) rows: Vec<Row>,
    pub(crate) matched: usize,
    pub(crate) selected: Option<usize>,
    /// Root entries and a protected selected path may require scrolling.
    pub(crate) overflow: bool,
    pub(crate) partial: bool,
}

pub(super) fn prepare(
    facts: &Facts,
    query: &str,
    budget: usize,
    selected: Option<&Path>,
    permit: &WorkerPermit,
) -> Result<Summary, String> {
    let query = facts.prepare_query(
        &DirectoryQuery::parse(query),
        ContentScope::default(),
        permit,
    )?;
    project(facts, &query, budget, usize::MAX, selected, permit)
}

pub(super) fn project(
    facts: &Facts,
    query: &QueryFacts,
    budget: usize,
    columns: usize,
    selected: Option<&Path>,
    permit: &WorkerPermit,
) -> Result<Summary, String> {
    permit.check()?;
    // Choosing visible rows and writing their text are the projection's two
    // costs; each stage covers one whole pass, never one row.
    let layout_stage = crate::event_trace::stage("directory summary layout");
    let count = facts.len();
    if query.matches.len() != count {
        return Err("Directory query belongs to another discovery snapshot".to_owned());
    }
    let matches = &query.matches;
    let mut retained = vec![false; count];
    retained[0] = true;
    let mut matched = 0;
    for (entry, matching) in matches.iter().enumerate().skip(1) {
        permit.check()?;
        if !matching {
            continue;
        }
        matched += 1;
        let mut node = entry;
        while let Some(parent) = facts.nodes[node].parent {
            retained[node] = true;
            node = parent;
        }
    }
    let mut selection_eligible = matches.to_vec();
    selection_eligible[0] = query.root_selectable;
    let selected = selected
        .map(|path| selected_entry(facts, path, &selection_eligible, permit))
        .transpose()?
        .flatten()
        .or_else(|| (1..count).find(|entry| matches[*entry]));
    let Layout {
        visible,
        omitted,
        shown,
        used,
    } = layout(facts, &retained, selected, budget, permit)?;
    let mut sibling_after = vec![false; count];
    for (parent, node) in facts.nodes.iter().enumerate() {
        permit.check()?;
        let mut last = None;
        for child in node.children.clone().filter(|child| visible[*child]) {
            if let Some(previous) = last.replace(child) {
                sibling_after[previous] = true;
            }
        }
        if let Some(last) = last {
            sibling_after[last] = omission_rows(facts, parent, shown[parent], omitted[parent]) != 0;
        }
    }
    drop(layout_stage);
    let _rows_stage = crate::event_trace::stage("directory summary rows");
    let mut rows = Vec::with_capacity(used);
    let mut stack = vec![(0, false)];
    let mut prefix_chain = Vec::with_capacity(128);
    let mut prefix_text = String::with_capacity(128 * 5 + 4);
    while let Some((entry, after_children)) = stack.pop() {
        permit.check()?;
        let node = &facts.nodes[entry];
        if after_children {
            // A directory with no shown children carries its omission inline.
            if shown[entry] == 0 {
                continue;
            }
            let unexplored = facts.is_dir(entry) && node.state != Children::Complete;
            if omitted[entry] != 0 {
                let prefix = tree_prefix(
                    facts,
                    entry,
                    &sibling_after,
                    Some(unexplored),
                    &mut prefix_chain,
                    &mut prefix_text,
                );
                rows.push(Row {
                    entry: None,
                    depth: node.depth + 1,
                    kind: RowKind::Unlisted(omitted[entry]),
                    text: format!(
                        "{}{prefix}{}{} unlisted\x1b[0m",
                        crate::tui::faces::OUTLINE_PATH,
                        crate::tui::faces::OUTLINE_FRONT_MATTER,
                        omitted[entry]
                    ),
                    highlights: Vec::new(),
                });
            }
            if unexplored {
                let prefix = tree_prefix(
                    facts,
                    entry,
                    &sibling_after,
                    Some(false),
                    &mut prefix_chain,
                    &mut prefix_text,
                );
                // Shown children with incomplete contents: a limit or a read
                // error stopped the directory, never the depth limit.
                rows.push(Row {
                    entry: None,
                    depth: node.depth + 1,
                    kind: RowKind::Unexplored,
                    text: format!(
                        "{}{prefix}{}? unlisted\x1b[0m",
                        crate::tui::faces::OUTLINE_PATH,
                        crate::tui::faces::OUTLINE_FRONT_MATTER
                    ),
                    highlights: Vec::new(),
                });
            }
            continue;
        }
        let prefix = tree_prefix(
            facts,
            entry,
            &sibling_after,
            None,
            &mut prefix_chain,
            &mut prefix_text,
        );
        use std::os::unix::ffi::OsStrExt;
        let basename = std::ffi::OsStr::from_bytes(&facts.names[node.name.clone()]);
        let icon = crate::mode::listing_icon(Path::new(basename), facts.is_dir(entry));
        let indent = prefix.chars().count() + icon.glyph.chars().count() + 1;
        let mut spans = query.highlights[entry].clone();
        spans.sort_unstable();
        spans.dedup();
        for span in &mut spans {
            span.0 += indent;
            span.1 += indent;
        }
        let mut text = format!(
            "{}{prefix}{}{} {}{}\x1b[0m",
            crate::tui::faces::OUTLINE_PATH,
            icon.face,
            icon.glyph,
            facts.label(entry),
            if facts.is_dir(entry) { "/" } else { "" }
        );
        if is_folded(facts, entry, shown[entry], omitted[entry]) {
            // After the name, so match highlights keep their offsets.
            use std::fmt::Write;
            let _ = write!(
                text,
                "{}{FOLDED_MARKER}\x1b[0m",
                crate::tui::faces::OUTLINE_FRONT_MATTER
            );
        }
        rows.push(Row {
            entry: Some(entry),
            depth: node.depth,
            kind: if entry == 0 {
                RowKind::Root
            } else if matches[entry] {
                RowKind::Match
            } else {
                RowKind::Context
            },
            text,
            highlights: spans,
        });
        stack.push((entry, true));
        for child in node.children.clone().rev() {
            if visible[child] {
                stack.push((child, false));
            }
        }
    }
    if query.content_scope().is_some() {
        // Read actual prepared row widths rather than estimating tree connectors,
        // icon width or sanitized labels. Long names retain a minimum gap.
        let widest = rows
            .iter()
            .filter(|row| row.entry.and_then(|entry| query.content(entry)).is_some())
            .map(|row| crate::render::visible_width(&row.text))
            .max()
            .unwrap_or(0);
        let excerpt_column = widest.saturating_add(4).min(columns / 2);
        let mut syntax_bytes = 0usize;
        let syntax = crate::tui::faces::settings().syntax_theme;
        for row in &mut rows {
            permit.check()?;
            let Some(hit) = row.entry.and_then(|entry| query.content(entry)) else {
                continue;
            };
            let gap = excerpt_column
                .saturating_sub(crate::render::visible_width(&row.text))
                .max(4);
            append_content_excerpt(
                &mut row.text,
                &mut row.highlights,
                hit,
                gap,
                &mut syntax_bytes,
                syntax,
                permit,
            );
        }
    }
    Ok(Summary {
        overflow: rows.len() > budget,
        rows,
        matched,
        selected,
        partial: query.partial,
    })
}

/// Which entries a summary shows and the rows they cost, before any text.
pub(super) struct Layout {
    pub(super) visible: Vec<bool>,
    omitted: Vec<usize>,
    shown: Vec<usize>,
    pub(super) used: usize,
}

/// Show the root's retained entries and the selected path, then give each
/// level's shown directories one more retained child in turn while the rows
/// fit `budget`.
pub(super) fn layout(
    facts: &Facts,
    retained: &[bool],
    selected: Option<usize>,
    budget: usize,
    permit: &WorkerPermit,
) -> Result<Layout, String> {
    let count = facts.len();
    let mut eligible_children = vec![0; count];
    for entry in 1..count {
        if retained[entry] {
            eligible_children[facts.nodes[entry].parent.unwrap()] += 1;
        }
    }
    let mut visible = vec![false; count];
    visible[0] = true;
    // Preserve root-level context and entries, matching broot's default
    // overflow policy. This is separate from descendant summarization.
    for child in facts.nodes[0].children.clone() {
        visible[child] = retained[child];
    }
    if let Some(mut entry) = selected {
        loop {
            visible[entry] = true;
            let Some(parent) = facts.nodes[entry].parent else {
                break;
            };
            entry = parent;
        }
    }
    let mut omitted = eligible_children;
    let mut shown = vec![0; count];
    for (node, _) in facts
        .nodes
        .iter()
        .zip(&visible)
        .skip(1)
        .filter(|(_, v)| **v)
    {
        let parent = node.parent.unwrap();
        omitted[parent] -= 1;
        shown[parent] += 1;
    }
    let mut used = (0..count)
        .filter(|entry| visible[*entry])
        .map(|entry| 1 + omission_rows(facts, entry, shown[entry], omitted[entry]))
        .sum::<usize>();
    // Each level gives the shown directories of the level above one child
    // in turn, in tree order: the order breadth-first discovery visits them.
    let mut parents = vec![0];
    while !parents.is_empty() {
        let mut level: VecDeque<_> = parents
            .iter()
            .map(|&parent| (parent, facts.nodes[parent].children.start))
            .collect();
        while let Some((parent, mut cursor)) = level.pop_front() {
            permit.check()?;
            let end = facts.nodes[parent].children.end;
            while cursor < end && !retained[cursor] {
                cursor += 1;
            }
            if cursor == end {
                continue;
            }
            let entry = cursor;
            level.push_back((parent, cursor + 1));
            if !visible[entry] {
                // A newly shown entry has no shown children, so its own
                // omission is the inline marker and costs no row; its parent
                // may gain or lose an omission row.
                let before = omission_rows(facts, parent, shown[parent], omitted[parent]);
                let after = omission_rows(facts, parent, shown[parent] + 1, omitted[parent] - 1);
                let additional = 1 + after - before;
                if used.saturating_add(additional) > budget {
                    continue;
                }
                visible[entry] = true;
                omitted[parent] -= 1;
                shown[parent] += 1;
                used += additional;
            }
        }
        parents = parents
            .iter()
            .flat_map(|&parent| facts.nodes[parent].children.clone())
            .filter(|&child| visible[child] && facts.is_dir(child))
            .collect();
    }
    Ok(Layout {
        visible,
        omitted,
        shown,
        used,
    })
}

/// Which directories the first frame's empty-query summary lists children
/// of, decided while discovery reads them, so the partial scan reads only
/// those. Discovery visits directories breadth first in tree order, the
/// order in which [`layout`] gives each level's directories their first
/// child, so the plan stops at the first directory the layout would fold.
pub(super) struct FirstFramePlan {
    budget: usize,
    /// The depth whose directories are being read, with the layout of
    /// everything above it.
    depth: Option<usize>,
    visible: Vec<bool>,
    used: usize,
}

impl FirstFramePlan {
    pub(super) fn new(budget: usize) -> Self {
        Self {
            budget,
            depth: None,
            visible: Vec::new(),
            used: 0,
        }
    }

    /// Whether `directory`, the next one discovery would read, can have a
    /// child shown. The first directory of each depth lays out the facts
    /// read so far, which places every level above it exactly.
    pub(super) fn admits(
        &mut self,
        facts: &Facts,
        directory: usize,
        permit: &WorkerPermit,
    ) -> Result<bool, String> {
        let depth = facts.nodes[directory].depth;
        if self.depth != Some(depth) {
            let retained = vec![true; facts.len()];
            let layout = layout(facts, &retained, None, self.budget, permit)?;
            self.depth = Some(depth);
            self.visible = layout.visible;
            self.used = layout.used;
        }
        Ok(self.visible.get(directory).copied().unwrap_or(false)
            && self.used.saturating_add(1) <= self.budget)
    }

    /// Account for a directory just read: its first child's rows if they
    /// fit, as the layout's first round at this depth spends them. False
    /// when they do not: at most one row is left, which only a later
    /// directory with a single child could use, so discovery stops here.
    pub(super) fn read(&mut self, facts: &Facts, directory: usize) -> bool {
        let children = facts.nodes[directory].children.len();
        if children == 0 {
            return true;
        }
        let cost = 1 + omission_rows(facts, directory, 1, children - 1);
        if self.used.saturating_add(cost) > self.budget {
            return false;
        }
        self.used += cost;
        true
    }
}

/// Written after a directory's name when none of its children are shown,
/// whether they are known, beyond the depth limit or not yet scanned.
pub(crate) const FOLDED_MARKER: &str = " …";

/// Whether a directory's children are omitted with none shown, so its row
/// carries [`FOLDED_MARKER`] instead of omission rows.
fn is_folded(facts: &Facts, entry: usize, shown: usize, omitted: usize) -> bool {
    facts.is_dir(entry)
        && shown == 0
        && (omitted != 0 || facts.nodes[entry].state != Children::Complete)
}

/// Rows a directory spends after its shown children: `N unlisted` for known
/// omitted children and one more for contents not yet complete. A directory
/// with no shown children spends none; it is [`is_folded`] instead.
fn omission_rows(facts: &Facts, entry: usize, shown: usize, omitted: usize) -> usize {
    if !facts.is_dir(entry) || shown == 0 {
        return 0;
    }
    usize::from(omitted != 0) + usize::from(facts.nodes[entry].state != Children::Complete)
}

/// The tree and flat occurrence list share line-number faces, highlight offsets
/// and bounded excerpt syntax preparation.
pub(crate) fn append_content_excerpt(
    text: &mut String,
    highlights: &mut Vec<(usize, usize)>,
    hit: &super::ContentMatch,
    gap: usize,
    syntax_bytes: &mut usize,
    syntax: Option<crate::tui::faces::SyntaxTheme>,
    permit: &WorkerPermit,
) {
    let prefix = format!("{}{} ", " ".repeat(gap), hit.line);
    let offset = ov_text::strip_ansi(text).chars().count() + prefix.chars().count();
    highlights.extend(
        hit.extract_highlights
            .iter()
            .map(|(start, end)| (start + offset, end + offset)),
    );
    let styled = if syntax_bytes.saturating_add(hit.extract.len()) <= 64 * 1024 {
        *syntax_bytes += hit.extract.len();
        crate::tui::highlight_excerpt(&hit.extract, &hit.path, syntax, permit)
    } else {
        None
    };
    text.push_str(crate::tui::faces::SEARCH_LINE.ansi);
    text.push_str(&prefix);
    text.push_str("\x1b[0m");
    text.push_str(styled.as_deref().unwrap_or(&hit.extract));
    text.push_str("\x1b[0m");
}

/// Prepare directory connectors once from visible sibling continuations.
/// Filesystem summaries and generated path trees share this formatter.
pub(crate) fn directory_prefix(
    prefix: &mut String,
    ancestors: impl IntoIterator<Item = bool>,
    branch: Option<bool>,
) {
    prefix.clear();
    prefix.push(' ');
    for after in ancestors {
        prefix.push_str(if after { "│  " } else { "   " });
    }
    if let Some(after) = branch {
        prefix.push_str(if after { "├─ " } else { "└─ " });
    }
}

/// Connectors are prepared with the visible sibling and omission rows, so a
/// summarized branch remains continuous without walking facts while drawing.
fn tree_prefix<'a>(
    facts: &Facts,
    entry: usize,
    sibling_after: &[bool],
    child: Option<bool>,
    chain: &mut Vec<usize>,
    prefix: &'a mut String,
) -> &'a str {
    chain.clear();
    let mut current = entry;
    while let Some(parent) = facts.nodes[current].parent {
        chain.push(current);
        current = parent;
    }
    chain.reverse();
    let ancestors = if child.is_some() {
        chain.len()
    } else {
        chain.len().saturating_sub(1)
    };
    directory_prefix(
        prefix,
        chain
            .iter()
            .take(ancestors)
            .map(|&ancestor| sibling_after[ancestor]),
        child.or_else(|| chain.last().map(|entry| sibling_after[*entry])),
    );
    prefix.as_str()
}

/// Selection lookup compares packed names without allocating every full path.
fn selected_entry(
    facts: &Facts,
    path: &Path,
    retained: &[bool],
    permit: &WorkerPermit,
) -> Result<Option<usize>, String> {
    use std::{os::unix::ffi::OsStrExt, path::Component};
    let Ok(relative) = path.strip_prefix(&facts.root) else {
        return Ok(None);
    };
    let mut names = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(name) => names.push(name.as_bytes()),
            Component::CurDir => {}
            _ => return Ok(None),
        }
    }
    for (entry, node) in facts.nodes.iter().enumerate() {
        permit.check()?;
        if !retained[entry] || node.depth != names.len() {
            continue;
        }
        let mut current = entry;
        let mut equal = true;
        for name in names.iter().rev() {
            let node = &facts.nodes[current];
            if *name != &facts.names[node.name.clone()] {
                equal = false;
                break;
            }
            current = node.parent.unwrap();
        }
        if equal {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}
