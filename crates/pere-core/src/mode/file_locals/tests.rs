use super::*;

fn fill(text: &str) -> Option<&str> {
    variable(text.as_bytes(), "fill-column")
}

#[test]
fn the_cookie_line_gives_pairs_or_a_bare_name() {
    assert_eq!(cookie("-*- org -*-\n"), Some(Cookie::Name(" org ")));
    let pairs = cookie("# -*- mode: org; fill-column: 72 -*-\n").unwrap();
    assert_eq!(
        pairs.pairs().collect::<Vec<_>>(),
        [("mode", "org"), ("fill-column", "72")]
    );
    assert_eq!(fill("#!/bin/sh\n# -*- fill-column: 60 -*-\n"), Some("60"));
    assert_eq!(
        fill("\u{feff}-*- fill-column: 61 -*-\r\nText\r\n"),
        Some("61")
    );
    assert_eq!(fill("Text\n# -*- fill-column: 72 -*-\n"), None);
    assert_eq!(fill("# -*- fill-column: 72\n"), None);
    assert_eq!(fill("-*- org -*-\n"), None);
}

#[test]
fn a_block_needs_its_prefix_suffix_and_end() {
    let org = "* Heading\n\n# Local Variables:\n# fill-column: 72\n# End:\n";
    assert_eq!(fill(org), Some("72"));
    let crlf = "Text\r\n# Local Variables:\r\n# fill-column: 73\r\n# End:\r\n";
    assert_eq!(fill(crlf), Some("73"));
    let suffixed = "<!-- Local Variables: -->\n<!-- fill-column: 74 -->\n<!-- End: -->\n";
    assert_eq!(fill(suffixed), Some("74"));
    let html = "Text\n\n<!--\nLocal Variables:\nfill-column: 75\nEnd:\n-->\n";
    assert_eq!(fill(html), Some("75"));
    assert_eq!(fill("# Local Variables:\n# fill-column: 72\n"), None);
    assert_eq!(
        fill("# Local Variables:\n# fill-column: 72\nfill-column: 90\n# End:\n"),
        None
    );
}

#[test]
fn the_block_wins_and_the_last_value_wins() {
    let both = "# -*- fill-column: 60 -*-\nText\n# Local Variables:\n# fill-column: 70\n# End:\n";
    assert_eq!(fill(both), Some("70"));
    let only_line = "# -*- fill-column: 60 -*-\nText\n# Local Variables:\n# mode: org\n# End:\n";
    assert_eq!(fill(only_line), Some("60"));
    assert_eq!(
        fill("-*- fill-column: 60; fill-column: 65 -*-\n"),
        Some("65")
    );
}

#[test]
fn other_pairs_do_not_hide_the_variable() {
    assert_eq!(
        fill("-*- mode: no-such-mode; fill-column: 72 -*-\n"),
        Some("72")
    );
    assert_eq!(fill("-*- Fill-Column: 72 -*-\n"), None);
    assert_eq!(fill("-*- fill-column: wide -*-\n"), Some("wide"));
}
