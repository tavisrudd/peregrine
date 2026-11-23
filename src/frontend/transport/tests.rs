use super::protocol::Control;
use super::*;
use crate::document::mode::ORG_MODE;
use crate::loading::mode_for_resource_in;
use crate::position::Snapshot;
use crate::test_fixtures::CATALOG;
use std::io::BufRead;
use std::path::Path;

fn connection() -> (Connection, UnixStream) {
    connection_with_initial(None)
}
pub(super) fn connection_with_initial(initial: Option<Value>) -> (Connection, UnixStream) {
    let (viewer, controller) = UnixStream::pair().unwrap();
    controller
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let connection = Connection::from_socket(viewer).unwrap();
    let mut parameters = json!({
        "version":1,"providers":[{"id":"cards","schemes":["vfs"],"scopes":["vfs://cards"],"capabilities":["read","resolve","list"]}],"limits":{"record_bytes":MAX_RECORD,"pending_requests":MAX_PENDING}
    });
    if let Some(initial) = initial {
        parameters["initial_resource"] = initial;
    }
    let control = protocol::decode_control("session.initialize", &parameters).unwrap();
    let Control::Initialize(configuration) = control else {
        panic!("initialization");
    };
    connection
        .client
        .initialize(configuration, "", Value::Null)
        .unwrap();
    (connection, controller)
}
fn request(reader: &mut impl BufRead) -> Value {
    let mut record = String::new();
    reader.read_line(&mut record).unwrap();
    serde_json::from_str(&record).unwrap()
}
fn reply(socket: &mut UnixStream, request: &Value, result: Value) {
    writeln!(
        socket,
        "{}",
        json!({"jsonrpc":"2.0","id":request["id"],"result":result})
    )
    .unwrap();
}
fn read(
    client: Arc<Client>,
    uri: &'static str,
    pin: Option<&'static str>,
) -> WorkerJob<Arc<ResourceData>> {
    WorkerJob::spawn("Virtual read", move |permit| {
        client
            .read(permit, uri, pin)
            .map_err(|error| error.to_string())
    })
}

fn fragmented_record_work(size: usize) -> (usize, usize) {
    const FRAGMENT: usize = 8 * 1024;
    let mut record = br#"{"text":""#.to_vec();
    record.resize(size - 2, b'x');
    record.extend_from_slice(b"\"}");
    assert_eq!(record.len(), size);
    record.push(b'\n');

    let mut input = RecordInput::new();
    let mut searched = 0;
    let mut records = 0;
    for fragment in record.chunks(FRAGMENT) {
        let stats = input
            .read(fragment, size + 1, |value| {
                assert_eq!(value["text"].as_str().unwrap().len(), size - 11);
                records += 1;
                Ok(())
            })
            .unwrap();
        searched += stats.searched_bytes;
        assert!(stats.compactions <= 1);
    }
    assert_eq!(records, 1);
    assert!(input.is_empty());
    (searched, record.len())
}

#[test]
fn fragmented_socket_record_search_scales_linearly() {
    const LENGTH: usize = 512 * 1024;
    let (small_searched, small_len) = fragmented_record_work(LENGTH);
    let (large_searched, large_len) = fragmented_record_work(2 * LENGTH);
    assert_eq!(small_searched, small_len);
    assert_eq!(large_searched, large_len);
    assert_eq!(large_searched, 2 * small_searched - 1);
}

#[test]
fn socket_records_compact_once_per_read_and_keep_size_limits() {
    let mut input = RecordInput::new();
    let mut records = Vec::new();
    let bytes = b"{\"n\":1}\n{\"n\":2}\n";
    let stats = input
        .read(bytes, 64, |value| {
            records.push(value);
            Ok(())
        })
        .unwrap();
    assert_eq!(records, [json!({"n": 1}), json!({"n": 2})]);
    assert_eq!(stats.searched_bytes, bytes.len());
    assert_eq!(stats.compactions, 1);
    assert!(input.is_empty());

    for oversized in [b"{\"n\":123456}\n".as_slice(), b"12345678"] {
        let mut input = RecordInput::new();
        assert_eq!(
            input.read(oversized, 8, |_| Ok(())).unwrap_err(),
            "incoming record too large"
        );
    }
}

fn launch_resource() -> Value {
    json!({
        "uri":"vfs://cards/launch", "canonical_uri":"vfs://cards/launch.org",
        "revision":"launch-version", "text":"* Launch\n", "mime":"text/org",
        "navigation":{"directory":"/application/sub", "project_root":"/application"}
    })
}

