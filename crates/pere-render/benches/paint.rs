//! Synthetic, reproducible paint microbenchmark. This is not a terminal or
//! input-to-frame benchmark; see the project performance rules for those.

use pere_render::{
    BaseCell, Face, GlyphArenaId, OverlayLayer, OverlaySpan, PaintPlan, PaintScratch, StylePatch,
};
use std::{hint::black_box, time::Instant};

fn main() {
    let iterations = std::env::var("PERE_PAINT_ITERS")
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
        OverlayLayer { spans: &matches },
        OverlayLayer { spans: &selected },
        OverlayLayer { spans: &pulse },
    ];
    let plan = PaintPlan::new(&base, &faces, &layers).expect("prepared spans");
    let mut scratch = PaintScratch::with_capacity(120 * 40, layers.len());
    let range = 80_000..84_800;
    scratch.paint(&plan, range.clone()).expect("warm paint");
    let samples = std::env::var("PERE_PAINT_SAMPLES")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&samples| samples > 0)
        .unwrap_or(7);
    // One discarded warm-up sample, then `samples` timed ones.
    let mut per_paint_us = Vec::with_capacity(samples);
    for sample in 0..=samples {
        let start = Instant::now();
        for _ in 0..iterations {
            black_box(
                scratch
                    .paint(&plan, black_box(range.clone()))
                    .expect("paint"),
            );
        }
        if sample > 0 {
            per_paint_us.push(start.elapsed().as_secs_f64() * 1_000_000.0 / iterations as f64);
        }
    }
    per_paint_us.sort_by(f64::total_cmp);
    let median = per_paint_us[per_paint_us.len() / 2];
    println!(
        "paint {} cells; {} iterations x {} samples; median {:.3} us/paint (min {:.3}, max {:.3}); {:.1} ns/cell",
        range.len(),
        iterations,
        samples,
        median,
        per_paint_us[0],
        per_paint_us[per_paint_us.len() - 1],
        median * 1_000.0 / range.len() as f64
    );
}
