//! Document window facade and its separately grouped buffer interpretation.
//! Resource/prepared facts are shared; point and render state remain window-local.

use super::*;
use crate::document::index::DocumentFacts;
use crate::document::literals::Literals;
use crate::faces;
use crate::retained::RetainedCache;
use crate::retirement::Retired;

mod adoption;
pub(in crate::tui) mod chrome;
mod diagnostics;
mod highlighting;
mod interpretation;
mod paint;
pub(in crate::tui) mod position;
mod projection;
pub(in crate::tui) mod reload;
mod search;
pub(in crate::tui) mod search_transfer;
mod search_worker;
mod shared;
#[cfg(test)]
mod tests;
pub(in crate::tui) mod viewport_preview;
use interpretation::DocumentInterpretation;
pub(in crate::tui) use projection::RenderKey;

/// One immutable document render, shared by the windows that show it and
/// by the buffer's retained renders; the last owner retires it on a worker.
pub(in crate::tui) type SharedRender = Arc<Retired<RenderOutput>>;
/// The buffer interpretation's retained renders: the current and previous
/// render keys, so a window returning to a width adopts its rows.
pub(in crate::tui) type RenderCache = RetainedCache<RenderKey, Retired<RenderOutput>>;
/// What another window of a buffer renders with besides the document: the
/// buffer's retained renders and its render settings.
pub(in crate::tui) struct RetainedFit {
    pub(in crate::tui) renders: Arc<Retired<RenderCache>>,
    pub(in crate::tui) fill_column: Option<usize>,
    pub(in crate::tui) title: Option<String>,
    #[cfg(test)]
    pub(in crate::tui) render_gate: Option<Arc<projection::RenderGate>>,
}
/// Renders retained per interpretation: current and previous.
const RETAINED_RENDERS: usize = 2;

/// A window's background render of its rows at the width its contents take
/// beside a summoned tree. The job is the window's: dropping it, when the
/// window closes or its view is replaced, cancels it.
pub(in crate::tui) enum TreeWidthRender {
    /// The window has not settled since it opened or was resized.
    Waiting,
    /// Decided: the job that renders the tree width, or none when nothing
    /// was needed (the tree is shown, does not fit, or is already rendered).
    Settled {
        /// Held for its drop, which cancels the job.
        _job: Option<crate::worker::WorkerJob<()>>,
    },
}

/// An empty render for a window that has not laid out yet.
pub(in crate::tui) fn empty_render() -> SharedRender {
    Arc::new(Retired::new(RenderOutput::default()))
}

/// A queued change carries its planning baseline, rather than granting a
/// window's complete fold snapshot authority over peer edits.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct StagePlan {
    pub(super) show_drawers: bool,
    before_drawers: bool,
    before: Folds,
    pub(super) folded: Folds,
    pub(super) landing: Option<usize>,
    search_edit: bool,
}
impl App {
    pub(in crate::tui) fn plan_stage(
        &self,
        change: (bool, Folds, Option<usize>),
        search_edit: bool,
    ) -> StagePlan {
        StagePlan {
            show_drawers: change.0,
            before_drawers: self.show_drawers,
            before: self.folded.clone(),
            folded: change.1,
            landing: change.2,
            search_edit,
        }
    }
    pub(in crate::tui) fn resolve_stage_plan(&mut self, plan: &StagePlan) -> (bool, Folds) {
        self.refresh_buffer_state();
        let mut folded = self.folded.clone();
        if plan.search_edit {
            if let Some(search) = self.search() {
                search.fold_undo.apply(&mut folded, self.source_byte_base);
            }
        } else {
            super::fold_state::merge_edits(&mut folded, &plan.before, &plan.folded, 0);
        }
        let drawers = if plan.show_drawers != plan.before_drawers {
            plan.show_drawers
        } else {
            self.show_drawers
        };
        (drawers, folded)
    }
    pub(in crate::tui) fn apply_stage_plan(&mut self, plan: &StagePlan) {
        let (drawers, folded) = self.resolve_stage_plan(plan);
        self.stage_show_drawers(drawers);
        self.folded = folded;
    }
}