#[test]
fn queued_control_retains_its_own_context_without_allocating_on_transfer() {
    let initiating = crate::event_trace::Context::root(crate::event_trace::new_event_id());
    let handler = crate::event_trace::Context::root(crate::event_trace::new_event_id());
    let queued = QueuedControl {
        request: Request {
            id: "controller:one".to_owned(),
            control: Control::Snapshot,
        },
        context: Some(initiating),
        started: Instant::now(),
    };
    let (send, receive) = mpsc::sync_channel(1);
    let _handler = crate::event_trace::context_guard(handler);
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        assert!(send.try_send(queued).is_ok());
        let queued = receive.try_recv().unwrap();
        assert_eq!(queued.context, Some(initiating));
        {
            let _context = queued.context.map(crate::event_trace::context_guard);
            assert_eq!(crate::event_trace::current(), Some(initiating));
        }
        assert_eq!(crate::event_trace::current(), Some(handler));
    });
    assert_eq!(allocations, 0);
}

#[test]
fn suppressed_control_admission_keeps_no_trace_context() {
    let request = Request {
        id: String::new(),
        control: Control::Snapshot,
    };
    let _suppression = crate::event_trace::suppress();
    let (queued, allocations) =
        crate::alloc_count::count_allocations(|| QueuedControl::new(request));
    assert!(queued.context.is_none());
    assert_eq!(allocations, 0);
}

#[test]
fn socket_causes_name_the_method_and_resource() {
    use crate::event_trace::{AttributeValue, EventId, Record, ResourceRole};
    let [reason, resource] = cause_records(EventId(7), "fs.changed", Some("vfs://cards/a.org"));
    std::assert_matches!(
        reason,
        Some(Record::Attribute {
            key: "pere.event.reason",
            value: AttributeValue::Text("fs.changed"),
            ..
        })
    );
    std::assert_matches!(
        resource,
        Some(Record::Resource {
            id: EventId(7),
            role: ResourceRole::RequestedDestination,
            original_len: 17,
            ..
        })
    );
    assert!(cause_records(EventId(7), "controller disconnected", None)[1].is_none());
    assert_eq!(
        protocol::Control::Cancel(String::new()).method(),
        "request.cancel"
    );
    assert_eq!(request_stage("fs.resolve"), "controller fs.resolve");
}

