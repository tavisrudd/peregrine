//! Bounded byte authority for the successfully presented body cells.
use super::{buffer_store::BufferId, canvas::Rect, window::WindowRef};
use crate::{
    document::{Affinity, PreparedRevision},
    resource::ResourceBytes,
};
use std::{ops::Range, sync::Arc};

#[derive(Clone)]
pub(super) enum Snapshot {
    Prepared(PreparedRevision),
    Literal {
        display: Arc<ResourceBytes>,
        raw: Arc<crate::resource::ResourceData>,
    },
}
impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Prepared(a), Self::Prepared(b)) => a == b,
            (
                Self::Literal {
                    display: a,
                    raw: ar,
                },
                Self::Literal {
                    display: b,
                    raw: br,
                },
            ) => Arc::ptr_eq(a, b) && Arc::ptr_eq(ar, br),
            _ => false,
        }
    }
}
impl Eq for Snapshot {}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Witness {
    pub window: WindowRef,
    pub buffer: BufferId,
    pub snapshot: Snapshot,
    pub body: Rect,
    pub top: usize,
    pub layout: u64,
    pub folds: u64,
    pub scope: Option<usize>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Hit {
    pub byte: usize,
    pub affinity: Affinity,
}
#[derive(Clone, Copy)]
struct Cell {
    owner: usize,
    hit: Hit,
}
#[derive(Default)]
struct Image {
    width: usize,
    cells: Vec<Option<Cell>>,
    owners: Vec<Witness>,
}
impl Image {
    fn begin(&mut self, width: usize, height: usize) {
        self.width = width;
        self.cells.resize(width.saturating_mul(height), None);
        self.cells.fill(None);
        self.owners.clear();
    }
    fn erase(&mut self, row: usize, columns: Range<usize>) {
        let start = row.saturating_mul(self.width);
        let from = start.saturating_add(columns.start.min(self.width));
        let to = start.saturating_add(columns.end.min(self.width));
        if let Some(cells) = self.cells.get_mut(from..to) {
            cells.fill(None);
        }
    }
}
#[derive(Default)]
pub(super) struct PresentedCells {
    pending: Image,
    accepted: Image,
    pub buffer: Option<BufferId>,
    known: bool,
    pub scratch: Vec<crate::render::provenance::Run>,
}
impl PresentedCells {
    pub fn begin(&mut self, width: usize, height: usize) {
        self.pending.begin(width, height);
        self.buffer = None;
    }
    pub fn erase(&mut self, row: usize, columns: Range<usize>) {
        self.pending.erase(row, columns);
    }
    pub fn owner(&mut self, witness: &Witness) -> usize {
        if let Some(index) = self.pending.owners.iter().position(|old| old == witness) {
            return index;
        }
        let index = self.pending.owners.len();
        self.pending.owners.push(witness.clone());
        index
    }
    pub fn glyph(
        &mut self,
        owner: usize,
        row: usize,
        columns: Range<usize>,
        before: usize,
        after: usize,
    ) {
        let width = columns.end.saturating_sub(columns.start);
        for column in columns.clone() {
            let trailing = width > 1 && column - columns.start >= width.div_ceil(2);
            let cell = Cell {
                owner,
                hit: Hit {
                    byte: if trailing { after } else { before },
                    affinity: if trailing {
                        Affinity::After
                    } else {
                        Affinity::Before
                    },
                },
            };
            if let Some(slot) = self
                .pending
                .cells
                .get_mut(row * self.pending.width + column)
            {
                *slot = Some(cell);
            }
        }
    }
    pub fn completed(&mut self) {
        std::mem::swap(&mut self.pending, &mut self.accepted);
        self.known = true;
    }
    pub fn failed(&mut self) {
        self.known = false;
    }
    pub fn current(&self, witness: &Witness) -> bool {
        self.known && self.accepted.owners.iter().any(|owner| owner == witness)
    }
    pub fn hit(&self, witness: &Witness, row: usize, column: usize) -> Option<Hit> {
        if !self.known || column >= self.accepted.width {
            return None;
        }
        let cell = self
            .accepted
            .cells
            .get(row.checked_mul(self.accepted.width)?.checked_add(column)?)?
            .as_ref()?;
        (self.accepted.owners.get(cell.owner)? == witness).then_some(cell.hit)
    }
}

/// The entire cluster must lie in one proved run. Replacements expose only
/// the source syntax endpoints; pure inserted decoration has no run.
pub(super) fn correspondence_run(
    runs: &[crate::render::provenance::Run],
    range: Range<usize>,
) -> Option<&crate::render::provenance::Run> {
    let at = runs.partition_point(|run| run.rendered.end <= range.start);
    runs.get(at).filter(|run| {
        run.kind != crate::render::provenance::Kind::Hidden
            && run.rendered.start <= range.start
            && range.end <= run.rendered.end
    })
}

impl super::Navigation {
    pub(super) fn position_witness(&self, layout: super::window::FrameLayout) -> Option<Witness> {
        let buffer = self.displayed_identity.as_ref()?.runtime()?.buffer;
        Some(self.source_view.as_ref().map_or_else(
            || self.app.position_witness(buffer, layout),
            |view| view.position_witness(buffer, layout),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{canvas::Canvas, presenter::ScreenPresenter, App, Navigation};
    use std::{
        io::{self, Write},
        path::Path,
    };

    fn navigation(text: &str) -> Navigation {
        let path = Path::new("cell-map.org");
        Navigation::new(App::new(text, path, 54, 30), None, false, path.to_owned())
    }
    fn buffer(nav: &Navigation) -> BufferId {
        nav.displayed_identity
            .as_ref()
            .unwrap()
            .runtime()
            .unwrap()
            .buffer
    }
    fn draw(nav: &mut Navigation, canvas: &mut Canvas) -> Witness {
        canvas.begin_frame(54, 30);
        let id = buffer(nav);
        canvas.positions.buffer = Some(id);
        let layout = nav.app.frame_layout();
        nav.app.draw_in(canvas, layout).unwrap();
        nav.app.position_witness(id, layout)
    }
    struct Failing;
    impl Write for Failing {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("disconnected"))
        }
    }
    #[test]
    fn hidden_source_boundaries_use_painted_geometry_without_mouse_authority() {
        use crate::{
            render::provenance::{Kind, Run},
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
            render::provenance::{Kind, Run},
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
    fn c307_presented_cells_commit_mask_fail_and_reject_stale_layout() {
        let mut nav = navigation("* Heading\nα界 é 👩‍💻 words\n");
        let mut canvas = Canvas::new(54, 30);
        let mut presenter = ScreenPresenter::default();
        let witness = draw(&mut nav, &mut canvas);
        let row = nav.app.view.plain_row(1);
        let first = row.find('α').unwrap();
        let screen_y = witness.body.y + 1;
        let screen_x = witness.body.x + crate::render::visible_width(&row[..first]);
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
        assert!(presenter.present(&mut Failing, &mut canvas).is_err());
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
        use crate::tui::{
            buffer_store::{BufferStore, Provisional},
            SourceView,
        };
        let path = Path::new("cell-map.rs");
        let text = format!(
            "// unsafe \u{202e} control\n// α界 {}\n",
            "x".repeat(100_000)
        );
        let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
        let link = crate::tui::FileLink {
            path: path.to_owned(),
            revision: None,
            line: None,
            search: None,
        };
        let mut view = SourceView::from_resource(
            &link,
            &crate::mode::RUST_MODE,
            54,
            30,
            None,
            resource.clone(),
        )
        .unwrap();
        let mut store = BufferStore::default();
        let registered = store
            .register(
                Provisional {
                    key: (path.to_owned(), None).into(),
                    payload: (),
                },
                &crate::mode::RUST_MODE,
            )
            .unwrap();
        let runtime = registered.lease.runtime();
        store.admit_resource(runtime, resource.clone()).unwrap();
        store.activate(runtime).unwrap();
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
        // A replacement inside the first line cannot fabricate raw coordinates.
        assert!(canvas
            .positions
            .hit(&witness, witness.body.y, witness.body.x + 10)
            .is_none());
        // Unchanged Unicode on the next very long clipped line remains exact.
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
            super::super::window::MouseTarget::Window(super::super::window::WindowId(0)),
            Some(hit),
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
                    .expect("actual painted producer has exact source cell");
                nav.app.mouse_in_with_position(
                    MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: (witness.body.x + column) as u16,
                        row: (witness.body.y + row) as u16,
                        modifiers: KeyModifiers::NONE,
                    },
                    nav.app.frame_layout(),
                    super::super::window::MouseTarget::Window(super::super::window::WindowId(0)),
                    Some(hit),
                );
                assert_eq!(nav.app.exact_point().unwrap().byte(), byte);
                assert_eq!(nav.app.editor_origin().unwrap().offset, byte);
            }
            let witness = draw(&mut nav, &mut canvas);
            presenter.present(&mut io::sink(), &mut canvas).unwrap();
            let comma = source.find(",*").unwrap();
            for row in 0..witness.body.height {
                for column in 0..witness.body.width {
                    if let Some(hit) = canvas.positions.hit(
                        &witness,
                        witness.body.y + row,
                        witness.body.x + column,
                    ) {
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
                runs.push(crate::render::provenance::Run {
                    kind: crate::render::provenance::Kind::Copied,
                    rendered: 0..1,
                    source: 0..1,
                });
                runs.push(crate::render::provenance::Run {
                    kind: crate::render::provenance::Kind::Copied,
                    rendered: 2..3,
                    source: 2..3,
                });
            });
        canvas.positions.completed();
        assert!(canvas
            .positions
            .hit(&witness, witness.body.y, witness.body.x)
            .is_none());
        nav.app.record_resize(100, 30);
        assert!(!canvas.positions.current(
            &nav.app
                .position_witness(buffer(&nav), nav.app.frame_layout())
        ));
    }
}