pub(super) struct App {
    pub(super) load_context: Option<std::sync::Arc<super::keymap::registry::Registry>>,
    /// Session defaults used by lazily created auxiliary source previews.
    pub(super) source_layout: super::line_wrap::Defaults,
    pub(super) buffer: DocumentInterpretation,
    pub(super) entries: Option<super::entry_view::EntryWindow>,
    /// Window-local companion owner; providers remain provisional until close.
    pub(super) link_preview: Option<Box<super::link_preview::Companion>>,
    /// Immutable space intent carried into projection preparation.
    pub(super) link_preview_space: window::LinkPreviewSpace,
    pub(super) link_preview_covered: bool,
    pub(super) link_preview_min_columns: usize,
    pub(super) frame_id: super::window::FrameId,
    pub(super) window_id: window::WindowId,
    // Projection text and maps describe this window, including partial loads.
    pub(super) source: crate::resource::SharedText,
    pub(super) literals: Literals,
    pub(super) source_byte_base: usize,
    /// The window currently holds a bounded prefix of the whole document.
    pub(super) partial_render: bool,
    /// A view requested the owning buffer's complete projection.
    pub(super) full_stage_demand: bool,
    pub(super) facts: Arc<DocumentFacts>,
    pub(super) outline: Arc<Vec<OutlineItem>>,
    pub(super) source_line_base: usize,
    pub(super) total_source_lines: usize,
    pub(super) outline_generation: u64,
    // Fold snapshots are render inputs; canonical whole-document state is shared.
    pub(super) folded: Folds,
    pub(super) show_drawers: bool,
    fold_snapshot: Folds,
    drawer_snapshot: bool,
    fold_generation: u64,
    fold_range: std::ops::Range<usize>,
    /// The window's renderer, whose arenas every relayout reuses.
    pub(super) renderer: crate::render::PositionRenderer,
    /// Immutable rows, shared with the buffer's retained renders.
    pub(super) view: SharedRender,
    /// The inputs `view` was rendered from, when this window rendered it or
    /// adopted it from the buffer's retained renders.
    pub(super) view_key: Option<RenderKey>,
    /// The background render of the rows this window shows once its tree is
    /// summoned beside it ([`App::prepare_tree_width`]).
    pub(super) tree_width: TreeWidthRender,
    /// Whether the last relayout fell back at a construct and `*log*` has
    /// not been told (see `take_render_fallback`).
    pub(super) fallback_unreported: bool,
    /// The theme generation `view` and everything drawn from it were
    /// styled with; a theme swap renders them again (see `restyle`).
    pub(super) theme_generation: u64,
    pub(super) highlighted_code: Vec<Option<CodeHighlightCache>>,
    pub(super) code_work: highlighting::CodeWorkset,
    /// Changes whenever highlighted code rows are installed or released, so
    /// a frame never keeps rows painted from older highlighting (C755).
    pub(super) paint_revision: u64,
    pub(super) full_view: RenderOutput,
    pub(super) full_plain_lines: Vec<String>,
    /// The rows of `full_plain_lines` the last reveal's query matched.
    pub(super) full_matches: Option<MatchedRows>,
    /// The rows of `plain_lines` the last search scan's query matched, and
    /// the content range it scanned.
    pub(super) layout_matches: Option<((usize, usize), MatchedRows)>,
    pub(super) hovered_link: Option<(usize, usize, usize)>,
    /// Last exact point considered by the shared automatic action preview.
    /// Retained across dismissal so stationary point cannot reopen a companion.
    pub(super) action_preview_point: Option<crate::document::PreparedPosition>,
    pub(super) action_selection: Option<std::sync::Arc<super::prepared_action::Selection>>,
    /// Where point lands when this window's generated text is next made
    /// again: the start of this action in the new text. A command that
    /// reorders the rows a generated buffer shows sets it, so point follows
    /// the row it moved. The refresh that captures it takes it; one set
    /// while that refresh runs passes to the text it installs.
    pub(super) generated_point: Option<crate::document::actions::ActionId>,
    /// Last window-local pointer used to resolve a contents link hover.
    pub(super) hover_pointer: Option<MouseEvent>,
    pub(super) echo_message: Option<Echo>,
    /// The window's header line over this buffer's outline.
    pub(super) header: HeaderLine,
    pub(super) layout_cache: window::LayoutCache<window::LayoutKey>,
    /// The window's modeline, kept between frames.
    pub(super) modeline: ModelineCache,
    /// The buffer-local minor modes' lighter the modeline shows after the
    /// mode name (`Survey 3/51`).
    pub(super) buffer_lighter: super::survey::Lighter,
    pub(super) cursor: usize,
    pub(super) current_line_highlight: CurrentLineHighlight,
    /// Persistent canonical source point; cursor is only its projection hint.
    pub(super) point: Option<crate::document::PreparedPosition>,
    pub(super) visual_point: Option<super::motion::VisualPoint>,
    pub(super) cursor_visibility: super::cursor_visibility::CursorVisibility,
    pub(super) top: usize,
    pub(super) link_landing: Option<Mark>,
    pub(super) link_flash: Option<LinkPulse>,
    /// Contents interaction state; tree visibility is a layout fact.
    pub(super) mode: ViewMode,
    pub(super) tree_visible: bool,
    pub(super) pointer_tree: Option<bool>,
    pub(super) companion_preview: bool,
    pub(super) rendered_width: usize,
    pub(super) rendered_height: usize,
    pub(super) paragraph_layout: crate::render::ParagraphLayout,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) recenter: RecenterCycle,
    pub(super) loading: Option<(usize, usize)>,
    pub(super) viewport_preview: Option<ViewportPreview>,
    pub(super) pending_view: Option<(bool, Folds)>,
    /// Landing retained without moving point on the old projection when a
    /// bounded viewport preview cannot represent the staged change.
    pub(super) stage_landing: Option<usize>,
    /// Set while the stage in flight (`pending_view`) carries the fold state
    /// of a line search; see [`App::refresh_search`].
    pub(super) search_stage: Option<SearchStage>,
    pub(super) search_work_generation: u64,
    pub(super) search_work: Option<Box<super::search_worker::SearchWork<search_worker::Source>>>,
    /// A search key's fold change for the loop to stage in the background
    /// once no input waits ([`run_search_stage`]).
    pub(super) stage_start: Option<StagePlan>,
    /// A search key superseded or ended the stage in flight: the loop drops it.
    pub(super) stage_drop: bool,
    /// Whole-document layouts made on this thread, for tests.
    #[cfg(test)]
    pub(super) reflows: usize,
    #[cfg(test)]
    pub(super) render_gate: Option<Arc<projection::RenderGate>>,
    pub(super) tree_cache: Option<TreeOutline>,
    /// The tree companion's width as the window's divider drag left it.
    pub(super) tree_share: Option<window::TreeShare>,
    pub(super) picker_rows: Option<usize>,
    pub(super) picker_contents_only: bool,
    pub(super) narrowed_to: Option<usize>,
    pub(super) narrow_range: Option<(usize, usize)>,
    pub(super) prefetch_top: usize,
    pub(super) prefetch_direction: isize,
    pub(super) prefetch_cursor: usize,
}