#[test]
fn initial_resource_resolves_and_reads_without_rpc_with_live_authority() {
    let (connection, mut controller) = connection_with_initial(Some(launch_resource()));
    let client = connection.client.clone();
    let resolved = WorkerJob::spawn("Launch resolve", move |permit| {
        client
            .resolve(permit, "vfs://cards/launch", "vfs://cards/launch")
            .map_err(|error| error.to_string())
    })
    .wait_result()
    .unwrap();
    assert_eq!(resolved["uri"], "vfs://cards/launch.org");
    let snapshot = read(connection.client.clone(), "vfs://cards/launch.org", None)
        .wait_result()
        .unwrap();
    assert_eq!(snapshot.text().unwrap(), "* Launch\n");
    assert_eq!(snapshot.version.as_deref(), Some("launch-version"));
    assert_eq!(
        snapshot.navigation.as_ref().unwrap().search_root(),
        Path::new("/application")
    );
    assert!(snapshot.origin.is_none() && snapshot.backing_path.is_none());
    let authority = snapshot.authority.as_ref().unwrap();
    assert_eq!(
        authority.path(),
        protocol::virtual_path("vfs://cards/launch.org").unwrap()
    );
    assert_eq!(authority.current(), Some(true));
    controller.set_nonblocking(true).unwrap();
    assert_eq!(
        controller.read(&mut [0; 1]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    connection
        .client
        .message(json!({"jsonrpc":"2.0", "method":"fs.changed", "params":{
            "uri":"vfs://cards/launch.org", "revision":"new-version"
        }}))
        .unwrap();
    assert_eq!(authority.current(), Some(false));
}

#[test]
fn fresh_read_discards_initial_resource_and_pinned_read_uses_rpc() {
    for pin in [None, Some("different-version")] {
        let (connection, mut controller) = connection_with_initial(Some(launch_resource()));
        let mut reader = io::BufReader::new(controller.try_clone().unwrap());
        let client = connection.client.clone();
        let worker = WorkerJob::spawn("Launch bypass", move |permit| {
            client
                .read_fresh(permit, "vfs://cards/launch", pin, pin.is_none())
                .map_err(|error| error.to_string())
        });
        let requested = request(&mut reader);
        assert_eq!(requested["method"], "fs.read");
        assert_eq!(requested["params"]["revision"].as_str(), pin);
        reply(
            &mut controller,
            &requested,
            json!({
                "uri":"vfs://cards/launch", "canonical_uri":"vfs://cards/launch.org",
                "revision":pin.unwrap_or("fresh-version"), "text":"* Requested\n"
            }),
        );
        assert_eq!(
            worker.wait_result().unwrap().text().unwrap(),
            "* Requested\n"
        );
        let initial = connection
            .client
            .registration
            .get()
            .unwrap()
            .initial_resource
            .as_ref()
            .unwrap();
        assert_eq!(initial.data.lock().unwrap().is_some(), pin.is_some());
    }
}

#[test]
fn canonical_change_before_initial_read_requires_current_rpc_snapshot() {
    let (connection, mut controller) = connection_with_initial(Some(launch_resource()));
    connection
        .client
        .message(json!({"jsonrpc":"2.0", "method":"fs.changed", "params":{
            "uri":"vfs://cards/launch.org", "revision":"changed-version"
        }}))
        .unwrap();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let worker = read(connection.client.clone(), "vfs://cards/launch", None);
    let requested = request(&mut reader);
    assert_eq!(requested["method"], "fs.read");
    reply(
        &mut controller,
        &requested,
        json!({
            "uri":"vfs://cards/launch", "canonical_uri":"vfs://cards/launch.org",
            "revision":"changed-version", "text":"* Changed\n"
        }),
    );
    assert_eq!(worker.wait_result().unwrap().text().unwrap(), "* Changed\n");
}

#[test]
fn canonical_change_during_initial_producer_read_cannot_publish_stale_host() {
    let mut initial = launch_resource();
    initial["producer_context"] = json!({"uri":"vfs://cards/context.org"});
    let (connection, mut controller) = connection_with_initial(Some(initial));
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let worker = read(connection.client.clone(), "vfs://cards/launch", None);
    let requested = request(&mut reader);
    assert_eq!(requested["params"]["uri"], "vfs://cards/context.org");
    connection
        .client
        .message(json!({"jsonrpc":"2.0", "method":"fs.changed", "params":{
            "uri":"vfs://cards/launch.org", "revision":"changed-version"
        }}))
        .unwrap();
    reply(
        &mut controller,
        &requested,
        json!({
            "uri":"vfs://cards/context.org", "revision":"context-version", "text":"* Context\n"
        }),
    );
    assert!(worker.wait_result().err().unwrap().contains("superseded"));
    let resources = connection.client.resources.lock().unwrap();
    assert!(
        resources
            .get(&("vfs://cards/launch".into(), None))
            .unwrap()
            .snapshot
            .is_none()
    );
}

#[test]
fn initial_envelope_metadata_uses_ordinary_read_validation() {
    let mut initial = launch_resource();
    initial["navigation"] = json!({"directory":"relative/path"});
    let (connection, _controller) = connection_with_initial(Some(initial));
    assert!(
        read(connection.client.clone(), "vfs://cards/launch", None)
            .wait_result()
            .is_err()
    );
    assert!(
        connection
            .client
            .resources
            .lock()
            .unwrap()
            .values()
            .all(|slot| slot.snapshot.is_none())
    );
}

#[test]
fn queued_output_records_drain_in_order_without_controller_input() {
    let (connection, controller) = connection();
    for index in 0..8 {
        connection.client.send(json!({"sequence":index})).unwrap();
    }
    let mut reader = io::BufReader::new(controller);
    for index in 0..8 {
        assert_eq!(request(&mut reader)["sequence"], index);
    }
}

#[test]
fn read_reply_rejects_text_above_snapshot_ceiling() {
    let (connection, mut controller) = connection();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let read_result = read_reply(
        &connection.client,
        &mut controller,
        &mut reader,
        "vfs://cards/oversized",
        json!({"uri":"vfs://cards/oversized", "revision":"r",
               "text":"x".repeat(protocol::MAX_SNAPSHOT_TEXT_BYTES + 1)}),
    );
    let error = read_result.err().expect("oversized text was accepted");
    assert!(error.contains("snapshot limit"), "{error}");
    assert!(
        connection
            .client
            .resources
            .lock()
            .unwrap()
            .values()
            .all(|slot| slot.snapshot.is_none())
    );
}

#[test]
fn alias_snapshot_bytes_are_charged_once_before_another_read() {
    let (connection, mut controller) = connection();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let read_result = read_reply(
        &connection.client,
        &mut controller,
        &mut reader,
        "vfs://cards/alias",
        json!({"uri":"vfs://cards/alias", "canonical_uri":"vfs://cards/canonical",
               "revision":"r", "text":"x".repeat(MAX_CACHED_BYTES / 2 + 1)}),
    );
    let held = read_result.unwrap();
    read_through(
        &connection.client,
        &mut controller,
        &mut reader,
        "small",
        None,
    )
    .unwrap();
    let resources = connection.client.resources.lock().unwrap();
    for uri in ["vfs://cards/alias", "vfs://cards/canonical"] {
        assert!(
            resources
                .get(&(uri.to_owned(), None))
                .and_then(|slot| slot.snapshot.as_ref())
                .is_some_and(|snapshot| Arc::ptr_eq(snapshot, &held)),
            "alias sharing evicted a snapshot that fits the byte budget"
        );
    }
}

#[test]
fn snapshot_ceiling_is_inclusive_and_cache_overflow_releases_old_text() {
    let (connection, mut controller) = connection();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let old = read_through(
        &connection.client,
        &mut controller,
        &mut reader,
        "old",
        None,
    )
    .unwrap();
    let read_result = read_reply(
        &connection.client,
        &mut controller,
        &mut reader,
        "vfs://cards/ceiling",
        json!({"uri":"vfs://cards/ceiling", "revision":"r",
               "text":"é".repeat(protocol::MAX_SNAPSHOT_TEXT_BYTES / 2)}),
    );
    let accepted = read_result.unwrap();
    assert_eq!(accepted.bytes.len(), protocol::MAX_SNAPSHOT_TEXT_BYTES);
    let resources = connection.client.resources.lock().unwrap();
    assert_eq!(
        retained_snapshot_bytes(resources.values().filter_map(|slot| slot.snapshot.as_ref())),
        MAX_CACHED_BYTES
    );
    assert!(
        resources
            .get(&("vfs://cards/old".to_owned(), None))
            .unwrap()
            .snapshot
            .is_none()
    );
    assert!(Arc::ptr_eq(
        resources
            .get(&("vfs://cards/ceiling".to_owned(), None))
            .unwrap()
            .snapshot
            .as_ref()
            .unwrap(),
        &accepted
    ));
    drop(resources);
    assert_eq!(
        old.text().unwrap(),
        "* T\n",
        "eviction preserves consumer-owned bytes"
    );
}

#[test]
fn uncached_packet_keeps_its_original_and_change_tracking_under_the_budget() {
    let (connection, mut controller) = connection();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let job = read(connection.client.clone(), "vfs://cards/packet", None);
    let asked = request(&mut reader);
    reply(
        &mut controller,
        &asked,
        json!({"uri":"vfs://cards/packet", "revision":"r",
               "text":"p".repeat(MAX_CACHED_BYTES / 2),
               "producer_context":{"uri":"vfs://cards/original"}}),
    );
    let context = request(&mut reader);
    reply(
        &mut controller,
        &context,
        json!({"uri":"vfs://cards/original", "revision":"r",
               "text":"o".repeat(MAX_CACHED_BYTES / 2 + 1)}),
    );
    let packet = job.wait_result().unwrap();
    assert_eq!(packet.bytes.len(), MAX_CACHED_BYTES / 2);
    assert_eq!(
        packet
            .producer
            .as_ref()
            .unwrap()
            .document
            .resource
            .bytes
            .len(),
        MAX_CACHED_BYTES / 2 + 1
    );
    {
        let mut resources = connection.client.resources.lock().unwrap();
        assert!(
            resources
                .get(&("vfs://cards/packet".to_owned(), None))
                .unwrap()
                .snapshot
                .is_none()
        );
        assert_eq!(
            retained_snapshot_bytes(resources.values().filter_map(|slot| slot.snapshot.as_ref())),
            MAX_CACHED_BYTES / 2 + 1
        );
        assert!(
            !evict_unused(&mut resources),
            "live uncached authority lost its slot"
        );
    }
    connection
        .client
        .message(json!({"jsonrpc":"2.0", "method":"fs.changed",
        "params":{"uri":"vfs://cards/packet", "revision":"next"}}))
        .unwrap();
    assert_eq!(packet.authority.as_ref().unwrap().current(), Some(false));
    drop(packet);
    assert!(evict_unused(
        &mut connection.client.resources.lock().unwrap()
    ));
}

#[test]
fn cache_replacement_and_shared_original_accounting_allocate_nothing() {
    let original = ResourceData::from_backend(vec![b'o'; MAX_CACHED_BYTES / 2], None, "r".into());
    let mut packet = ResourceData::from_backend(vec![b'p'; MAX_CACHED_BYTES / 2], None, "r".into());
    Arc::get_mut(&mut packet).unwrap().producer = Some(Arc::new(crate::producer::Context {
        document: Arc::new(Snapshot {
            path: "original.org".into(),
            resource: original.clone(),
        }),
    }));
    let key = ("vfs://cards/packet".to_owned(), None);
    let alias = ("vfs://cards/alias".to_owned(), None);
    let original_key = ("vfs://cards/original".to_owned(), None);
    let mut resources = HashMap::from([
        (key.clone(), Slot::default()),
        (alias.clone(), Slot::default()),
        (original_key.clone(), Slot::default()),
    ]);
    cache_snapshot(&mut resources, &original_key, &original_key, &original);
    cache_snapshot(&mut resources, &alias, &key, &packet);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        // The canonical/alias pair and the separately cached producer
        // original form exactly one full budget, even on replacement.
        cache_snapshot(&mut resources, &alias, &key, &packet);
        assert_eq!(
            retained_snapshot_bytes(resources.values().filter_map(|slot| slot.snapshot.as_ref())),
            MAX_CACHED_BYTES
        );
    });
    assert_eq!(allocations, 0);
    assert!(resources.values().all(|slot| slot.snapshot.is_some()));
}

