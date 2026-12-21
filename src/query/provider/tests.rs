use super::*;
use crate::document::OutlineDocument;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
static NEXT: AtomicUsize = AtomicUsize::new(0);
static QUERY_COMPLETION_NOTIFIED: AtomicBool = AtomicBool::new(false);

fn record_query_completion_notification() {
    QUERY_COMPLETION_NOTIFIED.store(true, Ordering::Release);
}
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = PathBuf::from(std::env::var_os("HOME").unwrap())
            .join(".cache/peregrine/scratch")
            .join(format!(
                "query-provider-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        std::fs::create_dir_all(&path).unwrap();
        // Origins carry resolved paths, so compare against the resolved root
        // even when ~/.cache/peregrine is a symlink.
        Self(std::fs::canonicalize(&path).unwrap())
    }
    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }
    fn prepare(&self, text: &str) -> (OutlineDocument, Arc<ResourceData>) {
        let path = self.write("host.org", text);
        let resource = ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
        let document = OutlineDocument::from_resource(
            &crate::document::mode::ORG_MODE,
            resource.clone(),
            &path,
        )
        .unwrap();
        (document, resource)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}
fn member(id: &str, groups: &str, title: &str) -> String {
    format!(
        "#+title: {title}\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: {id}\n:GROUPS: {groups}\n:END:\n* Content λ\n[[file:relative.org][member link]]\nBody\n"
    )
}
fn host(format: &str) -> String {
    format!(
        "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C14\n:END:\n* Members\nBefore\n#+BEGIN: pere-query :scope \".\" :entries files :query \"(contains GROUPS $CARD_ID)\" :format {format} :columns \"@title,CARD_ID\" :sort \"@title\"\nold rows\n#+END:\n* After\nTail\n"
    )
}
#[test]
fn query_provider_prepares_tables_lists_empty_results_and_errors() {
    let fixture = Fixture::new();
    fixture.write("member.org", &member("C22", "C14 C99", "Selected"));
    fixture.write("other.org", &member("C23", "C140", "Excluded"));
    for format in ["table", "list"] {
        let (document, _) = fixture.prepare(&host(format));
        assert!(document.contains("Selected"), "{}", &*document);
        assert!(!document.contains("Excluded"));
        assert!(!document.contains("old rows"));
        assert!(document.contains("Before") && document.contains("Tail"));
    }
    let (empty, _) = fixture.prepare(&host("table").replace("$CARD_ID", "\\\"C999\\\""));
    assert!(empty.contains("No matches"), "{}", &*empty);
    let (invalid, _) = fixture.prepare(&host("table").replace("contains GROUPS", "unknown GROUPS"));
    assert!(invalid.contains("Query error"), "{}", &*invalid);
}
#[test]
fn query_files_glob_narrows_a_scope_before_the_file_budget() {
    let fixture = Fixture::new();
    let write = |name: &str, text: &str| {
        let path = fixture.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("C22/index.org", &member("C22", "C14", "Selected"));
    write("C22/report.org", &member("C22", "C14", "Attached report"));
    write("C23/index.org", &member("C23", "C14", "Ignored card"));
    write("C23/.ignore", "index.org\n");
    write("deep/C24/index.org", &member("C24", "C14", "Deeper card"));
    let with_glob = |glob: &str| {
        host("list").replace(
            ":entries files",
            &format!(":files \"{glob}\" :entries files"),
        )
    };
    let (document, _) = fixture.prepare(&with_glob("C*/index.org"));
    assert!(document.contains("Selected"), "{}", &*document);
    for excluded in ["Attached report", "Ignored card", "Deeper card"] {
        assert!(!document.contains(excluded), "{}", &*document);
    }
    let (document, _) = fixture.prepare(&with_glob("**/index.org"));
    assert!(document.contains("Selected") && document.contains("Deeper card"));
    // Two blocks over one directory keep separate listings.
    let both = format!("{}{}", with_glob("C*/index.org"), {
        let text = with_glob("C*/report.org");
        text[text.find("#+BEGIN").unwrap()..].to_owned()
    });
    let (document, _) = fixture.prepare(&both);
    assert!(document.contains("Selected") && document.contains("Attached report"));

    let data = fixture.0.join("C22/data");
    std::fs::create_dir(&data).unwrap();
    for index in 0..=crate::query::MAX_FILES {
        std::fs::File::create(data.join(format!("{index}.txt"))).unwrap();
    }
    let (document, _) = fixture.prepare(&host("list"));
    assert!(
        document.contains("scope lists more than 10000 files"),
        "{}",
        &*document
    );
    for glob in ["C*/index.org", "**/index.org"] {
        let (document, _) = fixture.prepare(&with_glob(glob));
        assert!(document.contains("Selected"), "{}", &*document);
    }
}
#[test]
fn query_refresh_checks_only_files_the_glob_selects() {
    let fixture = Fixture::new();
    fixture.write("card-1.org", &member("C22", "C14", "Original"));
    let text = host("list").replace(":entries files", ":files \"card-*.org\" :entries files");
    let (provider, _) = prepared_queries(&fixture, &text);
    let changed = || {
        let cache = provider.cache.lock().unwrap();
        let facts = &cache.as_ref().unwrap().dependencies;
        facts.changed(&WorkerPermit::for_test()).unwrap()
    };
    assert!(!changed());
    fixture.write("notes.org", "* Unrelated\n");
    assert!(!changed());
    fixture.write("card-2.org", &member("C23", "C14", "Added"));
    assert!(changed());
}
#[test]
fn query_members_select_their_mode_through_the_session_catalog() {
    use crate::tui::keymap::registry::{DerivedMode, registered_catalog};
    let (registered, _) = registered_catalog(DerivedMode::of(&crate::document::mode::ORG_MODE));
    let builtin: Arc<pere_core::mode::Catalog> = crate::test_fixtures::catalog();
    let fixture = Fixture::new();
    let nested = "#+BEGIN: pere-query :scope \".\" :entries files :query \"(contains GROUPS $CARD_ID)\"\n#+END:\n";
    fixture.write(
        "member.derived",
        &format!("{}{nested}", member("C22", "C14", "Registered")),
    );
    for (catalog, expected) in [(&registered, true), (&builtin, false)] {
        for format in ["table", "include"] {
            let text = host(format);
            let path = fixture.write("host.org", &text);
            let resource = ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
            let document = OutlineDocument::prepare_resource(
                &crate::document::mode::ORG_MODE,
                resource,
                &path,
                Escapes::Dropped,
                catalog,
            )
            .unwrap()
            .document;
            assert_eq!(document.contains("Registered"), expected, "{}", &*document);
            if format == "include" {
                // The included member's own query block is found through
                // its registered Org-derived mode.
                assert_eq!(
                    document.contains("Nested query suppressed"),
                    expected,
                    "{}",
                    &*document
                );
            }
        }
    }
}
#[test]
fn query_provider_includes_use_exact_generic_member_and_host_snapshots() {
    let fixture = Fixture::new();
    let member_text = member("C22", "C14", "Included");
    let member_path = fixture.write("member.org", &member_text);
    let (document, resource) = fixture.prepare(&host("include"));
    assert!(document.contains("** Content λ"), "{}", &*document);
    let heading = document.find("** Content λ").unwrap();
    let suffix = document.origins().resolve(heading + 2).unwrap();
    assert_eq!(suffix.source.path, member_path);
    assert_eq!(suffix.offset, member_text.find("* Content λ").unwrap() + 1);
    let target = document.find("file:relative.org").unwrap();
    let link = document.origins().resolve(target).unwrap();
    assert_eq!(link.offset, member_text.find("file:relative.org").unwrap());
    std::fs::write(&member_path, "changed disk bytes").unwrap();
    assert_eq!(source_text(&link.source), member_text);
    let tail = document
        .origins()
        .resolve(document.find("Tail").unwrap())
        .unwrap();
    assert!(Arc::ptr_eq(&tail.source.resource, &resource));
}
#[test]
fn query_provider_sanitizes_host_and_members_without_changing_raw_origins() {
    let fixture = Fixture::new();
    let controls = "ESC \u{1b} C1 \u{85} bidi \u{202e} unchanged λ界";
    let member_text = format!("{}{}\n", member("C22", "C14", "Included"), controls);
    let member_path = fixture.write("member.org", &member_text);
    let host_text = format!("{}{}\n", host("include"), controls);
    let (document, host_resource) = fixture.prepare(&host_text);
    let safe = pere_text::sanitize_text(Cow::Borrowed(controls));
    assert_eq!(document.matches(safe.as_ref()).count(), 2);
    assert!(!document.contains(['\u{1b}', '\u{85}', '\u{202e}']));
    let positions: Vec<_> = document
        .match_indices(safe.as_ref())
        .map(|(offset, _)| offset)
        .collect();
    for (index, position) in positions.into_iter().enumerate() {
        let raw = if index == 0 { &member_text } else { &host_text };
        let raw_start = raw.find(controls).unwrap();
        for unsafe_text in ["\u{1b}", "\u{85}", "\u{202e}"] {
            let offset = controls.find(unsafe_text).unwrap();
            let origin = document.origins().resolve(position + offset).unwrap();
            assert_eq!(origin.offset, raw_start + offset);
            assert_eq!(source_text(&origin.source), raw);
            if index == 0 {
                assert_eq!(origin.source.path, member_path);
            } else {
                assert!(Arc::ptr_eq(&origin.source.resource, &host_resource));
            }
            // Both ASCII replacement bytes for one C1 scalar name its start.
            if unsafe_text == "\u{85}" {
                assert_eq!(
                    document
                        .origins()
                        .resolve(position + offset + 1)
                        .unwrap()
                        .offset,
                    origin.offset
                );
            }
        }
        let offset = controls.find("λ界").unwrap();
        let origin = document.origins().resolve(position + offset).unwrap();
        assert_eq!(origin.offset, raw_start + offset);
    }
    assert_eq!(std::fs::read_to_string(member_path).unwrap(), member_text);
    assert_eq!(host_resource.text().unwrap(), host_text);
}

#[test]
fn query_provider_rejects_nonidentity_host_projection_before_slicing() {
    let fixture = Fixture::new();
    let text = host("table");
    let path = fixture.write("host.org", &text);
    let resource = ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
    let host = Arc::new(Source { path, resource });
    let projection = Projection::plain(Cow::Owned(format!("prefix\n{text}")));
    let job = crate::worker::WorkerJob::spawn("transformed host fixture", move |permit| {
        evaluate(
            permit,
            &crate::document::mode::ORG_MODE,
            &crate::test_fixtures::CATALOG,
            projection,
            host,
        )
        .map(|_| ())
    });
    let result = job.wait_result();
    assert!(result.unwrap_err().contains("identity host projection"));
}

#[test]
fn query_provider_literals_cycles_and_repeated_includes_keep_distinct_semantics() {
    let fixture = Fixture::new();
    fixture.write("member.org", &member("C22", "C14", "Included"));
    let example_host = host("table");
    let envelope = &example_host[example_host.find("#+BEGIN:").unwrap()
        ..example_host.find("#+END:").unwrap() + "#+END:\n".len()];
    let literal = format!("#+begin_example\n{envelope}#+end_example\n* Outside\n");
    let (document, _) = fixture.prepare(&literal);
    assert_eq!(&*document, literal);
    let cycle = host("include")
        .replace(":scope \".\"", ":scope file")
        .replace("(contains GROUPS $CARD_ID)", "(exists CARD_ID)");
    let (document, _) = fixture.prepare(&cycle);
    assert!(document.contains("include cycle"), "{}", &*document);
    let text = host("include");
    let block =
        &text[text.find("#+BEGIN:").unwrap()..text.find("#+END:").unwrap() + "#+END:\n".len()];
    let repeated = format!("{text}{block}");
    let (document, _) = fixture.prepare(&repeated);
    let target = document.find("file:relative.org").unwrap();
    let origin = document.origins().resolve(target).unwrap();
    assert!(document.origins().locate(&origin).is_none());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            let found = document.origins().resolve(target).unwrap();
            assert_eq!(found.line_column(), origin.line_column());
            assert!(document.origins().locate(&found).is_none());
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn query_provider_uses_active_org_mode_for_an_extensionless_host() {
    let fixture = Fixture::new();
    let text = host("table")
        .replace(":scope \".\"", ":scope file")
        .replace("(contains GROUPS $CARD_ID)", "(exists CARD_ID)");
    let path = fixture.write("explicit-mode", &text);
    let resource = ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
    let document =
        OutlineDocument::from_resource(&crate::document::mode::ORG_MODE, resource, &path).unwrap();
    assert!(document.contains("C14"), "{}", &*document);
    assert!(!document.contains("Query error"), "{}", &*document);
}

#[test]
fn query_canonicalization_errors_name_the_operation_and_attempted_path() {
    let fixture = Fixture::new();
    let source = host("table");
    let resource = ResourceData::new(source.as_bytes().to_vec(), None);
    let attempted = fixture.0.join("missing-host.org");

    let mut initial = Queries::new(
        &crate::document::mode::ORG_MODE,
        runtime::Context::for_test(),
    );
    initial.path = attempted.clone();
    initial.initialize(resource.clone());
    let effect = wait_effect(&initial);
    let initial_error = match effect.result {
        Err(error) => error.to_string(),
        Ok(_) => panic!("initial adoption unexpectedly canonicalized a missing path"),
    };

    let ordinary = Queries::new(
        &crate::document::mode::ORG_MODE,
        runtime::Context::for_test(),
    );
    let ticket = ordinary.context.request();
    let ordinary_error = match ordinary.prepare(
        &source,
        &resource,
        &attempted,
        Escapes::Dropped,
        ticket,
        &WorkerPermit::for_test(),
    ) {
        Err(error) => error,
        Ok(_) => panic!("ordinary preparation unexpectedly canonicalized a missing path"),
    };

    assert_eq!(initial_error, ordinary_error);
    assert!(initial_error.contains("Could not canonicalize query source"));
    assert!(initial_error.contains(&crate::paths::display_home_path(&attempted)));
}

#[test]
fn query_provider_rejects_late_cache_admission_and_invalidates_removed_queries() {
    use crate::worker::WorkerJob;
    let fixture = Fixture::new();
    fixture.write("member.org", &member("C22", "C14", "Included"));
    let text = host("table");
    let path = fixture.write("host.org", &text).canonicalize().unwrap();
    let old_resource = ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
    let context = runtime::Context::for_test();
    let queries = Arc::new(Queries::new(
        &crate::document::mode::ORG_MODE,
        context.clone(),
    ));
    let old_ticket = context.request();
    let (ready, prepared) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let older_queries = queries.clone();
    let old_path = path.clone();
    let job = WorkerJob::spawn("query overlap fixture", move |permit| {
        let source = old_resource.text().unwrap();
        let host = Arc::new(Source {
            path: old_path.clone(),
            resource: old_resource.clone(),
        });
        let (_, index) = evaluate(
            permit,
            &crate::document::mode::ORG_MODE,
            &crate::test_fixtures::CATALOG,
            Projection::plain(Cow::Borrowed(source)),
            host.clone(),
        )?;
        ready.send(()).unwrap();
        wait.recv().unwrap();
        older_queries.admit_cache(old_ticket, index, host, Escapes::Dropped, permit)
    });
    prepared.recv().unwrap();
    let newer_ticket = context.request();
    let newer_resource =
        ResourceData::from_file(format!("{text}New host bytes\n").into_bytes(), None, &path);
    queries
        .prepare(
            newer_resource.text().unwrap(),
            &newer_resource,
            &path,
            Escapes::Dropped,
            newer_ticket,
            &WorkerPermit::for_test(),
        )
        .unwrap();
    release.send(()).unwrap();
    assert!(job.wait_result().unwrap_err().contains("superseded"));
    {
        let cache = queries.cache.lock().unwrap();
        let cache = cache.as_ref().unwrap();
        assert_eq!(cache.ticket, newer_ticket);
        assert!(context.current(cache.ticket));
        assert!(Arc::ptr_eq(&cache.host.resource, &newer_resource));
    }
    let delayed_plain = "* Older no-query host\n";
    queries
        .prepare_immediate(
            delayed_plain,
            &ResourceData::new(delayed_plain.as_bytes().to_vec(), None),
            &path,
            Escapes::Dropped,
            old_ticket,
        )
        .unwrap()
        .unwrap();
    assert!(queries.enabled());
    assert!(queries.due().is_some());
    let removed = ResourceData::new(b"* Queries removed\n".to_vec(), None);
    let removed_ticket = context.request();
    queries
        .prepare_immediate(
            removed.text().unwrap(),
            &removed,
            &path,
            Escapes::Dropped,
            removed_ticket,
        )
        .unwrap()
        .unwrap();
    let cache = queries.cache.lock().unwrap();
    assert!(!context.current(cache.as_ref().unwrap().ticket));
    assert!(queries.poll().is_none() && queries.due().is_none());
}

#[test]
fn query_provider_no_marker_preparation_and_idle_poll_allocate_nothing() {
    let path = Path::new("ordinary.org");
    let resource = ResourceData::new(b"* Ordinary\nbody\n".to_vec(), None);
    let provider = Queries::new(
        &crate::document::mode::ORG_MODE,
        runtime::Context::for_test(),
    );
    let text = resource.text().unwrap();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            let projection = provider
                .prepare_immediate(
                    text,
                    &resource,
                    path,
                    Escapes::Dropped,
                    provider.context.request(),
                )
                .unwrap()
                .unwrap();
            std::assert_matches!(projection.text, Cow::Borrowed(_));
            assert!(provider.poll().is_none());
            assert!(provider.due().is_none());
        }
    });
    assert_eq!(allocations, 0);
}
fn prepared_queries(fixture: &Fixture, text: &str) -> (Queries, Arc<ResourceData>) {
    let path = fixture.write("host.org", text);
    let resource = ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
    let provider = Queries::new(
        &crate::document::mode::ORG_MODE,
        runtime::Context::for_test(),
    );
    let ticket = provider.context.request();
    provider
        .prepare(
            text,
            &resource,
            &path,
            Escapes::Dropped,
            ticket,
            &WorkerPermit::for_test(),
        )
        .unwrap();
    (provider, resource)
}
fn wait_effect(provider: &Queries) -> runtime::Effect {
    loop {
        if let Some(effect) = provider.poll() {
            return effect;
        }
        std::thread::yield_now();
    }
}

