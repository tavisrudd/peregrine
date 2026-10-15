//! Immutable source isearch producer and guarded preparation results.
use super::*;
use crate::tui::search_ui::{SearchOccurrence, SearchSession};
use crate::tui::search_worker::{Query, SearchCorpus, SearchSource};

#[derive(Clone)]
pub(super) struct Restore {
    pub layout: FoldLayout,
    pub mark: SourceMark,
}

pub(super) struct Capture {
    pub restore: Option<Restore>,
    active: bool,
    resource: Arc<crate::resource::ResourceData>,
    source: Arc<crate::resource::ResourceBytes>,
    identity: Arc<Vec<std::sync::atomic::AtomicU8>>,
    starts: Arc<Vec<usize>>,
    links: Arc<HashSet<usize>>,
    syntax: Option<&'static dyn crate::mode::CommentLinks>,
    runtime: crate::mode::runtime::Runtime,
    visibility: Arc<visibility::SourceVisibility>,
    outline: Arc<Vec<Symbol>>,
    counts: Arc<Vec<usize>>,
    wrapped: bool,
    range: std::ops::Range<usize>,
    frame: super::super::window::FrameId,
    window: super::super::window::WindowId,
    generation: u64,
    folds: u64,
    projection: u64,
    size: (usize, usize),
    zoom: Option<usize>,
    undo: super::super::fold_state::FoldUndo<()>,
    anchor: Option<crate::position::LiteralPosition>,
    query_anchor: Option<crate::position::LiteralPosition>,
}

pub(super) struct Corpus {
    resource: Arc<crate::resource::ResourceData>,
    source: Arc<crate::resource::ResourceBytes>,
    identity: Arc<Vec<std::sync::atomic::AtomicU8>>,
    starts: Arc<Vec<usize>>,
    links: Arc<HashSet<usize>>,
    syntax: Option<&'static dyn crate::mode::CommentLinks>,
    range: std::ops::Range<usize>,
    literal: Option<(usize, buffer::LiteralLine)>,
    error: Option<String>,
}

pub(super) struct Rows<'a> {
    corpus: &'a mut Corpus,
    permit: &'a WorkerPermit,
}

impl SearchCorpus for Corpus {
    type Rows<'a> = Rows<'a>;
    fn rows<'a>(&'a mut self, permit: &'a WorkerPermit) -> Rows<'a> {
        Rows {
            corpus: self,
            permit,
        }
    }
}

impl super::super::search_ui::SearchRows for Rows<'_> {
    type Producer<'a>
        = SourceSearchProducer<'a>
    where
        Self: 'a;
    fn row_range(&self) -> std::ops::Range<usize> {
        self.corpus.range.clone()
    }
    fn check(&mut self) -> Result<(), String> {
        self.permit.check()?;
        self.corpus.error.take().map_or(Ok(()), Err)
    }
    fn producer(&mut self, row: usize, _proof: bool) -> Option<SourceSearchProducer<'_>> {
        let corpus = &mut self.corpus;
        let start = *corpus.starts.get(row.checked_sub(1)?)?;
        let end = corpus
            .starts
            .get(row)
            .copied()
            .unwrap_or(corpus.source.len());
        let display = corpus
            .source
            .text()
            .ok()?
            .get(start..end)?
            .trim_end_matches(['\r', '\n']);
        let identity = Arc::ptr_eq(&corpus.resource.bytes, &corpus.source)
            && !corpus.links.contains(&row)
            && !display.contains('\t')
            && !display.chars().any(char::is_control);
        if let Some(fact) = corpus.identity.get(row - 1) {
            fact.store(
                if identity { 1 } else { 2 },
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        if identity {
            return Some(SourceSearchProducer {
                text: std::borrow::Cow::Borrowed(display),
                literal: None,
                resource: &corpus.resource,
                source_start: start,
                identity: true,
            });
        }
        if corpus.literal.as_ref().is_none_or(|(line, _)| *line != row) {
            let links = if corpus.links.contains(&row) {
                CommentLinks::parse_with_syntax(display, 0, corpus.syntax)
            } else {
                CommentLinks::default()
            };
            let styled = if links.is_empty() {
                std::borrow::Cow::Borrowed(display)
            } else {
                std::borrow::Cow::Owned(links.style(display))
            };
            let raw = corpus
                .resource
                .text()
                .ok()
                .and_then(|text| text.get(start..end))
                .unwrap_or("");
            match buffer::LiteralLine::project_source_for_slicing_checked(
                &styled,
                buffer::LiteralSource {
                    raw,
                    display,
                    hidden: &links.hidden,
                },
                || self.permit.check(),
            ) {
                Ok(literal) => corpus.literal = Some((row, literal)),
                Err(error) => {
                    corpus.error = Some(error);
                    return None;
                }
            }
        }
        let literal = &corpus.literal.as_ref()?.1;
        Some(SourceSearchProducer {
            text: std::borrow::Cow::Borrowed(&literal.plain),
            literal: Some(literal),
            resource: &corpus.resource,
            source_start: start,
            identity: false,
        })
    }
}

