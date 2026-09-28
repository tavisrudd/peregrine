//! Synthetic, reproducible paint microbenchmark. This is not a terminal or
//! input-to-frame benchmark; see the project performance rules for those.

use ov_render::{
    BaseCell, Face, GlyphArenaId, OverlayLayer, OverlaySpan, PaintPlan, PaintScratch, StylePatch,
};
use std::{hint::black_box, time::Instant};

fn main() {
    let iterations = std::env::var("OV_PAINT_ITERS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(2_000);
    let arena = GlyphArenaId::from_parts(1, 1);
    let base = vec![
        BaseCell {
            glyph: 1,
            arena,
            face: 0,
            flags: 0
        };
        100_000
    ];
    let faces = [Face {
        fg: 1,
        bg: 2,
        attrs: 0,
    }];
    let matches: Vec<_> = (0..5_000)
        .map(|index| OverlaySpan {
            start: index * 20,
            end: index * 20 + 5,
            style: StylePatch::background(3),
        })
        .collect();
    let selected = [OverlaySpan {
        start: 82_000,
        end: 82_080,
        style: StylePatch::background(4),
    }];
    let pulse = [OverlaySpan {
        start: 82_040,
        end: 82_048,
        style: StylePatch::foreground(5),
    }];
    let layers = [
        OverlayLayer {
            priority: 10,
            spans: &matches,
        },
        OverlayLayer {
            priority: 20,
            spans: &selected,
        },
        OverlayLayer {
            priority: 30,
            spans: &pulse,
        },
    ];
    let plan = PaintPlan::new(&base, &faces, &layers).expect("prepared spans");
    let mut scratch = PaintScratch::with_capacity(120 * 40, layers.len());
    let range = 80_000..84_800;
    scratch.paint(&plan, range.clone()).expect("warm paint");
    let start = Instant::now();
    for _ in 0..iterations {
        black_box(
            scratch
                .paint(&plan, black_box(range.clone()))
                .expect("paint"),
        );
    }
    let elapsed = start.elapsed();
    println!(
        "paint {} cells; {} iterations; {:.3} us/paint; {:.1} ns/cell",
        range.len(),
        iterations,
        elapsed.as_secs_f64() * 1_000_000.0 / iterations as f64,
        elapsed.as_nanos() as f64 / (iterations * range.len()) as f64
    );
}
