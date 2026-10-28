use super::ResourceData;
#[test]
fn physical_coordinates_validate_unicode_and_trailing_newline_eof() {
    for (text, byte, expected) in [
        ("", 0, Some((1, 1))),
        ("bar", 3, Some((1, 4))),
        ("bar\n", 4, Some((2, 1))),
        ("bar\r\n", 5, Some((2, 1))),
        ("bar\n界needle", 7, Some((2, 2))),
        ("bar\n界needle", 5, None),
        ("bar", 4, None),
    ] {
        let resource = ResourceData::new(text.as_bytes().to_vec(), None);
        assert_eq!(resource.line_column(byte), expected);
    }
}

#[test]
fn inverse_coordinates_clamp_unicode_and_crlf_without_entering_terminators() {
    let resource = ResourceData::new("a界b\r\nnext\n".as_bytes().to_vec(), None);
    for (line, column, byte) in [
        (1, 1, 0),
        (1, 2, 1),
        (1, 3, 4),
        (1, 100, 5),
        (2, 3, 9),
        (3, 1, 12),
        (100, 100, 12),
    ] {
        assert_eq!(resource.byte_at_line_column(line, column), Some(byte));
    }
}

#[test]
fn long_inverse_coordinate_scan_checks_cancellation() {
    let resource = ResourceData::new("a".repeat(4096).into_bytes(), None);
    let mut checks = 0;
    let result = resource.line_column_at(1, 4097, || {
        checks += 1;
        if checks == 3 {
            Err("cancelled".to_owned())
        } else {
            Ok(())
        }
    });
    assert_eq!(result, Err("cancelled".to_owned()));
    assert_eq!(checks, 3);
}
