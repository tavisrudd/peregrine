use super::*;
use crate::resource::ResourceData;
use crate::tui::ScreenSize;
use crate::tui::window::{FrameId, WindowId};
use std::sync::mpsc;
use std::time::{Duration, Instant};
const SIZE: ScreenSize = ScreenSize {
    width: 80,
    height: 24,
};

fn prepared(job: &mut SourceJob) -> KillPrepared {
    job.wait_ready();
    let Opened::Kill(result) = job.poll().unwrap().unwrap() else {
        panic!("expected prepared window set")
    };
    *result
}
fn admit(nav: &mut Navigation, result: KillPrepared, finish: bool) -> Result<Vec<String>, ()> {
    if finish {
        return nav.finish_window_kill(result).map_err(|_| ());
    }
    match nav.settle_window_kill(result, SIZE) {
        KillProgress::Done(notices) => Ok(notices),
        KillProgress::Superseded => Err(()),
        _ => panic!("expected complete admission or supersession"),
    }
}
fn pending(job: &mut KillVisit) -> &mut Pending {
    job.pending.get_mut().unwrap().as_mut().unwrap()
}
fn group(state: &mut Pending, index: usize) -> &mut Group {
    let jobs = &mut state.jobs;
    jobs.iter_mut().find(|g| g.indices == [index]).unwrap()
}
fn receive<T>(channel: &mpsc::Receiver<T>) -> T {
    channel.recv_timeout(Duration::from_secs(5)).unwrap()
}
struct Barrier {
    release: mpsc::Sender<()>,
    status: mpsc::Receiver<bool>,
}
impl Barrier {
    fn hold(state: &mut Pending) -> Self {
        group(state, 0).job.as_mut().unwrap().wait_ready();
        let group = group(state, 1);
        let previous = group.job.take().unwrap();
        let (send, status) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        group.job = Some(WorkerJob::spawn_waking("Kill gap", move |permit| {
            // Preserve the original completion flags, but delay enqueue.
            let result = previous.wait_result();
            send.send(false).unwrap();
            wait.recv().unwrap();
            send.send(permit.cancelled()).unwrap();
            result
        }));
        Self { release, status }
    }
    fn arrived(&self) {
        assert!(!receive(&self.status));
    }
    fn release(&self, cancelled: bool) {
        self.release.send(()).unwrap();
        assert_eq!(receive(&self.status), cancelled);
    }
}

#[test]
fn both_admission_boundaries_reject_stale_origin_witnesses() {
    for finish in [false, true] {
        for mismatch in ["frame", "window", "runtime", "resource", "empty"] {
            let (_files, mut nav, mut work) = buffer_list::kill_fixture();
            let (origin, key) = (nav.selected_id, nav.key());
            let mut result = prepared(&mut work);
            match mismatch {
                "frame" => result.windows[0].reference.frame = FrameId(1),
                "window" => result.windows[0].reference.window = WindowId::at(9),
                "runtime" => {
                    let target = result.windows[1].target.as_ref().unwrap();
                    result.origin = target.runtime.unwrap();
                    result.resource = target.resource.as_ref().unwrap().clone();
                }
                "resource" => {
                    let resource = &mut result.resource;
                    *resource =
                        ResourceData::new(resource.bytes.to_vec(), resource.revision.clone());
                }
                "empty" => result.windows.clear(),
                _ => unreachable!(),
            }
            assert!(admit(&mut nav, result, finish).is_err(), "{mismatch}");
            assert_eq!((nav.selected_id, nav.key()), (origin, key));
            assert!(nav.store.resource_snapshot(origin.unwrap()).is_some());
            let mut peers = nav.attached_windows.values();
            assert!(peers.all(|peer| peer.state.selected_id == origin));
        }
    }
}
#[test]
fn completion_gap_and_deadline_preserve_one_atomic_publication() {
    for (case, expired, queued, cancelled, peer_target, notice_count) in [
        ("gap", false, false, false, "c.org", 0),
        ("queued-deadline", true, true, false, "c.org", 0),
        ("empty-deadline", true, false, true, "a.org", 1),
    ] {
        let (_files, mut nav, mut work) = buffer_list::kill_fixture();
        let origin = nav.selected_id;
        let SourceJob::Kill(job) = &mut work else {
            panic!("existing visit owns the batch")
        };
        let barrier = Barrier::hold(pending(job));
        barrier.arrived();
        for _ in 0..2 {
            assert!(job.poll().is_none());
            assert!(pending(job).armed.load(Ordering::Acquire));
        }
        assert_eq!(nav.selected_id, origin, "{case}");
        if !cancelled {
            barrier.release(cancelled);
        }
        let state = pending(job);
        if queued {
            group(state, 1).job.as_mut().unwrap().wait_ready();
        }
        if expired {
            let group = group(state, 1);
            group.due = Instant::now();
            state.due = Some(group.due);
        }
        if cancelled {
            assert!(job.poll().is_none());
            let state = pending(job);
            assert!(group(state, 1).job.is_none(), "{case}");
            let notice = state.windows[1].notice.as_ref().unwrap();
            assert!(notice.contains("timed out"), "{case}");
            barrier.release(cancelled);
        }
        let notices = admit(&mut nav, prepared(&mut work), false).unwrap();
        assert_eq!(notices.len(), notice_count, "{case}");
        assert_ne!(nav.selected_id, origin, "{case}");
        let peer = nav.attached_windows.values().next().unwrap();
        let key = nav.parked_key(peer).unwrap();
        assert_eq!(key.0.file_name().unwrap(), peer_target, "{case}");
        assert!(
            work.poll().is_none(),
            "{case}: a late result cannot publish twice"
        );
    }
}
