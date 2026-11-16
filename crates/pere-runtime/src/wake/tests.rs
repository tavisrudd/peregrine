use super::*;

#[test]
fn hint_capture_defaults_to_c1_and_invalid_values_keep_kernel_wait() {
    use std::ffi::OsStr;
    assert_eq!(wait_hint(None), Some(0));
    for (text, expected) in [
        ("0x00", Some(0)),
        ("0xf0", Some(240)),
        ("240", Some(240)),
        ("0x01", Some(1)),
        ("-1", None),
        ("4294967296", None),
        ("oops", None),
    ] {
        assert_eq!(wait_hint(Some(OsStr::new(text))), expected);
    }
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn feature_gate_rejects_missing_instructions_and_noninvariant_tsc() {
    let amd = [
        u32::from_le_bytes(*b"Auth"),
        u32::from_le_bytes(*b"enti"),
        u32::from_le_bytes(*b"cAMD"),
    ];
    assert!(MonitoredWait::supported(0x8000_0007, amd, 1 << 29, 1 << 8));
    assert!(!MonitoredWait::supported(0x8000_0000, amd, 1 << 29, 1 << 8));
    assert!(!MonitoredWait::supported(0x8000_0007, amd, 0, 1 << 8));
    assert!(!MonitoredWait::supported(0x8000_0007, amd, 1 << 29, 0));
    assert!(!MonitoredWait::supported(
        0x8000_0007,
        [0; 3],
        1 << 29,
        1 << 8
    ));
    assert!(MonitoredWait::monitor_geometry(64, 64));
    assert!(MonitoredWait::monitor_geometry(128, 128));
    for (minimum, maximum) in [(0, 0), (8, 8), (64, 128), (256, 256), (48, 48)] {
        assert!(!MonitoredWait::monitor_geometry(minimum, maximum));
    }
    let wait = MonitoredWait {
        hint: 0,
        ticks_per_second: 2_000_000_000,
        instructions: Instructions::Mwaitx,
    };
    assert_eq!(wait.ticks(std::time::Duration::from_micros(250)), 500_000);
    assert_eq!(wait.ticks(std::time::Duration::from_nanos(1)), 2);
    assert_eq!(wait.ticks(std::time::Duration::from_secs(10)), u32::MAX);
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn mwaitx_keeps_a_three_second_window_and_needs_no_power_answer() {
    assert_eq!(
        Instructions::Mwaitx.window(None),
        std::time::Duration::from_secs(3)
    );
    assert_eq!(Instructions::Mwaitx.power_rule(), PowerRule::Always);
    let battery = PowerState {
        source: super::PowerSource::Battery,
        low_power: false,
    };
    assert_eq!(
        Instructions::Mwaitx.window(Some(battery)),
        std::time::Duration::from_secs(3)
    );
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn publication_before_and_after_arming_never_enters_a_stale_wait() {
    struct Fake<'a> {
        publish_on_arm: bool,
        doorbell: &'a Doorbell,
        arms: usize,
        sleeps: usize,
    }
    impl WaitBackend for Fake<'_> {
        fn arm(&mut self, doorbell: &Doorbell) {
            assert!(std::ptr::eq(doorbell, self.doorbell));
            self.arms += 1;
            if self.publish_on_arm {
                self.doorbell.tail.fetch_add(1, Ordering::Release);
            }
        }
        fn sleep(&mut self, ticks: u32, hint: u32) {
            assert_eq!((ticks, hint), (123, 0xf0));
            self.sleeps += 1;
        }
    }
    for stage in 0..5 {
        let doorbell = Doorbell::new();
        let epoch = &doorbell.tail;
        let observed = epoch.load(Ordering::Acquire);
        if stage == 0 {
            epoch.fetch_add(1, Ordering::Release);
        }
        let mut fake = Fake {
            publish_on_arm: stage == 1,
            doorbell: &doorbell,
            arms: 0,
            sleeps: 0,
        };
        monitored_step(
            &doorbell,
            observed,
            || {
                if stage == 2 {
                    epoch.fetch_add(1, Ordering::Release);
                }
                Ok(stage == 3)
            },
            &mut fake,
            123,
            0xf0,
        )
        .unwrap();
        assert_eq!(fake.arms, usize::from(stage != 0));
        assert_eq!(fake.sleeps, usize::from(stage == 4));
        if stage == 4 {
            assert_eq!(epoch.load(Ordering::Acquire), observed);
        }
    }
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn delayed_hint_clear_cannot_override_authoritative_post_arm_readiness() {
    struct DelayedClear<'a> {
        bits: &'a AtomicU64,
        committed: &'a AtomicBool,
        publish_on_arm: bool,
        slept: bool,
    }
    impl WaitBackend for DelayedClear<'_> {
        fn arm(&mut self, _: &Doorbell) {
            if self.publish_on_arm {
                self.committed.store(true, Ordering::Release);
                self.bits.fetch_or(WORKER_RESULTS, Ordering::Release);
            }
            // Model an old collection clear delayed until after a new
            // publication. The transport word alone cannot prove empty.
            self.bits.store(0, Ordering::Relaxed);
        }
        fn sleep(&mut self, _: u32, _: u32) {
            self.slept = true;
        }
    }
    for during_arm in [false, true] {
        let tail = Doorbell::new();
        let bits = AtomicU64::new(0);
        let committed = AtomicBool::new(false);
        if !during_arm {
            committed.store(true, Ordering::Release);
            bits.fetch_or(WORKER_RESULTS, Ordering::Release);
        }
        let mut backend = DelayedClear {
            bits: &bits,
            committed: &committed,
            publish_on_arm: during_arm,
            slept: false,
        };
        monitored_step(
            &tail,
            0,
            || Ok(committed.load(Ordering::Acquire)),
            &mut backend,
            1,
            0,
        )
        .unwrap();
        assert_eq!(bits.load(Ordering::Acquire), 0);
        assert!(!backend.slept);
    }
}

