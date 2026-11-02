//! Document outline data, presentation and the document companion adapter.
//! Generic tree behavior lives in outline_tree and window.

use super::*;

pub(super) struct OutlineItem {
    pub(super) preamble: bool,
    pub(super) offset: usize,
    pub(super) level: usize,
    pub(super) parent: Option<usize>,
    pub(super) path: String,
    pub(super) segments: Vec<(usize, String)>,
    pub(super) keyword: Option<String>,
    pub(super) id: Option<String>,
    pub(super) header_links: Option<header_line::HeaderLinks>,
    /// The heading line's part the tree row leaves out, in bytes after
    /// `offset`: the title after its main part.
    pub(super) title_cut: Option<(usize, usize)>,
    /// The path the tree and heading search show, when a title on it has a
    /// main part ([`crate::org_scan::heading_main_part`]); `path` and
    /// `segments` keep the whole titles for the header line and for
    /// matching headings across reloads.
    pub(super) short: Option<Box<ShortPath>>,
}

/// An outline path naming each heading by its title's main part.
pub(super) struct ShortPath {
    path: String,
    segments: Vec<(usize, String)>,
}

impl OutlineItem {
    pub(super) fn identity(&self) -> crate::position::NodeKey<'_> {
        match self.id.as_deref() {
            Some(id) => (Some(id), "", false),
            None => (None, &self.path, self.preamble),
        }
    }
    /// The heading's own whole title, as the header line shows it.
    pub(super) fn title(&self) -> &str {
        self.segments.last().map_or("", |(_, title)| title.as_str())
    }
    /// The path heading search matches: each title's main part, then the
    /// TODO keyword.
    pub(super) fn short_path(&self) -> &str {
        self.short.as_ref().map_or(&self.path, |short| &short.path)
    }
    /// The path segments heading search shows: each title's main part.
    pub(super) fn short_segments(&self) -> &[(usize, String)] {
        self.short
            .as_ref()
            .map_or(&self.segments, |short| &short.segments)
    }
}

/// The short path of a heading at `level` titled `title`, whose main part
/// is `main` when it has one, under `parent`; `None` when it equals the
/// whole path.
fn short_path(
    parent: Option<&OutlineItem>,
    level: usize,
    title: &str,
    main: Option<&str>,
    keyword: Option<&str>,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<Option<Box<ShortPath>>, String> {
    if main.is_none() && parent.is_none_or(|parent| parent.short.is_none()) {
        return Ok(None);
    }
    let mut segments = Vec::new();
    for (level, title) in parent.map_or(&[][..], OutlineItem::short_segments) {
        check()?;
        segments.push((*level, crate::document::structure::copy_text(title, check)?));
    }
    let own = main.unwrap_or(title);
    segments.push((level, crate::document::structure::copy_text(own, check)?));
    let mut path = String::new();
    for (_, title) in &segments {
        check()?;
        if !path.is_empty() {
            path.push_str(" / ");
        }
        path.push_str(title);
    }
    if let Some(keyword) = keyword {
        path.push(' ');
        path.push_str(keyword);
    }
    Ok(Some(Box::new(ShortPath { path, segments })))
}

pub(super) struct TreeOutline {
    pub(super) projection: outline_tree::TreeProjection,
    pub(super) lines: TreeRows,
    pub(super) links: Vec<(usize, crate::render::OutlineLink)>,
    link_key: Option<outline_tree::TreeRowsKey>,
    pub(super) hovered: Option<(usize, usize, usize)>,
    hover_surface: Option<(window::FrameLayout, window::MouseTarget)>,
    pub(super) hover_epoch: u64,
    /// Plain search labels by outline node, without fold markers, so they
    /// survive fold changes; filled for every projected heading at once.
    pub(super) labels: TreeRows,
    label_work: outline_tree::TreeLabelWork<DocumentLabelSnapshot>,
    label_identity: Option<DocumentLabelKey>,
    labels_cover_all: bool,
    #[cfg(test)]
    pub(super) label_gate: Option<Arc<LabelGate>>,
    pub(super) offsets: Vec<usize>,
    pub(super) levels: Vec<usize>,
    pub(super) state: Companion,
    pub(super) generation: u64,
    pub(super) folded: Folds,
}

impl super::buffer::TreeLabelReadiness for App {
    fn tree_label_result_ready(&self) -> bool {
        App::tree_label_result_ready(self)
    }

    fn poll_tree_labels(&mut self) -> bool {
        App::poll_tree_labels(self)
    }
}

impl std::ops::Deref for TreeOutline {
    type Target = OutlineTree;
    fn deref(&self) -> &OutlineTree {
        &self.state
    }
}
impl std::ops::DerefMut for TreeOutline {
    fn deref_mut(&mut self) -> &mut OutlineTree {
        &mut self.state
    }
}

impl TreeOutline {
    pub(super) fn link_at(
        &self,
        mouse: MouseEvent,
        layout: window::FrameLayout,
        target: window::MouseTarget,
    ) -> Option<(usize, usize)> {
        let body = layout.body_input(target)?;
        let width = layout
            .companion
            .or(layout.tree.then_some(layout.rects))?
            .body
            .width;
        let (column, offset) = body.content_offset(mouse.column as usize, mouse.row as usize)?;
        let row = self.top.checked_add(offset)?;
        if row < self.range_start || row >= self.range_end {
            return None;
        }
        let painted = self.state.painted_end(row, width.saturating_sub(1))?;
        let range = self.row_link_range(row);
        let index = super::segment_targets::hit_painted(
            column,
            painted,
            self.links[range.clone()]
                .iter()
                .enumerate()
                .map(|(index, (_, link))| (link.start, link.end, range.start + index)),
        )?;
        Some((row, index))
    }
    pub(super) fn clear_hover(&mut self) -> bool {
        self.hover_surface = None;
        if self.hovered.take().is_none() {
            return false;
        }
        self.hover_epoch = self.hover_epoch.wrapping_add(1);
        true
    }
    fn row_link_range(&self, row: usize) -> std::ops::Range<usize> {
        let first = self.links.partition_point(|(entry, _)| *entry < row);
        let last = first + self.links[first..].partition_point(|(entry, _)| *entry == row);
        first..last
    }
    pub(super) fn row_links(&self, row: usize) -> &[(usize, crate::render::OutlineLink)] {
        &self.links[self.row_link_range(row)]
    }
    pub(super) fn transfer_links_from(&mut self, old: &mut Self) {
        std::mem::swap(&mut self.links, &mut old.links);
        std::mem::swap(&mut self.link_key, &mut old.link_key);
        if self.state.top == old.state.top {
            self.hovered = old.hovered.take();
            self.hover_surface = old.hover_surface.take();
            self.hover_epoch = old.hover_epoch;
        }
        self.state.transfer_paint_from(&mut old.state);
    }
    pub(super) fn transfer_labels_from(&mut self, old: &mut Self) -> bool {
        if !old.labels.is_empty() {
            std::mem::swap(&mut self.labels, &mut old.labels);
            std::mem::swap(&mut self.label_identity, &mut old.label_identity);
            std::mem::swap(&mut self.labels_cover_all, &mut old.labels_cover_all);
            true
        } else {
            false
        }
    }
}

impl OutlineLevels for Vec<OutlineItem> {
    fn entry_count(&self) -> usize {
        self.len()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self[entry].level
    }
}
impl outline_tree::OutlineFoldEntries for Vec<OutlineItem> {
    fn fold_key(&self, entry: usize) -> usize {
        self[entry].offset
    }
    fn has_parent(&self, entry: usize) -> bool {
        self[entry].parent.is_some()
    }
}
impl OutlineLevels for TreeOutline {
    fn entry_count(&self) -> usize {
        self.levels.len()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self.levels[entry]
    }
}
impl TreeEntries for TreeOutline {
    fn search_ready(&self) -> bool {
        self.state.search_ready()
    }
    fn source_anchor(&self, entry: usize) -> Option<usize> {
        self.offsets.get(entry).copied()
    }
    fn styled_row(&self, entry: usize) -> &str {
        &self.lines[entry]
    }
    fn hovered_link(&self, entry: usize) -> Option<(usize, usize)> {
        let (row, start, end) = self.hovered?;
        (row == entry).then_some((start, end))
    }
    fn search_text(&self, entry: usize) -> std::borrow::Cow<'_, str> {
        pere_text::strip_ansi(&self.lines[entry]).into()
    }
}

