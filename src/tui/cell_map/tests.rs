use super::*;
use crate::glyph_width::visible_width;
use crate::mode::{LOG_PATH, SessionData};
use crate::provenance;
use crate::resource::ResourceData;
use crate::tui::window::WindowId;
use crate::tui::{MessageLog, canvas::Patch, search_ui::SourceHighlights};
use std::path::Path;

use crate::tui::{
    Navigation,
    canvas::Canvas,
    cursor_tests::{buffer, document},
    frame_state::{Fixture, rust_session, session},
    presenter::ScreenPresenter,
};
use std::io;

fn navigation(text: &str) -> Navigation {
    document(text, "cell-map.org", 54)
}
fn draw(nav: &mut Navigation, canvas: &mut Canvas) -> Witness {
    canvas.begin_frame(54, 30);
    let id = buffer(nav);
    canvas.positions.buffer = Some(id);
    let layout = nav.app.frame_layout();
    nav.app.draw_in(canvas, layout).unwrap();
    nav.app.position_witness(id, layout)
}
#[test]
fn body_overlap_requires_the_same_projection_and_maps_both_directions() {
    let nav = navigation("* H\nbody\n");
    let layout = nav.app.frame_layout();
    let paint = BodyPaint {
        witness: nav.app.paint_witness(None, layout),
        decoration: None,
        search: None,
        hover: None,
        revisions: [0; 6],
    };
    let mut old = PaintRecord {
        paint: Paint::Body(paint),
        layout,
        theme: 0,
        generation: 0,
        point_row: None,
        chrome_hot: false,
        region: None,
    };
    let mut new = old.clone();
    let Paint::Body(ref mut body) = new.paint else {
        unreachable!()
    };
    body.witness.top += 1;
    assert!(!old.same_cells(&new));
    assert!(old.same_cells_with_top(&new, ViewportTop::Ignore));
    let y = layout.rects.body.y;
    let h = layout.rects.body.height;
    let overlap = BodyOverlap::between(&old, &new).unwrap();
    assert_eq!(overlap.accepted, y + 1);
    assert_eq!(overlap.current, y);
    assert_eq!(overlap.len, h - 1);
    assert_eq!(overlap.map_row(y), None);
    assert_eq!(overlap.map_row(y + 1), Some(y));
    assert_eq!(overlap.map_row(y + h), None);
    let reverse = BodyOverlap::between(&new, &old).unwrap();
    assert_eq!(reverse.accepted, overlap.current);
    assert_eq!(reverse.current, overlap.accepted);
    assert!(BodyOverlap::between(&old, &old).is_none());
    let mut changed = new.clone();
    changed.theme += 1;
    assert!(BodyOverlap::between(&old, &changed).is_none());
    let mut changed = new.clone();
    let Paint::Body(ref mut body) = changed.paint else {
        unreachable!()
    };
    body.hover = Some((0, 0, 1));
    assert!(BodyOverlap::between(&old, &changed).is_none());
    let mut hovered_old = old.clone();
    let Paint::Body(ref mut body) = hovered_old.paint else {
        unreachable!()
    };
    body.hover = Some((0, 0, 1));
    assert!(hovered_old.same_cells_with_top(&changed, ViewportTop::Ignore));
    assert!(BodyOverlap::between(&hovered_old, &changed).is_none());
    let mut changed = new.clone();
    let Paint::Body(ref mut body) = changed.paint else {
        unreachable!()
    };
    body.witness.top += h;
    assert!(BodyOverlap::between(&old, &changed).is_none());
    let Paint::Body(ref mut body) = old.paint else {
        unreachable!()
    };
    body.witness.layout += 1;
    assert!(BodyOverlap::between(&old, &new).is_none());
}
#[test]
fn ordered_paint_reuse_still_handles_reordering_changed_keys_and_failed_output() {
    let nav = navigation("* H\nbody\n");
    let layout = nav.app.frame_layout();
    let records: Vec<_> = (0..4)
        .map(|index| PaintRecord {
            paint: Paint::Chrome {
                owner: PaintScope::Frame(layout.frame),
                role: PaintRole::Header,
                rect: Rect {
                    x: index * 10,
                    y: 0,
                    width: 10,
                    height: 1,
                },
                identity: ChromePaint::Revision(index as u64),
            },
            layout,
            theme: 0,
            generation: 0,
            point_row: None,
            chrome_hot: false,
            region: None,
        })
        .collect();
    let mut cells = PresentedCells::default();
    cells.begin(54, 30);
    for record in &records {
        cells.record_paint(record.clone());
    }
    cells.completed();
    cells.begin(54, 30);
    for index in [0, 3, 1, 2] {
        let record = &records[index];
        assert!(cells.reusable(record, ViewportTop::Exact).is_some());
        cells.record_paint(record.clone());
    }
    let mut changed = records[0].clone();
    changed.theme += 1;
    assert!(cells.reusable(&changed, ViewportTop::Exact).is_none());
    changed = records[0].clone();
    changed.paint = Paint::Chrome {
        owner: PaintScope::Frame(layout.frame),
        role: PaintRole::Header,
        rect: records[0].rect(),
        identity: ChromePaint::Revision(99),
    };
    assert!(cells.reusable(&changed, ViewportTop::Exact).is_none());
    cells.failed();
    assert!(cells.reusable(&records[0], ViewportTop::Exact).is_none());
}

#[test]
fn compact_cells_preserve_full_width_offsets_and_row_ownership() {
    assert_eq!(std::mem::size_of::<Option<Cell>>(), 4);
    // Exclude the test-only mouse-byte vector and mutation counter.
    assert_eq!(
        std::mem::size_of::<Row>()
            - std::mem::size_of::<Vec<usize>>()
            - std::mem::size_of::<usize>(),
        88
    );
    assert_eq!(std::mem::size_of::<RowOwner>(), 144);
    let mut last = Row::default();
    last.begin(usize::from(u16::MAX));
    let column = usize::from(u16::MAX) - 1;
    last.put(
        column,
        Hit {
            byte: usize::MAX,
            affinity: Affinity::After,
        },
        false,
        #[cfg(test)]
        None,
    );
    assert_eq!(last.cells[column].unwrap().boundary.get(), u16::MAX);
    assert_eq!(last.boundaries[column], usize::MAX);
    let nav = navigation("* H\nbody\n");
    let witness = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let mut other = witness.clone();
    other.top += 1;
    let mut cells = PresentedCells::default();
    cells.begin(54, 30);
    let first = cells.owner(&witness);
    let second = cells.owner(&other);
    let (x, y) = (witness.body.x, witness.body.y);
    let byte = usize::MAX - 7;
    cells.glyph(first, y, x..x + 2, byte, byte + 3, true);
    cells.glyph(second, y, x..x + 1, 11, 12, false);
    cells.glyph(second, y, x + 4..x + 5, 13, 14, false);
    cells.boundary(
        first,
        y + 1,
        x,
        Hit {
            byte,
            affinity: Affinity::After,
        },
    );
    cells.completed();
    assert_eq!(cells.cell_at(&witness, y, x + 1).unwrap().hit.byte, byte);
    assert_eq!(cells.hit(&witness, y, x + 1).unwrap().byte, byte + 3);
    assert!(cells.cell_at(&witness, y, x).is_none());
    assert_eq!(cells.cell_at(&other, y, x).unwrap().hit.byte, 11);
    assert_eq!(
        cells.cell_at(&witness, y + 1, x).unwrap().hit,
        Hit {
            byte,
            affinity: Affinity::After
        }
    );
}

