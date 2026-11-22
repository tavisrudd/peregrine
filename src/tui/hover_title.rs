//! One frame-owned, cancellable metadata lookup for every link-hover surface.
use super::{
    frame_echo::Text, link_preview::target::LinkPreparation, navigation::Navigation,
    window::WindowRef,
};
use crate::document::OrgCapabilities as _;
use crate::glyph_width::visible_width;
use crate::{
    document::{OutlineDocument, prepared_text::PreparedRevision},
    position::Snapshot,
    resource::{FileStamp, ResourceData},
    worker::{WorkerJob, WorkerPermit},
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

/// Existing immutable origin facts; borrowing them performs no resolution or I/O.
#[derive(Clone, Copy)]
pub(super) struct Source<'a> {
    pub target: &'a str,
    pub path: &'a Path,
    pub resource: &'a Arc<ResourceData>,
    pub document: Option<&'a OutlineDocument>,
    pub offset: Option<usize>,
}

#[derive(Clone, Copy)]
pub(super) struct Target<'a> {
    window: WindowRef,
    source: Source<'a>,
    /// The session catalog that selects the linked file's mode.
    catalog: &'a Arc<pere_core::mode::Catalog>,
}

pub(super) fn target<'a>(
    nav: &'a Navigation,
    frame: &super::frame_state::FrameRuntime,
) -> Option<Target<'a>> {
    #[cfg(test)]
    frame
        .hover_title
        .probes
        .set(frame.hover_title.probes.get() + 1);
    let window = frame
        .input
        .hover_window
        .map_or(nav.selected_window_ref(), |window| WindowRef {
            frame: frame.selection.id(),
            window,
        });
    let source = if window == nav.selected_window_ref() {
        nav.window().hover_title()
    } else {
        nav.parked_view(window)?.view().hover_title()
    }?;
    Some(Target {
        window,
        source,
        catalog: &nav.registry.modes,
    })
}

struct Capture {
    window: WindowRef,
    path: PathBuf,
    resource: Arc<ResourceData>,
    revision: Option<PreparedRevision>,
    offset: Option<usize>,
    target: String,
}
impl Capture {
    fn matches(&self, target: Target<'_>) -> bool {
        self.window == target.window
            && self.path == target.source.path
            && Arc::ptr_eq(&self.resource, target.source.resource)
            && self.revision == target.source.document.map(OutlineDocument::revision)
            && self.offset == target.source.offset
            && self.target == target.source.target
    }
}

#[derive(Clone)]
struct Entry {
    path: PathBuf,
    stamp: FileStamp,
    title: Option<Arc<str>>,
}

#[derive(Default)]
pub(super) struct Controller {
    /// Pointer input or prepared-link completion requests one reconciliation.
    /// Only a live hover or job
    /// keeps the latch set afterwards; plain motion never probes its target.
    needs_poll: bool,
    #[cfg(test)]
    pub(super) probes: std::cell::Cell<usize>,
    #[cfg(test)]
    pub(super) polls: usize,
    capture: Option<Capture>,
    job: Option<WorkerJob<Option<Arc<str>>>>,
    cache: Arc<Mutex<VecDeque<Entry>>>,
    title: Option<Arc<str>>,
    plain: String,
    styled: String,
    style_key: Option<(usize, u64)>,
}

impl Controller {
    pub(super) fn needs_poll(&self) -> bool {
        self.needs_poll
    }

    pub(super) fn request_reconcile(&mut self) {
        self.needs_poll = true;
    }

    #[cfg(test)]
    pub(super) fn wait_ready(&mut self) {
        if let Some(job) = self.job.as_mut() {
            job.wait_ready();
        }
    }
    /// Stage the real metadata as a queued result, separating the frame oracle's
    /// target-only and decorated frames without racing worker completion.
    #[cfg(test)]
    pub(super) fn prepare_publication(&mut self, target: Target<'_>) {
        self.poll(Some(target));
        self.wait_ready();
        self.poll(Some(target));
        let title = self.title.take();
        self.style_key = None;
        self.job = Some(WorkerJob::spawn("Hover publication fixture", move |_| {
            Ok(title)
        }));
        self.wait_ready();
    }

