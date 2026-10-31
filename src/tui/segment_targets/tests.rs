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
