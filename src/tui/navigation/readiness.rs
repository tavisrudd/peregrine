//! Bounded collection by the existing navigation authorities. The runner keeps
//! input admission, frame effects and the selected-window visit coordinator.
use super::*;
use crate::retirement::Retired;
use crate::tui::{ScreenSize, async_open};

pub(in crate::tui) enum VisitUpdate {
    Killed {
        empty: bool,
        notices: Vec<String>,
    },
    Retrying {
        redraw: bool,
    },
    Reloaded {
        installed: bool,
    },
    ReloadFailed {
        guard: Box<ReloadGuard>,
        message: String,
    },
    Returned {
        document: bool,
    },
    ReturnFailed(String),
}

impl Navigation {
    pub(in crate::tui) fn landing_deadline(&self) -> Option<std::time::Instant> {
        self.selected_view().link_flash_deadline()
    }

    /// Collect one launch result, retrying its geometry before installation.
    pub(in crate::tui) fn poll_initial_source(&mut self, size: ScreenSize) -> io::Result<bool> {
        let Some(result) = self
            .pending_initial_source
            .as_ref()
            .and_then(WorkerJob::poll)
        else {
            return Ok(false);
        };
        self.pending_initial_source = None;
        let view = result.map_err(io::Error::other)?;
        let (width, height, _, _) = view.panel_geometry();
        if (width, height) != (size.width, size.height) {
            let mark = view.mark();
            self.pending_initial_source = Some(async_open::prepare_existing_source(
                view,
                mark,
                size.width,
                size.height,
                None,
            ));
        } else {
            self.install_initial_source(view);
        }
        Ok(true)
    }

    /// Extra buffers never select a window. Only completion ends this slot.
    pub(in crate::tui) fn poll_startup_buffers(
        &mut self,
        size: ScreenSize,
    ) -> Option<StartupUpdate> {
        let mut startup = self.startup_buffers.take()?;
        let update = startup.poll(self, size.width, size.height);
        if !matches!(update, Some(StartupUpdate::Finished(_))) {
            self.startup_buffers = Some(startup);
        }
        update
    }

    /// Take a ready worker result once; frame placement and controller
    /// admission retain their existing runner phase.
    pub(in crate::tui) fn poll_open_job(&mut self) -> Option<async_open::OpenReady> {
        let job = self.pending_source_open.as_ref()?;
        let result = job.poll()?;
        let note = job.note().map(str::to_owned);
        self.pending_source_open = None;
        Some(async_open::OpenReady { result, note })
    }

