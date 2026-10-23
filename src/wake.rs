//! Wake the idle event loop from another thread.
//!
//! Native crossterm watches the terminal and SIGWINCH. A wake therefore
//! records the request and raises SIGWINCH on this process. WASIX publishes
//! through the terminal backend's event descriptor instead:
//! crossterm answers with a resize event at the unchanged terminal size,
//! which [`is_wake`] recognizes, so the loop runs one pass (draining
//! background notices) without repainting the screen as a resize would.

use crate::event_trace::{self, Context, EventId, Origin, Outcome, Record};
use crossterm::event::Event;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

static REQUESTED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static TASK_NAME: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// Static publication identity follows a worker scope, including its existing
/// waking callback. It carries no user payload and cannot cross threads.
pub(crate) struct TaskContext {
    previous: Option<&'static str>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

pub(crate) fn task_context(name: &'static str) -> TaskContext {
    TaskContext {
        previous: TASK_NAME.with(|slot| slot.replace(Some(name))),
        _thread: std::marker::PhantomData,
    }
}

impl Drop for TaskContext {
    fn drop(&mut self) {
        TASK_NAME.with(|slot| slot.set(self.previous));
    }
}

const ORIGINS: [Origin; 11] = [
    Origin::Startup,
    Origin::Key,
    Origin::Mouse,
    Origin::Wheel,
    Origin::Resize,
    Origin::Focus,
    Origin::Paste,
    Origin::Timer,
    Origin::File,
    Origin::Socket,
    Origin::Worker,
];

struct PendingOrigins([AtomicU64; ORIGINS.len()]);
impl PendingOrigins {
    const fn new() -> Self {
        Self([const { AtomicU64::new(0) }; ORIGINS.len()])
    }
    fn replace(&self, origin: Origin, id: EventId) -> Option<EventId> {
        let index = match origin {
            Origin::Startup => 0,
            Origin::Key => 1,
            Origin::Mouse => 2,
            Origin::Wheel => 3,
            Origin::Resize => 4,
            Origin::Focus => 5,
            Origin::Paste => 6,
            Origin::Timer => 7,
            Origin::File => 8,
            Origin::Socket => 9,
            Origin::Worker => 10,
        };
        let previous = self.0[index].swap(id.0, Ordering::AcqRel);
        (previous != 0).then_some(EventId(previous))
    }
    fn take(&self) -> OriginEvents<'_> {
        OriginEvents {
            pending: self,
            index: 0,
        }
    }
}
static PENDING_ORIGINS: PendingOrigins = PendingOrigins::new();

fn worker_cause(id: EventId, origin: Origin) -> Option<Record> {
    if origin != Origin::Worker || TASK_NAME.with(std::cell::Cell::get).is_none() {
        return None;
    }
    Some(Record::WorkerCause {
        id,
        initiating: event_trace::current()?,
        command: event_trace::current_command(),
    })
}

/// One latest root per origin; iteration is bounded and borrows only atomics.
pub(crate) struct OriginEvents<'a> {
    pending: &'a PendingOrigins,
    index: usize,
}
impl Iterator for OriginEvents<'_> {
    type Item = (EventId, Origin);
    fn next(&mut self) -> Option<Self::Item> {
        while self.index < ORIGINS.len() {
            let index = self.index;
            self.index += 1;
            let slot = &self.pending.0[index];
            // Most passes have no independent cause. Avoid taking exclusive
            // ownership of an empty slot. A publication racing this load stays
            // queued for the next pass, just as one racing the old empty swap.
            if slot.load(Ordering::Acquire) == 0 {
                continue;
            }
            let id = slot.swap(0, Ordering::AcqRel);
            if id != 0 {
                return Some((EventId(id), ORIGINS[index]));
            }
        }
        None
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(ORIGINS.len() - self.index))
    }
}
impl std::iter::FusedIterator for OriginEvents<'_> {}