#[test]
fn versioned_resources_share_exact_snapshots_without_file_authority() {
    let (connection, mut controller) = connection();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let first = read(connection.client.clone(), "vfs://cards/a.org", None);
    let request_a = request(&mut reader);
    reply(
        &mut controller,
        &request_a,
        json!({"uri":"vfs://cards/a.org","revision":"opaque-a","text":"* A\n\u{001b} Raw\n"}),
    );
    let a = first.wait_result().unwrap();
    assert_eq!(a.version.as_deref(), Some("opaque-a"));
    assert_eq!(a.revision, None);
    assert!(a.backing_path.is_none() && a.file_stamp.is_none() && a.producer.is_none());
    assert!(a.text().unwrap().contains('\u{001b}'));
    let second = read(
        connection.client.clone(),
        "vfs://cards/b.org",
        Some("pin-b"),
    );
    let request_b = request(&mut reader);
    assert_eq!(request_b["params"]["revision"], "pin-b");
    reply(
        &mut controller,
        &request_b,
        json!({"uri":"vfs://cards/b.org","revision":"pin-b","text":"* B\n"}),
    );
    let b = second.wait_result().unwrap();
    assert_eq!(b.revision.as_deref(), Some("pin-b"));
    assert_eq!(b.version.as_deref(), Some("pin-b"));
    connection.client.disconnect("fixture disconnected");
    let cached = read(connection.client.clone(), "vfs://cards/a.org", None)
        .wait_result()
        .unwrap();
    assert!(Arc::ptr_eq(&a, &cached));
    assert_ne!(a.text().unwrap(), b.text().unwrap());
}

