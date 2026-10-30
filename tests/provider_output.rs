//! Socket printing shares CLI rendering without creating a terminal registry.
mod common;

use common::Sandbox;
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    process::{Output, Stdio},
    time::Duration,
};

fn socket_output(resources: Value, uri: &str, style: &str) -> (Output, Vec<Value>) {
    let (mut controller, child_socket) = UnixStream::pair().unwrap();
    controller
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let fd = child_socket.as_raw_fd();
    // SAFETY: fd belongs to child_socket and remains live until spawn completes.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        assert!(flags >= 0);
        assert_eq!(libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC), 0);
    }
    writeln!(
        controller,
        "{}",
        json!({
            "jsonrpc": "2.0", "id": "controller:init", "method": "session.initialize",
            "params": {"version": 1, "providers": [{"id": "test", "schemes": ["test"],
            "scopes": ["test:"], "capabilities": ["read", "resolve"]}],
            "limits": {"record_bytes": 2097152, "pending_requests": 32}}
        })
    )
    .unwrap();
    let sandbox = Sandbox::new();
    let child = sandbox
        .viewer()
        .args(["--frontend-fd", &fd.to_string(), uri, style])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child_socket);
    let service = std::thread::spawn(move || {
        let mut reader = BufReader::new(controller.try_clone().unwrap());
        let mut received = Vec::new();
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() != 0 {
            let message: Value = serde_json::from_str(&line).unwrap();
            line.clear();
            if message["method"] == "fs.read" {
                let uri = message["params"]["uri"].as_str().unwrap();
                let mut result = resources[uri].clone();
                assert!(result.is_object(), "unexpected read: {uri}");
                result["uri"] = json!(uri);
                result["canonical_uri"] = json!(uri);
                result["revision"] = json!("retained-v1");
                writeln!(
                    controller,
                    "{}",
                    json!({
                        "jsonrpc": "2.0", "id": message["id"], "result": result
                    })
                )
                .unwrap();
            }
            received.push(message);
        }
        received
    });
    let output = child.wait_with_output().unwrap();
    (output, service.join().unwrap())
}

#[test]
fn socket_pretty_matches_stdin_and_registration_has_no_fictional_windows() {
    let text = "* Heading\nA [[https://example.org][link]].\n";
    let (socket, messages) = socket_output(
        json!({
            "test:packet.org": {"text": text, "name": "", "mime": "text/org"}
        }),
        "test:packet.org",
        "--pretty",
    );
    assert!(
        socket.status.success(),
        "{}",
        String::from_utf8_lossy(&socket.stderr)
    );
    let sandbox = Sandbox::new();
    let mut stdin = sandbox
        .viewer()
        .args(["-", "--pretty", "--name", ""])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    stdin
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    let ordinary = stdin.wait_with_output().unwrap();
    assert!(ordinary.status.success());
    assert_eq!(socket.stdout, ordinary.stdout);
    let registration = messages
        .iter()
        .find(|message| message["id"] == "controller:init")
        .unwrap();
    assert_eq!(registration["result"]["mode"], "print");
    assert!(registration["result"].get("frames").is_none());
    assert!(registration["result"].get("session").is_none());
}

#[test]
fn socket_original_context_supplies_query_metadata_without_packet_coordinates() {
    let path = std::env::current_dir()
        .unwrap()
        .join("original-context.org");
    let packet = "* Packet\n#+BEGIN: pere-query :scope file :entries files :query \"(= CARD_ID $CARD_ID)\" :format table :columns \"@title,CARD_ID\"\nstale rows\n#+END:\n";
    let (output, messages) = socket_output(
        json!({
            "test:packet.org": {"text": packet, "name": "", "mime": "text/org",
                "producer_context": {"uri": "test:original.org"}},
            "test:original.org": {"text": "#+title: Original document\n* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C14\n:END:\n* Original\n",
                "origin": {"path": path, "cwd": path.parent().unwrap()}, "mime": "text/org"}
        }),
        "test:packet.org",
        "--plain",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("Original document") && text.contains("C14"),
        "{text}"
    );
    assert!(!text.contains("stale rows"));
    assert_eq!(
        messages.iter().filter(|m| m["method"] == "fs.read").count(),
        2
    );
    assert!(
        !path.exists(),
        "test must use retained context, never a local original"
    );
}

#[test]
fn socket_context_rejects_self_reference_and_nesting_with_bounded_reads() {
    for nested in [false, true] {
        let (output, messages) = socket_output(
            json!({
                "test:packet.org": {"text": "* Packet\n", "mime": "text/org",
                    "producer_context": {"uri": if nested {"test:original.org"} else {"test:packet.org"}}},
                "test:original.org": {"text": "* Original\n", "mime": "text/org",
                    "producer_context": {"uri": "test:other.org"}}
            }),
            "test:packet.org",
            "--plain",
        );
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(if nested {
                "nested producer"
            } else {
                "self-referential"
            }),
            "{stderr}"
        );
        assert!(messages.iter().filter(|m| m["method"] == "fs.read").count() <= 2);
    }
}
