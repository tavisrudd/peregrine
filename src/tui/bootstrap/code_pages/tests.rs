use super::*;

#[test]
fn relocated_text_is_rounded_without_including_data_or_overflow() {
    let rx = libc::PF_R | libc::PF_X;
    assert_eq!(
        text_range(0x10000, 0x123, 0x2345, rx, 4096),
        Some(0x10000..0x13000)
    );
    assert!(text_range(0, 0x1000, 4096, libc::PF_R | libc::PF_W, 4096).is_none());
    assert!(text_range(0, 0x1000, 4096, libc::PF_X, 4096).is_none());
    assert!(text_range(0, 0x1000, 0, rx, 4096).is_none());
    assert!(text_range(usize::MAX, 1, 1, rx, 4096).is_none());
    assert!(text_range(0, usize::MAX - 1, 1, rx, 4096).is_none());
    assert!(text_range(0, 0x1000, 4096, rx, 0).is_none());
}

#[test]
fn only_unsupported_advice_falls_back_and_failures_are_preserved() {
    let mut calls = Vec::new();
    assert!(
        advise(|advice| {
            calls.push(advice);
            if advice == libc::MADV_POPULATE_READ {
                Err(io::Error::from_raw_os_error(libc::EINVAL))
            } else {
                Ok(())
            }
        })
        .unwrap()
    );
    assert_eq!(calls, [libc::MADV_POPULATE_READ, libc::MADV_WILLNEED]);
    let mut count = 0;
    assert!(
        !advise(|_| {
            count += 1;
            Ok(())
        })
        .unwrap()
    );
    assert_eq!(count, 1);
    let error = advise(|_| Err(io::Error::from_raw_os_error(libc::ENOMEM))).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::ENOMEM));
    let error = advise(|advice| {
        Err(io::Error::from_raw_os_error(
            if advice == libc::MADV_POPULATE_READ {
                libc::EINVAL
            } else {
                libc::EIO
            },
        ))
    })
    .unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::EIO));
}

#[test]
fn main_mapping_contains_our_code_and_never_contains_writable_data() {
    let ranges = executable_ranges().unwrap();
    let function = executable_ranges as *const () as usize;
    assert!(ranges.iter().any(|range| range.contains(&function)));
    let heap = Box::new(0u8);
    let address = &raw const *heap as usize;
    assert!(ranges.iter().all(|range| !range.contains(&address)));
}

#[test]
fn population_runs_off_the_caller_and_cancels_between_bounded_chunks() {
    use crate::worker::WorkerJob;
    use std::{sync::mpsc, thread, time::Duration};

    let caller = thread::current().id();
    let (entered, receive) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let (completed, result) = mpsc::channel();
    let job = WorkerJob::spawn("Code population test", move |permit| {
        let outcome = populate_ranges(
            permit,
            std::slice::from_ref(&(4096..4096 + 2 * CHUNK)),
            |start, length, advice| {
                assert_ne!(thread::current().id(), caller);
                assert_eq!(
                    (start, length, advice),
                    (4096, CHUNK, libc::MADV_POPULATE_READ)
                );
                entered.send(()).unwrap();
                gate.recv().unwrap();
                Ok(())
            },
        );
        completed.send(outcome).unwrap();
        Ok(())
    });
    // The worker is blocked in its first request; the caller owns its
    // returned handle already and can cancel without joining that request.
    receive.recv_timeout(Duration::from_secs(5)).unwrap();
    drop(job);
    release.send(()).unwrap();
    assert_eq!(
        result.recv_timeout(Duration::from_secs(5)).unwrap(),
        Err("cancelled".to_owned())
    );
}

#[test]
fn null_program_headers_are_rejected() {
    // SAFETY: zeroed loader metadata is valid for this synthetic callback;
    // its name points to a live empty C string and its headers are null.
    let mut info: libc::dl_phdr_info = unsafe { std::mem::zeroed() };
    let name = c"";
    info.dlpi_name = name.as_ptr();
    let mut walk = MappingWalk {
        page: 4096,
        ranges: Vec::new(),
        found: false,
        invalid: false,
    };
    // SAFETY: both pointers remain valid for the synchronous callback.
    let result = unsafe { collect(&mut info, 0, (&raw mut walk).cast()) };
    assert_eq!(result, 1);
    assert!(walk.found && walk.invalid && walk.ranges.is_empty());
}