impl App {
    /// Test construction under an empty session catalog.
    #[cfg(test)]
    pub(super) fn from_document(
        source: &OutlineDocument,
        path: &Path,
        width: usize,
        height: usize,
    ) -> Self {
        Self::from_document_in(
            source,
            path,
            width,
            height,
            &crate::test_fixtures::catalog(),
        )
    }
    /// `catalog` is the session catalog the new runtime keeps.
    pub(super) fn from_document_in(
        source: &OutlineDocument,
        path: &Path,
        width: usize,
        height: usize,
        catalog: &Arc<pere_core::mode::Catalog>,
    ) -> Self {
        Self::from_document_with_runtime(
            source,
            path,
            width,
            height,
            source.mode().create_runtime(path, catalog),
        )
    }
    pub(in crate::tui) fn from_document_with_runtime(
        source: &OutlineDocument,
        path: &Path,
        width: usize,
        height: usize,
        runtime: crate::mode::runtime::Runtime,
    ) -> Self {
        Self::from_document_with_preview(source, path, width, height, runtime, None)
    }

    pub(in crate::tui) fn from_document_with_preview(
        source: &OutlineDocument,
        path: &Path,
        width: usize,
        height: usize,
        runtime: crate::mode::runtime::Runtime,
        picker: Option<super::buffer::PickerRows>,
    ) -> Self {
        let _stage = crate::event_trace::startup_stage("document view construction and styling");
        runtime.initialize(source.resource());
        let whole = source.len() == source.body_text().len();
        let startup = if whole {
            source.startup_visibility().clone()
        } else {
            source.mode().startup_visibility(source)
        };
        let mut app = Self::with_literals_and_preview(
            source.clone(),
            runtime,
            path,
            width,
            height,
            startup.show_drawers,
            startup.folds,
            picker,
        );
        // The render is already bound to the whole preparation at the
        // section's canonical base (`literal_shell`).
        app.buffer.document = source.whole();
        let canonical = if whole {
            source.startup_visibility().clone()
        } else {
            source
                .mode()
                .startup_visibility(app.buffer.prepared_document())
        };
        app.buffer.shared =
            shared::SharedDocumentState::new(canonical.folds, canonical.show_drawers);
        app
    }

