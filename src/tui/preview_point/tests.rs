use super::super::navigation::Navigation;
use super::*;
use crate::glyph_width::visible_width;
use std::path::Path;

fn navigation(text: &str) -> Navigation {
    let path = Path::new("preview-point.org");
    Navigation::new(App::new(text, path, 54, 30), None, false, path.to_owned())
}

fn witness(nav: &Navigation) -> Witness {
    let buffer = nav
        .displayed_identity
        .as_ref()
        .unwrap()
        .runtime()
        .unwrap()
        .buffer;
    nav.app.preview_witness(buffer, nav.app.frame_layout())
}

#[test]
fn lazy_projection_resolves_unicode_and_wrapped_rows() {
    let text = "* Heading\nα界 é words words words words words words words words words words words words words words words words words tail\n";
    let mut nav = navigation(text);
    let mut projection = PointProjection::default();
    assert!(projection.canvas.is_none());
    let layout = nav.app.frame_layout();
    let committed = witness(&nav);
    let key = (Path::new("preview-point.org").to_owned(), None);
    let first = nav.app.view.plain_row(1);
    let alpha = first.find('α').unwrap();
    let column = committed.body.x + visible_width(&first[..alpha]);
    let location = projection
        .click(
            &mut nav.app,
            &key,
            &committed,
            layout,
            committed.body.y + 1,
            column,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        location
            .mark
            .exact
            .as_ref()
            .unwrap()
            .prepared()
            .unwrap()
            .byte(),
        text.find('α').unwrap()
    );
    assert!(projection.canvas.is_some());
    let last_row = (0..nav.app.view.source_lines.len())
        .find(|row| nav.app.view.plain_row(*row).contains("tail"))
        .unwrap();
    assert!(last_row > 1, "fixture must wrap");
    let last = nav.app.view.plain_row(last_row);
    let tail = last.find("tail").unwrap();
    let column = committed.body.x + visible_width(&last[..tail]);
    let committed = witness(&nav);
    let location = projection
        .click(
            &mut nav.app,
            &key,
            &committed,
            layout,
            committed.body.y + last_row,
            column,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        location
            .mark
            .exact
            .as_ref()
            .unwrap()
            .prepared()
            .unwrap()
            .byte(),
        text.find("tail").unwrap()
    );
}