#[test]
fn whole_region_retention_visits_no_rows_and_does_not_revive_cleared_proofs() {
    let nav = navigation("* H\nbody\n");
    let witness = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let mut cells = PresentedCells::default();
    cells.begin(54, 30);
    let owner = cells.owner(&witness);
    cells.glyph(owner, witness.body.y, 1..2, 1, 2, false);
    cells.completed();
    for _ in 0..3 {
        cells.begin(54, 30);
        cells.keep_region(&witness, [None; 3], None);
        assert_eq!(cells.pending.used, 0);
        cells.completed();
        assert!(cells.cell_at(&witness, witness.body.y, 1).is_some());
    }
    // Full composition clears the proof without touching its old row.
    cells.begin(54, 30);
    cells.owner(&witness);
    cells.completed();
    assert!(cells.cell_at(&witness, witness.body.y, 1).is_none());
    cells.begin(54, 30);
    cells.keep_region(&witness, [None; 3], None);
    cells.completed();
    assert!(cells.cell_at(&witness, witness.body.y, 1).is_none());
}

#[test]
fn shifted_region_rebinds_retained_proofs_and_preserves_a_neighbor() {
    let nav = navigation("* H\nbody\n");
    let old = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let mut current = old.clone();
    current.top += 1;
    let mut neighbor = old.clone();
    neighbor.window.window = super::super::window::WindowId::at(2);
    neighbor.body.x = 20;
    neighbor.body.width = 10;
    let y = old.body.y;
    let mut cells = PresentedCells::default();
    cells.begin(54, 30);
    let first = cells.owner(&old);
    let second = cells.owner(&neighbor);
    for row in y..y + 4 {
        cells.glyph(first, row, 1..2, row + 10, row + 11, true);
        cells.glyph(second, row, 21..22, row + 20, row + 21, false);
    }
    cells.completed();
    cells.begin(54, 30);
    cells.keep_region(&old, [None; 3], None);
    cells.keep_region(&neighbor, [None; 3], None);
    cells.completed();
    cells.begin(54, 30);
    let overlap = BodyOverlap {
        accepted: y + 1,
        current: y,
        len: 3,
    };
    cells.keep_region(&current, [None; 3], Some((&old, overlap)));
    cells.keep_region(&neighbor, [None; 3], None);
    cells.completed();
    for row in y..y + 3 {
        assert_eq!(cells.cell_at(&current, row, 1).unwrap().hit.byte, row + 11);
        assert_eq!(
            cells.cell_at(&neighbor, row, 21).unwrap().hit.byte,
            row + 20
        );
        assert!(cells.cell_at(&old, row, 1).is_none());
    }
    let step = |cells: &mut PresentedCells, from: &Witness, to: &Witness, overlap| {
        cells.begin(54, 30);
        cells.keep_region(to, [None; 3], Some((from, overlap)));
        cells.keep_region(&neighbor, [None; 3], None);
        cells.completed();
    };
    let up = BodyOverlap {
        accepted: y,
        current: y + 1,
        len: 3,
    };
    for _ in 0..4 {
        step(&mut cells, &current, &old, up);
        step(&mut cells, &old, &current, overlap);
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..4 {
            step(&mut cells, &current, &old, up);
            step(&mut cells, &old, &current, overlap);
        }
    });
    assert_eq!(allocations, 0, "warm shifted proof admission");
}

#[test]
fn retained_owner_index_survives_reordered_windows_on_shared_rows() {
    let nav = navigation("* H\nbody\n");
    let base = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let witnesses: Vec<_> = (0..4)
        .map(|index| {
            let mut witness = base.clone();
            witness.window.window = super::super::window::WindowId::at(index + 1);
            witness.body.x = index * 10;
            witness.body.width = 10;
            witness
        })
        .collect();
    let mut cells = PresentedCells::default();
    cells.begin(54, 30);
    for (index, witness) in witnesses.iter().enumerate() {
        let owner = cells.owner(witness);
        cells.glyph(
            owner,
            witness.body.y,
            witness.body.x..witness.body.x + 1,
            index + 100,
            index + 101,
            false,
        );
    }
    cells.completed();
    for _ in 0..4 {
        cells.begin(54, 30);
        for witness in witnesses.iter().rev() {
            cells.keep_region(witness, [None; 3], None);
        }
        cells.completed();
        assert_eq!(cells.accepted.kept_index.len(), 4);
        for (index, witness) in witnesses.iter().enumerate() {
            let hit = cells
                .cell_at(witness, witness.body.y, witness.body.x)
                .unwrap();
            assert_eq!(hit.hit.byte, index + 100);
        }
    }
}

#[test]
fn two_unchanged_windows_keep_both_proof_owners_on_a_shared_row() {
    let nav = navigation("* H\nbody\n");
    let first = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let mut second = first.clone();
    second.window.window = super::super::window::WindowId::at(2);
    second.body.x += 10;
    let y = first.body.y;
    let mut cells = PresentedCells::default();
    cells.begin(54, 30);
    let a = cells.owner(&first);
    let b = cells.owner(&second);
    cells.glyph(a, y, 1..2, 1, 2, false);
    cells.glyph(b, y, 11..12, 3, 4, false);
    cells.completed();
    for _ in 0..3 {
        cells.begin(54, 30);
        cells.keep_row(&first, y);
        cells.keep_row(&second, y);
        assert_eq!(
            cells.staged_keyboard().cell(y, 1).unwrap().motion_hit.byte,
            1
        );
        assert_eq!(
            cells.staged_keyboard().cell(y, 11).unwrap().motion_hit.byte,
            3
        );
        cells.completed();
        assert_eq!(cells.keyboard().cell(y, 1).unwrap().motion_hit.byte, 1);
        assert_eq!(cells.keyboard().cell(y, 11).unwrap().motion_hit.byte, 3);
    }
}

