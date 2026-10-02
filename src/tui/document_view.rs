//! The existing document-view aggregate and construction.
//! Ownership and parent adapters remain unchanged.

use super::*;

mod adoption;
mod paint;
mod projection;
mod search;

pub(super) struct App {
    pub(super) source: Arc<str>,
    /// The spans of `source` its projection marked literal.
    pub(super) literals: crate::document::Literals,
    pub(super) source_byte_base: usize,
    pub(super) source_line_offsets: Vec<usize>,
    pub(super) source_blocks: Vec<(usize, usize)>,
    /// The buffer's major mode, which prepared `source`.
    pub(super) major_mode: &'static MajorMode,
    pub(super) path: PathBuf,
    pub(super) path_label: String,
    pub(super) modified_label: Option<String>,
    /// The file's modification time when this buffer read it.
    pub(super) modified: Option<std::time::SystemTime>,
    pub(super) title: Option<String>,
    pub(super) folded: Folds,
    pub(super) outline: Vec<OutlineItem>,
    /// The window's renderer, whose arenas every relayout reuses.
    pub(super) renderer: crate::render::Renderer,
    pub(super) view: RenderOutput,
    /// Whether the last relayout fell back at a construct and `*log*` has
    /// not been told (see `take_render_fallback`).
    pub(super) fallback_unreported: bool,
    /// The theme generation `view` and everything drawn from it were
    /// styled with; a theme swap renders them again (see `restyle`).
    pub(super) theme_generation: u64,
    pub(super) highlighted_code: Vec<Option<CodeHighlightCache>>,
    pub(super) full_view: RenderOutput,
    pub(super) full_plain_lines: Vec<String>,
    /// The rows of `full_plain_lines` the last reveal's query matched.
    pub(super) full_matches: Option<MatchedRows>,
    /// The rows of `plain_lines` the last search scan's query matched, and
    /// the content range it scanned.
    pub(super) layout_matches: Option<((usize, usize), MatchedRows)>,
    pub(super) hovered_link: Option<(usize, usize, usize)>,
    pub(super) echo_message: Option<Echo>,
    /// The window's header line over this buffer's outline.
    pub(super) header: HeaderLine,
    /// The window's modeline, kept between frames.
    pub(super) modeline: ModelineCache,
    pub(super) cursor: usize,
    pub(super) current_line_highlight: CurrentLineHighlight,
    /// A clicked position for the editor: the point's mark line, then the
    /// source line and column under the click, which differ from the mark
    /// line on a row that joins several source lines.
    pub(super) point_column: Option<(usize, usize, usize)>,
    pub(super) top: usize,
    pub(super) marks: Vec<Mark>,
    pub(super) link_landing: Option<Mark>,
    pub(super) link_flash: Option<LinkPulse>,
    pub(super) source_line_base: usize,
    pub(super) total_source_lines: usize,
    /// Contents interaction state; tree visibility is a layout fact.
    pub(super) mode: ViewMode,
    pub(super) tree_visible: bool,
    pub(super) pointer_tree: Option<bool>,
    pub(super) companion_preview: bool,
    pub(super) rendered_width: usize,
    pub(super) rendered_height: usize,
    pub(super) show_drawers: bool,
    pub(super) paragraph_layout: crate::render::ParagraphLayout,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) recenter: RecenterCycle,
    pub(super) loading: Option<(usize, usize)>,
    pub(super) viewport_preview: Option<ViewportPreview>,
    pub(super) pending_view: Option<(bool, Folds)>,
    /// Set while the stage in flight (`pending_view`) carries the fold state
    /// of a line search; see [`App::refresh_search`].
    pub(super) search_stage: Option<SearchStage>,
    /// A search key's fold change for the loop to stage in the background
    /// once no input waits ([`run_search_stage`]).
    pub(super) stage_start: Option<(bool, Folds, Option<usize>)>,
    /// A search key superseded or ended the stage in flight: the loop drops it.
    pub(super) stage_drop: bool,
    /// Whole-document layouts made on this thread, for tests.
    #[cfg(test)]
    pub(super) reflows: usize,
    pub(super) tree_cache: Option<TreeOutline>,
    pub(super) outline_generation: u64,
    pub(super) picker_rows: Option<usize>,
    pub(super) picker_contents_only: bool,
    pub(super) narrowed_to: Option<usize>,
    pub(super) narrow_range: Option<(usize, usize)>,
    pub(super) prefetch_top: usize,
    pub(super) prefetch_direction: isize,
    pub(super) prefetch_cursor: usize,
    /// When the frame being held for code highlighting was first held;
    /// see `hold_for_code_highlighting`.
    pub(super) code_hold_since: Option<Instant>,
}

