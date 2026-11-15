use super::*;
#[test]
fn malformed_batches_never_return_partial_results() {
    let good = r#"{"version":1,"kind":"file","path_bytes_base64":"L3RtcC9h"}"#;
    for bad in ["{}", "", r#"{"version":1,"version":1}"#] {
        assert!(decode(format!("{good}\n{bad}\n").as_bytes()).is_err());
    }
    assert!(decode(&[]).is_err());
}
#[test]
fn location_coordinates_and_authoritative_path_are_checked() {
    let good = r#"{"version":1,"kind":"location","path_bytes_base64":"L3RtcC9h","path":"/tmp/a","line":3,"column":7,"byte":0,"column_unit":"unicode-scalar"}"#;
    std::assert_matches!(
        decode(good.as_bytes()).unwrap()[0],
        PickResult::Location {
            line: 3,
            column: 7,
            ..
        }
    );
    for bad in [
        good.replace("\"line\":3", "\"line\":true"),
        good.replace("/tmp/a", "/tmp/b"),
        good.replace("unicode-scalar", "byte"),
    ] {
        assert!(decode(bad.as_bytes()).is_err());
    }
}