#[test]
fn navigation_metadata_is_snapshot_policy_without_source_authority() {
    let (connection, mut controller) = connection();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let first = read(connection.client.clone(), "vfs://cards/packet.org", None);
    let first_request = request(&mut reader);
    reply(
        &mut controller,
        &first_request,
        json!({
            "uri":"vfs://cards/packet.org", "revision":"one", "text":"* Packet\n",
            "navigation":{"directory":"/application/sub", "project_root":"/application"}
        }),
    );
    let original = first.wait_result().unwrap();
    assert_eq!(
        original.navigation.as_ref().unwrap().search_root(),
        Path::new("/application")
    );
    assert!(original.origin.is_none());
    assert!(original.backing_path.is_none() && original.file_stamp.is_none());
    assert!(!original.has_physical_origin());
    assert_eq!(
        original.authority.as_ref().unwrap().path(),
        protocol::virtual_path("vfs://cards/packet.org").unwrap()
    );
    let client = connection.client.clone();
    let fresh = WorkerJob::spawn("Fresh navigation", move |permit| {
        client
            .read_fresh(permit, "vfs://cards/packet.org", None, true)
            .map_err(|error| error.to_string())
    });
    let fresh_request = request(&mut reader);
    reply(
        &mut controller,
        &fresh_request,
        json!({
            "uri":"vfs://cards/packet.org", "revision":"two", "text":"* New packet\n",
            "navigation":{"directory":"/elsewhere"}
        }),
    );
    let replaced = fresh.wait_result().unwrap();
    assert_eq!(
        replaced.navigation.as_ref().unwrap().search_root(),
        Path::new("/elsewhere")
    );
    assert_eq!(
        original.navigation.as_ref().unwrap().search_root(),
        Path::new("/application")
    );
    assert!(!Arc::ptr_eq(&original, &replaced));
    connection.client.disconnect("fixture done");
}