#[test]
fn kept_frames_touch_only_their_painted_rows_without_allocating() {
    let nav = navigation("* H\nbody\n");
    let witness = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let (x, painted) = (witness.body.x, witness.body.y);
    let mut cells = PresentedCells::default();
    for _ in 0..3 {
        cells.begin(54, 30);
        let owner = cells.owner(&witness);
        for row in painted..painted + 3 {
            cells.glyph(owner, row, x..x + 2, 10 + row, 11 + row, true);
        }
        cells.completed();
    }
    let retained: Vec<_> = cells
        .accepted
        .rows
        .iter()
        .enumerate()
        .filter(|(row, _)| *row != painted)
        .map(|(row, data)| {
            (
                row,
                data.cells.as_ptr(),
                data.boundaries.as_ptr(),
                data.mutations,
            )
        })
        .collect();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for turn in 0..64 {
            cells.begin(54, 30);
            let owner = cells.owner(&witness);
            cells.erase(painted, 0..54);
            cells.glyph(owner, painted, x..x + 2, 100 + turn, 101 + turn, true);
            cells.keep_region(&witness, [Some(painted), None, None], None);
            assert_eq!(cells.pending.used, 1);
            cells.completed();
            assert_eq!(
                cells.cell_at(&witness, painted, x).unwrap().hit.byte,
                100 + turn
            );
            for (row, cells_at, boundaries_at, mutations) in &retained {
                let data = &cells.accepted.rows[*row];
                assert_eq!(data.cells.as_ptr(), *cells_at);
                assert_eq!(data.boundaries.as_ptr(), *boundaries_at);
                assert_eq!(data.mutations, *mutations);
            }
            assert!(
                cells
                    .pending
                    .rows
                    .iter()
                    .all(|row| row.cells.is_empty() && row.owners.is_empty())
            );
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn kept_rows_merge_painted_neighbours_and_filter_unkept_owners() {
    let nav = navigation("* H\nbody\n");
    let left = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let mut right = left.clone();
    right.top += 1;
    let (x, y) = (left.body.x, left.body.y);
    let mut cells = PresentedCells::default();
    cells.begin(54, 30);
    let a = cells.owner(&left);
    let b = cells.owner(&right);
    cells.glyph(a, y, x..x + 2, 10, 11, true);
    cells.glyph(b, y, x + 4..x + 6, 20, 21, false);
    cells.completed();
    cells.begin(54, 30);
    // Register right first so frame-local handles differ from the old row.
    let b = cells.owner(&right);
    cells.glyph(b, y, x + 4..x + 6, 30, 31, false);
    cells.keep_row(&left, y);
    assert_eq!(cells.pointer_cell(&right, y, x + 4).unwrap().hit.byte, 20);
    assert_eq!(
        cells
            .staged_keyboard()
            .image_cell(&right, y, x + 4)
            .unwrap()
            .hit
            .byte,
        30
    );
    cells.completed();
    assert_eq!(cells.cell_at(&left, y, x).unwrap().hit.byte, 10);
    assert_eq!(cells.cell_at(&right, y, x + 4).unwrap().hit.byte, 30);
    cells.begin(54, 30);
    // The reverse composition order must preserve kept neighbors too.
    cells.keep_row(&left, y);
    cells.erase(y, x + 4..x + 6);
    let b = cells.owner(&right);
    cells.glyph(b, y, x + 4..x + 6, 40, 41, false);
    assert_eq!(
        cells
            .staged_keyboard()
            .image_cell(&left, y, x)
            .unwrap()
            .hit
            .byte,
        10
    );
    cells.completed();
    assert_eq!(cells.cell_at(&left, y, x).unwrap().hit.byte, 10);
    assert_eq!(cells.cell_at(&right, y, x + 4).unwrap().hit.byte, 40);
    cells.begin(54, 30);
    cells.keep_row(&left, y);
    cells.completed();
    assert_eq!(cells.cell_at(&left, y, x).unwrap().hit.byte, 10);
    assert!(cells.cell_at(&right, y, x + 4).is_none());
    cells.begin(54, 30);
    cells.keep_row(&right, y);
    cells.completed();
    assert!(cells.cell_at(&right, y, x + 4).is_none());
    assert!(cells.cell_at(&left, y, x).is_none());
}

#[test]
fn owner_merges_copy_visible_spans_without_overwriting_holes_or_neighbours() {
    let nav = navigation("* H\nbody\n");
    let left = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let mut right = left.clone();
    right.top += 1;
    let mut from = Row::default();
    let mut to = Row::default();
    from.begin(16);
    to.begin(16);
    from.claim(0..12, 0, &left);
    for column in 0..12 {
        from.put(
            column,
            Hit {
                byte: usize::MAX - column,
                affinity: Affinity::After,
            },
            true,
            Some(Hit {
                byte: column,
                affinity: Affinity::Before,
            }),
        );
    }
    from.claim(4..6, 1, &right);
    from.cells[8] = None;
    to.claim(0..16, 2, &right);
    for column in 0..16 {
        to.put(
            column,
            Hit {
                byte: 100 + column,
                affinity: Affinity::Before,
            },
            false,
            None,
        );
    }
    to.copy_owner(&from, &left, &left, 3, 16);
    for column in 0..16 {
        let cell = to.cell(column).unwrap();
        if column < 12 && !(4..6).contains(&column) && column != 8 {
            assert!(cell.owner == &left);
            assert_eq!(cell.motion_hit.byte, usize::MAX - column);
            assert_eq!(cell.motion_hit.affinity, Affinity::After);
            assert_eq!(cell.mouse_hit.unwrap().byte, column);
            assert!(cell.word);
        } else {
            assert!(cell.owner == &right);
            assert_eq!(cell.motion_hit.byte, 100 + column);
        }
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..64 {
            to.begin(16);
            to.claim(0..16, 2, &right);
            for column in 0..16 {
                to.put(
                    column,
                    Hit {
                        byte: column,
                        affinity: Affinity::Before,
                    },
                    false,
                    None,
                );
            }
            to.copy_owner(&from, &left, &left, 3, 16);
        }
    });
    assert_eq!(allocations, 0, "warm span merges allocate nothing");
    from.keep_owners(std::slice::from_ref(&right));
    to.begin(16);
    to.claim(0..16, 2, &right);
    to.put(
        0,
        Hit {
            byte: 100,
            affinity: Affinity::Before,
        },
        false,
        None,
    );
    to.copy_owner(&from, &left, &left, 3, 16);
    assert!(to.cell(0).unwrap().owner == &right);
    assert_eq!(to.cell(0).unwrap().motion_hit.byte, 100);
}

#[test]
fn oversized_proof_widths_are_clamped_without_aliasing_the_last_cell() {
    let mut cells = PresentedCells::default();
    cells.begin(usize::MAX, 1);
    assert_eq!(cells.pending.width, usize::from(u16::MAX));
    let mut row = Row::default();
    row.begin(usize::from(u16::MAX) + 1);
    assert_eq!(row.cells.len(), usize::from(u16::MAX));
    let hit = Hit {
        byte: usize::MAX,
        affinity: Affinity::Before,
    };
    row.put(usize::from(u16::MAX) - 1, hit, false, None);
    row.put(usize::from(u16::MAX), hit, true, None);
    row.put(usize::MAX, hit, true, None);
    assert_eq!(row.cells.last().unwrap().unwrap().flags, 0);
}

#[test]
fn an_abandoned_draft_releases_its_unused_row_proofs_on_restart() {
    let nav = navigation("* H\nbody\n");
    let witness = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let mut cells = PresentedCells::default();
    cells.begin(54, 30);
    let owner = cells.owner(&witness);
    for row in 0..30 {
        cells.glyph(owner, row, 0..1, row, row + 1, false);
    }
    cells.failed();
    cells.begin(54, 30);
    let owner = cells.owner(&witness);
    cells.glyph(owner, 1, 0..1, 50, 51, false);
    assert_eq!(cells.pending.used, 1);
    assert!(
        cells.pending.rows[1..]
            .iter()
            .all(|row| row.cells.is_empty() && row.owners.is_empty())
    );
}

#[test]
fn staged_keyboard_proof_never_changes_accepted_pointer_authority() {
    let nav = navigation("* H\nbody\n");
    let witness = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let (x, y) = (witness.body.x, witness.body.y);
    let mut cells = PresentedCells::default();
    cells.begin(54, 30);
    let owner = cells.owner(&witness);
    cells.glyph(owner, y, x..x + 1, 1, 2, true);
    cells.completed();
    cells.begin(54, 30);
    let owner = cells.owner(&witness);
    cells.glyph(owner, y, x..x + 1, 3, 4, true);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            assert_eq!(
                cells
                    .staged_keyboard()
                    .edge_cell(&witness, true)
                    .unwrap()
                    .hit
                    .byte,
                3
            );
            assert_eq!(cells.pointer_cell(&witness, y, x).unwrap().hit.byte, 1);
        }
    });
    assert_eq!(allocations, 0);
    let mut stale = witness.clone();
    stale.top += 1;
    assert!(!cells.staged_keyboard().current(&stale));
    cells.failed();
    assert!(cells.pointer_cell(&witness, y, x).is_none());
    assert!(!cells.keyboard().current(&witness));
    assert!(cells.staged_keyboard().current(&witness));
    cells.completed();
    assert_eq!(cells.pointer_cell(&witness, y, x).unwrap().hit.byte, 3);
}

