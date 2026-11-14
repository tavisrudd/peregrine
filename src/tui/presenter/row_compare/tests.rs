use super::*;
use pere_render::FrameComposer;
use std::hint::black_box;

fn reference(front: &[StyledCell], back: &[StyledCell]) -> Option<Range<usize>> {
    let mut changed: Option<Range<usize>> = None;
    for (index, (a, b)) in front.iter().zip(back).enumerate() {
        if a != b {
            if let Some(range) = &mut changed {
                range.end = index + 1;
            } else {
                changed = Some(index..index + 1);
            }
        }
    }
    changed
}

fn check(front: &[StyledCell], back: &[StyledCell]) {
    let expected = reference(front, back);
    for backend in [RowComparator::portable(), RowComparator::detect()] {
        assert_eq!(backend.changed(front, back), expected, "{}", backend.name);
    }
}

const CAPACITY: usize = 407;

#[test]
#[should_panic(expected = "row comparison needs matching lengths")]
fn row_compare_rejects_mismatched_lengths_before_vector_loads() {
    RowComparator::detect().changed(&[StyledCell::default()], &[]);
}

#[repr(align(64))]
struct Aligned([std::mem::MaybeUninit<u8>; CAPACITY * 16 + 64]);

impl Aligned {
    fn new() -> Self {
        Self([std::mem::MaybeUninit::uninit(); CAPACITY * 16 + 64])
    }

    fn cells(&mut self, alignment: usize, len: usize) -> &mut [StyledCell] {
        assert!(alignment < 16 && len <= CAPACITY);
        // SAFETY: offsets 0,4,...60 cover every valid StyledCell
        // alignment modulo 64. The buffer has sufficient room, owns
        // these bytes exclusively, and lives as long as the result.
        // Zero initializes every integer field to a valid value.
        unsafe {
            let ptr = self.0.as_mut_ptr().add(alignment * 4).cast::<StyledCell>();
            ptr.write_bytes(0, len);
            std::slice::from_raw_parts_mut(ptr, len)
        }
    }
}

#[test]
fn row_compare_all_alignments_lengths_and_short_change_masks() {
    let mut front = Aligned::new();
    let mut back = Aligned::new();
    for a in 0..16 {
        for b in 0..16 {
            // Exhaust every change mask across two vector blocks,
            // including holes and adjacent boundary changes.
            for len in 0..=8 {
                let front = front.cells(a, len);
                let back = back.cells(b, len);
                for mask in 0..1usize << len {
                    for (index, cell) in back.iter_mut().enumerate() {
                        cell.glyph = ((mask >> index) & 1) as u32;
                    }
                    check(front, back);
                }
            }
            // Exhaust every length through the large-frame width plus
            // tails; through 129 also exhaust each changed position.
            for len in 0..=CAPACITY {
                let front = front.cells(a, len);
                let back = back.cells(b, len);
                check(front, back);
                if len <= 129 {
                    for index in 0..len {
                        back[index].glyph = 1;
                        check(front, back);
                        back[index].glyph = 0;
                    }
                } else {
                    for index in [0, 1, 3, 4, 7, 8, len / 2, len - 4, len - 1] {
                        back[index].glyph = 1;
                        check(front, back);
                        back[index].glyph = 0;
                    }
                }
            }
            for len in [169, 170, 171, 399, 400, 401, CAPACITY] {
                let front = front.cells(a, len);
                let back = back.cells(b, len);
                let edges = [0, 1, 3, 4, 7, 8, 63, 64, 127, 128, len - 4, len - 1];
                for &first in &edges {
                    for &last in &edges {
                        back[first].glyph = 1;
                        back[last].flags = StyledCell::ERASED;
                        check(front, back);
                        back[first].glyph = 0;
                        back[last].flags = 0;
                    }
                }
            }
        }
    }
}

fn flip(cell: &mut StyledCell, bit: usize) {
    use pere_render::GlyphArenaId;
    match bit {
        0..32 => cell.glyph ^= 1 << bit,
        32..48 => cell.arena = GlyphArenaId::from_parts(1 << (bit - 32), 0),
        48..64 => cell.arena = GlyphArenaId::from_parts(0, 1 << (bit - 48)),
        64..80 => cell.fg ^= 1 << (bit - 64),
        80..96 => cell.bg ^= 1 << (bit - 80),
        96..112 => cell.attrs ^= 1 << (bit - 96),
        112..128 => cell.flags ^= 1 << (bit - 112),
        _ => unreachable!(),
    }
}