/// Capture completion without changing the owner's existing non-waking policy.
/// A coalesced event's original timestamp is retained by its EventStarted record.
pub(crate) fn record_origin(origin: Origin) -> Option<EventId> {
    if !event_trace::enabled() {
        return None;
    }
    let id = event_trace::new_event_id();
    let at = Instant::now();
    event_trace::emit(Record::EventStarted { id, origin, at });
    if let Some(name) = TASK_NAME.with(std::cell::Cell::get) {
        event_trace::emit(Record::Attribute {
            context: Context::root(id),
            key: "ov.task.name",
            value: event_trace::AttributeValue::Text(name),
        });
    }
    if let Some(parent) = event_trace::current() {
        if let Some(cause) = worker_cause(id, origin) {
            event_trace::emit(cause);
        }
        event_trace::emit(Record::Link {
            context: Context::root(id),
            target: parent,
        });
    }
    if let Some(previous) = PENDING_ORIGINS.replace(origin, id) {
        event_trace::emit(Record::EventEnded {
            class: crate::event_trace::EventClass::Interaction,
            id: previous,
            origin,
            outcome: Outcome::Coalesced,
            started: at,
            ended: at,
            first_response: None,
        });
    }
    Some(id)
}

/// Take typed causes independently of the synthetic SIGWINCH resize envelope.
pub(crate) fn take_origin_events() -> OriginEvents<'static> {
    PENDING_ORIGINS.take()
}

/// A result delivery is transport for an existing causal event, never fresh
/// interaction ingress. Its task spans retain the initiating event identity.
pub(crate) fn result_ready() {
    event_trace::flush();
    signal_only();
}

/// Publication precedes this boundary. Flush trace capture before signalling,
/// so a persistent producer never retains an event's start until its shutdown.
pub(crate) fn request_origin(origin: Origin) {
    let _ = record_origin(origin);
    event_trace::flush();
    signal_only();
}

/// Notify an owner whose bounded queue carries its own causal envelope.
pub(crate) fn signal_only() {
    REQUESTED.store(true, Ordering::Release);
    #[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
    // WASIX signals are observed after a blocking poll returns. A shared event
    // descriptor makes the poll itself readable, without periodic wakeups.
    let _ = crossterm::event::wake();
    #[cfg(unix)]
    // SAFETY: `kill` on this process's own id with a standard signal touches
    // no memory; SIGWINCH is handled by crossterm or ignored before setup.
    unsafe {
        libc::kill(libc::getpid(), libc::SIGWINCH);
    }
}

/// Whether `input` is the resize a wake produced: a wake is pending and the
/// terminal size has not changed. A real resize to a new size is never
/// taken for a wake. Every resize clears the request, so a wake that
/// crossterm merged into a real resize cannot swallow a later one.
pub(crate) fn is_wake(input: &Event, width: usize, height: usize) -> bool {
    take_wake(&REQUESTED, input, width, height)
}

/// Forget a pending wake whose resize a burst of resize events absorbed:
/// the loop runs its pass for that burst anyway.
pub(crate) fn clear() {
    REQUESTED.store(false, Ordering::Release);
}