#[test]
fn leading_pointer_padding_uses_first_proved_cell_without_bridging_interior_gaps() {
    let nav = navigation("* H\nbody\n");
    let witness = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let (x, y) = (witness.body.x, witness.body.y);
    let mut cells = PresentedCells::default();
    cells.begin(54, 30);
    let owner = cells.owner(&witness);
    cells.glyph(owner, y, x + 4..x + 6, 10, 13, true);
    cells.glyph(owner, y, x + 8..x + 9, 14, 15, true);
    let expected = cells.projected_pointer_cell(&witness, y, x + 4).unwrap();
    assert!(cells.pointer_cell(&witness, y, x).is_none());
    for column in x..x + 5 {
        assert_eq!(
            cells.projected_pointer_cell(&witness, y, column),
            Some(expected)
        );
    }
    assert!(cells.projected_pointer_cell(&witness, y, x + 6).is_none());
    cells.completed();
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for column in x..x + 5 {
            assert_eq!(cells.pointer_cell(&witness, y, column), Some(expected));
        }
    });
    assert_eq!(allocations, 0);
    assert!(cells.pointer_cell(&witness, y, x + 6).is_none());
    assert!(cells.pointer_cell(&witness, y + 1, x).is_none());
    let mut stale = witness.clone();
    stale.layout += 1;
    assert!(cells.pointer_cell(&stale, y, x).is_none());
    cells.failed();
    assert!(cells.pointer_cell(&witness, y, x).is_none());
}

