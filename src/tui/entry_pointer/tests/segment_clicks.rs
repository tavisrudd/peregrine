use super::*;
use crate::alloc_count::count_allocations;
use crate::glyph_width::visible_width;
use crate::mode::DIRECTORY_MODE;
use crate::test_fixtures::catalog;
use crate::tui::{canvas::Canvas, keymap::Mode};
use pere_render::Face;
use std::{fs, os::unix::fs::symlink, thread::sleep, time::Duration};

struct Scene {
    _fixture: Fixture,
    nav: Navigation,
    map: Keymap,
    layout: FrameLayout,
    canvas: Canvas,
    press: MouseEvent,
}
impl Scene {
    fn new(width: usize) -> Self {
        Self::at(width, false)
    }
    fn at(width: usize, root_link: bool) -> Self {
        let (root, nav) = directory(width);
        drop(nav);
        fs::create_dir_all(root.0.join("dotfiles/docs")).unwrap();
        fs::write(root.0.join("dotfiles/docs/guide.org"), "* Guide\n").unwrap();
        symlink("dotfiles/docs", root.0.join("docs")).unwrap();
        symlink("dotfiles", root.0.join("profile")).unwrap();
        let path = if root_link {
            root.0.join("profile")
        } else {
            root.0.clone()
        };
        let (root, mut nav) = directory_at(width, root, path);
        let layout = nav.app.frame_layout();
        let mut canvas = Canvas::new(width, 30);
        nav.app.draw_in(&mut canvas, layout).unwrap();
        let entries = nav.app.entries.as_ref().unwrap();
        let rect = entries.allocations(layout).entries;
        let row = (rect.y..rect.y + rect.height)
            .find(|&y| {
                canvas.row_text(y).contains(if root_link {
                    "profile -> "
                } else {
                    " docs -> "
                })
            })
            .unwrap();
        let text = canvas.row_text(row);
        let column = visible_width(&text[..text.find("dotfiles/").unwrap()]);
        let mut map = Keymap::document_defaults(catalog());
        map.set_modes(&DIRECTORY_MODE, &[Mode::Minibuffer, Mode::EntrySearch]);
        assert_eq!(
            map.mouse_command(PointerArea::DirectoryLinkSegment, click(column, row)),
            Some(Command::EntryLinkClick)
        );
        stage(&mut nav, layout);
        commit(&mut nav, Some(7));
        assert!(
            nav.app
                .entries
                .as_ref()
                .unwrap()
                .segment_target((row, column), layout, Some(7))
                .is_some(),
            "row {row} column {column} text {text:?}"
        );
        Self {
            _fixture: root,
            nav,
            map,
            layout,
            canvas,
            press: click(column, row),
        }
    }
    fn motion(&self) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Moved,
            ..self.press
        }
    }
    fn hover(&mut self) {
        let mouse = self.motion();
        dispatch_with_root(&mut self.nav, &mut self.map, self.layout, Some(7), mouse);
        self.paint();
        assert_ne!(
            self.canvas.row(self.press.row as usize)[self.press.column as usize].attrs & Face::BOLD,
            0
        );
    }
    fn paint(&mut self) {
        self.canvas.begin_frame(self.canvas.width(), 30);
        self.nav.app.draw_in(&mut self.canvas, self.layout).unwrap();
    }
    fn assert_plain(&self) {
        assert_eq!(
            self.canvas.row(self.press.row as usize)[self.press.column as usize].attrs & Face::BOLD,
            0
        );
    }
}

#[test]
fn segment_press_rejects_a_changed_pointer_generation() {
    for width in [100, 54] {
        let mut scene = Scene::new(width);
        scene.nav.app.entries.as_mut().unwrap().command(
            Command::InputSelfInsert,
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE),
        );
        let (_, target) = dispatch_with_root(
            &mut scene.nav,
            &mut scene.map,
            scene.layout,
            Some(7),
            scene.press,
        );
        assert!(
            target.is_none(),
            "a new search generation has not been presented"
        );
    }
}

#[test]
fn segment_hover_clears_on_an_ordinary_row_cell() {
    let mut scene = Scene::new(100);
    scene.hover();
    let mouse = MouseEvent {
        column: 0,
        ..scene.motion()
    };
    dispatch_with_root(&mut scene.nav, &mut scene.map, scene.layout, Some(7), mouse);
    scene.paint();
    scene.assert_plain();
}

#[test]
fn segment_hover_clears_outside_the_entry_body() {
    let mut scene = Scene::new(100);
    scene.hover();
    let mouse = MouseEvent {
        column: 0,
        row: 29,
        ..scene.motion()
    };
    clear_root_hover_outside(&mut scene.nav, scene.layout, mouse, Some(7));
    scene.paint();
    scene.assert_plain();
}