#[derive(Clone)]
struct DocumentLabelKey {
    frame: window::FrameId,
    window: window::WindowId,
    revision: crate::document::PreparedRevision,
    outline: std::sync::Weak<Vec<OutlineItem>>,
    folded: Folds,
    generation: u64,
    range: std::ops::Range<usize>,
    width: usize,
    theme: u64,
    headings: crate::render::HeadingDisplay,
}

impl DocumentLabelKey {
    fn same_labels(&self, other: &Self) -> bool {
        self.frame == other.frame
            && self.window == other.window
            && self.revision == other.revision
            && std::sync::Weak::ptr_eq(&self.outline, &other.outline)
            && self.generation == other.generation
            && self.width == other.width
            && self.theme == other.theme
            && self.headings == other.headings
    }
}

impl PartialEq for DocumentLabelKey {
    fn eq(&self, other: &Self) -> bool {
        self.same_labels(other)
            && self.folded.same_snapshot(&other.folded)
            && self.range == other.range
    }
}

struct DocumentLabelSnapshot {
    key: DocumentLabelKey,
    outline: Arc<Vec<OutlineItem>>,
    document: OutlineDocument,
    source: crate::resource::SharedText,
    literals: crate::document::Literals,
    #[cfg(test)]
    gate: Option<Arc<LabelGate>>,
}

#[cfg(test)]
use super::outline_tree::tests::LabelGate;

impl outline_tree::TreeLabelSnapshot for DocumentLabelSnapshot {
    type Key = DocumentLabelKey;
    type Labels = super::entry_view::Retired<Vec<String>>;

    fn key(&self) -> Self::Key {
        self.key.clone()
    }

    fn prepare(self, permit: &crate::worker::WorkerPermit) -> Result<Self::Labels, String> {
        let headings = self.key.headings;
        let renderer = HeadingLabels {
            source: &self.source,
            literals: self.literals.view(0..self.source.len()),
            todo: self.document.todo_keywords(),
            width: self.key.width,
            show_ids: headings.tree_ids,
            keyword_markers: headings.keyword_markers,
            #[cfg(test)]
            gate: self.gate,
            #[cfg(test)]
            gated: std::cell::Cell::new(false),
        };
        let mut labels = Vec::with_capacity(self.outline.len());
        for (node, item) in self.outline.iter().enumerate() {
            permit.check()?;
            if item.preamble {
                labels.push(String::new());
            } else {
                let mut text = String::new();
                fill_heading_labels(
                    &renderer,
                    &self.outline,
                    &[node],
                    Some(permit),
                    |_, texts| {
                        text = texts.into_iter().next().unwrap_or_default();
                    },
                )?;
                labels.push(text);
            }
        }
        permit.check()?;
        Ok(super::entry_view::Retired::new(labels))
    }
}
/// A document tree's search labels: the cached plain heading labels with
/// each entry's fold marker appended, as the styled rows show them.
pub(super) struct DocumentTreeLabels<'a> {
    pub(super) tree: &'a TreeOutline,
    pub(super) outline: &'a [OutlineItem],
}
impl DocumentTreeLabels<'_> {
    /// The entry's label without its fold marker, and the marker.
    fn label(&self, entry: usize) -> (&str, Option<&'static str>) {
        let node = self.tree.projection.node(entry).unwrap();
        let item = &self.outline[node];
        if item.preamble {
            return (&item.path, None);
        }
        let label = self.tree.labels.get(node).map_or("", String::as_str);
        (
            label,
            self.tree.folded.get(item.offset).map(|fold| fold.mark()),
        )
    }
}
impl OutlineLevels for DocumentTreeLabels<'_> {
    fn entry_count(&self) -> usize {
        self.tree.entry_count()
    }
    fn entry_level(&self, entry: usize) -> usize {
        self.tree.entry_level(entry)
    }
}
impl TreeEntries for DocumentTreeLabels<'_> {
    fn styled_row(&self, entry: usize) -> &str {
        self.tree.styled_row(entry)
    }
    fn source_anchor(&self, entry: usize) -> Option<usize> {
        self.tree.source_anchor(entry)
    }
    fn label_parts(&self, entry: usize) -> Option<outline_tree::TreeLabelParts<'_>> {
        let (text, decoration) = self.label(entry);
        Some(outline_tree::TreeLabelParts {
            text,
            insertion: text.len(),
            decoration: decoration.unwrap_or(""),
        })
    }
}

/// The inputs that render a document's tree heading labels: each heading
/// line with its literal spans and the document's TODO keywords, at the
/// tree width, so a title shows as it does in the view.
pub(super) struct HeadingLabels<'a> {
    pub(super) source: &'a str,
    pub(super) literals: crate::document::LiteralView<'a>,
    pub(super) todo: &'a crate::render::TodoKeywords,
    pub(super) width: usize,
    pub(super) show_ids: bool,
    pub(super) keyword_markers: crate::render::KeywordMarkers,
    #[cfg(test)]
    gate: Option<Arc<LabelGate>>,
    #[cfg(test)]
    gated: std::cell::Cell<bool>,
}
impl HeadingLabels<'_> {
    fn rows<'b>(
        &self,
        items: impl Iterator<Item = &'b OutlineItem> + Clone,
    ) -> crate::render::OutlineRows {
        crate::render::outline_rows(
            self.source,
            self.literals,
            self.todo,
            items.map(|item| crate::render::OutlineRow {
                offset: item.offset,
                level: item.level,
                id: item.id.as_deref(),
                title_cut: item.title_cut,
            }),
            window::render_width(self.width),
            self.show_ids,
            crate::render::Decorations::Terminal,
            self.keyword_markers,
            Some(faces::OUTLINE_ID.ansi),
        )
    }
    /// The styled labels of `items`, one per item in order, rendered together
    /// in one renderer pass.
    pub(super) fn render<'b>(
        &self,
        items: impl Iterator<Item = &'b OutlineItem> + Clone,
    ) -> Vec<String> {
        self.render_with_links(items).lines
    }

    fn render_with_links<'b>(
        &self,
        items: impl Iterator<Item = &'b OutlineItem> + Clone,
    ) -> crate::render::OutlineRows {
        #[cfg(test)]
        if let Some(gate) = &self.gate {
            if !self.gated.replace(true) {
                gate.hold();
            }
        }
        let count = items.clone().count();
        let rows = self.rows(items.clone());
        if rows.lines.len() == count {
            return rows;
        }
        let mut result = crate::render::OutlineRows {
            lines: Vec::with_capacity(count),
            offsets: Vec::new(),
            levels: Vec::new(),
            links: Vec::new(),
        };
        for item in items {
            let mut row = self.rows(std::iter::once(item));
            let index = result.lines.len();
            result.lines.push(row.lines.pop().unwrap_or_default());
            result
                .links
                .extend(row.links.into_iter().map(|(_, link)| (index, link)));
        }
        result
    }
}