#[test]
fn keyboard_cells_keep_wide_and_tab_positions_and_skip_decoration() {
    let nav = navigation("* H\nwide and tab\n");
    let witness = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let (x, y) = (witness.body.x, witness.body.y);
    let mut cells = PresentedCells::default();
    cells.begin(54, 30);
    let owner = cells.owner(&witness);
    cells.glyph(owner, y, x..x + 2, 10, 13, true);
    cells.glyph(owner, y, x + 4..x + 8, 15, 16, true);
    cells.boundary_with_affinities(
        owner,
        y,
        x + 8,
        Hit {
            byte: 16,
            affinity: Affinity::After,
        },
        true,
    );
    cells.boundary(
        owner,
        y + 1,
        x,
        Hit {
            byte: 17,
            affinity: Affinity::Before,
        },
    );
    cells.glyph(owner, y + 2, x..x + 1, 18, 21, true);
    cells.record_cursor(
        Some((x, y)),
        Some(Hit {
            byte: 10,
            affinity: Affinity::Before,
        }),
    );
    cells.completed();
    assert_eq!(cells.edge_cell(&witness, true).unwrap().column, x);
    let last = cells.edge_cell(&witness, false).unwrap();
    assert_eq!((last.column, last.row, last.hit.byte), (x, y + 2, 18));
    assert_eq!(
        cells.accepted_cursor(
            &witness,
            Hit {
                byte: 10,
                affinity: Affinity::Before
            }
        ),
        Some((x, y))
    );
    let first = cells.next_cell(&witness, (x, y), true).unwrap();
    assert_eq!((first.column, first.row, first.hit.byte), (x + 1, y, 10));
    // The existing mouse's trailing-half endpoint is independent.
    assert_eq!(cells.hit(&witness, y, x + 1).unwrap().byte, 13);
    let mut at = (first.column, first.row);
    for column in x + 4..x + 8 {
        let target = cells.next_cell(&witness, at, true).unwrap();
        assert_eq!(
            (target.column, target.row, target.hit.byte),
            (column, y, 15)
        );
        at = (target.column, target.row);
    }
    let eol = cells.next_cell(&witness, at, true).unwrap();
    assert_eq!((eol.column, eol.row, eol.hit.byte), (x + 8, y, 16));
    assert_eq!(cells.row_edge(&witness, y, true), Some(eol));
    let before = Hit {
        byte: 16,
        affinity: Affinity::Before,
    };
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        assert_eq!(cells.cell_for_hit(&witness, before), Some(eol));
        assert_eq!(cells.cell_for_hit(&witness, eol.hit), Some(eol));
        assert!(
            cells
                .cell_for_hit(
                    &witness,
                    Hit {
                        byte: 17,
                        affinity: Affinity::After
                    }
                )
                .is_none()
        );
    });
    assert_eq!(allocations, 0);
    assert_eq!(cells.row_edge(&witness, y, false).unwrap().column, x);
    let blank = cells
        .next_cell(&witness, (eol.column, eol.row), true)
        .unwrap();
    assert_eq!((blank.column, blank.row, blank.hit.byte), (x, y + 1, 17));
    assert!(cells.hit(&witness, y + 1, x).is_none());
    assert_eq!(cells.row_edge(&witness, y + 1, false), Some(blank));
    assert_eq!(cells.row_edge(&witness, y + 1, true), Some(blank));
    let wrapped = cells
        .next_cell(&witness, (blank.column, blank.row), true)
        .unwrap();
    assert_eq!(
        (wrapped.column, wrapped.row, wrapped.hit.byte),
        (x, y + 2, 18)
    );
    assert_eq!(
        cells.next_cell(&witness, (wrapped.column, wrapped.row), false),
        Some(blank)
    );
    assert!(
        cells
            .next_cell(&witness, (wrapped.column, wrapped.row), true)
            .is_none()
    );
    assert!(cells.next_cell(&witness, (x, y), false).is_none());
}
#[test]
fn keyboard_cell_authority_commits_masks_and_rejects_failed_or_stale_images() {
    let nav = navigation("* H\nbody\n");
    let witness = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let (x, y) = (witness.body.x, witness.body.y);
    let hit = Hit {
        byte: 3,
        affinity: Affinity::Before,
    };
    let mut cells = PresentedCells::default();
    cells.begin(54, 30);
    let owner = cells.owner(&witness);
    cells.glyph(owner, y, x..x + 3, 3, 4, true);
    cells.boundary(owner, y, x + 3, hit);
    cells.record_cursor(Some((x, y)), Some(hit));
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            cells.record_cursor(Some((x, y)), Some(hit));
            assert_eq!(
                cells.staged_keyboard().accepted_cursor(&witness, hit),
                Some((x, y))
            );
            assert!(cells.pointer_cell(&witness, y, x).is_none());
        }
    });
    assert_eq!(allocations, 0);
    let mut stale_draft = witness.clone();
    stale_draft.layout += 1;
    assert!(
        cells
            .staged_keyboard()
            .accepted_cursor(&stale_draft, hit)
            .is_none()
    );
    stale_draft = witness.clone();
    stale_draft.folds += 1;
    assert!(
        cells
            .staged_keyboard()
            .accepted_cursor(&stale_draft, hit)
            .is_none()
    );
    stale_draft = witness.clone();
    stale_draft.scope = Some(1);
    assert!(
        cells
            .staged_keyboard()
            .accepted_cursor(&stale_draft, hit)
            .is_none()
    );
    assert!(cells.next_cell(&witness, (x, y), true).is_none());
    cells.completed();
    assert_eq!(cells.cell_for_hit(&witness, hit).unwrap().column, x);
    assert!(
        cells
            .accepted_cursor(
                &witness,
                Hit {
                    byte: 4,
                    affinity: Affinity::Before
                }
            )
            .is_none()
    );
    let mut stale = witness.clone();
    stale.layout += 1;
    assert!(cells.next_cell(&stale, (x, y), true).is_none());
    assert!(cells.row_edge(&stale, y, true).is_none());
    assert!(cells.accepted_cursor(&stale, hit).is_none());
    cells.begin(54, 30);
    let owner = cells.owner(&witness);
    cells.glyph(owner, y, x..x + 3, 3, 4, true);
    cells.boundary(owner, y, x + 3, hit);
    cells.erase(y, x + 1..x + 4);
    cells.record_cursor(Some((x + 1, y)), Some(hit));
    cells.completed();
    assert!(cells.next_cell(&witness, (x, y), true).is_none());
    assert!(cells.accepted_cursor(&witness, hit).is_none());
    cells.failed();
    assert!(cells.cell_for_hit(&witness, hit).is_none());
    assert!(cells.row_edge(&witness, y, false).is_none());
}
#[test]
fn hidden_source_boundaries_use_painted_geometry_without_mouse_authority() {
    use crate::{
        provenance::{Kind, Run},
        tui::canvas::{CursorBoundary, CursorRequest},
    };
    let nav = navigation("* Heading\nλ\r\n\r\n");
    let witness = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let row = witness.body.y;
    let x = witness.body.x;
    let mut canvas = Canvas::new(54, 30);
    let mut presenter = ScreenPresenter::default();
    for (text, source, boundary, column) in [("λ", 2..4, 2, 1), ("", 4..6, 0, 0)] {
        for byte in source.clone().chain(std::iter::once(source.end)) {
            for affinity in [Affinity::Before, Affinity::After] {
                canvas.begin_frame(54, 30);
                canvas.request_cursor(Some(CursorRequest {
                    witness: witness.clone(),
                    row,
                    boundary: CursorBoundary::Source { byte, affinity },
                    point: Hit { byte, affinity },
                }));
                canvas.text_mapped(row, x, text, witness.body.width);
                canvas.capture_positions(row, &witness, |runs| {
                    runs.push(Run {
                        kind: Kind::Hidden,
                        rendered: boundary..boundary,
                        source: source.clone(),
                    });
                });
                assert_eq!(canvas.cursor(), Some((x + column, row)));
                presenter.present(&mut io::sink(), &mut canvas).unwrap();
                assert!(canvas.positions.hit(&witness, row, x + column).is_none());
                canvas.region(witness.body).text(0, column, "overlay", 7);
                assert_eq!(canvas.cursor(), None);
            }
        }
    }
    canvas.begin_frame(54, 30);
    canvas.request_cursor(Some(CursorRequest {
        witness: witness.clone(),
        row,
        boundary: CursorBoundary::Source {
            byte: 9,
            affinity: Affinity::Before,
        },
        point: Hit {
            byte: 9,
            affinity: Affinity::Before,
        },
    }));
    canvas.text_mapped(row, x, "λ", witness.body.width);
    canvas.capture_positions(row, &witness, |runs| {
        runs.push(Run {
            kind: Kind::Hidden,
            rendered: 8..8,
            source: 9..10,
        });
    });
    assert_eq!(canvas.cursor(), None);
}
#[test]
fn cursor_uses_proved_glyph_geometry_and_overlay_erases_it() {
    use crate::{
        provenance::{Kind, Run},
        tui::canvas::{CursorBoundary, CursorRequest},
    };
    let nav = navigation("* Heading\nα界é words\n");
    let witness = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    let text = "α界é words";
    let base = "* Heading\n".len();
    let row = witness.body.y;
    let x = witness.body.x;
    let mut canvas = Canvas::new(54, 30);
    for (byte, column) in [(0, 0), (2, 1), (5, 3), (6, 3), (text.len(), 10)] {
        canvas.begin_frame(54, 30);
        canvas.request_cursor(Some(CursorRequest {
            witness: witness.clone(),
            row,
            boundary: CursorBoundary::Source {
                byte: base + byte,
                affinity: Affinity::Before,
            },
            point: Hit {
                byte: base + byte,
                affinity: Affinity::Before,
            },
        }));
        canvas.text_mapped(row, x, text, witness.body.width);
        canvas.capture_positions(row, &witness, |runs| {
            runs.push(Run {
                kind: Kind::Copied,
                rendered: 0..text.len(),
                source: base..base + text.len(),
            })
        });
        assert_eq!(
            canvas.cursor(),
            Some((x + column, row)),
            "source byte {byte}"
        );
        canvas.region(witness.body).text(0, column, "X", 1);
        assert_eq!(canvas.cursor(), None);
    }
    // A blank physical source line needs its explicit zero-width proof.
    canvas.begin_frame(54, 30);
    canvas.request_cursor(Some(CursorRequest {
        witness: witness.clone(),
        row,
        boundary: CursorBoundary::Source {
            byte: base,
            affinity: Affinity::Before,
        },
        point: Hit {
            byte: base,
            affinity: Affinity::Before,
        },
    }));
    canvas.text_mapped(row, x, "", witness.body.width);
    canvas.capture_positions(row, &witness, |runs| {
        runs.push(Run {
            kind: Kind::Copied,
            rendered: 0..0,
            source: base..base,
        })
    });
    assert_eq!(canvas.cursor(), Some((x, row)));

    // No correspondence means no cursor, even if the text has glyphs.
    canvas.begin_frame(54, 30);
    canvas.request_cursor(Some(CursorRequest {
        witness: witness.clone(),
        row,
        boundary: CursorBoundary::Display(0),
        point: Hit {
            byte: base,
            affinity: Affinity::Before,
        },
    }));
    canvas.text_mapped(row, x, text, witness.body.width);
    canvas.capture_positions(row, &witness, |_| {});
    assert_eq!(canvas.cursor(), None);
    // A point request cannot cross snapshot/layout ownership.
    let mut changed = witness.clone();
    changed.layout += 1;
    canvas.capture_positions(row, &changed, |runs| {
        runs.push(Run {
            kind: Kind::Copied,
            rendered: 0..text.len(),
            source: base..base + text.len(),
        })
    });
    assert_eq!(canvas.cursor(), None);
    // Replacement interiors have no invented source coordinates.
    for (byte, affinity, expected) in [
        (base, Affinity::Before, Some(x)),
        (base + 1, Affinity::Before, None),
        (base + 4, Affinity::After, Some(x + 3)),
    ] {
        canvas.begin_frame(54, 30);
        canvas.request_cursor(Some(CursorRequest {
            witness: witness.clone(),
            row,
            boundary: CursorBoundary::Source { byte, affinity },
            point: Hit { byte, affinity },
        }));
        canvas.text_mapped(row, x, "abc", witness.body.width);
        canvas.capture_positions(row, &witness, |runs| {
            runs.push(Run {
                kind: Kind::Replacement,
                rendered: 0..3,
                source: base..base + 4,
            })
        });
        assert_eq!(canvas.cursor(), expected.map(|column| (column, row)));
    }
}