#[test]
fn stale_projection_and_blank_rows_are_rejected_without_motion() {
    let mut nav = navigation("* Heading\nα body\n");
    let key = (Path::new("preview-point.org").to_owned(), None);
    let layout = nav.app.frame_layout();
    let committed = witness(&nav);
    let before = nav.app.preview_location(&key);
    let mut projection = PointProjection::default();
    assert!(
        projection
            .click(
                &mut nav.app,
                &key,
                &committed,
                layout,
                committed.body.y + committed.body.height - 1,
                committed.body.x
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(nav.app.preview_location(&key), before);
    let mut stale = committed.clone();
    stale.top += 1;
    assert!(
        projection
            .click(
                &mut nav.app,
                &key,
                &stale,
                layout,
                committed.body.y + 1,
                committed.body.x
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(nav.app.preview_location(&key), before);
}

#[test]
fn literal_picker_clicks_keep_tab_and_crlf_byte_authority() {
    let nav = navigation("* Origin\n");
    let id = witness(&nav).buffer;
    let path = Path::new("preview-point.txt");
    let text = "\tα界 tail\r\nsecond\r\n";
    let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
    let link = super::super::FileLink {
        path: path.to_owned(),
        revision: None,
        line: None,
        search: None,
        column: None,
    };
    let mut view = super::super::SourceView::from_resource(
        &link,
        &pere_syntax::prog::FUNDAMENTAL_MODE,
        54,
        30,
        Some(super::super::buffer::PickerRows {
            rows: 8,
            contents_only: true,
            current_line: false,
        }),
        resource,
    )
    .unwrap();
    let layout = view.frame_layout();
    let committed = view.preview_witness(id, layout);
    let key = (path.to_owned(), None);
    let mut projection = PointProjection::default();
    let mut canvas = Canvas::new(54, 30);
    canvas.positions.buffer = Some(id);
    view.paint_leaf(&mut canvas, layout, Instant::now())
        .unwrap();
    let target = (committed.body.x..committed.body.x + committed.body.width)
        .find_map(|column| {
            canvas
                .positions
                .projected_pointer_cell(&committed, committed.body.y, column)
                .filter(|target| target.hit.byte == text.find('α').unwrap())
        })
        .unwrap();
    let location = projection
        .click(
            &mut view,
            &key,
            &committed,
            layout,
            target.row,
            target.column,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        location
            .mark
            .exact
            .as_ref()
            .unwrap()
            .literal()
            .unwrap()
            .byte(),
        text.find('α').unwrap()
    );
    let committed = view.preview_witness(id, layout);
    let location = projection
        .click(
            &mut view,
            &key,
            &committed,
            layout,
            committed.body.y + 1,
            committed.body.x,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        location
            .mark
            .exact
            .as_ref()
            .unwrap()
            .literal()
            .unwrap()
            .byte(),
        text.find("second").unwrap()
    );
}

#[test]
fn included_resource_click_is_rejected_before_point_mutation() {
    let text = "* Host\nmember body\n";
    let offset = text.find("member").unwrap();
    let document = crate::test_fixtures::included_document(
        text,
        Path::new("member.org"),
        b"member body\n",
        offset..text.len(),
        0,
    );
    let path = Path::new("host.org");
    let app = App::from_document(&document, path, 54, 30);
    let mut nav = Navigation::new(app, None, false, path.to_owned());
    let committed = witness(&nav);
    let layout = nav.app.frame_layout();
    let key = (path.to_owned(), None);
    let before = nav.app.preview_location(&key);
    let mut projection = PointProjection::default();
    assert!(
        projection
            .click(
                &mut nav.app,
                &key,
                &committed,
                layout,
                committed.body.y + 1,
                committed.body.x
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(nav.app.preview_location(&key), before);
}

#[test]
fn loaded_org_picker_click_after_wheel_retains_exact_point() {
    fn scroll_loaded(buffer: &mut super::super::navigation::Buffer) {
        buffer.view_mut().scroll_preview(1);
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        loop {
            buffer.poll_geometry(std::time::Duration::ZERO);
            if matches!(buffer, super::super::navigation::Buffer::Document(document) if !document.app.partial_render)
            {
                break;
            }
            assert!(Instant::now() < deadline, "full preview stage settled");
            std::thread::yield_now();
        }
        for _ in 0..7 {
            buffer.view_mut().scroll_preview(1);
        }
    }
    let text = (0..100)
        .map(|row| format!("* ROW_{row:03} preview content\n"))
        .collect::<String>();
    let fixture = crate::test_fixtures::FixtureDir::new(&[("preview.org", text.as_bytes())]);
    let path = fixture.path().join("preview.org");
    let key = (path.clone(), None);
    let permit = crate::worker::WorkerPermit::for_test();
    let request = super::super::preview::Request {
        registry: std::sync::Arc::new(crate::tui::keymap::registry::Registry::default()),
        target: super::super::preview::Target {
            key: key.clone(),
            landing: super::super::preview::Landing::Start,
            text: None,
            preparation: None,
            search: None,
        },
        width: 100,
        height: 30,
        picker: super::super::buffer::PickerRows {
            rows: 8,
            contents_only: true,
            current_line: false,
        },
    };
    let mut buffer = super::super::navigation::load_preview(&permit, &request).unwrap();
    let id = witness(&navigation("* Host\n")).buffer;
    scroll_loaded(&mut buffer);
    let layout = buffer.frame_layout();
    let view = buffer.view_mut();
    let committed = view.preview_witness(id, layout);
    let mut projection = PointProjection::default();
    let clicked = projection
        .click(
            view,
            &key,
            &committed,
            layout,
            committed.body.y,
            committed.body.x + 2,
        )
        .unwrap();
    assert!(
        clicked.is_some(),
        "loaded file preview must resolve clicked heading"
    );
    assert_eq!(clicked.unwrap().source_mark().source_line, 9);
    let auxiliary_request = super::super::preview::Request {
        width: 59,
        height: 27,
        picker: super::super::buffer::PickerRows {
            rows: 0,
            contents_only: true,
            current_line: false,
        },
        ..request
    };
    let mut buffer = super::super::navigation::load_preview(&permit, &auxiliary_request).unwrap();
    scroll_loaded(&mut buffer);
    let owner = super::super::window::WindowRef {
        frame: super::super::window::FrameId(0),
        window: super::super::window::WindowId::FIRST,
    };
    let layout = FrameLayout::in_rect(
        owner.frame,
        owner.window,
        super::super::canvas::Rect {
            x: 41,
            y: 1,
            width: 59,
            height: 27,
        },
        super::super::window::PanelRequest::default(),
        0,
    );
    let view = buffer.view_mut();
    view.bind_window(owner);
    let committed = view.preview_witness(id, layout);
    let clicked = projection
        .click(
            view,
            &key,
            &committed,
            layout,
            committed.body.y,
            committed.body.x + 2,
        )
        .unwrap();
    assert!(
        clicked.is_some(),
        "placed auxiliary file preview must resolve clicked heading"
    );
    assert_eq!(clicked.unwrap().source_mark().source_line, 9);
}
