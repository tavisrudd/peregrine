use super::{Height, InlineRegion};
use std::str::FromStr;

#[test]
fn failed_cleanup_retains_the_region_for_retry() {
    use std::io::{self, Write};
    struct Lost;
    impl Write for Lost {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }
    let region = InlineRegion::resolve(Height::Rows(8), 80, 24, (3, 2)).unwrap();
    let mut presentation = super::Presentation {
        requested: Some(Height::Rows(8)),
        inline: Some(region),
        physical: Some((80, 24)),
        ..super::Presentation::default()
    };
    assert!(presentation.leave(&mut Lost).is_err());
    assert_eq!(presentation.inline, Some(region));
    presentation.leave(&mut Vec::new()).unwrap();
    assert!(presentation.inline.is_none());
}

#[test]
fn parses_rows_percentages_and_auto() {
    assert_eq!(Height::from_str("8").unwrap(), Height::Rows(8));
    assert_eq!(Height::from_str(" 45% ").unwrap(), Height::Percent(45));
    assert_eq!(Height::from_str("auto").unwrap(), Height::Auto);
}

#[test]
fn rejects_malformed_and_out_of_range_heights() {
    for value in ["", "0", "-2", "0%", "101%", "2.5", "AUTO", "ten"] {
        let error = Height::from_str(value).unwrap_err();
        assert!(!error.to_string().is_empty(), "{value:?}");
    }
}

#[test]
fn rows_and_percentages_are_clamped_to_a_usable_region() {
    assert_eq!(
        InlineRegion::resolve(Height::Rows(1), 80, 20, (7, 4))
            .unwrap()
            .height,
        2
    );
    assert_eq!(
        InlineRegion::resolve(Height::Rows(50), 80, 20, (7, 4))
            .unwrap()
            .height,
        19
    );
    assert_eq!(
        InlineRegion::resolve(Height::Percent(50), 80, 9, (7, 1))
            .unwrap()
            .height,
        4
    );
    assert_eq!(
        InlineRegion::resolve(Height::Percent(1), 80, 3, (7, 1))
            .unwrap()
            .height,
        2
    );
}

#[test]
fn auto_accounts_for_height_and_cursor_position() {
    let top = InlineRegion::resolve(Height::Auto, 80, 40, (7, 4)).unwrap();
    assert_eq!(top.height, 35);
    assert_eq!(top.scroll, 0);
    assert_eq!(top.origin, 5);
    assert_eq!(top.shell_cursor, (7, 4));

    let bottom = InlineRegion::resolve(Height::Auto, 80, 40, (7, 39)).unwrap();
    assert_eq!(bottom.height, 20);
    assert_eq!(bottom.scroll, 20);
    assert_eq!(bottom.shell_cursor.1, 19);
}

#[test]
fn scrolls_a_region_up_to_keep_the_shell_cursor_below_it() {
    let region = InlineRegion::resolve(Height::Rows(8), 80, 20, (90, 18)).unwrap();
    assert_eq!(region.scroll, 7);
    assert_eq!(region.origin, 12);
    assert_eq!(region.shell_cursor, (79, 11));
}

#[test]
fn returns_no_region_when_the_terminal_is_too_small() {
    assert_eq!(InlineRegion::resolve(Height::Rows(8), 80, 2, (0, 0)), None);
    assert_eq!(InlineRegion::resolve(Height::Rows(8), 0, 20, (0, 0)), None);
}

#[test]
fn tiny_dimensions_clamp_without_underflow() {
    let region = InlineRegion::resolve(Height::Rows(1), 1, 3, (9, 0)).unwrap();
    assert_eq!(region.height, 2);
    assert_eq!(region.shell_cursor, (0, 0));
    assert_eq!(region.origin, 1);
    assert_eq!(region.scroll, 0);
}

#[test]
fn extreme_cursor_coordinates_do_not_underflow() {
    let region =
        InlineRegion::resolve(Height::Percent(usize::MAX), 1, 3, (usize::MAX, usize::MAX)).unwrap();
    assert_eq!(region.height, 2);
    assert_eq!(region.shell_cursor, (0, 0));
    assert_eq!(region.origin, 1);
    assert_eq!(region.scroll, usize::MAX);
}
