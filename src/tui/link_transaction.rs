//! One cancellable resolution and editor handoff for every link adapter.
//! Workers own immutable requests; the frame validates the initiating owner
//! before admitting a destination or publishing an external completion.

use super::{
    async_open::OpenJob,
    buffer_store::IdentityWitness,
    navigation::{BufferKey, LinkDestination, Navigation, Opened},
    window::WindowRef,
};
use crate::{
    document::OutlineDocument,
    resource::{OriginDescriptor, ResourceData},
};
use std::{io, path::PathBuf, sync::Arc};

pub(super) struct OriginGuard {
    window: WindowRef,
    key: BufferKey,
    revision: Option<String>,
    identity: Option<IdentityWitness>,
    resource: Option<Arc<ResourceData>>,
    document: OutlineDocument,
}

impl OriginGuard {
    pub(super) fn capture(nav: &Navigation) -> Self {
        Self {
            window: nav.selected_window_ref(),
            key: nav.key(),
            revision: nav.current_revision.clone(),
            identity: nav
                .displayed_identity
                .as_ref()
                .map(|identity| identity.witness()),
            resource: nav.resource_snapshot().map(|snapshot| snapshot.0),
            document: nav.app.buffer.prepared_document().clone(),
        }
    }

    pub(super) fn admits(&self, nav: &Navigation) -> bool {
        self.window == nav.selected_window_ref()
            && self.key == nav.key()
            && self.revision == nav.current_revision
            && self.identity.as_ref().is_some_and(|witness| {
                nav.displayed_identity
                    .as_ref()
                    .is_some_and(|identity| witness.matches(identity))
            })
            && match (&self.resource, nav.resource_snapshot()) {
                (Some(before), Some((after, _))) => Arc::ptr_eq(before, &after),
                (None, None) => true,
                _ => false,
            }
            && self
                .document
                .shares_prepared(nav.app.buffer.prepared_document())
    }
}

pub(super) struct Completion {
    origin: OriginGuard,
    target: String,
    editor: bool,
    other: bool,
    result: io::Result<Effect>,
}

enum Effect {
    Destination(LinkDestination),
    Editor,
    PreparedHere(Box<super::link_activation::PreparedHere>),
}

/// This boundary starts work without filesystem probes or process waits.
pub(super) struct Request {
    pub physical_origin: PathBuf,
    pub target: crate::file_link::LinkTarget,
    pub descriptor: Option<Arc<OriginDescriptor>>,
    pub editor: bool,
    pub other: bool,
    pub prepared: Option<super::link_activation::PreparedContext>,
}

pub(super) fn start(nav: &Navigation, request: Request) -> OpenJob {
    let Request {
        physical_origin,
        target,
        descriptor,
        editor,
        other,
        prepared,
    } = request;
    let origin = OriginGuard::capture(nav);
    let label = if editor {
        "Editor link"
    } else {
        "Link destination"
    };
    let label_target = target.text().to_owned();
    #[cfg(test)]
    let gate = super::navigation::take_worker_hold(super::navigation::HeldWorker::LinkResolution);
    OpenJob::spawn(label_target.clone(), label, move |permit| {
        #[cfg(test)]
        if let Some(gate) = gate {
            let _ = gate.recv();
        }
        let result = if editor {
            target
                .wire_text(permit)
                .map_err(io::Error::other)
                .and_then(|target| super::external::follow_link(permit, &physical_origin, &target))
                .map(|()| Effect::Editor)
        } else if let Some(context) = prepared {
            match context.local_target(permit, &target) {
                Ok(Some(initial)) => Ok(Effect::PreparedHere(Box::new(
                    super::link_activation::PreparedHere::new(
                        context,
                        initial,
                        label_target.clone(),
                    ),
                ))),
                Ok(None) => resolve_destination(
                    permit,
                    &physical_origin,
                    &target,
                    descriptor.as_deref(),
                    &origin,
                    other,
                ),
                Err(error) => Err(io::Error::other(error)),
            }
        } else {
            resolve_destination(
                permit,
                &physical_origin,
                &target,
                descriptor.as_deref(),
                &origin,
                other,
            )
        };
        Ok(Opened::LinkResolved(Box::new(Completion {
            origin,
            target: label_target,
            editor,
            other,
            result,
        })))
    })
}

fn resolve_destination(
    permit: &crate::worker::WorkerPermit,
    physical_origin: &std::path::Path,
    target: &crate::file_link::LinkTarget,
    descriptor: Option<&OriginDescriptor>,
    origin: &OriginGuard,
    other: bool,
) -> io::Result<Effect> {
    super::link_resolution::resolve_file(permit, physical_origin, target, descriptor)
        .and_then(|file| {
            file.ok_or_else(|| io::Error::other(format!("Cannot follow {}", target.text())))
        })
        .and_then(|file| {
            super::classify_file_link(permit, file, origin.key.clone(), origin.window, other)
                .map_err(io::Error::other)
        })
        .map(Effect::Destination)
}

/// Return the existing navigation continuation, or publish an eligible notice
/// through the shared external completion sink. Stale failures are discarded too.
pub(super) fn admit(
    nav: &mut Navigation,
    messages: &mut super::MessageLog,
    completion: Completion,
) -> Option<LinkDestination> {
    if !completion.origin.admits(nav) {
        return None;
    }
    nav.clear_echo();
    match completion.result {
        Ok(Effect::Destination(destination)) => Some(destination),
        Ok(Effect::PreparedHere(prepared)) => Some(LinkDestination::PreparedHere {
            prepared,
            origin: completion.origin.key,
            window: completion.origin.window,
            other: completion.other,
        }),
        Ok(Effect::Editor) => {
            nav.echo(format!("Opened {}", completion.target));
            None
        }
        Err(error) => {
            if completion.editor {
                super::external::push_notice(format!("Link failed: {error}"));
            } else {
                super::report_link_failure(nav, messages, &error);
            }
            None
        }
    }
}

#[cfg(test)]
mod tests;