    pub(super) fn poll(&mut self, target: Option<Target<'_>>) -> bool {
        #[cfg(test)]
        {
            self.polls += 1;
        }
        let same = match (&self.capture, target) {
            (Some(capture), Some(target)) => capture.matches(target),
            (None, None) => true,
            _ => false,
        };
        let mut changed = false;
        if !same {
            self.job = None;
            changed = self.title.take().is_some();
            self.style_key = None;
            self.capture = target.map(|target| Capture {
                window: target.window,
                path: target.source.path.to_owned(),
                resource: target.source.resource.clone(),
                revision: target.source.document.map(OutlineDocument::revision),
                offset: target.source.offset,
                target: target.source.target.to_owned(),
            });
            if let Some(target) = target {
                let source = target.source;
                let snapshot = source
                    .document
                    .and_then(|document| {
                        source
                            .offset
                            .and_then(|offset| document.origins().resolve(offset))
                            .map(|origin| origin.source)
                    })
                    .or_else(|| {
                        source.document.is_none().then(|| {
                            Arc::new(Snapshot {
                                path: source.path.to_owned(),
                                resource: source.resource.clone(),
                            })
                        })
                    });
                let resolved = source.document.map_or_else(
                    || Ok(crate::file_link::LinkTarget::new(source.target, None)),
                    |document| document.link_target(source.offset, source.target),
                );
                let preparation = LinkPreparation::for_hover(
                    source.document.cloned(),
                    snapshot,
                    resolved,
                    (source.path.to_owned(), source.resource.revision.clone()),
                );
                let cache = self.cache.clone();
                let catalog = target.catalog.clone();
                self.job = Some(WorkerJob::spawn_waking_with_deadline(
                    "Link hover title",
                    Duration::from_secs(2),
                    move |permit| {
                        // Metadata is optional; failed resolution/read/deadline never becomes a notice.
                        Ok(load_title(&preparation, &catalog, &cache, permit)
                            .ok()
                            .flatten())
                    },
                ));
            }
        }
        if let Some(result) = self.job.as_ref().and_then(WorkerJob::poll) {
            self.job = None;
            self.title = result.ok().flatten();
            self.style_key = None;
            changed |= self.title.is_some();
        }
        self.needs_poll = target.is_some() || self.job.is_some();
        changed
    }

    pub(super) fn echo(&mut self, target: Option<Target<'_>>, width: usize) -> Option<Text<'_>> {
        let target = target?;
        let capture = self
            .capture
            .as_ref()
            .filter(|capture| capture.matches(target))?;
        let Some(title) = &self.title else {
            return Some(Text::plain(&capture.target));
        };
        let key = (width, crate::faces::generation());
        if self.style_key != Some(key) {
            self.plain.clear();
            self.plain.push_str(&capture.target);
            self.plain.push_str(" — ");
            self.plain.push_str(title);
            self.styled.clear();
            if width < 5 {
                super::label::push_elided(&mut self.styled, &capture.target, width);
            } else {
                let title_columns = visible_width(title).min((width - 3) / 2);
                super::label::compact_path_label_into(
                    &capture.target,
                    width - 3 - title_columns,
                    &mut self.styled,
                );
                self.styled.push_str(" — ");
                self.styled.push_str(crate::faces::LINK_TARGET_TITLE.ansi);
                super::label::push_elided(&mut self.styled, title, title_columns);
                self.styled.push_str(crate::faces::SEARCH_RESULT.ansi);
                self.styled.push_str("\x1b[0m");
            }
            self.style_key = Some(key);
        }
        Some(Text {
            plain: &self.plain,
            styled: Some(&self.styled),
        })
    }
}

fn load_title(
    preparation: &LinkPreparation,
    catalog: &pere_core::mode::Catalog,
    cache: &Mutex<VecDeque<Entry>>,
    permit: &WorkerPermit,
) -> Result<Option<Arc<str>>, String> {
    let path = crate::file_link::normalize_path(&preparation.resolve(permit, catalog)?.link.path);
    let cached = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|entry| entry.path == path)
        .cloned();
    let prefix = crate::loading::read_file_prefix(
        &path,
        permit,
        64 * 1024,
        256,
        cached.as_ref().map(|entry| &entry.stamp),
    )
    .map_err(|error| error.to_string())?;
    let title = match prefix.bytes {
        None => cached.and_then(|entry| entry.title),
        Some(bytes) => {
            let text = match std::str::from_utf8(&bytes) {
                Ok(text) => text,
                Err(error) if error.error_len().is_none() => {
                    std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or_default()
                }
                Err(_) => return Ok(None),
            };
            let mode = catalog.mode_for_content(&path, &bytes);
            mode.document()
                .and_then(|document| document.title_with_line(text))
                .and_then(|(_, title)| {
                    let title = pere_text::sanitize_label_owned(title);
                    let mut end = title.len().min(2048);
                    while !title.is_char_boundary(end) {
                        end -= 1;
                    }
                    let title = title[..end].trim();
                    (!title.is_empty()).then(|| Arc::<str>::from(title))
                })
        }
    };
    permit.check()?;
    let mut cache = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.retain(|entry| entry.path != path);
    if cache.len() == 32 {
        cache.pop_front();
    }
    cache.push_back(Entry {
        path,
        stamp: prefix.stamp,
        title: title.clone(),
    });
    Ok(title)
}

#[cfg(test)]
mod tests;