#[test]
fn cancelled_read_removes_ticket_and_late_reply_cannot_fill_cache() {
    let (connection, mut controller) = connection();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let worker = read(connection.client.clone(), "vfs://cards/a.org", None);
    let original = request(&mut reader);
    drop(worker);
    let cancellation = request(&mut reader);
    assert_eq!(cancellation["method"], "request.cancel");
    assert_eq!(cancellation["params"]["id"], original["id"]);
    assert!(connection.client.pending.lock().unwrap().is_empty());
    reply(
        &mut controller,
        &original,
        json!({"uri":"vfs://cards/a.org","revision":"late","text":"Wrong\n"}),
    );
    let current = read(connection.client.clone(), "vfs://cards/a.org", None);
    let fresh = request(&mut reader);
    assert_ne!(fresh["id"], original["id"]);
    reply(
        &mut controller,
        &fresh,
        json!({"uri":"vfs://cards/a.org","revision":"current","text":"Right\n"}),
    );
    let snapshot = current.wait_result().unwrap();
    assert_eq!(snapshot.version.as_deref(), Some("current"));
    assert_eq!(snapshot.text().unwrap(), "Right\n");
}

#[test]
fn notification_supersedes_inflight_read_without_mutating_pinned_snapshot() {
    let (connection, mut controller) = connection();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let old = read(connection.client.clone(), "vfs://cards/a.org", None);
    let request_a = request(&mut reader);
    // Calling the same admission method gives deterministic ordering between
    // notification and response, while the actual response uses the socket.
    connection.client.message(json!({"jsonrpc":"2.0","method":"fs.changed","params":{"uri":"vfs://cards/a.org","revision":"new"}})).unwrap();
    reply(
        &mut controller,
        &request_a,
        json!({"uri":"vfs://cards/a.org","revision":"old","text":"Old\n"}),
    );
    assert!(old.wait_result().err().unwrap().contains("superseded"));
    assert!(
        connection
            .client
            .resources
            .lock()
            .unwrap()
            .values()
            .all(|slot| slot.snapshot.is_none())
    );
}

#[test]
fn unsupported_requests_report_errors_without_disconnect_or_admission() {
    let (connection, controller) = connection();
    let mut reader = io::BufReader::new(controller);
    connection
        .client
        .message(json!({"jsonrpc":"2.0","id":"controller:bad","method":"ui.unknown","params":{}}))
        .unwrap();
    let response = request(&mut reader);
    assert_eq!(response["error"]["code"], -32601);
    assert!(connection.client.connected.load(Ordering::Acquire));
    assert!(connection.client.admitted.lock().unwrap().is_empty());
    connection
        .client
        .message(json!({"jsonrpc":"2.0","method":"unknown.notification"}))
        .unwrap();
    assert!(!connection.client.needs_poll());
}

#[test]
fn print_connection_rejects_frame_barrier_without_queueing_it() {
    let (connection, controller) = connection();
    connection.client.print_mode.store(true, Ordering::Release);
    let mut reader = io::BufReader::new(controller);
    connection
        .client
        .message(json!({"jsonrpc":"2.0", "id":"controller:barrier",
        "method":"ui.frame_barrier", "params":{"session":"s", "connection":"c", "frame":"f",
        "input":{"epoch":"i", "through_byte":"0"}, "timeout_ms":1000}}))
        .unwrap();
    assert_eq!(
        request(&mut reader)["error"]["message"],
        "barrier:unsupported"
    );
    assert!(!connection.client.needs_poll());
}

#[test]
fn outstanding_commands_remain_bounded_after_the_queue_is_drained() {
    let (connection, controller) = connection();
    let mut reader = io::BufReader::new(controller);
    for number in 0..MAX_CONTROL {
        let id = format!("controller:{number}");
        connection
            .client
            .message(json!({"jsonrpc":"2.0","id":id,"method":"session.snapshot"}))
            .unwrap();
        assert_eq!(connection.client.take().unwrap().request.id, id);
    }
    connection
        .client
        .message(json!({"jsonrpc":"2.0","id":"controller:overflow","method":"session.snapshot"}))
        .unwrap();
    assert_eq!(request(&mut reader)["error"]["code"], -32003);
    assert_eq!(
        connection.client.admitted.lock().unwrap().len(),
        MAX_CONTROL
    );
    assert!(!connection.client.needs_poll());
}

#[test]
fn reversed_same_resource_replies_cannot_overwrite_a_newer_snapshot() {
    let (connection, mut controller) = connection();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let older = read(connection.client.clone(), "vfs://cards/a.org", None);
    let old_request = request(&mut reader);
    let newer = read(connection.client.clone(), "vfs://cards/a.org", None);
    let new_request = request(&mut reader);
    reply(
        &mut controller,
        &new_request,
        json!({"uri":"vfs://cards/a.org","revision":"new","text":"New\n"}),
    );
    let installed = newer.wait_result().unwrap();
    reply(
        &mut controller,
        &old_request,
        json!({"uri":"vfs://cards/a.org","revision":"old","text":"Old\n"}),
    );
    assert!(older.wait_result().err().unwrap().contains("superseded"));
    let cached = read(connection.client.clone(), "vfs://cards/a.org", None)
        .wait_result()
        .unwrap();
    assert!(Arc::ptr_eq(&installed, &cached));
}