pub(super) struct Reveal {
    pub before_generation: u64,
    pub original: HashSet<usize>,
    pub folded: HashSet<usize>,
    pub snapshot: HashSet<usize>,
    pub canonical: Arc<HashSet<usize>>,
    pub markers: HashSet<usize>,
    pub visible: VisibleLines,
    pub undo: super::super::fold_state::FoldUndo<()>,
    pub zoom: Option<usize>,
}

pub(super) struct Publication {
    pub session: Option<SearchSession>,
    pub matches: Option<Vec<usize>>,
    pub anchors: Option<(
        crate::position::SnapshotPosition,
        crate::position::SnapshotPosition,
    )>,
    pub selected: Option<SearchOccurrence>,
    pub reveal: Option<Reveal>,
}

impl Capture {
    fn reveal(&self, line: usize, permit: &WorkerPermit) -> Result<Option<Reveal>, String> {
        let (generation, before) = self.visibility.snapshot(permit)?;
        let mut folded = before.clone();
        if let Some(restore) = &self.restore {
            restore.layout.undo.clone().undo(&mut folded, 0);
        } else {
            folded.retain(|index| {
                self.outline
                    .get(*index)
                    .is_none_or(|symbol| line <= symbol.line || line > symbol.end_line)
            });
        }
        if folded == before && self.restore.is_none() {
            return Ok(None);
        }
        permit.check()?;
        let mut undo = self.undo.clone();
        undo.record(&before, &folded, 0);
        let zoom = self
            .restore
            .as_ref()
            .map_or(self.zoom, |restore| restore.layout.zoom);
        let mut visible = VisibleLines::rebuild(self.starts.len(), &self.outline, &folded, zoom);
        if self.wrapped && self.counts.len() == self.starts.len() {
            visible.project_counts(&self.counts);
        }
        let markers = folded
            .iter()
            .filter_map(|index| self.outline.get(*index).map(|symbol| symbol.line))
            .collect();
        permit.check()?;
        Ok(Some(Reveal {
            before_generation: generation,
            original: before,
            snapshot: folded.clone(),
            canonical: Arc::new(folded.clone()),
            folded,
            markers,
            visible,
            undo,
            zoom,
        }))
    }
    pub(super) fn generation_matches(&self, view: &SourceView) -> bool {
        self.generation == view.search_generation && self.active == view.search().is_some()
    }
    pub(super) fn current(&self, view: &SourceView) -> bool {
        self.generation == view.search_generation
            && self.active == view.search().is_some()
            && Arc::ptr_eq(&self.resource, &view.buffer.resource)
            && self.runtime.same(&view.buffer.runtime)
            && self.frame == view.frame_id
            && self.window == view.window_id
            && self.folds == view.buffer.visibility.version()
            && self.projection == view.projection_generation
            && self.size == (view.width, view.height)
            && self.zoom == view.zoom
            && self.anchor == view.source_point()
            && Arc::ptr_eq(&self.outline, &view.buffer.outline)
    }
}

impl SearchSource for Capture {
    type Key = (usize, usize, usize, usize);
    type Corpus = Corpus;
    type Publication = Publication;
    fn key(&self) -> Self::Key {
        (
            Arc::as_ptr(&self.resource) as usize,
            Arc::as_ptr(&self.source) as usize,
            self.range.start,
            self.range.end,
        )
    }
    fn prepare(&self, permit: &WorkerPermit) -> Result<Corpus, String> {
        permit.check()?;
        Ok(Corpus {
            resource: self.resource.clone(),
            source: self.source.clone(),
            identity: self.identity.clone(),
            starts: self.starts.clone(),
            links: self.links.clone(),
            syntax: self.syntax,
            range: self.range.clone(),
            literal: None,
            error: None,
        })
    }
    fn prepare_query(
        &self,
        corpus: &mut Corpus,
        query: &Query,
        permit: &WorkerPermit,
    ) -> Result<Option<(usize, usize)>, String> {
        let Some(position) = self
            .query_anchor
            .as_ref()
            .or(self.anchor.as_ref())
            .filter(|_| query.anchor.1 == usize::MAX)
        else {
            return Ok(None);
        };
        let row = corpus
            .starts
            .partition_point(|start| *start <= position.byte())
            .max(1);
        let start = corpus.starts[row - 1];
        let mut rows = corpus.rows(permit);
        use super::super::search_ui::SearchRows;
        let Some(producer) = rows.producer(row, true) else {
            return Ok(Some((row, 0)));
        };
        let byte = position.byte().saturating_sub(start);
        let column = if producer.identity {
            byte
        } else {
            producer
                .literal
                .and_then(|literal| literal.plain_boundary_for_source(byte, position.affinity()))
                .unwrap_or(0)
        };
        Ok(Some((row, column)))
    }
    fn query_publication(
        &self,
        _corpus: &mut Corpus,
        session: &SearchSession,
        permit: &WorkerPermit,
    ) -> Result<Publication, String> {
        let selected = session.occurrences.selected();
        let reveal = if let Some(restore) = &self.restore {
            self.reveal(restore.mark.line, permit)?
        } else {
            selected
                .map(|selected| self.reveal(selected.row, permit))
                .transpose()?
                .flatten()
        };
        Ok(Publication {
            session: Some(session.clone()),
            matches: Some(session.candidate_rows().to_vec()),
            anchors: session.selected_anchors.clone(),
            selected,
            reveal,
        })
    }
    fn selection_publication(
        &self,
        corpus: &mut Corpus,
        selected: SearchOccurrence,
        _direction: i8,
        permit: &WorkerPermit,
    ) -> Result<Publication, String> {
        let anchors = super::super::search_ui::prove_occurrence(&mut corpus.rows(permit), selected);
        let reveal = self.reveal(selected.row, permit)?;
        Ok(Publication {
            session: None,
            matches: None,
            anchors,
            selected: Some(selected),
            reveal,
        })
    }
}