    pub(in crate::tui) fn from_prepared(
        prepared: &crate::document::Prepared,
        path: &Path,
        width: usize,
        height: usize,
    ) -> Self {
        Self::from_document_with_runtime(
            &prepared.document,
            path,
            width,
            height,
            prepared.runtime.clone(),
        )
    }
    #[cfg(test)]
    pub(super) fn new(source: &str, path: &Path, width: usize, height: usize) -> Self {
        let prepared = OutlineDocument::prepare_resource(
            mode_for(path),
            crate::resource::ResourceData::from_file(source.as_bytes().to_vec(), None, path),
            path,
            crate::document::Escapes::Dropped,
            &crate::test_fixtures::catalog(),
        )
        .expect("static document preparation");
        Self::from_prepared(&prepared, path, width, height).with_test_session()
    }
    #[cfg(test)]
    pub(in crate::tui) fn with_test_session(mut self) -> Self {
        self.configure_registry(Arc::new(super::keymap::registry::Registry::default()));
        self
    }
    #[cfg(test)]
    pub(in crate::tui) fn from_test_document(
        document: &OutlineDocument,
        path: &Path,
        width: usize,
        height: usize,
    ) -> Self {
        Self::from_document(document, path, width, height).with_test_session()
    }
    pub(super) fn placeholder(
        path: &Path,
        width: usize,
        height: usize,
        catalog: &Arc<pere_core::mode::Catalog>,
    ) -> Self {
        let document = OutlineDocument::from_projection(
            catalog.fallback(),
            crate::document::Projection::plain(std::borrow::Cow::Borrowed("")),
        )
        .expect("empty projection has no source mappings");
        Self::from_document_in(&document, path, width, height, catalog)
    }

    /// Show this window's view of a disk file under `visit`, the raw spelling
    /// its window visits (window plan, =decision-resource-alias-identity=).
    /// The view's own path is the window's spelling;
    /// the prepared document, its origins and folds stay shared.
    pub(in crate::tui) fn visit_as(&mut self, visit: &Path) {
        if self.entries.is_some()
            || self.buffer.resource().identity.is_none()
            || self.buffer.path.as_os_str() == visit.as_os_str()
        {
            return;
        }
        // The label stays: the shared formatter names a file by its resolved
        // path, so every spelling's label is the same, and recomputing it
        // would probe the filesystem here. The modeline's path segments name
        // the spelling ([`modeline::spelling`]).
        self.buffer.path = visit.to_owned();
    }

    /// The spelling the modeline's path segments name.
    pub(in crate::tui) fn modeline_spelling(&self) -> Option<&Path> {
        modeline::spelling(self.buffer.path(), self.buffer.resource())
            .filter(|path| path.is_absolute())
    }

