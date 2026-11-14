use super::*;
use pere_render::Face;

fn fixture() -> FileInfo {
    FileInfo {
        job: None,
        facts: Some(super::super::model::FileFacts {
            path: "~/src/project/notes/a-long-file.org".to_owned(),
            permissions: "0644".to_owned(),
            modified: "2026-09-27 12:34:00 PDT".to_owned(),
            id: Some("org:example-id".to_owned()),
            git: vec![GitEntry {
                sha: "abc1234".to_owned(),
                date: "2026-09-26".to_owned(),
                subject: "Keep complete commit subjects in cached records".to_owned(),
            }],
        }),
        error: None,
        path: "~/src/project/notes/a-long-file.org".to_owned(),
        skin: InfoSkin::Neutral,
        render_cache: None,
        render_dirty: true,
    }
}

#[test]
fn actual_file_info_date_uses_content_width_and_tiny_modeline_precedence() {
    let info = fixture();
    for width in [56, 57, 58] {
        let mut canvas = Canvas::new(width, 30);
        info.render(&mut canvas);
        assert_eq!(
            canvas
                .text_rows()
                .iter()
                .any(|row| row.contains("2026-09-26")),
            width >= 57
        );
    }
    let mut tiny = Canvas::new(54, 2);
    info.render(&mut tiny);
    assert!(!tiny.row_text(0).contains("File info"));
    assert!(tiny.row_text(0).contains("a-long-file.org"));
    assert!(tiny.row_text(1).trim().is_empty());
}

#[test]
fn file_info_lines_fit_narrow_and_wide_screens() {
    let entry = GitEntry {
        sha: "abc1234".to_owned(),
        date: "2026-09-27".to_owned(),
        subject: "A long commit subject about the preview renderer".to_owned(),
    };
    let mut canvas = Canvas::new(90, 2);
    git_line(&mut canvas, 0, &entry, 24, InfoSkin::Neutral);
    git_line(&mut canvas, 1, &entry, 80, InfoSkin::Neutral);
    let narrow = canvas.row_text(0);
    let wide = canvas.row_text(1);
    assert!(visible_width(narrow.trim_end()) <= 24);
    assert!(visible_width(wide.trim_end()) <= 80);
    assert!(!narrow.contains(&entry.date));
    assert!(wide.contains(&entry.date));
    assert_eq!(wrapped_field("Path", "a-very-long-name", 18).len(), 4);
}

#[test]
fn cached_facts_reflow_and_reskin_without_refetching() {
    let mut info = fixture();
    let narrow = info.cached_canvas(32, 16).unwrap().text_rows();
    let cached = info.cached_canvas(32, 16).unwrap() as *const Canvas;
    assert_eq!(narrow, info.cached_canvas(32, 16).unwrap().text_rows());
    assert_eq!(cached, info.cached_canvas(32, 16).unwrap() as *const Canvas);
    let canvas = info.cached_canvas(32, 16).unwrap();
    // The header band covers every column; other rows leave the last one.
    assert!(
        canvas
            .row(0)
            .iter()
            .all(|cell| cell.bg != Face::DEFAULT_COLOR)
    );
    assert!((1..16).all(|row| canvas.row_text(row).ends_with(' ')));
    assert!(canvas.row(14)[0].bg != Face::DEFAULT_COLOR);

    let wide = info.cached_canvas(80, 16).unwrap().ansi();
    let wide_text = info.cached_canvas(80, 16).unwrap().text_rows().join("\n");
    assert!(wide_text.contains("2026-09-26"));
    assert!(wide_text.contains("Keep complete commit subjects"));
    assert_eq!(wide_text.matches("abc1234").count(), 1);
    assert_eq!(info.cycle_skin(), "Warm");
    let warm = info.cached_canvas(80, 16).unwrap().ansi();
    assert_ne!(wide, warm);
}

#[test]
fn fields_align_and_no_commit_header_without_commits() {
    let mut info = fixture();
    let text = info.cached_canvas(80, 16).unwrap().text_rows().join("\n");
    let column = |label: &str| {
        let start = text.find(label).unwrap();
        let rest = &text[start + label.len()..];
        label.len() + rest.len() - rest.trim_start().len()
    };
    assert_eq!(column("Path"), column("Permissions"));
    assert_eq!(column("Modified"), column("Permissions"));
    assert_eq!(column("Org ID"), column("Permissions"));
    assert!(text.contains("Recent Git commits"));
    info.facts.as_mut().unwrap().git.clear();
    info.render_dirty = true;
    let text = info.cached_canvas(80, 16).unwrap().text_rows().join("\n");
    assert!(!text.contains("Recent Git commits"), "{text}");
}

#[test]
fn own_rows_win_over_commits_on_a_short_narrow_screen() {
    let mut info = fixture();
    let rows = info.cached_canvas(30, 10).unwrap().text_rows();
    let text = rows.join("\n");
    assert!(text.contains("Permissions"), "{text}");
    assert!(text.contains("Modified"), "{text}");
    assert!(text.contains("Org ID"), "{text}");
    // With no room left for the heading and a commit, neither shows.
    let rows = info.cached_canvas(30, 9).unwrap().text_rows();
    let text = rows.join("\n");
    assert!(text.contains("Modified"), "{text}");
    assert!(!text.contains("abc1234"), "{text}");
}
