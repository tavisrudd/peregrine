//! Retained source rows, cache access and readiness invalidation.

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::tui::{
        buffer_store::{BufferId, BufferStore, Provisional},
        cursor_motion::{self, CursorCommand, CursorState, Outcome},
        motion::VisualPoint,
        presenter::ScreenPresenter,
    };

    fn fixture(width: usize) -> (SourceView, BufferId) {
        fixture_lines(width, 50)
    }

    fn fixture_lines(width: usize, lines: usize) -> (SourceView, BufferId) {
        let path = Path::new("source-cache.rs");
        let text = "// cursor moves here\n".to_owned()
            + &(1..lines)
                .map(|line| format!("// [[https://example.test/{line}][label {line}]]\n"))
                .collect::<String>();
        let resource = crate::resource::ResourceData::new(text.into_bytes(), None);
        let link = FileLink {
            path: path.to_owned(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let mut view =
            SourceView::from_resource(&link, &crate::mode::RUST_MODE, width, 30, None, resource)
                .unwrap();
        view.wait_for_frame_fixture();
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
        (view, registered.lease.runtime().buffer)
    }

    fn draw(view: &mut SourceView, id: BufferId, canvas: &mut Canvas, retained: bool) {
        let layout = view.frame_layout();
        if retained {
            canvas.begin_retained_frame(layout.rects.total.width, 30, layout, true);
            canvas.permit_kept_body(true);
        } else {
            canvas.begin_frame(layout.rects.total.width, 30);
            canvas.permit_kept_body(false);
        }
        canvas.positions.buffer = Some(id);
        view.draw_in(canvas, layout, Instant::now()).unwrap();
    }

    #[test]
    fn kept_source_motion_skips_row_cache_lookups_and_retains_link_hits() {
        for width in [100, 54] {
            let (mut view, id) = fixture(width);
            let mut canvas = Canvas::new(width, 30);
            let mut presenter = ScreenPresenter::default();
            draw(&mut view, id, &mut canvas, false);
            presenter.present(&mut io::sink(), &mut canvas).unwrap();
            // Warm both proof images and the presenter's alternate frame storage.
            for _ in 0..2 {
                draw(&mut view, id, &mut canvas, true);
                presenter.keep_presented_body(&mut canvas);
                presenter.present(&mut io::sink(), &mut canvas).unwrap();
            }
            let layout = view.frame_layout();
            let witness = view.position_witness(id, layout);
            let mut state = CursorState {
                target: canvas
                    .positions
                    .cell_at(&witness, layout.rects.body.y, layout.rects.body.x + 1)
                    .unwrap(),
                goal_column: None,
            };
            let hits = view.visible_links.clone();
            assert!(!hits.is_empty());
            view.literal_lines.lookup_counts = Some(
                (0..view.buffer.total)
                    .map(|_| std::cell::Cell::new(0))
                    .collect(),
            );
            // Three successive retained frames must work without a full repaint
            // rebuilding the hit boxes or geometry between them.
            for command in [
                CursorCommand::ForwardCell,
                CursorCommand::BackwardCell,
                CursorCommand::ForwardCell,
            ] {
                let Outcome::Moved { stop, goal } =
                    cursor_motion::move_cursor(&canvas.positions, &witness, &state, command, None)
                else {
                    panic!("motion stays in the accepted row")
                };
                state = CursorState {
                    target: stop.target,
                    goal_column: goal,
                };
                crate::tui::cursor_dispatch::install_stop(
                    &mut view,
                    VisualPoint {
                        witness: stop.witness,
                        target: stop.target,
                        goal_column: goal,
                    },
                    true,
                );
                for count in view.literal_lines.lookup_counts.as_ref().unwrap() {
                    count.set(0);
                }
                let (_, allocations) = crate::alloc_count::count_allocations(|| {
                    draw(&mut view, id, &mut canvas, true);
                });
                assert_eq!(allocations, 0, "warm retained source draw");
                assert!(canvas.keeps_body());
                let counts = view.literal_lines.lookup_counts.as_ref().unwrap();
                let mut kept = 0;
                for row in 0..layout.rects.body.height {
                    if !canvas.painted_rows()[layout.rects.body.y + row] {
                        let line = view
                            .visible
                            .line_at(layout.content_top(view.top) + row)
                            .unwrap();
                        assert_eq!(counts[line - 1].get(), 0, "kept line {line}");
                        kept += 1;
                    }
                }
                assert!(kept > 20);
                assert_eq!(view.visible_links.len(), hits.len());
                for (hit, previous) in view.visible_links.iter().zip(&hits) {
                    assert_eq!(
                        (hit.row, hit.start, hit.end, &hit.target),
                        (previous.row, previous.start, previous.end, &previous.target),
                    );
                }
                presenter.keep_presented_body(&mut canvas);
                presenter.present(&mut io::sink(), &mut canvas).unwrap();
            }
            let presented = presenter.presented_image(&canvas);
            draw(&mut view, id, &mut canvas, false);
            canvas.assert_image(&presented, "kept source motion matches full repaint");
        }
    }

    #[test]
    fn search_publication_keeps_its_full_paint_policy_without_bumping_revision() {
        use crate::tui::window::WindowPaint;
        let (mut view, id) = fixture(100);
        let mut canvas = Canvas::new(100, 30);
        let mut presenter = ScreenPresenter::default();
        // Keep the prompt allocation fixed while its results arrive.
        view.start_search(false);
        draw(&mut view, id, &mut canvas, false);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        view.search_mut().unwrap().session.query.push_str("cursor");
        view.refresh_search();
        let before = view.paint_revision;
        view.wait_for_search_work();
        assert!(!view.search().unwrap().matches.is_empty());
        assert_eq!(view.paint_revision, before);
        let layout = view.frame_layout();
        assert!(view.body_paint(&layout, Some(id), Instant::now()).is_none());
        draw(&mut view, id, &mut canvas, true);
        assert!(!canvas.keeps_body(), "search results are painted normally");
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        let image = presenter.presented_image(&canvas);
        draw(&mut view, id, &mut canvas, false);
        canvas.assert_image(&image, "search publication matches full repaint");
    }

    #[test]
    fn offscreen_requested_publication_keeps_the_next_motion_frame() {
        for width in [100, 54] {
            let (mut view, id) = fixture_lines(width, 400);
            let mut canvas = Canvas::new(width, 30);
            let mut presenter = ScreenPresenter::default();
            draw(&mut view, id, &mut canvas, false);
            presenter.present(&mut io::sink(), &mut canvas).unwrap();
            let before = view.paint_revision;
            let chunk = 2;
            let rows = (chunk * CHUNK + 1..=(chunk + 1) * CHUNK)
                .map(|line| format!("\x1b[31m{}\x1b[0m", view.source_line(line)))
                .collect();
            view.pending.insert(chunk);
            view.held_results.push_back(HighlightResult::Chunk {
                epoch: view.highlight_epoch,
                chunk,
                visible: None,
                rows: Ok(Arc::new(rows)),
                typed: None,
                syntax: view.worker_setup.syntax,
                approximate: false,
            });
            assert!(view.poll(), "requested publication still reports progress");
            assert_eq!(
                view.paint_revision, before,
                "offscreen publication at {width}"
            );
            assert!(!view.pending.contains(&chunk));
            let layout = view.frame_layout();
            let witness = view.position_witness(id, layout);
            let state = CursorState {
                target: canvas
                    .positions
                    .cell_at(&witness, layout.rects.body.y, layout.rects.body.x + 1)
                    .unwrap(),
                goal_column: None,
            };
            let Outcome::Moved { stop, goal } = cursor_motion::move_cursor(
                &canvas.positions,
                &witness,
                &state,
                CursorCommand::ForwardCell,
                None,
            ) else {
                panic!("motion stays on the accepted first row")
            };
            crate::tui::cursor_dispatch::install_stop(
                &mut view,
                VisualPoint {
                    witness: stop.witness,
                    target: stop.target,
                    goal_column: goal,
                },
                true,
            );
            draw(&mut view, id, &mut canvas, true);
            assert!(canvas.keeps_body(), "motion after an offscreen publication");
            presenter.keep_presented_body(&mut canvas);
            presenter.present(&mut io::sink(), &mut canvas).unwrap();
            let image = presenter.presented_image(&canvas);
            draw(&mut view, id, &mut canvas, false);
            canvas.assert_image(&image, "offscreen publication motion matches full repaint");
        }
    }

    #[test]
    fn arriving_source_style_invalidates_retained_rows_before_the_early_skip() {
        let (mut view, id) = fixture(100);
        let mut canvas = Canvas::new(100, 30);
        let mut presenter = ScreenPresenter::default();
        draw(&mut view, id, &mut canvas, false);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        draw(&mut view, id, &mut canvas, true);
        assert!(canvas.keeps_body());
        presenter.keep_presented_body(&mut canvas);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        let row = view.frame_layout().rects.body.y;
        let foreground = canvas.row(row)[3].fg;
        let rows = (1..=view.buffer.total)
            .map(|line| format!("\x1b[31m{}\x1b[0m", view.source_line(line)))
            .collect();
        view.pending.insert(0);
        view.held_results.push_back(HighlightResult::Chunk {
            epoch: view.highlight_epoch,
            chunk: 0,
            visible: None,
            rows: Ok(Arc::new(rows)),
            typed: None,
            syntax: view.worker_setup.syntax,
            approximate: false,
        });
        assert!(view.poll());
        draw(&mut view, id, &mut canvas, true);
        assert!(
            !canvas.keeps_body(),
            "visible style arrival invalidates reuse"
        );
        assert_ne!(canvas.row(row)[3].fg, foreground);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        let presented = presenter.presented_image(&canvas);
        draw(&mut view, id, &mut canvas, false);
        canvas.assert_image(&presented, "arriving source style matches full repaint");
    }

    #[test]
    fn companion_tree_preserves_retained_body_link_hits() {
        let (mut view, id) = fixture(170);
        view.tree.shown = true;
        view.refresh_companion_projection();
        assert!(view.frame_layout().companion.is_some());
        let mut canvas = Canvas::new(170, 30);
        let mut presenter = ScreenPresenter::default();
        draw(&mut view, id, &mut canvas, false);
        presenter.present(&mut io::sink(), &mut canvas).unwrap();
        let hits = view.visible_links.clone();
        assert!(!hits.is_empty());
        for _ in 0..3 {
            draw(&mut view, id, &mut canvas, true);
            assert!(canvas.keeps_body());
            assert_eq!(view.visible_links.len(), hits.len());
            for (actual, expected) in view.visible_links.iter().zip(&hits) {
                assert_eq!(actual.row, expected.row);
                assert_eq!(actual.start, expected.start);
                assert_eq!(actual.end, expected.end);
                assert_eq!(actual.target, expected.target);
            }
            presenter.keep_presented_body(&mut canvas);
            presenter.present(&mut io::sink(), &mut canvas).unwrap();
        }
        let presented = presenter.presented_image(&canvas);
        draw(&mut view, id, &mut canvas, false);
        canvas.assert_image(&presented, "companion tree preserves retained body");
    }

    #[test]
    fn source_without_comment_links_skips_candidate_preparation() {
        let resource = crate::resource::ResourceData::new(
            b"[[https://example.test][literal]]\n".repeat(64),
            None,
        );
        let link = FileLink {
            path: Path::new("literal").to_owned(),
            revision: None,
            line: None,
            search: None,
            column: None,
        };
        let view = SourceView::from_resource(
            &link,
            &crate::mode::FUNDAMENTAL_MODE,
            100,
            30,
            None,
            resource,
        )
        .unwrap();
        assert!(view.buffer.comment_link_syntax.is_none());
        assert!(view.buffer.link_candidates.is_empty());
        assert!(!view.buffer.may_hold_link(1));
    }

    #[test]
    fn source_index_caches_use_integer_hashes_and_link_candidates_are_shared() {
        use std::hash::BuildHasher;
        let mut cache = IndexMap::default();
        for index in [0, 1, CHUNK, usize::MAX] {
            assert_eq!(
                cache.hasher().hash_one(index),
                (index as u64).wrapping_mul(0x9E3779B97F4A7C15)
            );
            cache.insert(index, index);
        }
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                for index in [0, 1, CHUNK, usize::MAX] {
                    assert_eq!(cache.get(&index), Some(&index));
                }
            }
        });
        assert_eq!(allocations, 0);

        let (mut view, _) = fixture(100);
        let bits = Arc::clone(&view.buffer.link_candidates);
        assert!(!view.buffer.may_hold_link(0));
        assert!(!view.buffer.may_hold_link(1));
        assert!(view.buffer.may_hold_link(2));
        assert!(!view.buffer.may_hold_link(view.buffer.total + 1));
        view.resize(54, 30);
        assert!(Arc::ptr_eq(&bits, &view.buffer.link_candidates));
        let peer = view.buffer.clone();
        assert!(Arc::ptr_eq(&bits, &peer.link_candidates));
        // Candidate preparation allocates one dense bit vector, not per line.
        for count in [32, 64] {
            let line = b"// https://example.test\n";
            let source = line.repeat(count);
            let starts: Vec<_> = (0..count).map(|index| index * line.len()).collect();
            let (bits, allocations) = crate::alloc_count::count_allocations(|| {
                projection::link_candidates(&source, &starts)
            });
            assert_eq!(allocations, 1);
            assert_eq!(bits.len(), count);
            assert!(bits.iter().all(|bit| *bit));
        }
    }

    #[test]
    fn source_readiness_reuses_an_answer_until_viewport_or_cache_changes() {
        let (mut view, _) = fixture(100);
        view.viewport_readiness.invalidate();
        view.viewport_readiness.computations.set(0);
        assert!(view.first_viewport_ready());
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..32 {
                assert!(view.first_viewport_ready());
            }
        });
        assert_eq!(allocations, 0);
        assert_eq!(view.viewport_readiness.computations.get(), 1);
        view.top += 1;
        assert!(view.first_viewport_ready());
        assert_eq!(view.viewport_readiness.computations.get(), 2);
        view.resize(100, 12);
        assert!(view.first_viewport_ready());
        assert_eq!(view.viewport_readiness.computations.get(), 3);

        let complete = Arc::clone(&view.cache[&0]);
        view.store_chunk_rows(0, Some(vec![0]), Arc::clone(&complete), None, true);
        assert!(
            !view.first_viewport_ready(),
            "new partial coverage invalidates true"
        );
        assert_eq!(view.viewport_readiness.computations.get(), 4);
        assert!(!view.first_viewport_ready());
        assert_eq!(view.viewport_readiness.computations.get(), 4);
        view.store_chunk_rows(0, None, complete, None, false);
        assert!(
            view.first_viewport_ready(),
            "new complete coverage invalidates false"
        );
        assert_eq!(view.viewport_readiness.computations.get(), 5);
        view.rebuild_visibility(0);
        assert!(view.first_viewport_ready());
        assert_eq!(view.viewport_readiness.computations.get(), 6);
    }
}