    /// Label the buffer as `revision` of its file, as the source view does.
    pub(super) fn set_revision(&mut self, revision: Option<&str>) {
        if revision.is_some() {
            self.buffer.set_path_label(modeline::resource_label(
                self.buffer.major_mode(),
                self.buffer.path(),
                revision,
                self.buffer.resource(),
            ));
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
            // Prepared as a projection, so it gets its generated text.
            OutlineDocument::from_projection(
                major_mode,
                crate::document::Projection::plain(source.into()),
            )
            .expect("valid test projection"),
            major_mode.create_runtime(path, &crate::test_fixtures::catalog()),
            path,
            width,
            height,
            show_drawers,
            folded,
        )
    }

    /// A view of `source`, text `major_mode` has already prepared, and the
    /// spans of it the projection marked literal.
    #[cfg(test)]
    pub(super) fn with_literals(
        document: OutlineDocument,
        runtime: crate::mode::runtime::Runtime,
        path: &Path,
        width: usize,
        height: usize,
        show_drawers: bool,
        folded: Folds,
    ) -> Self {
        Self::with_literals_and_preview(
            document,
            runtime,
            path,
            width,
            height,
            show_drawers,
            folded,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)] // The preview option shares the existing construction inputs.
    fn with_literals_and_preview(
        document: OutlineDocument,
        runtime: crate::mode::runtime::Runtime,
        path: &Path,
        width: usize,
        height: usize,
        show_drawers: bool,
        folded: Folds,
        picker: Option<super::buffer::PickerRows>,
    ) -> Self {
        let mut app =
            Self::literal_shell(document, runtime, path, width, height, show_drawers, folded);
        if let Some(picker) = picker {
            super::buffer::PickerPanel::set_picker(&mut app, Some(picker));
            app.reflow_preview(width, height);
        } else {
            app.reflow(width, height);
        }
        app.start_on_first_row();
        app
    }