#[test]
fn a_neighbour_row_wider_than_its_region_keeps_the_next_window_cells() {
    use crate::{
        provenance::{Kind, Run},
        tui::canvas::{CursorBoundary, CursorRequest, Rect},
    };
    let nav = navigation("* Heading\nright words\n");
    let mut right = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    right.body.x = 30;
    right.body.width = 24;
    let text = "right words";
    let base = "* Heading\n".len();
    let row = right.body.y;
    let mut canvas = Canvas::new(54, 30);
    canvas.begin_frame(54, 30);
    canvas.request_cursor(Some(CursorRequest {
        witness: right.clone(),
        row,
        boundary: CursorBoundary::Source {
            byte: base,
            affinity: Affinity::Before,
        },
        point: Hit {
            byte: base,
            affinity: Affinity::Before,
        },
    }));
    canvas.text_mapped(row, right.body.x, text, right.body.width);
    canvas.capture_positions(row, &right, |runs| {
        runs.push(Run {
            kind: Kind::Copied,
            rendered: 0..text.len(),
            source: base..base + text.len(),
        })
    });
    // The left window draws after the selected one, with a row span
    // (a projection width from before a split) wider than its region.
    let mut left = canvas.region(Rect {
        x: 0,
        y: row,
        width: 29,
        height: 1,
    });
    left.text_mapped(0, 0, "left words", 54);
    left.text(0, 0, "left words", 54);
    assert_eq!(canvas.cursor(), Some((right.body.x, row)));
    ScreenPresenter::default()
        .present(&mut io::sink(), &mut canvas)
        .unwrap();
    assert!(canvas.positions.hit(&right, row, right.body.x).is_some());
    assert!(
        canvas
            .positions
            .keyboard()
            .nearest_row_cell(&right, row, false)
            .is_some()
    );
}

