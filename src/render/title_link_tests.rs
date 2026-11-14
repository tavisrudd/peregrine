#[test]
fn title_links_reuse_display_conversion_and_source_targets() {
    for raw in [
        "Prefix :: [[file:a.org][子 *bold*]] [[file:b.org][same]]",
        " [[file:a.org][first\nsecond]] ",
        "[[file:a.org]] and https://example.org/path",
        "[[#anchor][é]] _tail_",
    ] {
        let (label, links) = super::title_label(raw, 123);
        assert_eq!(label, super::plain_title_text(raw));
        let links = links.unwrap();
        assert!(
            links
                .windows(2)
                .all(|pair| pair[0].plain.end <= pair[1].plain.start)
        );
        for link in links.iter() {
            assert!(!label[link.plain.clone()].is_empty());
            assert_eq!(
                &raw[link.offset - 123..link.offset - 123 + link.target.len()],
                link.target
            );
        }
    }
    assert!(super::title_label("ordinary title", 0).1.is_none());
}