#[test]
fn root_target_spans_follow_the_rebuilt_path_prefix() {
    let mut scene = Scene::at(200, true);
    let root = scene.nav.app.entries.as_ref().unwrap().root().to_owned();
    let (_, change) = dispatch_with_root(
        &mut scene.nav,
        &mut scene.map,
        scene.layout,
        Some(7),
        scene.press,
    );
    assert_eq!(change, Some(RootChange::Follow(root, 0)));
}

#[test]
fn segment_press_is_not_a_row_acceptance_or_a_double_click() {
    for width in [100, 54] {
        let mut scene = Scene::new(width);
        let rect = scene
            .nav
            .app
            .entries
            .as_ref()
            .unwrap()
            .allocations(scene.layout)
            .entries;
        let cell = (scene.press.column as usize, scene.press.row as usize);
        let viewport = TreeViewport {
            body_start: rect.y,
            height: rect.height,
            width: rect.width,
        };
        // A previous ordinary row press can predate the target's new painted cells.
        let entries = scene.nav.app.entries.as_mut().unwrap();
        let end = entries.tree.range_end;
        assert!(
            entries
                .tree
                .click(cell, viewport, end, Instant::now(), true)
                .is_none()
        );
        scene.paint();
        stage(&mut scene.nav, scene.layout);
        commit(&mut scene.nav, Some(7));
        let (_, change) = dispatch_with_root(
            &mut scene.nav,
            &mut scene.map,
            scene.layout,
            Some(7),
            scene.press,
        );
        assert_eq!(
            change,
            Some(RootChange::Follow(scene._fixture.0.join("docs"), 1))
        );
        assert!(
            scene
                .nav
                .app
                .entries
                .as_mut()
                .unwrap()
                .tree
                .double_click(cell, Instant::now(), false)
                .is_none()
        );
        assert!(
            scene
                .nav
                .app
                .entries
                .as_mut()
                .unwrap()
                .pointer_double_click(cell, Instant::now())
                .is_none()
        );
    }
}

#[test]
fn directory_preview_segments_require_its_committed_frame() {
    for width in [100, 54] {
        let mut scene = Scene::new(width);
        let entries = scene.nav.app.entries.as_mut().unwrap();
        let rect = entries.allocations(scene.layout).entries;
        assert!(entries.pointer_select(
            (0, scene.press.row as usize),
            TreeViewport {
                body_start: rect.y,
                height: rect.height,
                width: rect.width
            },
            Instant::now()
        ));
        let deadline = Instant::now() + Duration::from_secs(10);
        while scene.nav.app.entries.as_ref().unwrap().waiting() {
            scene.nav.app.entries.as_mut().unwrap().poll();
            assert!(Instant::now() < deadline);
            sleep(Duration::from_millis(1));
        }
        scene.paint();
        let rect = scene
            .nav
            .app
            .entries
            .as_ref()
            .unwrap()
            .allocations(scene.layout)
            .preview;
        let row = (rect.y..rect.y + rect.height)
            .find(|&row| scene.canvas.row_text(row).contains(" docs -> "))
            .unwrap();
        let text = scene.canvas.row_text(row);
        let column = visible_width(&text[..text.rfind("dotfiles/").unwrap()]);
        let at = (row, column);
        assert!(
            scene
                .nav
                .app
                .entries
                .as_mut()
                .unwrap()
                .preview_for_test()
                .segment_target(at, Some(8))
                .is_none()
        );
        stage(&mut scene.nav, scene.layout);
        commit(&mut scene.nav, Some(8));
        scene
            .nav
            .app
            .entries
            .as_mut()
            .unwrap()
            .commit_preview_paint(Some(8), Instant::now());
        let target = scene
            .nav
            .app
            .entries
            .as_mut()
            .unwrap()
            .preview_for_test()
            .segment_target(at, Some(8))
            .map(|(path, segment)| (path.to_owned(), segment.from_end));
        assert_eq!(target, Some((scene._fixture.0.join("docs"), 1)));
        let (_, change) = dispatch_with_root(
            &mut scene.nav,
            &mut scene.map,
            scene.layout,
            Some(8),
            click(column, row),
        );
        assert_eq!(
            change,
            Some(RootChange::Follow(scene._fixture.0.join("docs"), 1))
        );
    }
}

#[test]
fn warm_segment_hit_hover_and_paint_allocate_nothing() {
    let mut scene = Scene::new(100);
    for _ in 0..3 {
        scene.hover();
    }
    let (_, allocations) = count_allocations(|| {
        for _ in 0..20 {
            let mouse = scene.motion();
            dispatch_with_root(&mut scene.nav, &mut scene.map, scene.layout, Some(7), mouse);
            scene.paint();
            stage(&mut scene.nav, scene.layout);
            commit(&mut scene.nav, Some(7));
        }
    });
    assert_eq!(allocations, 0);
}