impl SourceView {
    pub(super) fn install_search_reveal(&mut self, reveal: Reveal) -> bool {
        let reveal = super::super::entry_view::Retired::new(reveal);
        let (generation, old_canonical) = if self.publish_folds {
            let Some((generation, previous)) = self
                .buffer
                .visibility
                .install(reveal.before_generation, &reveal.canonical)
            else {
                return false;
            };
            (generation, Some(previous))
        } else {
            if self.buffer.visibility.version() != reveal.before_generation {
                return false;
            }
            (reveal.before_generation, None)
        };
        let mut reveal = reveal.into_inner();
        if !self.publish_folds {
            std::mem::swap(&mut reveal.snapshot, &mut reveal.original);
        }
        let old_undo = self
            .search_mut()
            .map(|search| std::mem::replace(&mut search.layout.undo, reveal.undo));
        let old = (
            old_undo,
            old_canonical,
            reveal.original,
            std::mem::replace(&mut self.folded, reveal.folded),
            std::mem::replace(&mut self.fold_snapshot, reveal.snapshot),
            std::mem::replace(&mut self.fold_markers, reveal.markers),
            std::mem::replace(&mut self.visible, reveal.visible),
            reveal.canonical,
        );
        self.fold_generation = generation;
        self.zoom = reveal.zoom;
        self.tree_projection_dirty = true;
        drop(super::super::entry_view::Retired::new(old));
        true
    }
    pub(super) fn queue_search_restore(&mut self, layout: FoldLayout, mark: SourceMark) {
        self.search_generation = self.search_generation.wrapping_add(1);
        let mut capture = self.search_capture();
        capture.restore = Some(Restore { layout, mark });
        let query = Query {
            query: String::new(),
            input_cursor: 0,
            direction: 1,
            origin: None,
            anchor: (self.point, 0),
            purpose: super::super::search_ui::RebuildPurpose::ProjectionReplacement,
        };
        self.search_work
            .get_or_insert_with(|| Box::new(super::super::search_worker::SearchWork::new()))
            .query(capture, query);
    }
    pub(super) fn search_capture(&self) -> Capture {
        Capture {
            restore: None,
            active: self.search().is_some(),
            resource: self.buffer.resource.clone(),
            source: self.buffer.source.clone(),
            identity: self.buffer.search_identity.clone(),
            starts: self.buffer.line_starts.clone(),
            links: self.buffer.link_lines.clone(),
            syntax: self.buffer.comment_link_syntax,
            runtime: self.buffer.runtime.clone(),
            visibility: self.buffer.visibility.clone(),
            outline: self.buffer.outline.clone(),
            counts: self.projection_counts.clone(),
            wrapped: self.projection_wrapped,
            range: self.search_row_range(),
            frame: self.frame_id,
            window: self.window_id,
            generation: self.search_generation,
            folds: self.buffer.visibility.version(),
            projection: self.projection_generation,
            size: (self.width, self.height),
            zoom: self.zoom,
            undo: self
                .search()
                .map(|search| search.layout.undo.clone())
                .unwrap_or_default(),
            anchor: self.source_point(),
            query_anchor: self
                .search()
                .and_then(|search| {
                    search.session.selected_anchors.as_ref().map(|pair| {
                        if search.direction < 0 {
                            &pair.1
                        } else {
                            &pair.0
                        }
                    })
                })
                .and_then(|anchor| match anchor {
                    crate::position::SnapshotPosition::Literal(position) => Some(position.clone()),
                    _ => None,
                }),
        }
    }
}
