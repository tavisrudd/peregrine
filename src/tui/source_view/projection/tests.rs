use super::*;
use crate::document::index::source_line_offsets;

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

#[test]
fn partial_projection_proves_the_opening_outside_its_window_within_the_cap() {
    let text = format!("{}\nbody\nend\n", "long heading ".repeat(30));
    let resource = crate::resource::ResourceData::new(text.into_bytes(), None);
    let starts = source_line_offsets(resource.bytes.text().unwrap());
    let partial = LiteralProjection::prepare_window(
        &resource.bytes,
        &resource.bytes,
        54,
        true,
        super::super::super::line_layout::WrapOptions::default(),
        None,
        &starts,
        1..3,
        Some(0),
    );
    let complete = LiteralProjection::prepare(
        &resource.bytes,
        &resource.bytes,
        54,
        true,
        super::super::super::line_layout::WrapOptions::default(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(partial.opening, Some((0, true)));
    assert!(partial.counts[0] > 1);
    assert_eq!(partial.counts[0], complete.counts[0]);

    let text = format!("{}\nbody\n", "x".repeat(PARTIAL_PROJECTION_BYTES / 2 + 1));
    let resource = crate::resource::ResourceData::new(text.into_bytes(), None);
    let starts = source_line_offsets(resource.bytes.text().unwrap());
    let over_cap = LiteralProjection::prepare_window(
        &resource.bytes,
        &resource.bytes,
        54,
        true,
        super::super::super::line_layout::WrapOptions::default(),
        None,
        &starts,
        1..2,
        Some(0),
    );
    assert_eq!(over_cap.opening, Some((0, false)));
    assert_eq!(over_cap.counts[0], 1);
}

#[test]
fn prepared_lines_hold_no_spare_capacity() {
    let text =
        "short\n\tindented line with some words that wrap at this narrow width\n\n".repeat(50);
    let resource = crate::resource::ResourceData::new(text.into_bytes(), None);
    let options = super::super::super::line_layout::WrapOptions::default();
    for (width, wrapped) in [(20, true), (100, false)] {
        let projection = LiteralProjection::prepare(
            &resource.bytes,
            &resource.bytes,
            width,
            wrapped,
            options,
            None,
            None,
        )
        .unwrap();
        assert_eq!(projection.lines.capacity(), projection.lines.len());
        assert_eq!(projection.columns.capacity(), projection.columns.len());
        for line in projection.lines.iter() {
            assert_eq!(line.rows.capacity(), line.rows.len());
            assert_eq!(line.source_ends.capacity(), line.source_ends.len());
            for row in &line.rows {
                assert_eq!(row.positions.capacity(), row.positions.len());
                assert_eq!(row.plain_canvas.capacity(), row.plain_canvas.len());
            }
        }
    }
}