impl window::CompanionView for App {
    fn tree_motion(&mut self) -> Option<TreeWindow<'_>> {
        self.tree_window()
    }
    fn companion(&self) -> Option<&Companion> {
        self.tree_cache.as_ref().map(|tree| &tree.state)
    }
    fn companion_mut(&mut self) -> Option<&mut Companion> {
        self.tree_cache.as_mut().map(|tree| &mut tree.state)
    }
    fn tree_focused(&self) -> bool {
        self.tree_only()
    }
    /// The rows reflow for the new contents width through the window's
    /// background stage, as on a resize.
    fn set_tree_share(&mut self, share: Option<window::TreeShare>) -> bool {
        if self.tree_share == share {
            return false;
        }
        self.tree_share = share;
        self.prefetch_top = usize::MAX;
        self.prefetch_cursor = 0;
        true
    }
    fn set_tree_focus(&mut self, tree: bool) {
        self.set_tree_only(tree);
    }
    fn companion_suspended(&self) -> bool {
        self.picker_rows.is_some()
    }
    fn pointer_window(&mut self, tree: Option<bool>) -> bool {
        self.pointer_tree = tree;
        tree == Some(true)
            && (self.hovered_link.is_some() || self.header.has_hover())
            && buffer::LinkHover::clear_link_hover(self)
    }
    fn can_summon(&mut self) -> bool {
        let message = super::buffer::SelectedView::outline_unavailable(self).map(str::to_owned);
        !super::buffer::outline_notice(
            message,
            super::buffer::OutlineNotice::Buffer(&mut self.echo_message),
        )
    }
    fn ensure_companion(&mut self) {
        if self.tree_cache.is_none() {
            self.tree_cache = Some(self.build_tree());
        }
    }
    fn companion_beside(&self) -> bool {
        self.frame_layout().companion.is_some()
    }
    fn companion_height(&self) -> usize {
        let layout = self.frame_layout();
        layout
            .companion
            .map_or(layout.rects.body.height, |tree| tree.body.height)
    }
    fn companion_label_end(&self, entry: usize) -> Option<usize> {
        let tree = self.tree_cache.as_ref()?;
        (entry < tree.lines.len()).then(|| tree.label_end(entry))
    }
    fn contents_entry(&self) -> Option<usize> {
        let projection = &self.tree_cache.as_ref()?.projection;
        self.contents_outline_index()
            .map(|node| projection.entry(node))
            .or_else(|| self.outline.first().filter(|item| item.preamble).map(|_| 0))
    }
    fn selected_row(&mut self, entry: usize) -> Option<usize> {
        let projection = &self.tree_cache.as_ref()?.projection;
        let entry = projection.node(entry)?;
        if self.outline.get(entry)?.preamble {
            self.widen_content();
            return (self.view.row_count() > 0).then_some(0);
        }
        let offset = self.outline.get(entry)?.offset;
        let row = self
            .view
            .headings
            .binary_search_by_key(&offset, |heading| heading.offset)
            .ok()
            .map(|index| self.view.headings[index].row);
        if self.narrowed_to.is_some()
            && !row.is_some_and(|row| {
                self.narrow_range
                    .as_ref()
                    .is_some_and(|range| (range.0..range.1).contains(&row))
            })
        {
            self.widen_content();
        }
        if row.is_some() {
            return row;
        }
        let mut parent = self.outline[entry].parent;
        let mut hidden = false;
        while let Some(index) = parent {
            hidden |= self.folded.contains(&self.outline[index].offset);
            parent = self.outline[index].parent;
        }
        if !hidden
            || self.stage_start.as_ref().is_some_and(|plan| {
                plan.landing == Some(heading_source_line(self, offset) - self.source_line_base)
            })
        {
            return None;
        }
        let mut folded = self.folded.clone();
        let mut parent = self.outline[entry].parent;
        let mut changed = false;
        while let Some(index) = parent {
            changed |= folded.reveal(self.outline[index].offset, false);
            parent = self.outline[index].parent;
        }
        if changed {
            self.stage_start = Some(self.plan_stage(
                (
                    self.show_drawers,
                    folded,
                    Some(heading_source_line(self, offset) - self.source_line_base),
                ),
                false,
            ));
            return None;
        }
        self.view
            .headings
            .binary_search_by_key(&offset, |heading| heading.offset)
            .ok()
            .map(|index| self.view.headings[index].row)
    }
    fn cancel_companion_preview(&mut self) {
        self.viewport_preview = None;
        if let Some(plan) = &mut self.stage_start {
            plan.landing = None;
        }
        if let Some(stage) = &mut self.search_stage {
            stage.landing = None;
        }
    }
    fn contents_mark(&self) -> Option<Mark> {
        self.current_mark()
    }
    fn origin_row(&mut self, origin: Mark) -> Option<usize> {
        self.row_for_mark(&origin)
    }
    fn push_origin(&mut self, origin: Mark) {
        self.push_mark(origin);
    }
}

#[cfg(test)]
pub(super) fn outline_items(source: &str, show_drawers: bool) -> Vec<OutlineItem> {
    let crate::render::OrgStructure {
        excluded,
        headings,
        hidden_headings,
        drawers,
        ..
    } = visible_source(source, &Folds::new(), show_drawers);
    let mut ids = HashMap::new();
    for drawer in drawers.into_iter().filter(|drawer| drawer.properties) {
        for line in source[drawer.start..drawer.end].lines() {
            let trimmed = line.trim_start();
            const ID_PROPERTY: &str = ":ID:";
            if let Some(value) = crate::render::strip_prefix_ascii_ci(trimmed, ID_PROPERTY) {
                let id = value.trim();
                if !id.is_empty() {
                    // The drawer belongs to the last heading before it, kept or
                    // hidden; a hidden owner leaves the ID unused.
                    let before = drawer.start.saturating_sub(1);
                    let hidden = hidden_headings
                        .partition_point(|offset| *offset <= before)
                        .checked_sub(1)
                        .map(|index| hidden_headings[index]);
                    if let Some(heading) = headings.before(before) {
                        if hidden.is_none_or(|offset| offset < heading.offset) {
                            ids.insert(heading.offset, id.to_owned());
                        }
                    }
                }
            }
        }
    }
    let mut result = Vec::new();
    let mut parents: Vec<(usize, String)> = Vec::new();
    let mut parent_indices: Vec<(usize, usize)> = Vec::new();
    let mut excluded_cursor = 0;
    for heading in &headings.items {
        let offset = heading.offset;
        let level = heading.level;
        let title =
            crate::render::title_label(headings.title(heading), heading.title_range().start)
                .0
                .into_owned();
        let keyword = headings.keyword(heading, source).map(str::to_owned);
        let raw_title = headings.title(heading);
        let title_range = heading.title_range();
        let main_len = crate::org_scan::heading_main_part(raw_title, |_| false, &mut || Ok(()))
            .expect("uncancelled main title");
        let main =
            main_len.map(|len| crate::render::title_label(&raw_title[..len], title_range.start).0);
        if crate::render::excluded_overlaps(&excluded, &mut excluded_cursor, offset, offset + 1) {
            continue;
        }
        while parents
            .last()
            .is_some_and(|(parent_level, _)| *parent_level >= level)
        {
            parents.pop();
        }
        while parent_indices
            .last()
            .is_some_and(|(parent_level, _)| *parent_level >= level)
        {
            parent_indices.pop();
        }
        let segments: Vec<(usize, String)> = parents
            .iter()
            .cloned()
            .chain(std::iter::once((level, title.clone())))
            .collect();
        let path = segments
            .iter()
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>()
            .join(" / ");
        let path = keyword
            .as_ref()
            .map_or(path.clone(), |word| format!("{path} {word}"));
        let parent = parent_indices.last().map(|(_, index)| *index);
        let short = short_path(
            parent.map(|index| &result[index]),
            level,
            &title,
            main.as_deref(),
            keyword.as_deref(),
            &mut || Ok(()),
        )
        .expect("uncancelled short path");
        result.push(OutlineItem {
            preamble: false,
            offset,
            level,
            parent,
            path,
            segments,
            keyword,
            id: ids.remove(&offset),
            header_links: None,
            title_cut: main_len
                .map(|len| (title_range.start + len - offset, title_range.end - offset)),
            short,
        });
        parents.push((level, title));
        parent_indices.push((level, result.len() - 1));
    }
    result
}