impl App {
    pub(super) fn from_document(
        source: &OutlineDocument<'_>,
        path: &Path,
        width: usize,
        height: usize,
    ) -> Self {
        let startup = source.mode().startup_visibility(source);
        Self::with_literals(
            source,
            source.literals().clone(),
            source.mode(),
            path,
            width,
            height,
            startup.show_drawers,
            startup.folds,
        )
    }

    pub(super) fn new(source: &str, path: &Path, width: usize, height: usize) -> Self {
        let document = OutlineDocument::from_source(mode_for(path), source, path);
        Self::from_document(&document, path, width, height)
    }

    /// Label the buffer as `revision` of its file, as the source view does.
    pub(super) fn set_revision(&mut self, revision: Option<&str>) {
        if revision.is_some() {
            self.path_label = buffer_label(self.major_mode, &self.path, revision);
        }
    }

    /// A view of `source`, text `major_mode` has already prepared with no
    /// literal spans, such as Org text or a generated buffer.
    #[cfg(test)]
    pub(super) fn new_with_view(
        source: &str,
        major_mode: &'static MajorMode,
        path: &Path,
        width: usize,
        height: usize,
        show_drawers: bool,
        folded: Folds,
    ) -> Self {
        Self::with_literals(
            source,
            crate::document::Literals::default(),
            major_mode,
            path,
            width,
            height,
            show_drawers,
            folded,
        )
    }

    /// A view of `source`, text `major_mode` has already prepared, and the
    /// spans of it the projection marked literal.
    #[allow(clippy::too_many_arguments)] // The view's text and its initial state.
    pub(super) fn with_literals(
        source: &str,
        literals: crate::document::Literals,
        major_mode: &'static MajorMode,
        path: &Path,
        width: usize,
        height: usize,
        show_drawers: bool,
        folded: Folds,
    ) -> Self {
        let outline = buffer_outline_items(source, show_drawers, major_mode, true);
        let line_offsets = source_line_offsets(source);
        let source_blocks = crate::org_scan::block_ranges(source);
        let modified = std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok();
        let mut app = Self {
            source: Arc::from(source),
            literals,
            source_byte_base: 0,
            source_line_offsets: line_offsets,
            source_blocks,
            major_mode,
            path: path.to_owned(),
            path_label: buffer_label(major_mode, path, None),
            modified_label: modified.map(|modified| {
                let local: DateTime<Local> = modified.into();
                format_modified_label(local, Local::now())
            }),
            modified,
            title: document_title(source),
            folded,
            outline,
            renderer: crate::render::Renderer::default(),
            view: RenderOutput::default(),
            fallback_unreported: false,
            theme_generation: faces::generation(),
            highlighted_code: Vec::new(),
            full_view: RenderOutput::default(),
            full_plain_lines: Vec::new(),
            full_matches: None,
            layout_matches: None,
            hovered_link: None,
            echo_message: None,
            header: HeaderLine::default(),
            modeline: ModelineCache::default(),
            cursor: 0,
            current_line_highlight: CurrentLineHighlight::new(CurrentLineOptions::DOCUMENT),
            point_column: None,
            top: 0,
            marks: Vec::new(),
            link_landing: None,
            link_flash: None,
            source_line_base: 0,
            total_source_lines: source.lines().count(),
            mode: ViewMode::Contents,
            tree_visible: false,
            pointer_tree: None,
            companion_preview: false,
            rendered_width: 0,
            rendered_height: 0,
            show_drawers,
            paragraph_layout: crate::render::ParagraphLayout::for_mode(major_mode),
            width,
            height,
            recenter: RecenterCycle::default(),
            loading: None,
            viewport_preview: None,
            pending_view: None,
            search_stage: None,
            stage_start: None,
            stage_drop: false,
            #[cfg(test)]
            reflows: 0,
            tree_cache: None,
            outline_generation: 0,
            picker_rows: None,
            picker_contents_only: true,
            narrowed_to: None,
            narrow_range: None,
            prefetch_top: usize::MAX,
            prefetch_direction: 1,
            prefetch_cursor: 0,
            code_hold_since: None,
        };
        app.reflow(width, height);
        app
    }
}
