use super::*;
use std::path::Path;

#[test]
fn laid_out_segments_prove_their_destinations() {
    let mut targets = Vec::new();
    let path = Path::new("/home/tavis/src/界/file.org");
    path_layout(
        "~/src/界/file.org",
        "~/src/界/file.org",
        path,
        2,
        false,
        &mut targets,
    );
    assert_eq!(
        targets
            .iter()
            .map(|target| target.directory.as_path())
            .collect::<Vec<_>>(),
        [
            Path::new("/home/tavis"),
            Path::new("/home/tavis/src"),
            Path::new("/home/tavis/src/界"),
            Path::new("/home/tavis/src/界")
        ]
    );
    assert_eq!(
        hit(
            2,
            targets
                .iter()
                .enumerate()
                .map(|(index, target)| (target.start, target.end, index))
        ),
        Some(0)
    );
    assert_eq!(
        hit(
            3,
            targets
                .iter()
                .enumerate()
                .map(|(index, target)| (target.start, target.end, index))
        ),
        None
    );
    path_layout(
        "C1001/file.org",
        "~/src/界/file.org",
        path,
        0,
        false,
        &mut targets,
    );
    assert_eq!(targets.len(), 1);
    assert!(!targets[0].is_directory);
    path_layout(
        "~/src/界",
        "~/src/界",
        path.parent().unwrap(),
        0,
        true,
        &mut targets,
    );
    assert_eq!(targets.last().unwrap().directory, path.parent().unwrap());
    assert!(targets.last().unwrap().is_directory);
}

#[test]
fn painted_extent_excludes_a_clipped_wide_cell() {
    let mut canvas = crate::tui::Canvas::new(54, 1);
    let text = format!("{}界", "a".repeat(53));
    let end = canvas.text_mapped(0, 0, &text, 54);
    assert_eq!(end, 53);
    assert_eq!(canvas.row_text(0).chars().last(), Some(' '));
    assert_eq!(hit_painted(52, end, [(0, 54, 7)]), Some(7));
    assert_eq!(hit_painted(53, end, [(0, 54, 7)]), None);
}