#[test]
fn row_compare_every_field_bit_and_wide_or_combining_cells() {
    let front = [StyledCell::default(); 129];
    for index in [0, 1, 3, 4, 7, 8, 63, 64, 128] {
        for bit in 0..128 {
            let mut back = front;
            flip(&mut back[index], bit);
            check(&front, &back);
        }
    }
    let mut canvas = crate::tui::canvas::Canvas::new(40, 1);
    canvas.text(0, 0, "a界e\u{301}🙂x", 40);
    assert!(canvas.has_cluster(0));
    let front = canvas.surface().cells();
    assert!(front.iter().any(|cell| cell.is_wide_lead()));
    assert!(front.iter().any(|cell| cell.is_wide_continuation()));
    // The comparator returns exact cell bounds. Composer integration
    // retains responsibility for widening them to old/new glyph edges
    // and preserving the presenter's whole-row cluster fallback.
    for start in 0..front.len() {
        for end in start..=front.len() {
            let front = &front[start..end];
            let mut back = front.to_vec();
            check(front, &back);
            for index in 0..back.len() {
                for bit in [0, 31, 32, 63, 64, 79, 80, 95, 96, 111, 112, 127] {
                    back.copy_from_slice(front);
                    flip(&mut back[index], bit);
                    check(front, &back);
                }
            }
        }
    }
}