impl buffer::LinkHover for App {
    fn hover_link(
        &mut self,
        mouse: MouseEvent,
        layout: window::FrameLayout,
        target: window::MouseTarget,
    ) -> bool {
        if matches!(target, window::MouseTarget::Companion(id) if id == layout.window)
            && self.viewport_preview.is_none()
        {
            self.hover_pointer = Some(mouse);
            let left_other = self.hovered_link.is_some() || self.header.has_hover();
            if left_other {
                self.clear_link_hover();
                self.arm_hover_preview();
            }
            let tree = match self.tree_cache.as_mut() {
                Some(tree) => tree,
                None => return left_other,
            };
            let hit = tree.link_at(mouse, layout, target);
            tree.hover_surface = hit.map(|_| (layout, target));
            let fact = hit.map(|(row, index)| {
                let link = &tree.links[index].1;
                buffer::HoverFact {
                    span: (row, link.start, link.end),
                    target: &link.target,
                    anchor: link.anchor,
                }
            });
            let before = tree.hovered;
            let changed = buffer::HoverState {
                link: &mut tree.hovered,
                header: &mut self.header,
                echo: &mut self.echo_message,
            }
            .update(fact, buffer::HoverMiss::OnlyWhenHovered);
            if before != tree.hovered {
                tree.hover_epoch = tree.hover_epoch.wrapping_add(1);
                self.hovered_link = None;
                self.header.set_hover(None);
                self.arm_hover_preview();
            }
            return changed || left_other;
        }
        if self.tree_only()
            || layout.tree
            || self.viewport_preview.is_some()
            || !matches!(target, window::MouseTarget::Window(_))
            || layout.panel_input(target)
        {
            return self.clear_link_hover();
        }
        self.update_hover_in(mouse, layout.body_input(target))
    }
    fn revalidate_link_hover(&mut self, tree: Option<bool>) -> bool {
        if tree == Some(true)
            && self
                .tree_cache
                .as_ref()
                .is_none_or(|tree| tree.hovered.is_none())
        {
            return false;
        }
        if tree == Some(true)
            && (window::CompanionView::companion_suspended(self)
                || !self
                    .tree_cache
                    .as_ref()
                    .is_some_and(|tree| tree.state.shown))
        {
            return self.clear_link_hover();
        }
        let witness = (tree == Some(true))
            .then(|| self.tree_cache.as_ref()?.hover_surface)
            .flatten()
            .and_then(|(layout, target)| Some((self.hover_pointer?, layout, target)));
        match witness {
            Some((mouse, layout, target)) => self.hover_link(mouse, layout, target),
            None => self.clear_link_hover(),
        }
    }
    fn clear_additional_link_hover(&mut self) -> bool {
        self.tree_cache
            .as_mut()
            .is_some_and(TreeOutline::clear_hover)
    }
    fn hover_state(&mut self) -> buffer::HoverState<'_> {
        buffer::HoverState {
            link: &mut self.hovered_link,
            header: &mut self.header,
            echo: &mut self.echo_message,
        }
    }
    fn link_hover_echo(&self) -> Option<&str> {
        (self.hovered_link.is_some()
            || self
                .tree_cache
                .as_ref()
                .is_some_and(|tree| tree.hovered.is_some()))
        .then_some(self.echo_message.as_deref())
        .flatten()
    }
    fn auxiliary_hover_title(&self) -> Option<super::hover_title::Source<'_>> {
        self.link_preview
            .as_deref()
            .and_then(super::link_preview::Companion::hover_title)
    }
    fn hover_title(&self) -> Option<super::hover_title::Source<'_>> {
        if let Some(source) = self
            .link_preview
            .as_deref()
            .and_then(super::link_preview::Companion::hover_title)
        {
            return Some(source);
        }
        let document = self.buffer.prepared_document();
        let echo = self
            .echo_message
            .as_ref()
            .filter(|echo| echo.kind() == super::message_log::EchoKind::Transient)?;
        let offset = if let Some(link) = self.header.hovered_link(&document.revision()) {
            if &**echo != link.target.as_str() {
                return None;
            }
            link.offset
        } else {
            let fact = super::buffer::LineLinks::hovered_preview_link(self)?;
            let target = if fact.anchor {
                echo.strip_prefix('#')?
            } else {
                echo
            };
            if target != fact.target {
                return None;
            }
            fact.prepared_offset
        };
        Some(super::hover_title::Source {
            target: echo,
            path: self.buffer.path(),
            resource: document.resource(),
            document: Some(document),
            offset: Some(offset),
        })
    }
}

impl outline_tree::PreambleEntry for OutlineItem {
    fn start(&self) -> usize {
        self.offset
    }
    fn level(&self) -> usize {
        self.level
    }
    fn preamble(label: &'static str, start: usize, _end: usize, level: usize) -> Self {
        Self {
            preamble: true,
            offset: start,
            level,
            parent: None,
            path: label.to_owned(),
            segments: vec![(level, label.to_owned())],
            keyword: None,
            id: None,
            header_links: None,
            title_cut: None,
            short: None,
        }
    }
    fn shift_parent(&mut self) {
        if let Some(parent) = &mut self.parent {
            *parent += 1;
        }
    }
}

/// A section projects the canonical structural owner; visibility never deletes
/// records from that owner and fold state is not an input to source facts.
pub(super) fn prepared_outline_items(
    document: &OutlineDocument,
    range: std::ops::Range<usize>,
    show_drawers: bool,
    include_preamble: bool,
) -> Vec<OutlineItem> {
    prepared_outline_items_checked(document, range, show_drawers, include_preamble, None)
        .expect("uncancelled outline projection")
}

pub(super) fn prepared_outline_items_checked(
    document: &OutlineDocument,
    range: std::ops::Range<usize>,
    show_drawers: bool,
    include_preamble: bool,
    permit: Option<&async_open::WorkerPermit>,
) -> Result<Vec<OutlineItem>, String> {
    let mut check = || permit.map_or(Ok(()), async_open::WorkerPermit::check);
    check()?;
    let facts = document.structure();
    let headings = facts.headings_in_range(range.clone(), show_drawers);
    let mut items: Vec<OutlineItem> = Vec::with_capacity(headings.size_hint().1.unwrap_or(0));
    let mut parents: Vec<(usize, usize)> = Vec::new();
    for heading in headings {
        check()?;
        debug_assert!(heading
            .parent
            .is_none_or(|parent| facts.headings[parent].offset < heading.offset));
        debug_assert!(heading.title_range.end <= document.canonical_len());
        while parents
            .last()
            .is_some_and(|(level, _)| *level >= heading.level)
        {
            check()?;
            parents.pop();
        }
        let parent = parents.last().map(|(_, index)| *index);
        let mut segments = Vec::new();
        if let Some(index) = parent {
            for (level, title) in &items[index].segments {
                segments.push((
                    *level,
                    crate::document::structure::copy_text(title, &mut check)?,
                ));
            }
        }
        segments.push((
            heading.level,
            crate::document::structure::copy_text(&heading.title, &mut check)?,
        ));
        let mut path = String::new();
        for (_, title) in &segments {
            check()?;
            if !path.is_empty() {
                path.push_str(" / ");
            }
            path.push_str(&crate::document::structure::copy_text(title, &mut check)?);
        }
        if let Some(keyword) = &heading.keyword {
            path.push(' ');
            path.push_str(keyword);
        }
        let short = short_path(
            parent.map(|index| &items[index]),
            heading.level,
            &heading.title,
            heading.main.as_ref().map(|main| main.label.as_str()),
            heading.keyword.as_deref(),
            &mut check,
        )?;
        items.push(OutlineItem {
            preamble: false,
            offset: heading.offset - range.start,
            level: heading.level,
            parent,
            path,
            segments,
            keyword: heading.keyword.clone(),
            id: heading.id.clone(),
            header_links: heading
                .title_links
                .as_ref()
                .map(|links| header_line::HeaderLinks {
                    revision: document.revision(),
                    links: links.clone(),
                    label_prefix: heading
                        .keyword
                        .as_ref()
                        .map_or(0, |keyword| keyword.len() + 1),
                }),
            title_cut: heading
                .title_cut()
                .map(|cut| (cut.start - heading.offset, cut.end - heading.offset)),
            short,
        });
        parents.push((heading.level, items.len() - 1));
    }
    if include_preamble {
        outline_tree::include_preamble(&mut items, document.mode(), 0);
    }
    check()?;
    Ok(items)
}

