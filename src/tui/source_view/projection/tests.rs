use super::*;

#[test]
fn source_projection_cache_shares_one_preparation_per_geometry() {
    let resource = crate::resource::ResourceData::new(b"first line\nsecond line\n".to_vec(), None);
    let cache = ProjectionCache::new();
    let key = Key {
        width: 40,
        theme: 0,
        wrapped: true,
        options: super::super::super::line_layout::WrapOptions::default(),
    };
    let prepare = |key| {
        cache
            .prepare_projection(
                &resource.bytes,
                &resource.bytes,
                key,
                None,
                &WorkerPermit::for_test(),
            )
            .unwrap()
    };
    let first = prepare(key);
    assert!(Arc::ptr_eq(&first, &prepare(key)));
    assert!(Arc::ptr_eq(&first, &cache.get(&key).unwrap()));
    assert_eq!(first.counts.as_ref(), &[1, 1]);
    for width in [41, 42, 43] {
        prepare(Key { width, ..key });
    }
    assert!(cache.get(&key).is_none(), "three keys are retained");
}

#[test]
fn shared_geometry_does_not_share_window_styling() {
    let resource = crate::resource::ResourceData::new(b"original\n".to_vec(), None);
    let prepared = LiteralProjection::prepare(
        &resource.bytes,
        &resource.bytes,
        40,
        true,
        super::super::super::line_layout::WrapOptions::default(),
        None,
        None,
    )
    .unwrap();
    let mut first = ProjectionLines::new(prepared.lines.clone(), 0);
    let second = ProjectionLines::new(prepared.lines.clone(), 0);
    first.set(0, buffer::LiteralLine::project("styled replacement", 40));
    assert_eq!(pere_text::strip_ansi(&second[0].rows[0].text), "original");
    assert_eq!(
        pere_text::strip_ansi(&first[0].rows[0].text),
        "styled replacement"
    );
    assert_eq!(
        pere_text::strip_ansi(&prepared.lines[0].rows[0].text),
        "original"
    );
}