#[test]
fn operation_deadline_bounds_service_requests_and_initialization() {
    let (connection, _controller) = connection();
    *connection.client.configuration.lock().unwrap() = None;
    let client = connection.client.clone();
    let service = WorkerJob::spawn_service("Deadline fixture", move |permit| {
        assert_eq!(permit.deadline(), None);
        let mut operation = Operation::new(permit);
        operation.deadline = Instant::now();
        assert!(
            client
                .provider(&operation, "vfs://cards/a.org", false)
                .unwrap_err()
                .to_string()
                .contains("timed out")
        );
        assert!(
            client
                .request_operation(&operation, "fs.read", Value::Null)
                .unwrap_err()
                .to_string()
                .contains("timed out")
        );
        assert!(client.pending.lock().unwrap().is_empty());
        Ok(())
    });
    service.wait_result().unwrap();
}

#[test]
fn cancelled_owner_cannot_receive_a_cached_snapshot() {
    let (connection, _controller) = connection();
    let key = ("vfs://cards/a.org".to_owned(), None);
    connection.client.resources.lock().unwrap().insert(
        key,
        Slot {
            generation: 1,
            observed: Arc::default(),
            canonical: None,
            last_used: 0,
            pending: 0,
            snapshot: Some(ResourceData::from_backend(
                b"Cached\n".to_vec(),
                None,
                "cached".into(),
            )),
        },
    );
    let (ready, started) = mpsc::channel();
    let (resume, resumed) = mpsc::channel();
    let (done, completed) = mpsc::channel();
    let client = connection.client.clone();
    let reader = WorkerJob::spawn("Cached read", move |permit| {
        ready.send(()).unwrap();
        resumed.recv().unwrap();
        let error = client
            .read(permit, "vfs://cards/a.org", None)
            .err()
            .unwrap();
        assert!(error.to_string().contains("cancelled"));
        done.send(()).unwrap();
        Ok(())
    });
    started.recv().unwrap();
    drop(reader);
    resume.send(()).unwrap();
    completed.recv().unwrap();
}

#[test]
fn warm_control_readiness_allocates_nothing() {
    let (connection, _controller) = connection();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1000 {
            assert!(!connection.client.needs_poll());
            assert!(connection.client.take().is_none());
        }
    });
    assert_eq!(allocations, 0);
}
#[test]
fn canonical_aliases_share_newest_snapshot_and_change_stamp() {
    let (connection, mut controller) = connection();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let older = read(connection.client.clone(), "vfs://cards/C252", None);
    let old = request(&mut reader);
    let newer = read(
        connection.client.clone(),
        "vfs://cards/C252/index.org",
        None,
    );
    let new = request(&mut reader);
    reply(
        &mut controller,
        &new,
        json!({"uri":"vfs://cards/C252/index.org","canonical_uri":"vfs://cards/C252/index.org",
        "revision":"new","mime":"text/org","text":"* Current\n","origin":{"path":"/project/notes/C252/index.org","cwd":"/project/notes/C252","repository":null}}),
    );
    let accepted = newer.wait_result().unwrap();
    reply(
        &mut controller,
        &old,
        json!({"uri":"vfs://cards/C252","canonical_uri":"vfs://cards/C252/index.org","revision":"old","text":"* Old\n"}),
    );
    assert!(older.wait_result().err().unwrap().contains("superseded"));
    assert!(accepted.origin.as_ref().unwrap().repository.is_none());
    assert!(std::ptr::eq(
        mode_for_resource_in(
            &CATALOG,
            accepted.authority.as_ref().unwrap().path(),
            &accepted
        )
        .unwrap(),
        &ORG_MODE
    ));
    let alias = read(connection.client.clone(), "vfs://cards/C252", None);
    let alias_request = request(&mut reader);
    reply(
        &mut controller,
        &alias_request,
        json!({"uri":"vfs://cards/C252","canonical_uri":"vfs://cards/C252/index.org","revision":"new","text":"* Current\n"}),
    );
    let alias = alias.wait_result().unwrap();
    let cached = read(
        connection.client.clone(),
        "vfs://cards/C252/index.org",
        None,
    )
    .wait_result()
    .unwrap();
    assert!(Arc::ptr_eq(&alias, &cached));
    connection.client.message(json!({"jsonrpc":"2.0","method":"fs.changed","params":{"uri":"vfs://cards/C252/index.org","revision":"next"}})).unwrap();
    assert_eq!(accepted.authority.as_ref().unwrap().current(), Some(false));
    assert_eq!(alias.authority.as_ref().unwrap().current(), Some(false));
}
fn read_reply(
    client: &Arc<Client>,
    controller: &mut UnixStream,
    reader: &mut impl BufRead,
    uri: &'static str,
    result: serde_json::Value,
) -> Result<Arc<ResourceData>, String> {
    let job = read(client.clone(), uri, None);
    let asked = request(reader);
    reply(controller, &asked, result);
    job.wait_result()
}
/// Reads `vfs://cards/{name}` through the fake controller; `canonical`
/// makes the reply name a different canonical URI.
fn read_through(
    client: &Arc<Client>,
    controller: &mut UnixStream,
    reader: &mut impl BufRead,
    name: &str,
    canonical: Option<&str>,
) -> Result<Arc<ResourceData>, String> {
    let uri: &'static str = Box::leak(format!("vfs://cards/{name}").into_boxed_str());
    let mut result = json!({"uri":uri,"revision":"r","text":"* T\n"});
    if let Some(canonical) = canonical {
        result["canonical_uri"] = json!(format!("vfs://cards/{canonical}"));
    }
    read_reply(client, controller, reader, uri, result)
}