fn wait_for_notified_effect(provider: &Queries) -> runtime::Effect {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !QUERY_COMPLETION_NOTIFIED.load(Ordering::Acquire) {
        assert!(
            std::time::Instant::now() < deadline,
            "query completion notification timed out"
        );
        std::thread::yield_now();
    }
    provider
        .poll()
        .expect("query result was unavailable when its notifier ran")
}

fn arm_query_completion_gate(
    provider: &Queries,
    label: &'static str,
) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (entered, entered_rx) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    provider.arm_completion_gate_for_test(label, entered, release_rx);
    (entered_rx, release)
}

#[test]
fn query_completion_publishes_before_waking_for_both_jobs() {
    let fixture = Fixture::new();
    fixture.write("member.org", &member("C22", "C14", "Selected"));
    let text = host("table");
    let path = fixture.write("host.org", &text).canonicalize().unwrap();
    let resource = ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
    let mut provider = Queries::new(
        &crate::document::mode::ORG_MODE,
        runtime::Context::for_test(),
    );
    provider.path = path;
    provider.notify = record_query_completion_notification;
    provider.initialize(resource);

    QUERY_COMPLETION_NOTIFIED.store(false, Ordering::Release);
    let (entered, release) = arm_query_completion_gate(&provider, "Query interpretation adoption");
    assert!(provider.poll().is_none());
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("initial query completion did not reach its gate");
    assert!(
        !QUERY_COMPLETION_NOTIFIED.load(Ordering::Acquire),
        "initial completion notified before its result was published"
    );
    assert!(
        provider.poll().is_none(),
        "gated result was already published"
    );
    release.send(()).expect("initial completion gate closed");
    let initial = wait_for_notified_effect(&provider);
    assert!(initial.result.unwrap().projection.contains("Selected"));

    provider.acknowledge(initial.generation);
    assert!(provider.poll().is_none());
    QUERY_COMPLETION_NOTIFIED.store(false, Ordering::Release);
    let (entered, release) = arm_query_completion_gate(&provider, "Query dependency update");
    assert_eq!(provider.request_update(), runtime::RequestUpdate::Queued);
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("query update completion did not reach its gate");
    assert!(
        !QUERY_COMPLETION_NOTIFIED.load(Ordering::Acquire),
        "query update notified before its result was published"
    );
    assert!(
        provider.poll().is_none(),
        "gated update was already published"
    );
    release.send(()).expect("update completion gate closed");
    let update = wait_for_notified_effect(&provider);
    assert!(update.result.unwrap().projection.contains("Selected"));
}