/// Buffer outline data includes its preamble alongside ordinary headings.
pub(super) fn buffer_outline_items(
    document: &crate::document::OutlineDocument,
    show_drawers: bool,
    include_preamble: bool,
) -> Vec<OutlineItem> {
    prepared_outline_items(
        document,
        document.canonical_range(),
        show_drawers,
        include_preamble,
    )
}

/// The tree of `source`'s `outline`, rendered whole: the reference that
/// tests compare lazily prepared and batched rows with. Each heading line
/// renders with its literal spans from `literals` and the document's TODO
/// keywords `todo`, so a title shows as it does in the view.
#[cfg(test)]
#[allow(clippy::too_many_arguments)] // Each is one input of the rendered rows.
pub(super) fn build_tree_outline(
    source: &str,
    literals: crate::document::LiteralView<'_>,
    todo: &crate::render::TodoKeywords,
    outline: &[OutlineItem],
    width: usize,
    show_ids: bool,
    decorations: crate::render::Decorations,
    keyword_markers: crate::render::KeywordMarkers,
) -> TreeOutline {
    let rendered = crate::render::outline_rows(
        source,
        literals,
        todo,
        outline.iter().map(|item| crate::render::OutlineRow {
            offset: item.offset,
            level: item.level,
            id: item.id.as_deref(),
            title_cut: item.title_cut,
        }),
        window::render_width(width),
        show_ids,
        decorations,
        keyword_markers,
        Some(faces::OUTLINE_ID.ansi),
    );
    let crate::render::OutlineRows {
        lines,
        links,
        offsets,
        levels,
    } = rendered;
    let range_end = lines.len();
    TreeOutline {
        projection: outline_tree::TreeProjection::default(),
        lines: TreeRows::from_lines(lines),
        links,
        link_key: None,
        hovered: None,
        hover_surface: None,
        hover_epoch: 0,
        labels: TreeRows::default(),
        label_work: outline_tree::TreeLabelWork::default(),
        label_identity: None,
        labels_cover_all: false,
        #[cfg(test)]
        label_gate: None,
        offsets,
        levels,
        state: Companion::new(range_end),
        generation: 0,
        folded: Folds::new(),
    }
}

impl App {
    pub(super) fn tree_only(&self) -> bool {
        !(self.picker_rows.is_some() && self.picker_contents_only)
            && self.pointer_tree.unwrap_or(self.tree_visible)
    }

    pub(super) fn set_tree_only(&mut self, tree: bool) {
        self.tree_visible = tree;
        if tree {
            if let Some(companion) = &mut self.tree_cache {
                companion.state.shown = true;
            }
        }
        if !tree {
            self.set_tree_search(None);
        }
    }
    pub(super) fn tree_search(&self) -> Option<&TreeSearch> {
        self.tree_cache.as_ref()?.state.search.as_ref()
    }
    pub(super) fn tree_search_mut(&mut self) -> Option<&mut TreeSearch> {
        self.tree_cache.as_mut()?.state.search.as_mut()
    }
    pub(super) fn set_tree_search(&mut self, search: Option<TreeSearch>) {
        if let Some(tree) = &mut self.tree_cache {
            if search.is_none() {
                tree.label_work.cancel();
            }
            tree.state.query_ready();
            tree.state.search = search;
        } else {
            debug_assert!(search.is_none());
        }
    }
    pub(super) fn take_tree_search(&mut self) -> Option<TreeSearch> {
        let tree = self.tree_cache.as_mut()?;
        tree.label_work.cancel();
        tree.state.query_ready();
        tree.state.search.take()
    }
}

impl App {
    /// The tree in this window, for movement, while the tree is shown.
    pub(super) fn tree_window(&mut self) -> Option<TreeWindow<'_>> {
        let layout = self.frame_layout();
        let height = layout
            .companion
            .map_or(layout.rects.body.height, |tree| tree.body.height);
        let tree = self.tree_cache.as_mut()?;
        Some(TreeWindow {
            tree: &mut tree.state,
            entries: &tree.levels,
            height,
        })
    }
}

impl App {
    pub(super) fn build_tree(&self) -> TreeOutline {
        let mut projection = outline_tree::TreeProjection::default();
        projection.rebuild(self.outline.as_ref(), |node| {
            matches!(
                self.folded.get(self.outline[node].offset),
                Some(crate::folds::Fold::Subtree | crate::folds::Fold::Children)
            )
        });
        let count = projection.count(self.outline.len());
        let mut offsets = Vec::with_capacity(count);
        let mut levels = Vec::with_capacity(count);
        for entry in 0..count {
            let node = projection.node(entry).unwrap();
            offsets.push(self.outline[node].offset);
            levels.push(self.outline[node].level);
        }
        TreeOutline {
            projection,
            lines: TreeRows::default(),
            links: Vec::new(),
            link_key: None,
            hovered: None,
            hover_surface: None,
            hover_epoch: 0,
            labels: TreeRows::default(),
            label_work: outline_tree::TreeLabelWork::default(),
            label_identity: None,
            labels_cover_all: false,
            #[cfg(test)]
            label_gate: None,
            offsets,
            levels,
            state: Companion::new(count),
            generation: self.outline_generation,
            folded: self.folded.clone(),
        }
    }
}

/// The tree label inputs of a document `App` at `width`, borrowing only the
/// fields they read, so the tree cache stays mutable beside them.
macro_rules! heading_labels {
    ($app:expr, $width:expr) => {
        HeadingLabels {
            source: &$app.source,
            literals: $app.literals.view(0..$app.source.len()),
            todo: $app.buffer.prepared_document().todo_keywords(),
            width: $width,
            show_ids: $app.paragraph_layout.headings().tree_ids,
            keyword_markers: $app.paragraph_layout.headings().keyword_markers,
            #[cfg(test)]
            gate: None,
            #[cfg(test)]
            gated: std::cell::Cell::new(false),
        }
    };
}

/// Headings rendered per renderer pass when search fills its labels, so a
/// cancelled worker stops between passes.
const LABEL_BATCH: usize = 1024;

fn fill_heading_labels(
    renderer: &HeadingLabels<'_>,
    outline: &[OutlineItem],
    nodes: &[usize],
    permit: Option<&super::async_open::WorkerPermit>,
    mut fill: impl FnMut(&[usize], Vec<String>),
) -> Result<(), String> {
    let batch_size = if permit.is_some() { 1 } else { LABEL_BATCH };
    for batch in nodes.chunks(batch_size) {
        if let Some(permit) = permit {
            permit.check()?;
        }
        let rendered = renderer.render(batch.iter().map(|node| &outline[*node]));
        fill(
            batch,
            rendered
                .iter()
                .map(|line| pere_text::strip_ansi(line))
                .collect(),
        );
    }
    Ok(())
}

impl App {
    /// The width of this window's tree rows.
    fn tree_width(&self) -> usize {
        let layout = self.frame_layout();
        layout
            .companion
            .map_or(layout.rects.body, |tree| tree.body)
            .width
    }