#[test]
fn opening_more_than_the_cap_evicts_unused_resources() {
    let (connection, mut controller) = connection();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let client = &connection.client;
    let held = read_through(client, &mut controller, &mut reader, "held", None).unwrap();
    for index in 0..MAX_RESOURCES + 10 {
        let name = format!("n{index}");
        read_through(client, &mut controller, &mut reader, &name, None).unwrap();
    }
    let resources = client.resources.lock().unwrap();
    assert!(resources.len() <= MAX_RESOURCES);
    // The referenced resource was never evicted, and still tracks changes.
    let slot = resources
        .get(&("vfs://cards/held".to_owned(), None))
        .expect("referenced slot kept");
    assert!(Arc::ptr_eq(slot.snapshot.as_ref().unwrap(), &held));
    drop(resources);
    client
        .message(json!({"jsonrpc":"2.0","method":"fs.changed","params":{"uri":"vfs://cards/held","revision":"next"}}))
        .unwrap();
    assert_eq!(held.authority.as_ref().unwrap().current(), Some(false));
}

#[test]
fn eviction_keeps_canonical_aliases_resolving() {
    let (connection, mut controller) = connection();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let client = &connection.client;
    let held = read_through(
        client,
        &mut controller,
        &mut reader,
        "alias",
        Some("alias/index.org"),
    )
    .unwrap();
    for index in 0..MAX_RESOURCES + 10 {
        let name = format!("m{index}");
        read_through(client, &mut controller, &mut reader, &name, None).unwrap();
    }
    // Both the alias and its canonical key still serve the held snapshot.
    for name in ["alias", "alias/index.org"] {
        let uri: &'static str = Box::leak(format!("vfs://cards/{name}").into_boxed_str());
        let cached = read(client.clone(), uri, None).wait_result().unwrap();
        assert!(Arc::ptr_eq(&cached, &held));
    }
    // Once released, the alias pair is evictable and can be read again.
    drop(held);
    for index in 0..MAX_RESOURCES * 2 {
        let name = format!("k{index}");
        read_through(client, &mut controller, &mut reader, &name, None).unwrap();
    }
    let again = read_through(
        client,
        &mut controller,
        &mut reader,
        "alias",
        Some("alias/index.org"),
    );
    assert!(again.is_ok());
}

#[test]
fn referenced_resources_still_hit_the_cap() {
    let (connection, mut controller) = connection();
    let mut reader = io::BufReader::new(controller.try_clone().unwrap());
    let client = &connection.client;
    let mut held = Vec::new();
    for index in 0..MAX_RESOURCES {
        let name = format!("h{index}");
        held.push(read_through(client, &mut controller, &mut reader, &name, None).unwrap());
    }
    let error = read(client.clone(), "vfs://cards/over", None)
        .wait_result()
        .err()
        .unwrap();
    assert!(error.contains("too many virtual resources"));
    assert_eq!(held.len(), MAX_RESOURCES);
}

#[test]
fn immutable_registration_is_available_during_configuration_contention() {
    let (connection, _controller) = connection();
    let _held = connection.client.configuration.lock().unwrap();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..1024 {
            assert!(connection.client.accepts("vfs://cards/a.org"));
            assert!(!connection.client.accepts("cards:C252"));
        }
    });
    assert_eq!(allocations, 0);
}