    /// The visit slot still coordinates the selected window under C383.
    /// Navigation owns retry and publication; the returned facts request only
    /// frame fitting, notices and controller disposition at the current site.
    pub(in crate::tui) fn poll_visit(
        &mut self,
        slot: &mut Option<PendingVisit>,
        size: ScreenSize,
    ) -> Option<VisitUpdate> {
        let pending = slot.as_ref()?;
        let result = pending.job.poll()?;
        if pending
            .origin
            .as_ref()
            .is_some_and(|origin| !origin.admits(self))
        {
            drop(Retired::new(result));
            slot.take();
            return Some(VisitUpdate::ReturnFailed(
                "Return superseded before installation".to_owned(),
            ));
        }
        let result = match result {
            Ok(Opened::FreshSource(prepared)) => {
                let (width, height, _, _) = prepared.view.panel_geometry();
                if (width, height) != (size.width, size.height) {
                    let PendingVisit {
                        saved,
                        route,
                        reload,
                        origin,
                        ..
                    } = slot.take().unwrap();
                    let mark = saved.source_mark();
                    *slot = Some(PendingVisit {
                        saved,
                        route,
                        reload,
                        origin,
                        job: async_open::prepare_resized_fresh(
                            *prepared,
                            mark,
                            size.width,
                            size.height,
                        )
                        .into(),
                    });
                    return Some(VisitUpdate::Retrying { redraw: false });
                }
                self.checked_fresh_source(*prepared)
                    .map(|view| Opened::Source(view, true))
            }
            other => other,
        };
        let failure = result
            .as_ref()
            .err()
            .map(|error| pending.failure_message(error));
        let PendingVisit {
            saved,
            route,
            reload,
            origin,
            ..
        } = slot.take().unwrap();
        if route == Return::Reload {
            let result = match result {
                Ok(Opened::Reload(reloaded)) => {
                    let resize = match &reloaded.primary {
                        Opened::Source(view, _) => {
                            let (width, height, _, _) = view.panel_geometry();
                            (width, height) != (size.width, size.height)
                        }
                        _ => false,
                    };
                    if resize {
                        *slot = Some(PendingVisit {
                            origin,
                            saved,
                            route,
                            reload,
                            job: async_open::prepare_resized_reload(
                                *reloaded,
                                size.width,
                                size.height,
                            )
                            .into(),
                        });
                        return Some(VisitUpdate::Retrying { redraw: false });
                    }
                    Ok(Opened::Reload(reloaded))
                }
                other => other,
            };
            let result = match result {
                Ok(Opened::Source(view, pulse)) => {
                    let (width, height, _, _) = view.panel_geometry();
                    if (width, height) != (size.width, size.height) {
                        let mark = view.mark();
                        *slot = Some(PendingVisit {
                            origin,
                            saved,
                            route,
                            reload,
                            job: async_open::prepare_resized_visit(
                                view,
                                mark,
                                size.width,
                                size.height,
                                pulse,
                            )
                            .into(),
                        });
                        return Some(VisitUpdate::Retrying { redraw: false });
                    }
                    Ok(Opened::Source(view, pulse))
                }
                other => other,
            };
            let guard = reload.expect("reload publication guard");
            return Some(match result {
                Ok(opened) => VisitUpdate::Reloaded {
                    installed: self.finish_reload(*guard, opened),
                },
                Err(_) => VisitUpdate::ReloadFailed {
                    guard,
                    message: failure.unwrap_or_default(),
                },
            });
        }
        if let Ok(Opened::Kill(prepared)) = result {
            return Some(match self.settle_window_kill(*prepared, size) {
                super::kill::KillProgress::Retry(next) => {
                    let Visit::Pending(next) = *next else {
                        unreachable!("kill retry stays pending");
                    };
                    *slot = Some(next);
                    VisitUpdate::Retrying { redraw: false }
                }
                super::kill::KillProgress::Done(notices) => VisitUpdate::Killed {
                    empty: false,
                    notices,
                },
                super::kill::KillProgress::Empty(notices) => VisitUpdate::Killed {
                    empty: true,
                    notices,
                },
                _ => VisitUpdate::ReturnFailed("Kill superseded before installation".to_owned()),
            });
        }
        if let Ok(Opened::RetainedMode(checked)) = result {
            return Some(
                match self.finish_retained_mode(*checked, saved, size.width, size.height) {
                    Visit::Shown => VisitUpdate::Returned {
                        document: self.source_view.is_none(),
                    },
                    Visit::Pending(pending) => {
                        *slot = Some(pending);
                        VisitUpdate::Retrying { redraw: false }
                    }
                    Visit::Failed(_, message) => VisitUpdate::ReturnFailed(message),
                },
            );
        }
        Some(match result {
            Ok(Opened::Source(view, pulse)) => {
                let (width, height, _, _) = view.panel_geometry();
                if (width, height) != (size.width, size.height) {
                    let mark = saved.source_mark();
                    *slot = Some(PendingVisit {
                        origin,
                        saved,
                        route,
                        reload,
                        job: if view.resume_origin.is_some() {
                            self.resume_source(
                                view,
                                async_open::ResumeTarget::Resize(mark, size.width, size.height),
                            )
                            .expect("consumed receipt releases its retained slot")
                        } else {
                            async_open::prepare_resized_visit(
                                view,
                                mark,
                                size.width,
                                size.height,
                                pulse,
                            )
                            .into()
                        },
                    });
                    VisitUpdate::Retrying { redraw: true }
                } else {
                    self.finish_visit(route, view);
                    VisitUpdate::Returned { document: false }
                }
            }
            Ok(Opened::Document(opened)) => {
                self.finish_visit_document(route, *opened);
                VisitUpdate::Returned { document: true }
            }
            other => {
                let message = if other.is_err() {
                    failure.unwrap_or_default()
                } else {
                    "Could not reopen file".to_owned()
                };
                self.return_failed(saved, route);
                VisitUpdate::ReturnFailed(message)
            }
        })
    }
}