    pub(super) fn prepare_tree_rows(&mut self) {
        let layout = self.frame_layout();
        let rect = layout.companion.map_or(layout.rects.body, |tree| tree.body);
        let height = rect.height;
        let width = rect.width;
        let labels = heading_labels!(self, width);
        let Some(tree) = &mut self.tree_cache else {
            return;
        };
        let link_key = (
            self.outline_generation,
            width,
            faces::generation(),
            Some(self.paragraph_layout.headings()),
        );
        if tree.link_key != Some(link_key) {
            tree.links.clear();
            tree.clear_hover();
            tree.state.commit_paint_extents(false);
            tree.link_key = Some(link_key);
        }
        tree.lines.configure(
            tree.projection.count(self.outline.len()),
            self.outline_generation,
            width,
            faces::generation(),
            Some(self.paragraph_layout.headings()),
        );
        let range = tree.top..(tree.top + height).min(tree.range_end);
        let missing = tree.lines.missing(range);
        if missing.is_empty() {
            return;
        }
        let projection = &tree.projection;
        let item = |row: &usize| &self.outline[projection.node(*row).unwrap()];
        let rows = labels.render_with_links(missing.iter().map(item).filter(|item| !item.preamble));
        let mut rendered = rows.lines.into_iter();
        let mut row_links = rows.links.into_iter().peekable();
        let mut rendered_row = 0;
        let mut links = Vec::new();
        let texts = missing.iter().map(|row| {
            let item = item(row);
            if item.preamble {
                let mut text = String::new();
                outline_tree::write_preamble(&item.path, &mut text);
                return text;
            }
            let mut text = rendered.next().unwrap_or_default();
            while row_links
                .peek()
                .is_some_and(|(index, _)| *index == rendered_row)
            {
                links.push((*row, row_links.next().unwrap().1));
            }
            rendered_row += 1;
            if !text.is_empty() {
                if let Some(fold) = tree.folded.get(item.offset) {
                    text.push_str(faces::FOLD_MARKER.ansi);
                    text.push_str(fold.mark());
                    text.push_str("\x1b[0m");
                }
            }
            text
        });
        let texts: Vec<String> = texts.collect();
        tree.lines.fill(&missing, texts);
        tree.links.extend(links);
        tree.links.sort_unstable_by_key(|(row, _)| *row);
    }

    /// Fill the plain search label of every heading in the tree's range that
    /// has none, keyed like the styled rows. Permit-backed preparation checks
    /// cancellation between headings. Fold markers are appended at lookup.
    pub(in crate::tui) fn prepare_tree_labels(
        &mut self,
        permit: Option<&super::async_open::WorkerPermit>,
    ) -> Result<(), String> {
        let width = self.tree_width();
        let labels = heading_labels!(self, width);
        #[cfg(test)]
        let labels = {
            let mut labels = labels;
            labels.gate = self
                .tree_cache
                .as_ref()
                .and_then(|tree| tree.label_gate.clone());
            labels
        };
        let Some(tree) = &mut self.tree_cache else {
            return Ok(());
        };
        tree.labels.configure(
            self.outline.len(),
            self.outline_generation,
            labels.width,
            faces::generation(),
            Some(self.paragraph_layout.headings()),
        );
        let projection = &tree.projection;
        let missing = tree.labels.missing(
            (tree.range_start..tree.range_end)
                .filter_map(|entry| projection.node(entry))
                .filter(|node| !self.outline[*node].preamble),
        );
        fill_heading_labels(&labels, &self.outline, &missing, permit, |nodes, texts| {
            tree.labels.fill(nodes, texts);
        })
    }
}

impl App {
    #[cfg(test)]
    pub(super) fn enter_tree(&mut self) {
        self.set_tree_search(None);
        self.header.set_hover(None);
        window::focus_companion(self, true, false);
        if let Some(tree) = self.tree_cache.as_mut() {
            tree.last_click = None;
        }
        self.prepare_tree_rows();
    }
}

impl App {
    #[cfg(test)]
    pub(super) fn cancel_tree(&mut self) {
        window::focus_companion(self, false, true);
    }
}

impl App {
    pub(super) fn refresh_tree_cache(&mut self) {
        self.refresh_tree_cache_mapped(None);
    }

    pub(super) fn refresh_tree_cache_mapped(
        &mut self,
        mapped: Option<(Option<usize>, Option<usize>)>,
    ) {
        if self.picker_rows.is_some() && self.picker_contents_only {
            return;
        }
        // Rebuild the projection only for changed outline data or contents folds.
        if let Some(tree) = &mut self.tree_cache {
            if tree.generation == self.outline_generation && tree.folded == self.folded {
                return;
            }
        } else {
            return;
        }
        let mut previous = self.tree_cache.take().unwrap();
        let selected = previous.source_anchor(previous.cursor);
        let mut tree = self.build_tree();
        // Plain labels belong to outline nodes, not projected rows, and
        // carry no fold marker, so they stay valid across fold changes.
        if mapped.is_none() && previous.generation == self.outline_generation {
            tree.labels = std::mem::take(&mut previous.labels);
            tree.label_identity = previous.label_identity.take();
            tree.labels_cover_all = previous.labels_cover_all;
        }
        tree.state.shown = previous.state.shown;
        tree.state.origin = previous.state.origin.clone();
        tree.state.accepting = previous.state.accepting;
        tree.state.hide_after_accept = previous.state.hide_after_accept;
        let previewed = previous
            .state
            .previewed
            .and_then(|entry| previous.source_anchor(entry));
        let projected = |mut node: usize| loop {
            let entry = tree.projection.entry(node);
            if tree.projection.node(entry) == Some(node) {
                break Some(entry);
            }
            match self.outline.get(node).and_then(|item| item.parent) {
                Some(parent) => node = parent,
                None => break None,
            }
        };
        tree.state.previewed = mapped
            .and_then(|(_, preview)| preview)
            .and_then(projected)
            .or_else(|| {
                previewed
                    .filter(|_| !tree.offsets.is_empty())
                    .map(|offset| {
                        tree.offsets
                            .partition_point(|candidate| *candidate <= offset)
                            .saturating_sub(1)
                    })
            });
        tree.cursor = mapped
            .and_then(|(selected, _)| selected)
            .and_then(projected)
            .or_else(|| {
                selected.and_then(|offset| {
                    tree.offsets
                        .partition_point(|candidate| *candidate <= offset)
                        .checked_sub(1)
                })
            })
            .unwrap_or(0);
        tree.top = tree
            .cursor
            .saturating_sub(previous.cursor.saturating_sub(previous.top));
        self.tree_cache = Some(tree);
    }
}

impl App {
    pub(super) fn exit_tree(&mut self) {
        self.exit_tree_with_selection(false);
    }
}

impl App {
    pub(super) fn exit_tree_with_selection(&mut self, open_heading: bool) {
        if open_heading {
            if let Some(offset) = self
                .tree_cache
                .as_ref()
                .and_then(|tree| tree.source_anchor(tree.cursor))
            {
                if self.folded.contains(&offset) {
                    let mut folded = self.folded.clone();
                    folded.reveal(offset, false);
                    self.stage_start = Some(self.plan_stage(
                        (
                            self.show_drawers,
                            folded,
                            Some(heading_source_line(self, offset) - self.source_line_base),
                        ),
                        false,
                    ));
                }
            }
        }
        window::synchronize_companion(self);
        window::focus_companion(self, false, false);
    }
}

impl App {
    fn tree_label_key(&self) -> Option<DocumentLabelKey> {
        let tree = self.tree_cache.as_ref()?;
        Some(DocumentLabelKey {
            frame: self.frame_id,
            window: self.window_id,
            revision: self.buffer.prepared_document().revision(),
            outline: Arc::downgrade(&self.outline),
            folded: tree.folded.clone(),
            generation: self.outline_generation,
            range: tree.range_start..tree.range_end,
            width: self.tree_width(),
            theme: faces::generation(),
            headings: self.paragraph_layout.headings(),
        })
    }

    fn tree_rows_key(key: &DocumentLabelKey) -> outline_tree::TreeRowsKey {
        (key.generation, key.width, key.theme, Some(key.headings))
    }