#[test]
fn row_compare_warm_backends_allocate_nothing() {
    let front = [StyledCell::default(); 400];
    let mut back = front;
    back[17].bg = 1;
    back[370].flags = StyledCell::WIDE_CONTINUATION;
    for backend in [RowComparator::portable(), RowComparator::detect()] {
        backend.changed(&front, &back);
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..256 {
                assert_eq!(
                    backend.changed(black_box(&front), black_box(&back)),
                    Some(17..371)
                );
                assert_eq!(backend.changed(black_box(&front), black_box(&front)), None);
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn row_compare_guard_pages_bound_both_ends() {
    struct Guarded {
        ptr: *mut libc::c_void,
        page: usize,
    }

    impl Guarded {
        fn new() -> Self {
            // SAFETY: sysconf requires no pointer arguments. Each
            // mapping is private, and only its middle page is readable.
            let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            assert!(page > 0);
            let page = page as usize;
            // SAFETY: mmap chooses a fresh three-page mapping; no
            // existing mapping or file descriptor is supplied.
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    page * 3,
                    libc::PROT_NONE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                )
            };
            assert_ne!(ptr, libc::MAP_FAILED);
            let mapping = Self { ptr, page };
            // SAFETY: this page-aligned middle page belongs to mapping.
            assert_eq!(
                unsafe { libc::mprotect(ptr.add(page), page, libc::PROT_READ | libc::PROT_WRITE) },
                0
            );
            mapping
        }

        fn cells(&mut self, len: usize, at_end: bool) -> &mut [StyledCell] {
            let bytes = len * std::mem::size_of::<StyledCell>();
            assert!(bytes <= self.page);
            let offset = self.page + if at_end { self.page - bytes } else { 0 };
            // SAFETY: the selected cell-aligned range lies entirely in
            // the writable middle page. Zeroed integer fields are valid,
            // and the borrow prevents overlapping mutable slices.
            unsafe {
                let ptr = self.ptr.add(offset).cast::<StyledCell>();
                ptr.write_bytes(0, len);
                std::slice::from_raw_parts_mut(ptr, len)
            }
        }
    }

    impl Drop for Guarded {
        fn drop(&mut self) {
            // SAFETY: this object uniquely owns the complete mapping.
            assert_eq!(unsafe { libc::munmap(self.ptr, self.page * 3) }, 0);
        }
    }

    let mut front = Guarded::new();
    let mut back = Guarded::new();
    for front_end in [false, true] {
        for back_end in [false, true] {
            for len in 0..=129 {
                let front = front.cells(len, front_end);
                let back = back.cells(len, back_end);
                check(front, back);
                for index in 0..len {
                    back[index].glyph = 1;
                    check(front, back);
                    back[index].glyph = 0;
                }
            }
        }
    }
}

fn frame_fixture(case: &str, width: usize, height: usize) -> FrameComposer {
    use pere_render::WindowSurface;
    let mut canvas = WindowSurface::new(width, height).unwrap();
    let ink = width * 3 / 4;
    for y in 0..height {
        for x in 0..ink {
            canvas.cells_mut()[y * width + x].glyph = (1 + y * 53 + x % 51) as u32;
        }
    }
    let mut frame = FrameComposer::new(width, height, height).unwrap();
    frame.stage_rows(&canvas, &vec![true; height]).unwrap();
    frame.commit();
    let mut painted = vec![false; height];
    if case != "noop" {
        painted[0] = true;
        painted[height - 2] = true;
        painted[height - 1] = true;
    }
    match case {
        "noop" => {}
        "cursor-lr" => painted[height / 2] = true,
        "cursor-ud" => {
            for y in [height / 2, height / 2 + 1] {
                painted[y] = true;
                for cell in &mut canvas.cells_mut()[y * width..(y + 1) * width] {
                    cell.bg = 7;
                }
            }
        }
        "scroll" => {
            painted.fill(true);
            for y in 1..height - 2 {
                for x in 0..ink {
                    canvas.cells_mut()[y * width + x].glyph = (1 + (y + 1) * 53 + x % 51) as u32;
                }
            }
        }
        "full" => {
            painted.fill(true);
            frame.terminal_state_unknown();
        }
        other => panic!("unknown case {other}"),
    }
    frame.stage_rows(&canvas, &painted).unwrap();
    frame
}

#[inline(never)]
fn consume_frame(frame: &FrameComposer, backend: RowComparator) -> (usize, usize) {
    let mut rows = 0;
    let mut cells = 0;
    let trim = |a: &[StyledCell], b: &[StyledCell]| backend.changed(a, b);
    for run in black_box(frame).diff_with(&trim) {
        rows += 1;
        cells += black_box(run.cells).len();
    }
    (rows, cells)
}

#[test]
fn bulk_frame_diff_repeated_iterations_allocate_nothing() {
    for (width, height) in [(170, 48), (400, 100)] {
        for case in ["noop", "cursor-lr", "cursor-ud", "scroll", "full"] {
            let frame = frame_fixture(case, width, height);
            let backend = RowComparator::detect();
            let expected = consume_frame(&frame, backend);
            let ((), allocations) = crate::alloc_count::count_allocations(|| {
                for _ in 0..16 {
                    assert_eq!(consume_frame(black_box(&frame), backend), expected);
                }
            });
            assert_eq!(allocations, 0);
        }
    }
}

#[test]
#[ignore = "C871 frame diff microbenchmark; cycles/time need quiet-host approval"]
fn frame_diff_harness() {
    let width: usize = std::env::var("C871_DIFF_WIDTH").unwrap().parse().unwrap();
    let height = match width {
        170 => 48,
        400 => 100,
        _ => panic!("unknown width"),
    };
    let case = std::env::var("C871_DIFF_CASE").unwrap();
    let iterations: usize = std::env::var("C871_DIFF_ITERS").unwrap().parse().unwrap();
    let frame = frame_fixture(&case, width, height);
    let backend = RowComparator::detect();
    let expected = match case.as_str() {
        "noop" | "cursor-lr" => (0, 0),
        "cursor-ud" => (2, width * 2),
        "scroll" => (height - 3, (width * 3 / 4) * (height - 3)),
        "full" => (height, width * height),
        _ => unreachable!(),
    };
    assert_eq!(consume_frame(&frame, backend), expected);
    let mut checksum = 0usize;
    for _ in 0..100 {
        checksum ^= consume_frame(&frame, backend).1;
    }
    let start = std::time::Instant::now();
    for _ in 0..iterations {
        let (rows, cells) = consume_frame(&frame, backend);
        checksum = checksum.wrapping_add(black_box(rows ^ cells));
    }
    let elapsed = start.elapsed().as_nanos();
    println!(
        "{} {width} {height} {iterations} {elapsed} {checksum}",
        case
    );
}

#[test]
#[ignore = "C871 isolated comparator microbenchmark; cycles/time need quiet-host approval"]
fn row_compare_harness() {
    // Read configuration once, outside the measured loop.
    let backend = match std::env::var("C871_DIFF_BACKEND").as_deref() {
        Ok("portable") => RowComparator::portable(),
        Ok("reference") => RowComparator {
            trim: reference,
            name: "reference",
        },
        Ok("avx512") => {
            let backend = RowComparator::detect();
            assert_eq!(backend.name, "avx512");
            backend
        }
        Ok("auto") | Err(_) => RowComparator::detect(),
        Ok(other) => panic!("unknown backend {other}"),
    };
    let width: usize = std::env::var("C871_DIFF_WIDTH")
        .unwrap_or_else(|_| "170".into())
        .parse()
        .unwrap();
    assert!([170, 400].contains(&width));
    let iterations: usize = std::env::var("C871_DIFF_ITERS")
        .unwrap_or_else(|_| "100000".into())
        .parse()
        .unwrap();
    let case = std::env::var("C871_DIFF_CASE").unwrap_or_else(|_| "equal".into());
    let front = vec![StyledCell::default(); width];
    let mut back = front.clone();
    match case.as_str() {
        "equal" => {}
        "first" => back[0].glyph = 1,
        "last" => back[width - 1].glyph = 1,
        "sparse" => {
            back[width / 4].glyph = 1;
            back[width * 3 / 4].glyph = 1;
        }
        "dense" => back.fill(StyledCell {
            bg: 1,
            ..StyledCell::default()
        }),
        other => panic!("unknown case {other}"),
    }
    assert_eq!(backend.changed(&front, &back), reference(&front, &back));
    for _ in 0..100 {
        black_box(backend.changed(black_box(&front), black_box(&back)));
    }
    let start = std::time::Instant::now();
    let mut checksum = 0;
    for _ in 0..iterations {
        if let Some(range) = black_box(backend).changed(black_box(&front), black_box(&back)) {
            checksum ^= range.start.wrapping_add(range.end);
        }
    }
    let elapsed = start.elapsed().as_nanos();
    println!(
        "backend={} width={width} case={case} iterations={iterations} elapsed_ns={elapsed} checksum={checksum}",
        backend.name
    );
}
