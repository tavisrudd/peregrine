use super::*;
use crate::mode::ModeCapabilities as _;
use crate::{mode::JSON_MODE, source_outline, worker::WorkerJob};
use pere_core::mode::MajorMode;
use pere_ext::{Compile, InProcess, Kind, load_bytes};
use std::sync::OnceLock;

/// Run build.sh first and pass PERE_OUTLINE_COMPONENT to the explicit ignored
/// test gate. No nested Cargo build ever runs under the host build lock.
fn artifact() -> &'static [u8] {
    static IMAGE: OnceLock<Vec<u8>> = OnceLock::new();
    IMAGE.get_or_init(|| {
        let path = std::env::var_os("PERE_OUTLINE_COMPONENT")
            .expect("build crates/pere-ext/guests/outline/build.sh and set PERE_OUTLINE_COMPONENT");
        let bytes = std::fs::read(path).unwrap();
        InProcess::default()
            .compile(&bytes, super::super::host::SETTINGS)
            .unwrap()
    })
}
pub(crate) fn guest_mode(
    parent: &'static MajorMode,
) -> (&'static MajorMode, &'static GuestOutline) {
    guest_mode_with_reservation(parent, source_outline::qualification::reserve)
}

pub(crate) fn guest_mode_with_reservation(
    parent: &'static MajorMode,
    reserve: source_outline::qualification::Reservation,
) -> (&'static MajorMode, &'static GuestOutline) {
    let (host, _reports) = Host::new(pere_ext::Pool::DEFAULT);
    let worker_host = Arc::clone(&host);
    let extension = super::super::tests::on_worker(move |permit| {
        let loaded = load_bytes(worker_host.engine(permit)?, Kind::Component, artifact())
            .map_err(|error| format!("{error:?}"))?;
        worker_host
            .install(
                permit,
                "outline-fixture",
                super::super::host::SETTINGS,
                loaded,
            )
            .map_err(|error| error.to_string())
    });
    let mut guest = GuestOutline::new(host, extension);
    guest.reserve_qualified = reserve;
    let guest = Box::leak(Box::new(guest));
    let mut mode = MajorMode::derived(parent, "Guest outline fixture", None);
    mode.name = parent.name;
    mode.add_capability::<dyn crate::mode::Symbols>(guest);
    (Box::leak(Box::new(mode)), guest)
}
pub(crate) fn synthetic(bytes: usize) -> String {
    let mut out = String::from("{\n  \"modules\": [\n");
    let mut item = 0usize;
    while out.len() < bytes {
        if item > 0 {
            out.push_str(",\n");
        }
        let n = item;
        out.push_str(&format!(
            "    {{\"name\": \"module_{n}\", \"id\": {n}, \"note\": \"tab\\tquote\\\" é {n}\",\n     \
             \"fixtures\": {{\"main\": {{\"hex\": \"{n:x}\", \"list\": [1, 2, {{\"k\": [ ]}}]}}, \"ключ_{n}\": {{}}}},\n     \
             \"calls\": [{{\"label\": \"prepare_{n}\", \"input\": \"long scalar {n}\"}}, [[{{\"title\": \"deep\\u0041\"}}]], {{}}]}}"
        ));
        item += 1;
    }
    out.push_str("\n  ],\n  \"trailer\": {\"done\": true}\n}\n");
    out
}

fn parity(mode: &'static MajorMode, bytes: &[u8]) {
    assert_eq!(
        source_outline::parse(mode, bytes).unwrap(),
        source_outline::parse(&JSON_MODE, bytes).unwrap(),
        "{} bytes",
        bytes.len()
    );
}