#[cfg(all(
    target_arch = "x86_64",
    not(all(target_os = "wasi", target_vendor = "wasmer"))
))]
#[test]
fn native_wait_returns_on_publication_and_bounded_timeout() {
    let Some(mut hardware) = MonitoredWait::detect(Some(0)) else {
        return;
    };
    let doorbell = std::sync::Arc::new(Doorbell::new());
    let epoch = &doorbell.tail;
    let go = std::sync::Arc::new(AtomicBool::new(false));
    let value = std::sync::Arc::new(AtomicU64::new(0));
    // A timeout is a recheck, with no fabricated publication.
    monitored_step(&doorbell, 0, || Ok(false), &mut hardware, 1, 0).unwrap();
    assert_eq!(epoch.load(Ordering::Acquire), 0);
    let (sender_doorbell, sender_go, sender_value) = (doorbell.clone(), go.clone(), value.clone());
    let job = crate::worker::WorkerJob::spawn("Native wait publication", move |permit| {
        while !sender_go.load(Ordering::Acquire) {
            if permit.cancelled() {
                return Err("cancelled".into());
            }
            std::thread::yield_now();
        }
        sender_value.store(42, Ordering::Relaxed);
        sender_doorbell.tail.fetch_add(1, Ordering::Release);
        Ok(())
    });
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while epoch.load(Ordering::Acquire) == 0 {
        assert!(
            Instant::now() < deadline,
            "publication did not reach monitored consumer"
        );
        monitored_step(
            &doorbell,
            0,
            || {
                go.store(true, Ordering::Release);
                Ok(false)
            },
            &mut hardware,
            100_000,
            0,
        )
        .unwrap();
    }
    assert_eq!(value.load(Ordering::Relaxed), 42);
    job.wait_result().unwrap();
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn warm_monitor_rechecks_and_returns_allocate_nothing() {
    struct Fake;
    impl WaitBackend for Fake {
        fn arm(&mut self, _: &Doorbell) {}
        fn sleep(&mut self, _: u32, _: u32) {}
    }
    let doorbell = Doorbell::new();
    let mut backend = test_waits::Entered {
        backend: Fake,
        entered: None,
    };
    let (_, allocations) = pere_test_support::count_allocations(|| {
        for _ in 0..32 {
            monitored_step(&doorbell, 0, || Ok(false), &mut backend, 1, 0).unwrap();
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn startup_audit_capture_is_scoped_and_unarmed_capture_allocates_nothing() {
    let (_, allocations) = pere_test_support::count_allocations(|| {
        for _ in 0..32 {
            assert!(NotificationContext::current_startup_audit_context().is_none());
        }
    });
    assert_eq!(allocations, 0);
    {
        let _scope = NotificationContext::capture()
            .audit_startup_for_test()
            .install();
        let captured = NotificationContext::current_startup_audit_context().unwrap();
        let _nested = captured.install();
        assert!(NotificationContext::startup_audited());
    }
    assert!(NotificationContext::current_startup_audit_context().is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn worker_inherits_the_armed_startup_audit() {
    let _audit = crate::startup_audit::forbid();
    let job = crate::worker::WorkerJob::spawn("Audit context", |_| {
        Ok(NotificationContext::startup_audited())
    });
    assert!(job.wait_result().unwrap());
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn worker_and_nested_worker_publish_directly_to_the_session_doorbell() {
    let wake = UiWake::new().unwrap();
    let expected = std::sync::Arc::clone(&wake.notifier);
    let before = expected.worker_bits();
    let job = crate::worker::WorkerJob::spawn("Epoch parent", move |_| {
        let capture = NotificationContext::capture();
        assert!(std::sync::Arc::ptr_eq(
            capture.notifier.as_ref().unwrap(),
            &expected
        ));
        let child = crate::worker::WorkerJob::spawn("Epoch child", move |_| {
            let capture = NotificationContext::capture();
            assert!(std::sync::Arc::ptr_eq(
                capture.notifier.as_ref().unwrap(),
                &expected
            ));
            // No SIGWINCH or listener is involved in this publication.
            published();
            Ok(())
        });
        child.wait_result()
    });
    job.wait_result().unwrap();
    assert!(wake.notifier.worker_bits() > before);
    assert!(wake.poll(std::time::Duration::ZERO).unwrap());
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn session_notification_retains_publication_and_isolates_monitored_line() {
    use std::time::Duration;
    let wake = UiWake::new().unwrap();
    assert_eq!(std::mem::size_of::<UiLines>(), 384);
    let epoch_line = std::ptr::addr_of!(wake.notifier.lines.doorbell) as usize / 128;
    assert_ne!(
        epoch_line,
        std::ptr::addr_of!(wake.notifier.writer) as usize / 128
    );
    assert_ne!(
        epoch_line,
        std::ptr::addr_of!(wake.notifier.reader) as usize / 128
    );
    let before = wake.notifier.worker_bits();
    wake.notifier.notify_for(WORKER_RESULTS);
    assert!(wake.poll(Duration::ZERO).unwrap());
    assert!(wake.notifier.worker_bits() > before);
    wake.consume().unwrap();
    // Another publication after drain must retain a kernel wake as well.
    wake.notifier.notify_for(WORKER_RESULTS);
    assert!(wake.poll(Duration::ZERO).unwrap());
}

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
    let ((), allocations) = pere_test_support::count_allocations(|| {
        std::assert_matches!(worker_cause(id, Origin::Worker), Some(Record::WorkerCause {
            id: actual, initiating: parent, command: Some(actual_command)
        }) if actual == id && parent == initiating && actual_command == command
        );
        assert!(worker_cause(id, Origin::File).is_none());
        let _independent = event_trace::without_context();
        assert!(worker_cause(id, Origin::Worker).is_none());
    });
    assert_eq!(allocations, 0);
    let _different = event_trace::context_guard(Context::root(event_trace::new_event_id()));
    std::assert_matches!(
        worker_cause(id, Origin::Worker),
        Some(Record::WorkerCause { command: None, .. })
    );
}

#[test]
fn worker_publication_label_is_thread_local_nested_and_zero_alloc() {
    assert_eq!(TASK_NAME.with(std::cell::Cell::get), None);
    let (_, allocations) = pere_test_support::count_allocations(|| {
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
    pending.replace(Origin::Key, EventId(1));
    assert!(
        pending
            .take()
            .all(|(_, origin)| origin != Origin::AsyncPreview)
    );
    assert_eq!(pending.replace(Origin::File, EventId(11)), None);
    assert_eq!(pending.replace(Origin::Socket, EventId(12)), None);
    assert_eq!(
        pending.replace(Origin::File, EventId(13)),
        Some(EventId(11))
    );
    let ((), allocations) = pere_test_support::count_allocations(|| {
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

/// A test can suppress its own fallback without changing another session.
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
#[test]
fn scoped_fallback_suppression_does_not_notify_another_wake() {
    if !crate::test_support::run_isolated(
        "wake::tests::scoped_fallback_suppression_does_not_notify_another_wake",
        |_| {},
    ) {
        return;
    }
    let wake = UiWake::new().unwrap();
    let other = std::thread::spawn(|| {
        let _scope = NotificationContext::capture()
            .suppress_fallback_for_test()
            .install();
        result_ready();
        result_ready_for(MODE_RESULTS);
    });
    other.join().unwrap();
    assert!(!wake.poll(std::time::Duration::from_millis(100)).unwrap());
    assert_eq!(wake.notifier.take_worker_word(), 0);
}

#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
mod darwin_policy {
    use super::super::darwin::{
        PowerSource, PowerState, parse_low_power, parse_source, wfxt_from_sysctl,
    };
    use super::super::{Instructions, PowerRule};

    // Captured on an M1 Pro, macOS 27.2.1: `pmset -g batt` and `pmset -g`
    // on mains, and on battery in Low Power Mode.
    const BATT_MAINS: &str = include_str!("../../../../tests/fixtures/pmset/ac-batt.txt");
    const BATT_BATTERY: &str = include_str!("../../../../tests/fixtures/pmset/lpm-batt.txt");
    const SETTINGS: &str = include_str!("../../../../tests/fixtures/pmset/ac-g.txt");
    const SETTINGS_LOW_POWER: &str = include_str!("../../../../tests/fixtures/pmset/lpm-g.txt");
    const BATT_DESKTOP: &str = "Now drawing from 'AC Power'\n";

    #[test]
    fn captured_pmset_output_reads_as_the_power_state_it_was_taken_in() {
        let read = |batt, settings| {
            let source = parse_source(batt)?;
            let low_power = parse_low_power(settings)?;
            Some(PowerState { source, low_power })
        };
        let mains = read(BATT_MAINS, SETTINGS).unwrap();
        assert_eq!(mains.source, PowerSource::Mains);
        assert!(!mains.low_power);
        assert!(mains.permits_hardware_wait());
        let low_power = read(BATT_BATTERY, SETTINGS_LOW_POWER).unwrap();
        assert_eq!(low_power.source, PowerSource::Battery);
        assert!(low_power.low_power);
        assert!(!low_power.permits_hardware_wait());
        // Battery with Low Power Mode off: no capture of its own, so the
        // battery source line with the mains settings.
        let battery = read(BATT_BATTERY, SETTINGS).unwrap();
        assert_eq!(battery.source, PowerSource::Battery);
        assert!(!battery.low_power);
        assert!(battery.permits_hardware_wait());
        // Low Power Mode on mains keeps the kernel wait too.
        assert!(
            !read(BATT_MAINS, SETTINGS_LOW_POWER)
                .unwrap()
                .permits_hardware_wait()
        );
    }

    #[test]
    fn pmset_source_names_mains_and_battery_and_nothing_else() {
        assert_eq!(parse_source(BATT_MAINS), Some(PowerSource::Mains));
        assert_eq!(parse_source(BATT_DESKTOP), Some(PowerSource::Mains));
        assert_eq!(parse_source(BATT_BATTERY), Some(PowerSource::Battery));
        for text in [
            "",
            "Now drawing from 'UPS Power'\n",
            "Now drawing from 'AC Pow",
            "pmset: unknown option\n",
        ] {
            assert_eq!(parse_source(text), None, "{text:?}");
        }
    }

    #[test]
    fn pmset_low_power_reads_the_settings_in_use() {
        assert_eq!(parse_low_power(SETTINGS), Some(false));
        assert_eq!(parse_low_power(SETTINGS_LOW_POWER), Some(true));
        // Releases naming it powermode: 1 is Low Power, 2 High Power.
        let named = SETTINGS.replace("lowpowermode         0", " powermode            1");
        assert_eq!(parse_low_power(&named), Some(true));
        let high = SETTINGS.replace("lowpowermode         0", " powermode            2");
        assert_eq!(parse_low_power(&high), Some(false));
        // A Mac without the setting has no Low Power Mode.
        let absent = SETTINGS.replace(" lowpowermode         0\n", "");
        assert_eq!(parse_low_power(&absent), Some(false));
        // No settings section, or an unreadable value, is no answer.
        assert_eq!(parse_low_power(""), None);
        assert_eq!(parse_low_power(" lowpowermode 0\n"), None);
        let garbled = SETTINGS.replace("lowpowermode         0", "lowpowermode         on");
        assert_eq!(parse_low_power(&garbled), None);
    }

    #[test]
    fn wfe_runs_on_either_source_outside_low_power_mode() {
        let state = |source, low_power| Some(PowerState { source, low_power });
        let rule = Instructions::Wfe { wfxt: false }.power_rule();
        assert_eq!(rule, PowerRule::OutsideLowPower);
        assert!(rule.permits(state(PowerSource::Mains, false)));
        assert!(rule.permits(state(PowerSource::Battery, false)));
        assert!(!rule.permits(state(PowerSource::Mains, true)));
        assert!(!rule.permits(state(PowerSource::Battery, true)));
        // No answer yet, or a failed read, keeps the kernel wait.
        assert!(!rule.permits(None));
        // MWAITX never waits for a power answer.
        assert!(PowerRule::Always.permits(None));
        assert!(PowerRule::Always.permits(state(PowerSource::Battery, true)));
    }

    #[test]
    fn wfet_only_where_the_sysctl_reports_it() {
        assert!(wfxt_from_sysctl(Some(1)));
        for value in [None, Some(0), Some(2), Some(-1)] {
            assert!(!wfxt_from_sysctl(value), "{value:?}");
        }
    }

    #[test]
    fn macos_window_follows_the_power_state() {
        let state = |source, low_power| Some(PowerState { source, low_power });
        let second = std::time::Duration::from_secs(1);
        for wfxt in [false, true] {
            let wfe = Instructions::Wfe { wfxt };
            assert_eq!(wfe.window(state(PowerSource::Mains, false)), second);
            assert_eq!(
                wfe.window(state(PowerSource::Battery, false)),
                std::time::Duration::from_millis(500)
            );
            // Unread or failed: the mains length, with the kernel wait
            // standing in until an answer permits the hardware wait.
            assert_eq!(wfe.window(None), second);
            assert!(wfe.description().contains("500 ms on battery"));
        }
        assert!(
            Instructions::Wfe { wfxt: true }
                .description()
                .contains("WFET")
        );
        assert!(
            Instructions::Mwaitx
                .description()
                .contains("3 s active window")
        );
    }
}
