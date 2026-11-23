//! The Org half of the mode capability lookup: what the renderer cluster
//! asks a major mode (its document projection, startup visibility, query
//! providers, elements, keyword faces, preview rendering and preparation
//! runtime). The viewer half is [`crate::mode::ModeCapabilities`].

use crate::document::mode::runtime::{Preparation, Runtime};
use crate::document::mode::{Document, Elements, KeywordFaces};
use crate::document::{Escapes, OutlineDocument, prepared_text::Projection};
use crate::folds::StartupVisibility;
use crate::query::{QueryBlocks, QueryEntries};
use crate::render::{Decorations, ParagraphLayout, render_document_named};
use pere_core::mode::{Catalog, MajorMode};
use std::{borrow::Cow, path::Path, sync::Arc};

/// What the Org renderer cluster asks a major mode: each method looks up
/// the capability its owner keys (see [`pere_core::capability`]) along the
/// mode's parent chain, with the renderer's defaults where the mode sets
/// none. Implemented once, for [`MajorMode`].
pub(crate) trait OrgCapabilities {
    fn create_runtime(&'static self, path: &Path, catalog: &Arc<Catalog>) -> Runtime;

    fn query_blocks(&'static self) -> Option<&'static dyn QueryBlocks>;

    fn query_entries(&'static self) -> Option<&'static dyn QueryEntries>;

    fn document(&'static self) -> Option<&'static dyn Document>;

    fn org_source(&'static self) -> bool;

    fn prepare<'a>(&'static self, source: &'a str, path: Option<&Path>) -> Projection<'a>;

    fn prepare_with<'a>(
        &'static self,
        source: &'a str,
        path: Option<&Path>,
        escapes: Escapes,
    ) -> Projection<'a>;

    fn elements(&'static self) -> Option<&'static dyn Elements>;

    fn startup_visibility(&'static self, text: &str) -> StartupVisibility;

    fn keyword_faces(&'static self) -> Option<&'static dyn KeywordFaces>;

    fn render_preview(
        &'static self,
        source: &OutlineDocument,
        width: usize,
        color: bool,
        decorations: Decorations,
    ) -> String;
}

impl OrgCapabilities for MajorMode {
    fn create_runtime(&'static self, path: &Path, catalog: &Arc<Catalog>) -> Runtime {
        let preparation = if self.is_session_buffer() {
            None
        } else {
            self.get::<dyn Preparation>()
        };
        Runtime::new(self, path, preparation, catalog)
    }

    fn query_blocks(&'static self) -> Option<&'static dyn QueryBlocks> {
        self.get::<dyn QueryBlocks>()
    }

    fn query_entries(&'static self) -> Option<&'static dyn QueryEntries> {
        self.get::<dyn QueryEntries>()
    }

    fn document(&'static self) -> Option<&'static dyn Document> {
        self.get::<dyn Document>()
    }

    fn org_source(&'static self) -> bool {
        self.document()
            .is_some_and(|document| document.org_source())
    }

    fn prepare<'a>(&'static self, source: &'a str, path: Option<&Path>) -> Projection<'a> {
        self.prepare_with(source, path, Escapes::Dropped)
    }

    fn prepare_with<'a>(
        &'static self,
        source: &'a str,
        path: Option<&Path>,
        escapes: Escapes,
    ) -> Projection<'a> {
        self.document().map_or_else(
            || Projection::plain(Cow::Borrowed(source)),
            |document| document.prepare_with(source, path, escapes),
        )
    }

    fn elements(&'static self) -> Option<&'static dyn Elements> {
        self.get::<dyn Elements>()
    }

    fn startup_visibility(&'static self, text: &str) -> StartupVisibility {
        self.document()
            .map_or_else(StartupVisibility::default, |document| {
                document.startup_visibility(text)
            })
    }

    fn keyword_faces(&'static self) -> Option<&'static dyn KeywordFaces> {
        self.get::<dyn KeywordFaces>()
    }

    fn render_preview(
        &'static self,
        source: &OutlineDocument,
        width: usize,
        color: bool,
        decorations: Decorations,
    ) -> String {
        let layout = ParagraphLayout::for_document(source).with_decorations(decorations);
        let literals = source.literals().view(0..source.len());
        render_document_named(source, literals, layout, width, color)
    }
}
