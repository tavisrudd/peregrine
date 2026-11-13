use super::*;
use pere_ext::{Compile, InProcess, Kind};
use std::sync::{Arc, OnceLock};

type Invocation = Snapshot;
struct Packed {
    words: Vec<u32>,
    heap: Vec<u8>,
}
#[path = "../../../crates/pere-ext/guests/command/src/logic.rs"]
mod logic;

pub(crate) fn native(
    name: &str,
    snapshot: &Snapshot,
    permit: &WorkerPermit,
) -> Result<Effects, String> {
    let answer =
        logic::run(name, snapshot).map_err(|error| String::from_utf8_lossy(&error).into_owned())?;
    decode(&answer.words, &answer.heap, snapshot, permit).map_err(str::to_owned)
}

pub(crate) fn install(host: Arc<Host>, namespace: &'static str) {
    crate::ext::tests::on_worker(move |permit| {
        static IMAGE: OnceLock<Vec<u8>> = OnceLock::new();
        let artifact = IMAGE.get_or_init(|| {
            let path = std::env::var_os("PERE_COMMAND_COMPONENT").expect(
                "build crates/pere-ext/guests/command/build.sh and set PERE_COMMAND_COMPONENT",
            );
            let bytes = std::fs::read(path).unwrap();
            InProcess::default()
                .compile(&bytes, crate::ext::host::SETTINGS)
                .unwrap()
        });
        let component = pere_ext::load_bytes(host.engine(permit)?, Kind::Component, artifact)
            .map_err(|error| format!("{error:?}"))?;
        host.install(permit, namespace, crate::ext::host::SETTINGS, component)
            .map_err(|error| error.to_string())?;
        Ok(())
    })
}

fn snapshot() -> Snapshot {
    Snapshot {
        window: 7,
        buffer: 8,
        generation: 9,
        outline_generation: 10,
        byte: 0,
        after: false,
        prefix: 1,
        text: "λ word\nsecond word\n".as_bytes().to_vec(),
        nodes: vec![Node {
            start: 0,
            end: 20,
            depth: 0,
        }],
    }
}
fn answer(tag: u32, owner: u64, generation: u64, first: u32, count: u32, flags: u32) -> Vec<u32> {
    vec![
        MAGIC,
        1,
        1,
        0,
        tag,
        owner as u32,
        (owner >> 32) as u32,
        generation as u32,
        (generation >> 32) as u32,
        first,
        count,
        flags,
    ]
}
#[test]
fn command_decoder_checks_complete_answer_before_materialization() {
    let snapshot = snapshot();
    let permit = WorkerPermit::for_test();
    let good = answer(1, 7, 9, 8, 0, 3);
    let result = decode(&good, &[], &snapshot, &permit).unwrap();
    assert_eq!(
        result.effects,
        [Effect::MovePoint {
            byte: 8,
            after: true,
            push_mark: true
        }]
    );
    for (at, value) in [(4, 4), (5, 8), (7, 8), (9, 1), (10, 1), (11, 4)] {
        let mut bad = good.clone();
        bad[at] = value;
        assert!(decode(&bad, &[], &snapshot, &permit).is_err(), "{at}");
    }
    let mut mixed = good.clone();
    mixed[2] = 2;
    mixed.extend_from_slice(&[0, 0, 0, 0, 0, 0, 2, 0]);
    assert!(decode(&mixed, b"\x1bX", &snapshot, &permit).is_err());
}
#[test]
fn command_decoder_enforces_arena_bounds_and_utf8() {
    let mut snapshot = snapshot();
    let permit = WorkerPermit::for_test();
    let message = answer(0, 0, 0, 0, 1, 0);
    assert!(decode(&message, "λ".as_bytes(), &snapshot, &permit).is_err());
    assert!(decode(&message, &vec![b'x'; MESSAGE_LIMIT + 1], &snapshot, &permit).is_err());
    let mut folds = answer(2, 8, 10, 0, 1, 0);
    folds[3] = 1;
    folds.extend_from_slice(&[0, 1]);
    assert_eq!(
        decode(&folds, &[], &snapshot, &permit).unwrap().folds,
        [FoldAssignment {
            node: 0,
            folded: true
        }]
    );
    folds[12] = 1;
    assert!(decode(&folds, &[], &snapshot, &permit).is_err());
    snapshot.text = vec![b'x'; TEXT_LIMIT + 1];
    assert!(snapshot.validate().is_err());
    snapshot.text = b"text".to_vec();
    snapshot.nodes = vec![
        Node {
            start: 0,
            end: 4,
            depth: 0
        };
        NODE_LIMIT + 1
    ];
    assert!(snapshot.validate().is_err());
}

#[test]
fn full_message_arena_counts_drops_without_losing_other_effects_or_allocating_a_fallback() {
    let snapshot = snapshot();
    let permit = WorkerPermit::for_test();
    let mut words = answer(1, 7, 9, 8, 0, 0);
    words[2] = 2;
    words.extend_from_slice(&[0, 0, 0, 0, 0, 0, 4, 0]);
    let effects = decode_with_message_capacity(&words, b"done", &snapshot, &permit, 0).unwrap();
    assert_eq!(effects.dropped_messages, 1);
    assert_eq!(effects.messages.capacity(), 0);
    assert_eq!(
        effects.effects,
        [Effect::MovePoint {
            byte: 8,
            after: false,
            push_mark: false
        }]
    );
}

#[test]
fn command_decoder_accepts_exact_capacity_and_refuses_count_overflow() {
    let mut snapshot = snapshot();
    snapshot.text = vec![b'x'; TEXT_LIMIT];
    snapshot.nodes = vec![
        Node {
            start: 0,
            end: TEXT_LIMIT as u32,
            depth: 0
        };
        NODE_LIMIT
    ];
    assert!(snapshot.validate().is_ok());
    let permit = WorkerPermit::for_test();
    let mut words = vec![MAGIC, 1, EFFECT_LIMIT as u32, FOLD_LIMIT as u32];
    for _ in 0..EFFECT_LIMIT {
        words.extend_from_slice(&[2, 8, 0, 10, 0, 0, FOLD_LIMIT as u32, 0]);
    }
    for node in 0..FOLD_LIMIT {
        words.extend_from_slice(&[node as u32, 1]);
    }
    let effects = decode(&words, &vec![b'x'; MESSAGE_LIMIT], &snapshot, &permit).unwrap();
    assert_eq!(effects.effects.len(), EFFECT_LIMIT);
    assert_eq!(effects.folds.len(), FOLD_LIMIT);
    for (field, value) in [(2, EFFECT_LIMIT + 1), (3, FOLD_LIMIT + 1)] {
        let mut overflow = words.clone();
        overflow[field] = value as u32;
        let (answer, allocations) =
            crate::alloc_count::count_allocations(|| decode(&overflow, &[], &snapshot, &permit));
        assert!(answer.is_err());
        assert_eq!(allocations, 0);
    }
}
