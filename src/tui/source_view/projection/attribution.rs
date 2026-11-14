use super::*;
/// Attribution only: includes real glyph, producer-proof and row allocation
/// work, but excludes loading, syntax, scheduling and terminal presentation.
#[test]
#[ignore = "manual cold source projection attribution"]
fn source_projection_profile() {
    let path = std::env::var_os("PERE_PROJECTION_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tui.rs"));
    let bytes = std::fs::read(path).expect("read projection fixture");
    let text = std::str::from_utf8(&bytes).expect("UTF-8 projection fixture");
    let offsets: Vec<_> = text
        .split_inclusive('\n')
        .scan(0usize, |offset, line| {
            let start = *offset;
            *offset += line.len();
            Some(start..*offset)
        })
        .collect();
    assert!(offsets.len() > 128, "fixture needs more than two viewports");
    let end = offsets.len();
    for (name, range) in [
        ("head64", 0..offsets[63].end),
        ("tail64", offsets[end - 64].start..bytes.len()),
        ("half", 0..offsets[end / 2 - 1].end),
        ("full", 0..bytes.len()),
    ] {
        let resource = crate::resource::ResourceData::new(bytes[range].to_vec(), None);
        let permit = WorkerPermit::for_test();
        for (width, wrapped) in [(100, true), (49, true), (50, true), (128, false)] {
            for round in 0..3 {
                let cpu = crate::alloc_count::thread_cpu_time();
                let start = Instant::now();
                let (projection, allocations) = crate::alloc_count::count_allocations(|| {
                    LiteralProjection::prepare(
                        &resource.bytes,
                        &resource.bytes,
                        width,
                        wrapped,
                        super::super::super::line_layout::WrapOptions::default(),
                        crate::mode::mode_for(Path::new("fixture.rs")).comment_links(),
                        Some(&permit),
                    )
                    .unwrap()
                });
                let elapsed = start.elapsed();
                let cpu = crate::alloc_count::thread_cpu_time() - cpu;
                let rows: usize = projection.counts.iter().sum();
                println!(
                    "projection case={name} bytes={} lines={} width={width} wrapped={wrapped} round={round} rows={rows} allocations={allocations} wall_us={} cpu_us={}",
                    resource.bytes.len(),
                    projection.lines.len(),
                    elapsed.as_micros(),
                    cpu.as_micros()
                );
                std::hint::black_box(&projection);
                drop(projection);
            }
        }
    }
}
