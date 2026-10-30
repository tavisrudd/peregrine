use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
enum T {
    N(u32, u16),
    L(u32, u16),
    C,
}

struct Rng(u64);
impl Rng {
    fn n(&mut self, m: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % m.max(1)
    }
}

fn put_narrow(row: &mut [T], x: usize, t: T) {
    match row[x] {
        T::C if x > 0 => row[x - 1] = T::N(32, 0xEEEE),
        T::L(..) if x + 1 < row.len() => row[x + 1] = T::N(32, 0xEEEE),
        _ => {}
    }
    row[x] = t;
}

fn expected(c: StyledCell) -> T {
    if c.is_wide_continuation() {
        T::C
    } else if c.is_wide_lead() {
        T::L(c.glyph, c.bg)
    } else if c.flags & StyledCell::ERASED != 0 {
        T::N(32, c.bg)
    } else {
        T::N(c.glyph, c.bg)
    }
}

pub(super) fn reference_trim(
    front: &[StyledCell],
    back: &[StyledCell],
) -> Option<std::ops::Range<usize>> {
    let first = front.iter().zip(back).position(|(a, b)| a != b)?;
    let last = front.iter().zip(back).rposition(|(a, b)| a != b).unwrap();
    Some(first..last + 1)
}

fn write(frame: &FrameComposer, screen: &mut [Vec<T>]) {
    let mut bulk = screen.to_vec();
    apply_runs(frame.diff_with(&reference_trim), &mut bulk);
    apply_runs(frame.diff(), screen);
    assert_eq!(
        bulk, screen,
        "bulk and exact runs leave the same terminal image"
    );
}

fn apply_runs<'a>(runs: impl Iterator<Item = DiffRun<'a>>, screen: &mut [Vec<T>]) {
    for run in runs {
        assert!(
            !run.cells[0].is_wide_continuation(),
            "run starts on continuation {:?}",
            (run.x, run.y)
        );
        assert!(
            !run.cells.last().unwrap().is_wide_lead(),
            "run ends on lead {:?}",
            (run.x, run.y, run.cells.len())
        );
        let row = &mut screen[run.y];
        let mut x = run.x;
        let mut i = 0;
        while i < run.cells.len() {
            let c = run.cells[i];
            if c.is_wide_continuation() {
                panic!("unexpected continuation at {x}");
            }
            if c.is_wide_lead() {
                assert!(x + 1 < row.len(), "lead in last column");
                put_narrow(row, x, T::N(0, 0));
                put_narrow(row, x + 1, T::N(0, 0));
                row[x] = T::L(c.glyph, c.bg);
                row[x + 1] = T::C;
                x += 2;
                i += 2;
            } else {
                put_narrow(row, x, expected(c));
                x += 1;
                i += 1;
            }
        }
    }
}

/// Replays random blits, fills, discards and commits through a model
/// terminal. `PERE_RENDER_FUZZ_SEEDS` raises the seed count (the review
/// ran 300,000).
#[test]
fn random_ops_match_terminal_model() {
    let seeds = std::env::var("PERE_RENDER_FUZZ_SEEDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(2_000);
    for seed in 0..seeds {
        let mut r = Rng(seed);
        let w = 1 + r.n(9);
        let h = 1 + r.n(3);
        let cap = 1 + r.n(4);
        let mut frame = FrameComposer::new(w, h, cap).unwrap();
        let mut screen = vec![vec![T::N(0xFFFF, 0); w]; h];
        let mut g = 100u32;
        for _step in 0..12 {
            for _op in 0..1 + r.n(4) {
                g += 1;
                if r.n(2) == 0 {
                    let rect = Rect::new(r.n(w + 2), r.n(h + 1), r.n(w + 1), 1 + r.n(h));
                    let cell = StyledCell {
                        glyph: g,
                        bg: r.n(3) as u16,
                        flags: if r.n(4) == 0 {
                            StyledCell::WIDE_LEAD
                        } else {
                            0
                        },
                        ..StyledCell::default()
                    };
                    frame.fill(rect, cell).unwrap();
                } else {
                    let ww = 1 + r.n(w + 2);
                    let wh = 1 + r.n(h);
                    let mut win = WindowSurface::new(ww, wh).unwrap();
                    for row in win.cells_mut().chunks_mut(ww) {
                        let mut x = 0;
                        while x < ww {
                            g += 1;
                            if x + 1 < ww && r.n(3) == 0 {
                                let bg = r.n(3) as u16;
                                row[x] = StyledCell {
                                    glyph: g,
                                    bg,
                                    flags: StyledCell::WIDE_LEAD,
                                    ..StyledCell::default()
                                };
                                row[x + 1] = StyledCell {
                                    glyph: g,
                                    bg: r.n(3) as u16,
                                    flags: StyledCell::WIDE_CONTINUATION,
                                    ..StyledCell::default()
                                };
                                x += 2;
                            } else {
                                row[x] = StyledCell {
                                    glyph: g % 5,
                                    bg: r.n(3) as u16,
                                    ..StyledCell::default()
                                };
                                x += 1;
                            }
                        }
                    }
                    let lx = r.n(ww);
                    let ly = r.n(wh);
                    let local = Rect::new(lx, ly, 1 + r.n(ww - lx), 1 + r.n(wh - ly));
                    let wr = Rect::new(r.n(w + 1), r.n(h + 1), ww, wh);
                    if ww == w && wh == h && r.n(2) == 0 {
                        frame.stage_frame(&mut win).unwrap();
                    } else {
                        frame.blit_window(wr, &win, local).unwrap();
                    }
                }
            }
            // invariant
            for line in frame.back.chunks(w) {
                for (x, c) in line.iter().enumerate() {
                    if c.is_wide_lead() {
                        assert!(
                            x + 1 < w && line[x + 1].is_wide_continuation(),
                            "seed {seed} lead {x}"
                        );
                    }
                    if c.is_wide_continuation() {
                        assert!(x > 0 && line[x - 1].is_wide_lead(), "seed {seed} cont {x}");
                    }
                }
            }
            match r.n(6) {
                0 => {
                    frame.discard_pending();
                }
                1 => {
                    frame.terminal_state_unknown();
                    write(&frame, &mut screen);
                    frame.commit();
                }
                _ => {
                    write(&frame, &mut screen);
                    frame.commit();
                }
            }
            if frame.initialized {
                for (y, line) in frame.front.chunks(w).enumerate() {
                    let want: Vec<T> = line.iter().map(|c| expected(*c)).collect();
                    assert_eq!(screen[y], want, "seed {seed} row {y}");
                }
                // A whole-frame commit swaps the images; the staged one is
                // then restored before the next partial write.
                if !frame.back_stale {
                    assert_eq!(
                        frame.front, frame.back,
                        "seed {seed}: front/back diverge after commit"
                    );
                }
            }
        }
    }
}