#[test]
#[ignore = "requires the source-built outline component"]
fn guest_outline_conformance_and_corpus() {
    let (mode, guest) = guest_mode(&JSON_MODE);
    for which in [&JSON_MODE, mode] {
        let symbols =
            source_outline::parse(which, br#"{"root":[{"name":"named","child":{}},[]]}"#).unwrap();
        assert_eq!(
            symbols
                .iter()
                .map(|s| (s.depth, s.label.as_str()))
                .collect::<Vec<_>>(),
            [(0, "root"), (1, "[0] named"), (2, "child"), (1, "[1]")]
        );
        assert_eq!(symbols[1].aliases, ["[0]"]);
        assert_eq!(symbols[2].qualified, "root / [0] named / child");
    }
    for source in [
        "",
        "{}",
        "{\"a\":{}}",
        "[{}, {\"name\":\"a\"}]",
        "{\"\\u001b[31m\":{},\"表\":[{}]}",
        "{\"a\":{\"b\":[{\"id\":\"x\"}]}}",
        "[{{",
    ] {
        parity(mode, source.as_bytes());
    }
    let corpus = super::super::tests::on_worker(|permit| {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let output = permit
            .run(
                std::process::Command::new("git")
                    .current_dir(root)
                    .args(["ls-files", "-z", "*.json"]),
                std::time::Duration::from_secs(10),
                1 << 20,
            )
            .map_err(|e| e.to_string())?;
        if !output.success() {
            return Err("git ls-files failed".into());
        }
        output
            .stdout
            .split(|&b| b == 0)
            .filter(|p| !p.is_empty())
            .map(|path| {
                let path = std::str::from_utf8(path).map_err(|e| e.to_string())?;
                std::fs::read(root.join(path)).map_err(|e| e.to_string())
            })
            .collect::<Result<Vec<_>, String>>()
    });
    assert!(!corpus.is_empty(), "tracked JSON corpus must be exercised");
    for source in corpus {
        parity(mode, &source);
    }
    for size in [3_000, 300_000, 4_000_000] {
        let source = synthetic(size);
        parity(mode, source.as_bytes());
        for cut in 1..=8 {
            parity(mode, &source.as_bytes()[..source.len() * cut / 9]);
        }
    }
    assert!(guest.calls.load(std::sync::atomic::Ordering::SeqCst) > 0);
}

#[test]
#[ignore = "requires the source-built outline component"]
fn guest_outline_preserves_definition_backends() {
    let parent = &crate::mode::RUST_MODE;
    let (mode, _) = guest_mode(parent);
    assert!(mode.grammar() == parent.grammar());
    let selection = |mode: &'static MajorMode| {
        mode.xref_backends()
            .iter()
            .filter(|backend| backend.applies(mode))
            .map(|backend| backend.name())
            .collect::<Vec<_>>()
    };
    assert_eq!(selection(mode), selection(parent));
    // The outline capability is replaced while the independent grammar remains.
    assert!(mode.symbols().unwrap().requires_worker());
}

#[test]
#[ignore = "requires the source-built outline component and quiet-host GO"]
fn guest_outline_job_ratios() {
    let (mode, _) = guest_mode(&JSON_MODE);
    let inputs: [Vec<u8>; 4] = [
        include_bytes!("../../../docs/logo/hero_cw.json").to_vec(),
        include_bytes!("../../../vendor/tree-sitter-nu/src/node-types.json").to_vec(),
        synthetic(1_000_000).into_bytes(),
        synthetic(4_000_000).into_bytes(),
    ];
    // C1096 cohorts, rounded up to whole six-order cycles for balanced arms.
    for (input, rounds) in inputs.into_iter().zip([402, 66, 24, 12]) {
        let bytes = input.len();
        let source: Arc<[u8]> = input.into();
        let run = |which: &'static MajorMode| {
            let source = source.clone();
            let start = std::time::Instant::now();
            let result = WorkerJob::spawn("Outline ratio", move |_| {
                source_outline::parse(which, &source)
            })
            .wait_result()
            .unwrap();
            std::hint::black_box(result);
            start.elapsed().as_secs_f64()
        };
        for which in [&JSON_MODE, mode, &JSON_MODE] {
            run(which);
        }
        let mut totals = [0.0; 3];
        let orders = [
            [0, 1, 2],
            [1, 2, 0],
            [2, 0, 1],
            [0, 2, 1],
            [2, 1, 0],
            [1, 0, 2],
        ];
        for round in 0..rounds {
            for arm in orders[round % orders.len()] {
                totals[arm] += run(if arm == 1 { mode } else { &JSON_MODE });
            }
        }
        println!(
            "{bytes} bytes rounds={rounds} guest/native={} A/A={}",
            totals[1] / totals[0],
            totals[2] / totals[0]
        );
    }
}