#[test]
fn c307_presented_cells_commit_mask_fail_and_reject_stale_layout() {
    let mut nav = navigation("* Heading\nα界 é 👩‍💻 words\n");
    let mut canvas = Canvas::new(54, 30);
    let mut presenter = ScreenPresenter::default();
    let witness = draw(&mut nav, &mut canvas);
    let row = nav.app.view.plain_row(1);
    let first = row.find('α').unwrap();
    let screen_y = witness.body.y + 1;
    let screen_x = witness.body.x + visible_width(&row[..first]);
    assert!(canvas.positions.hit(&witness, screen_y, screen_x).is_none());
    presenter.present(&mut io::sink(), &mut canvas).unwrap();
    let hit = canvas.positions.hit(&witness, screen_y, screen_x).unwrap();
    assert_eq!(hit.byte, nav.app.source.find('α').unwrap());
    let wide = canvas
        .positions
        .hit(&witness, screen_y, screen_x + 2)
        .unwrap();
    assert_eq!(
        wide.byte,
        nav.app.source.find('界').unwrap() + '界'.len_utf8()
    );
    assert_eq!(wide.affinity, Affinity::After);
    let before = witness.clone();
    nav.app.reflow(54, 30);
    let changed = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    assert!(!canvas.positions.current(&changed));
    assert!(canvas.positions.current(&before));
    let witness = draw(&mut nav, &mut canvas);
    // A later overlay write erases source authority for its actual cells.
    canvas
        .region(witness.body)
        .text(1, 0, "overlay", witness.body.width);
    presenter.present(&mut io::sink(), &mut canvas).unwrap();
    assert!(canvas.positions.hit(&witness, screen_y, screen_x).is_none());
    let witness = draw(&mut nav, &mut canvas);
    assert!(
        presenter
            .present(&mut crate::test_fixtures::FailedFlush, &mut canvas)
            .is_err()
    );
    assert!(!canvas.positions.current(&witness));
    let witness = draw(&mut nav, &mut canvas);
    presenter.present(&mut io::sink(), &mut canvas).unwrap();
    assert!(canvas.positions.hit(&witness, screen_y, screen_x).is_some());
    for _ in 0..3 {
        draw(&mut nav, &mut canvas);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            draw(&mut nav, &mut canvas);
            presenter.present(&mut io::sink(), &mut canvas).unwrap();
        }
    });
    assert_eq!(allocations, 0);
}
#[test]
fn c307_source_presented_raw_boundaries_and_warm_draw() {
    use crate::tui::{SourceView, cursor_tests::open_source};
    let text = format!(
        "// unsafe \u{202e} control\n// α界 {}\n",
        "x".repeat(100_000)
    );
    let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
    let (mut view, runtime) = open_source(
        "cell-map.rs",
        &pere_lang::modes::RUST_MODE,
        &resource,
        54,
        |view| {
            view.wait_until(
                "source provenance projection",
                SourceView::first_viewport_ready,
            )
        },
    );
    let mut canvas = Canvas::new(54, 30);
    let mut presenter = ScreenPresenter::default();
    let mut draw = |view: &mut SourceView, canvas: &mut Canvas| {
        canvas.begin_frame(54, 30);
        canvas.positions.buffer = Some(runtime.buffer);
        view.draw(canvas).unwrap();
        presenter.present(&mut io::sink(), canvas).unwrap();
    };
    draw(&mut view, &mut canvas);
    let witness = view.position_witness(runtime.buffer, view.frame_layout());
    assert!(canvas.positions.current(&witness));
    // A prepared replacement grants its producer-proved endpoints, never
    // an interior byte of the unsafe UTF-8 control it replaces.
    let control = text.find('\u{202e}').unwrap();
    let hit = canvas
        .positions
        .hit(&witness, witness.body.y, witness.body.x + 10)
        .expect("replacement cell retains endpoint authority");
    assert!(hit.byte == control || hit.byte == control + '\u{202e}'.len_utf8());
    assert!(resource.text().unwrap().is_char_boundary(hit.byte));
    // Unchanged Unicode on the next very long projected line remains exact.
    let hit = canvas
        .positions
        .hit(&witness, witness.body.y + 1, witness.body.x + 3)
        .unwrap();
    assert_eq!(hit.byte, text.find('α').unwrap());
    assert!(resource.text().unwrap().is_char_boundary(hit.byte));
    for _ in 0..3 {
        draw(&mut view, &mut canvas);
    }
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..8 {
            draw(&mut view, &mut canvas);
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn c307_later_replacement_fragment_keeps_presented_endpoint_point() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let source = format!("* Heading\nx^{{{}}} after\n", "1234567890".repeat(12));
    let mut nav = navigation(&source);
    let mut canvas = Canvas::new(54, 30);
    let mut presenter = ScreenPresenter::default();
    let witness = draw(&mut nav, &mut canvas);
    presenter.present(&mut io::sink(), &mut canvas).unwrap();
    let syntax = source.find("^{").unwrap();
    let (row, column, hit) = (2..witness.body.height)
        .find_map(|row| {
            (0..witness.body.width).find_map(|column| {
                let hit = canvas.positions.hit(
                    &witness,
                    witness.body.y + row,
                    witness.body.x + column,
                )?;
                (hit.byte == syntax && hit.affinity == Affinity::Before)
                    .then_some((row, column, hit))
            })
        })
        .expect("replacement spans later visible rows");
    let layout = nav.app.frame_layout();
    nav.app.mouse_in_with_position(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: (witness.body.x + column) as u16,
            row: (witness.body.y + row) as u16,
            modifiers: KeyModifiers::NONE,
        },
        layout,
        super::super::window::MouseTarget::Window(super::super::window::WindowId::FIRST),
        Some(super::super::motion::VisualPoint {
            witness: witness.clone(),
            target: CellTarget {
                hit,
                column: witness.body.x + column,
                row: witness.body.y + row,
            },
            goal_column: None,
        }),
    );
    assert_eq!(nav.app.exact_point().unwrap().byte(), syntax);
    assert_eq!(nav.app.editor_origin().unwrap().offset, syntax);
    assert_eq!(nav.app.current_mark().unwrap().source_column, 2);
    nav.app.reflow(100, 30);
    assert_eq!(nav.app.exact_point().unwrap().byte(), syntax);
    assert_eq!(nav.app.editor_origin().unwrap().offset, syntax);
}

#[test]
fn c307_presented_table_tab_and_block_positions_are_exact_and_warm() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let source = "* Heading\n| tableleft | tab\ttableword |\n#+begin_example\n,* blockword λ界\n#+end_example\n";
    for width in [100, 54] {
        let mut nav = navigation(source);
        nav.app.reflow(width, 30);
        let mut canvas = Canvas::new(width, 30);
        let mut presenter = ScreenPresenter::default();
        let draw = |nav: &mut Navigation, canvas: &mut Canvas| {
            canvas.begin_frame(width, 30);
            let id = buffer(nav);
            canvas.positions.buffer = Some(id);
            let layout = nav.app.frame_layout();
            nav.app.draw_in(canvas, layout).unwrap();
            nav.app.position_witness(id, layout)
        };
        for word in ["tableword", "blockword", "λ界"] {
            let witness = draw(&mut nav, &mut canvas);
            presenter.present(&mut io::sink(), &mut canvas).unwrap();
            let byte = source.find(word).unwrap();
            let (row, column, hit) = (0..witness.body.height)
                .find_map(|row| {
                    (0..witness.body.width).find_map(|column| {
                        let hit = canvas.positions.hit(
                            &witness,
                            witness.body.y + row,
                            witness.body.x + column,
                        )?;
                        (hit.byte == byte && hit.affinity == Affinity::Before)
                            .then_some((row, column, hit))
                    })
                })
                .unwrap_or_else(|| {
                    panic!("actual painted producer lacks source cell for {word} at width {width}")
                });
            nav.app.mouse_in_with_position(
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: (witness.body.x + column) as u16,
                    row: (witness.body.y + row) as u16,
                    modifiers: KeyModifiers::NONE,
                },
                nav.app.frame_layout(),
                super::super::window::MouseTarget::Window(super::super::window::WindowId::FIRST),
                Some(super::super::motion::VisualPoint {
                    witness: witness.clone(),
                    target: CellTarget {
                        hit,
                        column: witness.body.x + column,
                        row: witness.body.y + row,
                    },
                    goal_column: None,
                }),
            );
            assert_eq!(nav.app.exact_point().unwrap().byte(), byte);
            assert_eq!(nav.app.editor_origin().unwrap().offset, byte);
        }
        let witness = draw(&mut nav, &mut canvas);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        let comma = source.find(",*").unwrap();
        for row in 0..witness.body.height {
            for column in 0..witness.body.width {
                if let Some(hit) =
                    canvas
                        .positions
                        .hit(&witness, witness.body.y + row, witness.body.x + column)
                {
                    assert_ne!(hit.byte, comma, "omitted comma never gains a painted hit");
                }
            }
        }
        for _ in 0..3 {
            draw(&mut nav, &mut canvas);
            presenter.present(&mut io::sink(), &mut canvas).unwrap();
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..8 {
                draw(&mut nav, &mut canvas);
                presenter.present(&mut io::sink(), &mut canvas).unwrap();
            }
        });
        assert_eq!(allocations, 0);
    }
}