    fn request_tree_labels(&mut self) -> bool {
        let Some(key) = self.tree_label_key() else {
            return false;
        };
        let Some(tree) = self.tree_cache.as_mut() else {
            return false;
        };
        if tree.label_identity.as_ref().is_some_and(|identity| {
            identity.same_labels(&key) && (tree.labels_cover_all || identity == &key)
        }) && tree
            .labels
            .complete_for(Self::tree_rows_key(&key), self.outline.len())
        {
            return true;
        }
        if !tree.label_work.request(DocumentLabelSnapshot {
            key,
            outline: self.outline.clone(),
            document: self.buffer.prepared_document().clone(),
            source: self.source.clone(),
            literals: self.literals.clone(),
            #[cfg(test)]
            gate: tree.label_gate.clone(),
        }) {
            tree.state.query_failed();
        }
        false
    }

    pub(super) fn tree_label_result_ready(&self) -> bool {
        self.tree_cache
            .as_ref()
            .is_some_and(|tree| tree.label_work.result_ready())
    }

    pub(super) fn poll_tree_labels(&mut self) -> bool {
        if self
            .tree_cache
            .as_ref()
            .is_none_or(|tree| !tree.label_work.pending())
        {
            return false;
        }
        let Some(key) = self.tree_label_key() else {
            return false;
        };
        let Some(tree) = self.tree_cache.as_mut() else {
            return false;
        };
        match tree.label_work.poll(&key) {
            outline_tree::TreeLabelResult::Pending => false,
            outline_tree::TreeLabelResult::Ready(labels) => {
                tree.labels
                    .install_complete(Self::tree_rows_key(&key), labels.into_inner());
                tree.label_identity = Some(key);
                tree.labels_cover_all = true;
                self.refresh_tree_search_matches(true, None)
                    .expect("interactive tree search cannot be cancelled");
                true
            }
            outline_tree::TreeLabelResult::Failed(error) => {
                tree.state.query_failed();
                self.echo_message = Some(format!("Tree search: {error}").into());
                true
            }
            outline_tree::TreeLabelResult::Stale => {
                self.refresh_tree_search();
                true
            }
        }
    }

    #[cfg(test)]
    pub(super) fn wait_tree_labels(&mut self) {
        if let Some(tree) = self.tree_cache.as_mut() {
            if tree.label_work.pending() {
                tree.label_work.wait_ready();
                self.poll_tree_labels();
            }
        }
    }

    pub(super) fn refresh_tree_search(&mut self) {
        if let Some(tree) = self.tree_cache.as_mut() {
            tree.state.query_changed();
        }
        if self.tree_search().is_some() && self.request_tree_labels() {
            self.refresh_tree_search_matches(true, None)
                .expect("interactive tree search cannot be cancelled");
        }
    }

    pub(in crate::tui) fn refresh_tree_search_matches(
        &mut self,
        preview: bool,
        permit: Option<&super::async_open::WorkerPermit>,
    ) -> Result<(), String> {
        if self.tree_search().is_none() {
            return Ok(());
        }
        if permit.is_some() {
            self.prepare_tree_labels(permit)?;
            let identity = self.tree_label_key();
            if let Some(tree) = self.tree_cache.as_mut() {
                tree.labels.mark_complete();
                tree.label_identity = identity;
                tree.labels_cover_all = false;
            }
        }
        // Take the search while the companion supplies its entry labels.
        let Some(search) = self
            .tree_cache
            .as_mut()
            .and_then(|tree| tree.state.search.take())
        else {
            return Ok(());
        };
        let Some(tree) = self.tree_cache.as_mut() else {
            return Ok(());
        };
        let mut search = search;
        let entries = DocumentTreeLabels {
            tree,
            outline: &self.outline,
        };
        let range = tree.range_start..tree.range_end;
        if let Some(permit) = permit {
            search.refresh_checked(&entries, range, tree.cursor, false, || permit.check())?;
        } else {
            search.refresh(&entries, range, tree.cursor, false);
        }
        tree.state.search = Some(search);
        self.publish_tree_search(preview, false);
        Ok(())
    }
    /// Complete a query using its prepared matches and the shared jump rule.
    pub(in crate::tui) fn publish_tree_search(&mut self, preview: bool, select_origin: bool) {
        let Some(tree) = self.tree_cache.as_mut() else {
            return;
        };
        let cursor = tree.cursor;
        let Some(search) = tree.state.search.as_mut() else {
            return;
        };
        if select_origin {
            search.select_from_origin(cursor, false);
        }
        let row = search.matches.get(search.selected).copied();
        tree.state.query_ready();
        if preview {
            if let Some(row) = row {
                self.select_tree_match(row);
            }
        }
    }
}

impl App {
    pub(super) fn tree_search_step(&mut self, amount: isize, wrap: bool) {
        if self
            .tree_cache
            .as_ref()
            .is_some_and(|tree| !tree.state.search_ready())
        {
            return;
        }
        let Some(search) = self.tree_search_mut() else {
            return;
        };
        search.step(amount, wrap);
        if let Some(row) = search.matches.get(search.selected).copied() {
            self.select_tree_match(row);
        }
    }

    pub(super) fn tree_search_endpoint(&mut self, last: bool) {
        if self
            .tree_cache
            .as_ref()
            .is_some_and(|tree| !tree.state.search_ready())
        {
            return;
        }
        let Some(search) = self.tree_search_mut() else {
            return;
        };
        if !search.select_endpoint(last) {
            return;
        }
        if let Some(row) = search.matches.get(search.selected).copied() {
            self.select_tree_match(row);
        }
    }
}

impl App {
    /// A tree search match, selected and placed by the shared jump rule.
    pub(super) fn select_tree_match(&mut self, row: usize) {
        if let Some(mut window) = self.tree_window() {
            window.tree.cursor = row;
            window.place_jump();
        }
        self.prepare_tree_rows();
    }
}

impl App {
    #[cfg(test)]
    pub(super) fn tree_search_key(&mut self, key: KeyEvent) -> bool {
        match self.tree_search_mut().unwrap().key(key, false) {
            SearchAction::Cancel => {
                if let Some(search) = self.take_tree_search() {
                    let tree = self.tree_cache.as_mut().unwrap();
                    tree.cursor = search.origin_cursor;
                    tree.top = search.origin_top;
                }
            }
            SearchAction::Accept => {
                if self
                    .tree_cache
                    .as_ref()
                    .is_some_and(|tree| tree.state.search_ready())
                {
                    self.set_tree_search(None);
                }
            }
            SearchAction::Step(amount, wrap) => self.tree_search_step(amount, wrap),
            SearchAction::Endpoint(last) => self.tree_search_endpoint(last),
            SearchAction::Changed => self.refresh_tree_search(),
            SearchAction::Recenter | SearchAction::None => {}
        }
        false
    }