fn take_wake(requested: &AtomicBool, input: &Event, width: usize, height: usize) -> bool {
    let Event::Resize(w, h) = input else {
        return false;
    };
    requested.swap(false, Ordering::AcqRel) && (*w as usize, *h as usize) == (width, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_task_scoped_worker_publication_has_command_cause_without_allocating() {
        let initiating = Context::root(event_trace::new_event_id());
        let _context = event_trace::context_guard(initiating);
        let command = event_trace::CommandIdentity {
            namespace: &["core"],
            mode: Some("directory"),
            name: "search-self-insert",
        };
        let _command = event_trace::command_guard(Some(command));
        let id = event_trace::new_event_id();
        assert!(worker_cause(id, Origin::Worker).is_none());
        let _task = task_context("entry-query");
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            assert!(
                matches!(worker_cause(id, Origin::Worker), Some(Record::WorkerCause {
                id: actual, initiating: parent, command: Some(actual_command)
            }) if actual == id && parent == initiating && actual_command == command)
            );
            assert!(worker_cause(id, Origin::File).is_none());
            let _independent = event_trace::without_context();
            assert!(worker_cause(id, Origin::Worker).is_none());
        });
        assert_eq!(allocations, 0);
        let _different = event_trace::context_guard(Context::root(event_trace::new_event_id()));
        assert!(matches!(
            worker_cause(id, Origin::Worker),
            Some(Record::WorkerCause { command: None, .. })
        ));
    }

    #[test]
    fn worker_publication_label_is_thread_local_nested_and_zero_alloc() {
        assert_eq!(TASK_NAME.with(std::cell::Cell::get), None);
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            let _outer = task_context("query");
            assert_eq!(TASK_NAME.with(std::cell::Cell::get), Some("query"));
            {
                let _inner = task_context("projection");
                assert_eq!(TASK_NAME.with(std::cell::Cell::get), Some("projection"));
            }
            assert_eq!(TASK_NAME.with(std::cell::Cell::get), Some("query"));
        });
        assert_eq!(allocations, 0);
        assert_eq!(TASK_NAME.with(std::cell::Cell::get), None);
    }

    #[test]
    fn typed_origins_coalesce_independently_and_take_without_allocations() {
        let pending = PendingOrigins::new();
        assert_eq!(pending.replace(Origin::File, EventId(11)), None);
        assert_eq!(pending.replace(Origin::Socket, EventId(12)), None);
        assert_eq!(
            pending.replace(Origin::File, EventId(13)),
            Some(EventId(11))
        );
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            let mut events = pending.take();
            assert_eq!(events.next(), Some((EventId(13), Origin::File)));
            assert_eq!(events.next(), Some((EventId(12), Origin::Socket)));
            assert_eq!(events.next(), None);
            assert_eq!(events.next(), None);
            assert_eq!(pending.take().next(), None);
        });
        assert_eq!(allocations, 0);
    }

    #[test]
    fn concurrent_origin_publication_keeps_each_distinct_cause() {
        let pending = std::sync::Arc::new(PendingOrigins::new());
        std::thread::scope(|scope| {
            for (index, origin) in ORIGINS.into_iter().enumerate() {
                let pending = pending.clone();
                scope.spawn(move || {
                    pending.replace(origin, EventId(index as u64 + 1));
                });
            }
        });
        let mut events = pending.take();
        for (index, origin) in ORIGINS.into_iter().enumerate() {
            assert_eq!(events.next(), Some((EventId(index as u64 + 1), origin)));
        }
        assert_eq!(events.next(), None);
    }

    #[test]
    fn publication_after_an_empty_scan_remains_for_the_next_pass() {
        let pending = PendingOrigins::new();
        let mut empty = pending.take();
        assert_eq!(empty.next(), None);
        pending.replace(Origin::Worker, EventId(42));
        assert_eq!(empty.next(), None, "the completed iterator stays fused");
        assert_eq!(pending.take().next(), Some((EventId(42), Origin::Worker)));
        assert_eq!(pending.take().next(), None);
    }

    #[test]
    fn concurrent_scans_keep_each_producers_final_publication() {
        const PUBLICATIONS: u64 = 256;
        let pending = PendingOrigins::new();
        let done = std::sync::atomic::AtomicUsize::new(0);
        let mut seen = [0; ORIGINS.len()];
        std::thread::scope(|scope| {
            for (index, origin) in ORIGINS.into_iter().enumerate() {
                let pending = &pending;
                let done = &done;
                scope.spawn(move || {
                    for sequence in 1..=PUBLICATIONS {
                        pending.replace(origin, EventId(index as u64 * PUBLICATIONS + sequence));
                        std::thread::yield_now();
                    }
                    done.fetch_add(1, Ordering::AcqRel);
                });
            }
            loop {
                // Once every producer is done, this final fresh scan must find
                // any last publication missed while an earlier scan passed it.
                let finished = done.load(Ordering::Acquire) == ORIGINS.len();
                for (id, origin) in pending.take() {
                    let index = ORIGINS.iter().position(|value| *value == origin).unwrap();
                    seen[index] = seen[index].max(id.0);
                }
                if finished {
                    break;
                }
                std::thread::yield_now();
            }
        });
        for (index, id) in seen.into_iter().enumerate() {
            assert_eq!(id, (index as u64 + 1) * PUBLICATIONS);
        }
        assert_eq!(pending.take().next(), None);
    }

    #[test]
    fn only_a_same_size_resize_after_a_request_is_a_wake() {
        let requested = AtomicBool::new(false);
        assert!(!take_wake(&requested, &Event::Resize(80, 24), 80, 24));
        requested.store(true, Ordering::Release);
        assert!(!take_wake(&requested, &Event::FocusGained, 80, 24));
        // A real resize that carried the wake clears it: the next resize at
        // the same size is a real one again.
        assert!(!take_wake(&requested, &Event::Resize(100, 24), 80, 24));
        assert!(!take_wake(&requested, &Event::Resize(80, 24), 80, 24));
        requested.store(true, Ordering::Release);
        assert!(take_wake(&requested, &Event::Resize(80, 24), 80, 24));
        // One request wakes the loop once.
        assert!(!take_wake(&requested, &Event::Resize(80, 24), 80, 24));
    }
}