    /// [`Self::with_literals`] fitting another window of a buffer to new
    /// geometry: it renders with that buffer's fill column and title, and
    /// adopts the buffer's retained render of the same key, or renders and
    /// retains one.
    pub(super) fn with_retained_literals(
        document: OutlineDocument,
        runtime: crate::mode::runtime::Runtime,
        path: &Path,
        (width, height): (usize, usize),
        (show_drawers, folded): (bool, Folds),
        buffer: RetainedFit,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<Self, String> {
        let mut app = Self::retained_shell(
            document,
            runtime,
            path,
            (width, height),
            (show_drawers, folded),
            buffer,
        );
        app.prepare_retained_render(width, height, permit)?;
        app.start_on_first_row();
        Ok(app)
    }

    /// The unrendered window [`Self::with_retained_literals`] lays out.
    pub(super) fn retained_shell(
        document: OutlineDocument,
        runtime: crate::mode::runtime::Runtime,
        path: &Path,
        (width, height): (usize, usize),
        (show_drawers, folded): (bool, Folds),
        buffer: RetainedFit,
    ) -> Self {
        let mut app = Self::literal_shell(
            document,
            runtime,
            path,
            width,
            height,
            show_drawers,
            folded.clone(),
        );
        app.buffer.shared =
            shared::SharedDocumentState::with_fill_column(folded, show_drawers, buffer.fill_column);
        // Synchronize from that state before rendering, as an attached view does.
        app.fold_generation = u64::MAX;
        app.buffer.set_title(buffer.title);
        app.buffer.renders = buffer.renders;
        #[cfg(test)]
        {
            app.render_gate = buffer.render_gate;
        }
        app
    }

    /// Worker preparation fills the final projection after calculating folds.
    pub(super) fn prepare_literal_shell(
        document: OutlineDocument,
        runtime: crate::mode::runtime::Runtime,
        path: &Path,
        size: (usize, usize),
        show_drawers: bool,
        folded: Folds,
        permit: &crate::worker::WorkerPermit,
    ) -> Result<Self, String> {
        permit.check()?;
        Ok(Self::literal_shell(
            document,
            runtime,
            path,
            size.0,
            size.1,
            show_drawers,
            folded,
        ))
    }

    fn literal_shell(
        document: OutlineDocument,
        runtime: crate::mode::runtime::Runtime,
        path: &Path,
        width: usize,
        height: usize,
        show_drawers: bool,
        folded: Folds,
    ) -> Self {
        let range = document.canonical_range();
        let outline = Arc::new(prepared_outline_items(
            &document,
            range.clone(),
            show_drawers,
            true,
        ));
        let source = document.text_view();
        let resource = document.resource().clone();
        let facts = document.facts();
        let literals = document.literals().clone();
        let major_mode = document.mode();
        let modified = resource.modified;
        let buffer_modes = super::keymap::BufferModeDefaults::of(major_mode, resource.text().ok());
        Self {
            load_context: None,
            source_layout: super::line_wrap::Defaults::default(),
            entries: None,
            link_preview: None,
            link_preview_space: window::LinkPreviewSpace::Disabled,
            link_preview_covered: false,
            link_preview_min_columns: 40,
            frame_id: window::FrameId(0),
            window_id: window::WindowId::FIRST,
            buffer: DocumentInterpretation {
                runtime,
                document: document.whole(),
                resource,
                major_mode,
                path: path.to_owned(),
                path_label: modeline::resource_label(major_mode, path, None, document.resource()),
                modified_label: modified.map(|modified| {
                    format_modified_label(&local_time::at(modified), &local_time::now())
                }),
                title: document_title(&source),
                buffer_modes,
                shared: shared::SharedDocumentState::new(folded.clone(), show_drawers),
                marks: super::mark_ring::MarkRing::default(),
                renders: RenderCache::with_capacity(RETAINED_RENDERS),
            },
            folded: folded.clone(),
            show_drawers,
            fold_snapshot: folded,
            drawer_snapshot: show_drawers,
            fold_generation: 0,
            fold_range: 0..source.len(),
            source: source.clone(),
            literals,
            source_byte_base: range.start,
            partial_render: false,
            full_stage_demand: false,
            facts,
            outline,
            source_line_base: 0,
            total_source_lines: source.lines().count(),
            outline_generation: 0,
            renderer: crate::render::PositionRenderer::default(),
            view: empty_render(),
            view_key: None,
            tree_width: TreeWidthRender::Waiting,
            fallback_unreported: false,
            theme_generation: faces::generation(),
            paint_revision: 0,
            highlighted_code: Vec::new(),
            code_work: Default::default(),
            full_view: RenderOutput::default(),
            full_plain_lines: Vec::new(),
            full_matches: None,
            layout_matches: None,
            hovered_link: None,
            action_preview_point: None,
            action_selection: None,
            generated_point: None,
            hover_pointer: None,
            echo_message: None,
            header: HeaderLine::default(),
            layout_cache: Default::default(),
            modeline: ModelineCache::default(),
            cursor: 0,
            current_line_highlight: CurrentLineHighlight::new(CurrentLineOptions::DOCUMENT),
            point: None,
            visual_point: None,
            cursor_visibility: Default::default(),
            top: 0,
            link_landing: None,
            link_flash: None,
            mode: ViewMode::Contents,
            tree_visible: false,
            pointer_tree: None,
            companion_preview: false,
            rendered_width: 0,
            rendered_height: 0,
            paragraph_layout: crate::render::ParagraphLayout::for_document(&document),
            width,
            height,
            recenter: RecenterCycle::default(),
            loading: None,
            viewport_preview: None,
            pending_view: None,
            stage_landing: None,
            search_stage: None,
            search_work: None,
            search_work_generation: 0,
            stage_start: None,
            stage_drop: false,
            #[cfg(test)]
            reflows: 0,
            #[cfg(test)]
            render_gate: None,
            tree_cache: None,
            tree_share: None,
            picker_rows: None,
            picker_contents_only: true,
            narrowed_to: None,
            narrow_range: None,
            prefetch_top: usize::MAX,
            prefetch_direction: 1,
            prefetch_cursor: 0,
            buffer_lighter: Default::default(),
        }
    }

    /// A new window's point starts on the first row, as in Emacs: the
    /// metadata rows ([`crate::render::MetaRows`]) are ordinary text, so
    /// point there is a position like any other.
    fn start_on_first_row(&mut self) {
        if self.cursor == 0 && self.point.is_none() {
            self.set_point_row(0);
        }
    }
}

impl super::point_information::PointInformation for App {}