#[test]
fn query_refresh_detects_membership_and_preserves_host_until_reload() {
    let fixture = Fixture::new();
    let member_path = fixture.write("member.org", &member("C22", "C14", "Original"));
    let text = host("include");
    let (provider, resource) = prepared_queries(&fixture, &text);
    // An unseen initial cache is sufficient to schedule its first check.
    let ticket = provider.cache.lock().unwrap().as_ref().unwrap().ticket;
    {
        let mut state = provider.refresh.lock().unwrap();
        state.seen = Some(ticket);
        state.due = Some(std::time::Instant::now());
    }
    fixture.write("host.org", "* Changed disk host\n");
    std::fs::write(&member_path, member("C22", "C14", "Updated")).unwrap();
    let effect = wait_effect(&provider);
    let content = effect.result.unwrap();
    assert!(content.projection.contains("Updated"));
    assert!(!content.projection.contains("Changed disk host"));
    assert!(Arc::ptr_eq(&content.resource, &resource));
    assert!(provider.due().is_none());
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            assert!(provider.poll().is_none());
            assert!(provider.due().is_none());
        }
    });
    assert_eq!(allocations, 0);
    // A contended rejected command must preserve the awaiting delivery.
    let held = provider.refresh.lock().unwrap();
    assert_eq!(provider.request_update(), runtime::RequestUpdate::Busy);
    assert!(provider.context.current(effect.generation));
    provider.acknowledge(effect.generation); // Durable despite the held lock.
    drop(held);
    assert!(provider.poll().is_none());
    assert!(provider.due().is_some());
    let extra = fixture.write("extra.org", &member("C23", "C14", "New member"));
    {
        let mut state = provider.refresh.lock().unwrap();
        state.due = Some(std::time::Instant::now());
    }
    let effect = wait_effect(&provider);
    assert!(
        effect
            .result
            .as_ref()
            .unwrap()
            .projection
            .contains("New member")
    );
    provider.acknowledge(effect.generation);
    provider.poll();
    std::fs::remove_file(extra).unwrap();
    assert_eq!(provider.request_update(), runtime::RequestUpdate::Queued);
    let effect = wait_effect(&provider);
    assert!(
        !effect
            .result
            .as_ref()
            .unwrap()
            .projection
            .contains("New member")
    );
    let old = effect.generation;
    assert_eq!(provider.request_update(), runtime::RequestUpdate::Queued);
    assert!(!provider.context.current(old));
    let latest = wait_effect(&provider);
    assert!(provider.context.current(latest.generation));
}
#[test]
fn query_refresh_parks_unpolled_cache_and_preserves_contended_suspend_intent() {
    let fixture = Fixture::new();
    fixture.write("member.org", &member("C22", "C14", "Original"));
    let path = fixture.write("host.org", &host("table"));
    let resource = ResourceData::from_file(std::fs::read(&path).unwrap(), None, &path);
    let prepared = OutlineDocument::prepare_resource(
        &crate::document::mode::ORG_MODE,
        resource.clone(),
        &path,
        Escapes::Dropped,
        &crate::test_fixtures::catalog(),
    )
    .unwrap();
    prepared.runtime.suspend();
    assert_eq!(
        prepared.runtime.request_update(),
        runtime::RequestUpdate::Inactive
    );
    fixture.write("member.org", &member("C22", "C14", "After resume"));
    prepared.runtime.activate();
    let update = loop {
        if let Some(update) = prepared.runtime.poll() {
            break update;
        }
        std::thread::yield_now();
    };
    assert!(
        update
            .content
            .as_ref()
            .unwrap()
            .projection
            .contains("After resume")
    );
    assert!(Arc::ptr_eq(
        &update.content.as_ref().unwrap().resource,
        &resource
    ));
    update.acknowledge();
    assert!(prepared.runtime.poll().is_none());
    let (provider, _) = prepared_queries(&fixture, &host("table"));
    let held = provider.refresh.lock().unwrap();
    provider.suspend();
    provider.resume();
    drop(held);
    let effect = wait_effect(&provider);
    assert!(effect.result.unwrap().projection.contains("After resume"));
}
#[test]
fn query_refresh_error_keeps_last_cache_and_reports_once_until_acknowledged() {
    let fixture = Fixture::new();
    let member_path = fixture.write("member.org", &member("C22", "C14", "Original"));
    let (provider, _) = prepared_queries(&fixture, &host("table"));
    std::fs::write(
        &member_path,
        "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C22\n:CARD_ID: duplicate\n:END:\n",
    )
    .unwrap();
    assert_eq!(provider.request_update(), runtime::RequestUpdate::Queued);
    let effect = wait_effect(&provider);
    assert!(effect.result.err().unwrap().contains("duplicate property"));
    assert_eq!(
        provider
            .cache
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .ticket
            .sequence()
            + 1,
        effect.generation.sequence()
    );
    for _ in 0..16 {
        assert!(provider.poll().is_none());
        assert!(provider.due().is_none());
    }
    provider.acknowledge(effect.generation);
    provider.poll();
    assert!(provider.due().is_some());
    std::fs::write(&member_path, member("C22", "C14", "Repaired")).unwrap();
    assert_eq!(provider.request_update(), runtime::RequestUpdate::Queued);
    assert!(
        wait_effect(&provider)
            .result
            .unwrap()
            .projection
            .contains("Repaired")
    );
}