    pub(in crate::tui) fn tree_search_input_command(
        &mut self,
        command: Option<crate::tui::keymap::Command>,
        key: Option<crossterm::event::KeyEvent>,
    ) -> bool {
        let Some(tree) = self.tree_window() else {
            return false;
        };
        let page_step = crate::tui::half_page(tree.height) as isize;
        let Some(action) = crate::tui::search_ui::interpret_search_command(
            command,
            key,
            page_step,
            crate::tui::search_ui::SearchTabAction::Ignore,
        ) else {
            return false;
        };
        crate::tui::interaction_context::implementation(
            crate::tui::keymap::Mode::TreeSearch.name(),
        );
        match action {
            crate::tui::search_ui::SearchKeyAction::Cancel => {
                if let Some(search) = self.take_tree_search() {
                    let tree = self.tree_cache.as_mut().unwrap();
                    tree.cursor = search.origin_cursor;
                    tree.top = search.origin_top;
                }
            }
            crate::tui::search_ui::SearchKeyAction::Accept => {
                if self
                    .tree_cache
                    .as_ref()
                    .is_some_and(|tree| tree.state.search_ready())
                {
                    self.set_tree_search(None);
                }
            }
            crate::tui::search_ui::SearchKeyAction::Direction(direction) => {
                if let Some(search) = self.tree_search_mut() {
                    search.direction = direction as isize;
                }
                self.tree_search_step(direction as isize, false);
            }
            crate::tui::search_ui::SearchKeyAction::Endpoint(last) => {
                self.tree_search_endpoint(last)
            }
            crate::tui::search_ui::SearchKeyAction::Step { amount, wrap } => {
                self.tree_search_step(amount, wrap)
            }
            crate::tui::search_ui::SearchKeyAction::Page(amount) => {
                self.tree_search_step(amount, false)
            }
            crate::tui::search_ui::SearchKeyAction::Edit => {
                if let Some(key) = key {
                    if self.tree_search_mut().is_some_and(|search| {
                        crate::tui::search_ui::edit_query(
                            &mut search.query,
                            &mut search.input_cursor,
                            key,
                        ) == crate::tui::search_ui::QueryEdit::Changed
                    }) {
                        self.refresh_tree_search();
                    }
                }
            }
            crate::tui::search_ui::SearchKeyAction::EditCommand(_) => {
                let changed = self.tree_search_mut().is_some_and(|search| {
                    crate::tui::search_ui::edit_search_query(
                        &mut search.query,
                        &mut search.input_cursor,
                        command,
                        key,
                    ) == crate::tui::search_ui::QueryEdit::Changed
                });
                if changed {
                    self.refresh_tree_search();
                }
            }
            crate::tui::search_ui::SearchKeyAction::Recenter => {
                if let Some(mut tree) = self.tree_window() {
                    tree.recenter();
                }
            }
            crate::tui::search_ui::SearchKeyAction::Complete
            | crate::tui::search_ui::SearchKeyAction::Ignore => {}
        }
        window::synchronize_companion(self);
        true
    }
}

impl App {
    #[cfg(test)]
    pub(super) fn tree_key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        if let Some(tree) = self.tree_cache.as_mut() {
            tree.last_click = None;
        }
        if self.tree_search().is_some() {
            return self.tree_search_key(key);
        }
        if key.modifiers.is_empty() && key.code == KeyCode::Char('b') {
            if self.pop_mark() {
                self.pulse_current_line();
            }
            return false;
        }
        if matches!(
            key.code,
            KeyCode::Char('/') | KeyCode::Char('s') | KeyCode::Char('r')
        ) && (key.modifiers.is_empty() && key.code == KeyCode::Char('/')
            || key.modifiers == KeyModifiers::CONTROL)
        {
            self.start_tree_search(key.code == KeyCode::Char('r'));
            return false;
        }
        if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Char('/') {
            return true;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('g') {
            self.cancel_tree();
            return false;
        }
        if key.code == KeyCode::Esc {
            self.cancel_tree();
            return false;
        }
        if key.modifiers.is_empty() && matches!(key.code, KeyCode::Char('t') | KeyCode::Enter) {
            self.exit_tree();
            return false;
        }
        let Some(mut tree) = self.tree_window() else {
            return false;
        };
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('l') {
            tree.recenter();
            return false;
        }
        if !(key.modifiers.is_empty()
            || key.code == KeyCode::Char('G') && key.modifiers == KeyModifiers::SHIFT)
        {
            return false;
        }
        tree.tree.recenter.reset();
        let motion = match key.code {
            KeyCode::Char('q') => return true,
            KeyCode::Char('k') => Move::Lines(1),
            KeyCode::Char('j') => Move::Lines(-1),
            KeyCode::Char('l') | KeyCode::Char('n') => {
                tree.sibling_entry(true);
                return false;
            }
            KeyCode::Char('h') | KeyCode::Char('p') => {
                tree.sibling_entry(false);
                return false;
            }
            KeyCode::Char('u') => {
                tree.up_entry();
                return false;
            }
            KeyCode::Home => Move::Start,
            KeyCode::Char('G') | KeyCode::End => Move::End,
            code => match scroll_key_move(code) {
                Some(motion) => motion,
                None => return false,
            },
        };
        tree.apply_move(motion);
        false
    }
}

impl App {
    #[cfg(test)]
    pub(super) fn tree_mouse(&mut self, mouse: MouseEvent) -> bool {
        let layout = self.frame_layout().focused(true);
        self.tree_mouse_in(
            mouse,
            layout.body_input(window::MouseTarget::Companion(layout.window)),
        )
    }

    pub(super) fn tree_mouse_in(
        &mut self,
        mouse: MouseEvent,
        body: Option<window::InputRegion>,
    ) -> bool {
        if let Some(direction) = wheel_direction(mouse.kind) {
            if let Some(tree) = self.tree_cache.as_mut() {
                tree.last_click = None;
            }
            return match self.tree_window() {
                Some(mut tree) => {
                    tree.scroll(direction);
                    true
                }
                None => false,
            };
        }
        let Some(tree) = self.tree_cache.as_mut() else {
            return false;
        };
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left)
                if body.is_some_and(|body| {
                    body.contains(mouse.column as usize, mouse.row as usize)
                }) =>
            {
                let end = tree.range_end;
                if tree.state.click(
                    (mouse.column as usize, mouse.row as usize),
                    TreeViewport {
                        body_start: body.unwrap().origin.1,
                        height: body.unwrap().visible.y + body.unwrap().visible.height
                            - body.unwrap().origin.1,
                        width: body.unwrap().visible.width,
                    },
                    end,
                    Instant::now(),
                    true,
                ) {
                    self.exit_tree_with_selection(true);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(tree) = self.tree_cache.as_mut() {
                    tree.last_click = None;
                }
                return false;
            }
            _ => return false,
        }
        true
    }
}

pub(super) fn clip_outline_path(path: &str, max_width: usize) -> String {
    let width: usize = path.chars().map(|ch| ch.width().unwrap_or(0)).sum();
    if width <= max_width {
        return path.to_owned();
    }
    if max_width <= 2 {
        return "…".to_owned();
    }
    let mut suffix = Vec::new();
    let mut used = 0;
    for ch in path.chars().rev() {
        let char_width = ch.width().unwrap_or(0);
        if used + char_width > max_width - 2 {
            break;
        }
        suffix.push(ch);
        used += char_width;
    }
    format!("… {}", suffix.into_iter().rev().collect::<String>())
}

pub(super) fn colored_outline_path(item: &OutlineItem, max_width: usize) -> String {
    if item.preamble {
        let label = clip_outline_path(&item.path, max_width);
        let mut out =
            String::with_capacity(faces::OUTLINE_FRONT_MATTER.ansi.len() + label.len() + 4);
        outline_tree::write_preamble(&label, &mut out);
        return out;
    }
    let path = item
        .short_segments()
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join(" / ");
    let clipped = clip_outline_path(&path, max_width);
    let suffix = clipped.strip_prefix("… ").unwrap_or(&clipped);
    if !path.ends_with(suffix) {
        return format!("{}{clipped}\x1b[0m", faces::OUTLINE_PATH);
    }
    let start = path.len().saturating_sub(suffix.len());
    let mut out = String::new();
    if start > 0 {
        out.push_str(faces::OUTLINE_PATH.ansi);
        out.push_str("… \x1b[0m");
    }
    let mut offset = 0;
    for (index, (level, text)) in item.short_segments().iter().enumerate() {
        if index > 0 {
            let separator = " / ";
            if offset + separator.len() > start {
                let from = start.saturating_sub(offset);
                out.push_str(faces::OUTLINE_PATH.ansi);
                out.push_str(&separator[from..]);
                out.push_str("\x1b[0m");
            }
            offset += separator.len();
        }
        if offset + text.len() > start {
            let from = start.saturating_sub(offset);
            out.push_str(heading_style(*level, false));
            out.push_str(&text[from..]);
            out.push_str("\x1b[0m");
        }
        offset += text.len();
    }
    out
}

#[cfg(test)]
mod tests;