#[test]
fn c307_cluster_gap_cannot_gain_copied_cell_authority() {
    let mut nav = navigation("* H\ná\n");
    let mut canvas = Canvas::new(54, 30);
    canvas.positions.buffer = Some(buffer(&nav));
    let witness = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    canvas.region(witness.body).text_mapped(0, 0, "á", 54);
    canvas
        .region(witness.body)
        .capture_positions(0, &witness, |runs| {
            runs.push(provenance::Run {
                kind: provenance::Kind::Copied,
                rendered: 0..1,
                source: 0..1,
            });
            runs.push(provenance::Run {
                kind: provenance::Kind::Copied,
                rendered: 2..3,
                source: 2..3,
            });
        });
    canvas.positions.completed();
    assert!(
        canvas
            .positions
            .hit(&witness, witness.body.y, witness.body.x)
            .is_none()
    );
    nav.app.record_resize(100, 30);
    assert!(
        !canvas.positions.current(
            &nav.app
                .position_witness(buffer(&nav), nav.app.frame_layout())
        )
    );
}

#[test]
fn selected_window_witness_keeps_the_supplied_layout_and_snapshot() {
    let fixture = Fixture::new("selected-witness");
    let document = session(&fixture, 100);
    let source = rust_session(&fixture, 100);
    for runtime in [&document, &source] {
        let nav = &runtime.navigation;
        let mut layout = nav.selected_view().frame_layout();
        layout.rects.body.x += 1;
        let witness = nav.position_witness(layout).unwrap();
        assert_eq!(witness.body, layout.rects.body);
        assert_eq!(
            witness.buffer,
            nav.displayed_identity
                .as_ref()
                .unwrap()
                .runtime()
                .unwrap()
                .buffer
        );
    }
    let nav = &document.navigation;
    let layout = nav.selected_view().frame_layout();
    let id = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    assert!(nav.position_witness(layout).unwrap() == nav.app.position_witness(id, layout));
    let nav = &source.navigation;
    let layout = nav.selected_view().frame_layout();
    let id = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    assert!(
        nav.position_witness(layout).unwrap()
            == nav
                .source_view
                .as_ref()
                .unwrap()
                .position_witness(id, layout)
    );
}

#[test]
fn region_witness_gates_cells_and_extends_only_physical_newlines() {
    let nav = navigation("* H\nbody\n");
    let resource = ResourceData::new("éabc\n\nxyz\n".as_bytes().to_vec(), None);
    let mut witness = nav
        .app
        .position_witness(buffer(&nav), nav.app.frame_layout());
    witness.snapshot = Snapshot::Literal {
        display: resource.bytes.clone(),
        raw: resource.clone(),
    };
    witness.body = Rect {
        x: 2,
        y: 1,
        width: 12,
        height: 8,
    };
    let mut canvas = Canvas::new(20, 12);
    canvas.region_paint = Some((
        RegionPaint {
            witness: witness.clone(),
            bytes: 2..10,
        },
        Patch::face(&crate::faces::REGION),
    ));
    let region = canvas.palette.rgb(crate::faces::REGION.bg.unwrap());
    let row = |canvas: &mut Canvas, y, text, source, rendered| {
        canvas.region(witness.body).text_mapped(y, 0, text, 12);
        canvas.capture_positions(y + 1, &witness, |runs| {
            runs.push(provenance::Run {
                kind: provenance::Kind::Copied,
                source,
                rendered,
            })
        });
    };
    // A soft wrap shades its copied bytes but never extends to the right.
    row(&mut canvas, 0, "éa", 0..3, 0..3);
    assert_ne!(canvas.row(1)[2].bg, region);
    assert_eq!(canvas.row(1)[3].bg, region);
    assert_ne!(canvas.row(1)[4].bg, region);
    // The final physical fragment includes its newline; empty lines extend too.
    row(&mut canvas, 1, "bc", 3..5, 0..2);
    row(&mut canvas, 2, "", 6..6, 0..0);
    assert!(canvas.row(2)[2..14].iter().all(|cell| cell.bg == region));
    assert!(canvas.row(3)[2..14].iter().all(|cell| cell.bg == region));
    assert_ne!(canvas.row(2)[14].bg, region);
    // A range ending before the newline has no extension, including at EOF.
    row(&mut canvas, 3, "xyz", 7..10, 0..3);
    assert!(canvas.row(4)[2..5].iter().all(|cell| cell.bg == region));
    assert_ne!(canvas.row(4)[5].bg, region);
    // Replacement coverage is whole-span; hidden bytes and decoration have no cells.
    canvas.region(witness.body).text_mapped(4, 0, "…-", 12);
    canvas.capture_positions(5, &witness, |runs| {
        runs.extend([
            provenance::Run {
                kind: provenance::Kind::Replacement,
                source: 1..4,
                rendered: 0..3,
            },
            provenance::Run {
                kind: provenance::Kind::Decoration,
                source: 0..0,
                rendered: 3..4,
            },
        ])
    });
    assert_eq!(canvas.row(5)[2].bg, region);
    assert_ne!(canvas.row(5)[3].bg, region);
    // Window, buffer and snapshot are independently authoritative.
    let mut foreign = navigation("other");
    foreign.open_generated(
        Path::new(LOG_PATH),
        &SessionData::with_log(&MessageLog::default()),
        54,
        30,
    );
    foreign.finish_generated_for_test(54, 30);
    let foreign_buffer = buffer(&foreign);
    assert_ne!(foreign_buffer, witness.buffer);
    for change in 0..3 {
        let mut other = witness.clone();
        match change {
            0 => other.window.window = WindowId::new(99, 0),
            1 => other.buffer = foreign_buffer,
            _ => {
                other.snapshot = Snapshot::Literal {
                    display: resource.bytes.clone(),
                    raw: ResourceData::new(resource.bytes.to_vec(), None),
                }
            }
        }
        canvas.region(witness.body).text_mapped(5, 0, "éabc", 12);
        canvas.capture_positions(6, &other, |runs| {
            runs.push(provenance::Run {
                kind: provenance::Kind::Copied,
                source: 0..5,
                rendered: 0..5,
            })
        });
        assert!(canvas.row(6).iter().all(|cell| cell.bg != region));
    }
    // Search-only capture from an auxiliary sharing the same snapshot cannot shade.
    canvas.source_search = Some(Arc::new(SourceHighlights {
        resource,
        spans: vec![(2, 3, true)],
    }));
    canvas.region(witness.body).text_mapped(6, 0, "éabc", 12);
    canvas.capture_search(7, &witness.snapshot, |runs| {
        runs.push(provenance::Run {
            kind: provenance::Kind::Copied,
            source: 0..5,
            rendered: 0..5,
        })
    });
    assert!(canvas.row(7).iter().all(|cell| cell.bg != region));
}