#[test]
fn query_refresh_independent_runtime_adopts_host_and_disables_literal_only_inputs() {
    let fixture = Fixture::new();
    fixture.write("member.org", &member("C22", "C14", "First"));
    let text = host("table");
    let path = fixture.write("host.org", &text);
    let resource = ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
    let prepared = OutlineDocument::prepare_resource(
        &crate::document::mode::ORG_MODE,
        resource.clone(),
        &path,
        Escapes::Dropped,
        &crate::test_fixtures::catalog(),
    )
    .unwrap();
    let indirect =
        crate::document::mode::ORG_MODE.create_runtime(&path, &crate::test_fixtures::catalog());
    indirect.initialize(prepared.document.resource());
    assert!(!indirect.same(&prepared.runtime));
    fixture.write("member.org", &member("C22", "C14", "Indirect member"));
    let update = loop {
        if let Some(update) = indirect.poll() {
            break update;
        }
        std::thread::yield_now();
    };
    assert!(
        update
            .content
            .as_ref()
            .unwrap()
            .projection
            .contains("Indirect member")
    );
    assert!(Arc::ptr_eq(
        &update.content.as_ref().unwrap().resource,
        &resource
    ));
    update.acknowledge();
    indirect.poll();
    assert!(indirect.due().is_some());
    // Marker-only large input takes one adoption worker, then remains idle.
    let literal = format!(
        "#+begin_example\n#+BEGIN: pere-query :query \"(exists ID)\"\n#+END:\n#+end_example\n{}",
        "ordinary body\n".repeat(6000)
    );
    let path = fixture.write("literal.org", &literal);
    let resource = ResourceData::from_file(literal.as_bytes().to_vec(), None, &path);
    let literal_runtime =
        crate::document::mode::ORG_MODE.create_runtime(&path, &crate::test_fixtures::catalog());
    literal_runtime.initialize(&resource);
    let update = loop {
        if let Some(update) = literal_runtime.poll() {
            break update;
        }
        std::thread::yield_now();
    };
    update.acknowledge();
    literal_runtime.poll();
    assert!(literal_runtime.due().is_none());
    assert_eq!(
        literal_runtime.request_update(),
        runtime::RequestUpdate::Inactive
    );
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            assert!(literal_runtime.poll().is_none());
            assert!(literal_runtime.due().is_none());
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn query_refresh_initial_dependency_error_has_a_retained_host_retry() {
    let fixture = Fixture::new();
    fixture.write(
        "member.org",
        "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C22\n:CARD_ID: duplicate\n:END:\n",
    );
    let text = host("table");
    let path = fixture.write("host.org", &text);
    let resource = ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
    let mode_runtime =
        crate::document::mode::ORG_MODE.create_runtime(&path, &crate::test_fixtures::catalog());
    mode_runtime.initialize(&resource);
    let failure = loop {
        if let Some(update) = mode_runtime.poll() {
            break update;
        }
        std::thread::yield_now();
    };
    assert!(
        failure
            .content
            .as_ref()
            .err()
            .unwrap()
            .contains("duplicate property")
    );
    failure.acknowledge();
    mode_runtime.poll();
    fixture.write("member.org", &member("C22", "C14", "Recovered"));
    assert_eq!(
        mode_runtime.request_update(),
        runtime::RequestUpdate::Queued
    );
    let update = loop {
        if let Some(update) = mode_runtime.poll() {
            break update;
        }
        std::thread::yield_now();
    };
    assert!(
        update
            .content
            .as_ref()
            .unwrap()
            .projection
            .contains("Recovered")
    );
    assert!(Arc::ptr_eq(
        &update.content.as_ref().unwrap().resource,
        &resource
    ));
}

#[test]
fn query_refresh_suspend_cancels_owned_job_before_resumed_work() {
    let fixture = Fixture::new();
    fixture.write("member.org", &member("C22", "C14", "Original"));
    let (provider, _) = prepared_queries(&fixture, &host("table"));
    let ticket = provider.context.request();
    provider.enabled.store(ticket.sequence(), Ordering::Release);
    let (started, start) = std::sync::mpsc::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let (finished, finish) = std::sync::mpsc::channel();
    let work = crate::worker::WorkerJob::spawn("query cancellation fixture", move |permit| {
        started.send(()).unwrap();
        blocked.recv().unwrap();
        let result = permit.check();
        finished.send(result.clone()).unwrap();
        result.map(|_| None)
    });
    provider.refresh.lock().unwrap().job = Some(PendingJob { ticket, work });
    start.recv().unwrap();
    provider.suspend();
    assert!(provider.refresh.lock().unwrap().job.is_none());
    release.send(()).unwrap();
    assert!(finish.recv().unwrap().is_err());
    fixture.write("member.org", &member("C22", "C14", "After cancellation"));
    provider.resume();
    assert!(
        wait_effect(&provider)
            .result
            .unwrap()
            .projection
            .contains("After cancellation")
    );
}

#[test]
fn producer_context_refresh_retains_packet_and_deleted_original() {
    let fixture = Fixture::new();
    let original_text = "#+title: Retained original\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C14\n:END:\n* Original\n";
    let original = fixture.write("original.org", original_text);
    let sidecar = fixture.write(
        "context.json",
        &serde_json::json!({"version":1,"document":original}).to_string(),
    );
    let context = crate::producer::load(&WorkerPermit::for_test(), &sidecar).unwrap();
    let original_resource = context.document.resource.clone();
    fixture.write("member.org", &member("C22", "C14", "Initial member"));
    let text = host("include").replace("* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C14\n:END:\n", "");
    let packet_path = fixture.0.join("virtual-C99.org");
    let mut packet = ResourceData::from_file(text.as_bytes().to_vec(), None, &packet_path);
    Arc::get_mut(&mut packet).unwrap().producer = Some(context.clone());
    let provider = Queries::new(
        &crate::document::mode::ORG_MODE,
        runtime::Context::for_test(),
    );
    let initial = provider
        .prepare(
            &text,
            &packet,
            &packet_path,
            Escapes::Dropped,
            provider.context.request(),
            &WorkerPermit::for_test(),
        )
        .unwrap();
    assert!(initial.contains("Initial member"));
    let packet_origin = initial
        .origins
        .as_ref()
        .unwrap()
        .resolve(initial.find("Tail").unwrap())
        .unwrap();
    assert!(Arc::ptr_eq(&packet_origin.source.resource, &packet));
    assert!(!Arc::ptr_eq(
        &packet_origin.source.resource,
        &original_resource
    ));
    std::fs::remove_file(&original).unwrap();
    fixture.write("member.org", &member("C22", "C14", "Updated member"));
    assert_eq!(provider.request_update(), runtime::RequestUpdate::Queued);
    let effect = wait_effect(&provider);
    let content = effect.result.unwrap();
    assert!(content.projection.contains("Updated member"));
    assert!(Arc::ptr_eq(&content.resource, &packet));
    assert!(Arc::ptr_eq(
        &content
            .resource
            .producer
            .as_ref()
            .unwrap()
            .document
            .resource,
        &original_resource
    ));
    provider.acknowledge(effect.generation);
    // File scope reads the retained containing snapshot after pathname deletion.
    let file_packet = text
        .replace(":scope \".\"", ":scope file")
        .replace("(contains GROUPS $CARD_ID)", "(= CARD_ID $CARD_ID)")
        .replace(":format include", ":format table");
    let mut input = ResourceData::from_file(file_packet.as_bytes().to_vec(), None, &packet_path);
    Arc::get_mut(&mut input).unwrap().producer = Some(context);
    let prepared = provider
        .prepare(
            &file_packet,
            &input,
            &packet_path,
            Escapes::Dropped,
            provider.context.request(),
            &WorkerPermit::for_test(),
        )
        .unwrap();
    assert!(
        prepared.contains("Retained original"),
        "{}",
        &*prepared.projection
    );
    assert!(prepared.diagnostics.is_empty());
}

#[test]
fn failed_backend_host_fetch_preserves_installed_query_authority_and_ready_effect() {
    use crate::resource::{OriginDescriptor, SnapshotAuthority};
    struct HostAuthority {
        path: PathBuf,
        change: AtomicU64,
        reads: AtomicUsize,
    }
    impl SnapshotAuthority for HostAuthority {
        fn path(&self) -> &Path {
            &self.path
        }
        fn matches(&self, path: &Path, pin: Option<&str>) -> bool {
            self.path == path && pin.is_none()
        }
        fn current(&self) -> Option<bool> {
            Some(self.change.load(Ordering::Acquire) == 0)
        }
        fn change(&self) -> Option<u64> {
            Some(self.change.load(Ordering::Acquire))
        }
        fn read(&self, permit: &WorkerPermit, _: bool) -> std::io::Result<Arc<ResourceData>> {
            permit.check().map_err(std::io::Error::other)?;
            self.reads.fetch_add(1, Ordering::AcqRel);
            Err(std::io::Error::other("backend unavailable"))
        }
    }
    let fixture = Fixture::new();
    let text = host("table");
    let path = fixture.write("host.org", &text);
    fixture.write("member.org", &member("C22", "C14", "Selected"));
    let authority = Arc::new(HostAuthority {
        path: path.clone(),
        change: AtomicU64::new(0),
        reads: AtomicUsize::new(0),
    });
    let mut resource = ResourceData::from_backend(text.as_bytes().to_vec(), None, "host-v1".into());
    let data = Arc::get_mut(&mut resource).unwrap();
    data.authority = Some(authority.clone());
    data.origin = Some(Arc::new(OriginDescriptor {
        link_repository: None,
        path: path.clone(),
        cwd: fixture.0.clone(),
        repository: None,
    }));
    let runtime =
        crate::document::mode::ORG_MODE.create_runtime(&path, &crate::test_fixtures::catalog());
    let initial = OutlineDocument::from_runtime(
        &crate::document::mode::ORG_MODE,
        resource.clone(),
        &path,
        runtime.clone(),
        Escapes::Dropped,
    )
    .unwrap();
    assert!(initial.contains("Selected"));
    authority.change.store(1, Ordering::Release);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let failed = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "first backend failure did not arrive"
        );
        if let Some(update) = runtime.poll() {
            break update;
        }
        std::thread::yield_now();
    };
    assert!(failed.content.is_err());
    failed.acknowledge();
    fixture.write("member.org", &member("C22", "C14", "Still active"));
    assert_eq!(runtime.request_update(), runtime::RequestUpdate::Queued);
    let derived = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "derived update did not arrive"
        );
        if let Some(update) = runtime.poll() {
            break update;
        }
        std::thread::yield_now();
    };
    let content = derived.content.as_ref().unwrap();
    assert!(content.projection.text.contains("Still active"));
    assert!(Arc::ptr_eq(&content.resource, &resource));
    assert_eq!(authority.reads.load(Ordering::Acquire), 1);
    authority.change.store(2, Ordering::Release);
    let still = runtime.poll().unwrap();
    assert!(Arc::ptr_eq(still.content.as_ref().unwrap(), content));
    assert_eq!(authority.reads.load(Ordering::Acquire), 1);
    derived.acknowledge();
    let second = loop {
        assert!(
            std::time::Instant::now() < deadline,
            "second backend failure did not arrive"
        );
        if let Some(update) = runtime.poll() {
            break update;
        }
        std::thread::yield_now();
    };
    assert!(second.content.is_err());
    second.acknowledge();
    assert_eq!(runtime.request_update(), runtime::RequestUpdate::Queued);
}
