use super::*;

#[test]
fn canonical_projection_matches_reference_outline_and_section_offsets() {
    let source = "Preamble\n#+TODO: NEXT | FINISHED\n* NEXT [#A] λ parent :tag:\n:PROPERTIES:\n:ID: parent-id\n:END:\n** FINISHED child :: [[file:x::y][more]]\n* COMMENT hidden\n:PROPERTIES:\n:ID: secret-id\n:END:\n** secret child\n* Last\n";
    let document = OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        source,
        Path::new("projection.org"),
    );
    let comparable = |items: Vec<OutlineItem>| {
        items
            .into_iter()
            .map(|item| {
                (
                    (item.short_path().to_owned(), item.short_segments().to_vec()),
                    item.title_cut,
                    item.offset,
                    item.level,
                    item.parent,
                    item.path,
                    item.segments,
                    item.keyword,
                    item.id,
                )
            })
            .collect::<Vec<_>>()
    };
    for show in [false, true] {
        assert_eq!(
            comparable(prepared_outline_items(
                &document,
                0..source.len(),
                show,
                false
            )),
            comparable(outline_items(source, show))
        );
    }
    let child = &prepared_outline_items(&document, 0..source.len(), false, false)[1];
    assert_eq!(child.short_path(), "λ parent / child FINISHED");
    assert_eq!(child.title(), "child :: more");
    let start = source.find("* Last").unwrap();
    let section = document.section(start..source.len());
    let items = prepared_outline_items(&section, section.canonical_range(), false, false);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].offset, 0);
    assert_eq!(items[0].path, "Last");
    assert!(std::ptr::eq(
        section.outline().unwrap().get(0).unwrap().title,
        document.outline().unwrap().get(0).unwrap().title,
    ));
}

#[test]
fn worker_projection_propagates_cancelled_permit() {
    let source = OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "* Heading\n",
        Path::new("cancel.org"),
    );
    let (ready, started) = std::sync::mpsc::channel();
    let (send, receive) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let job = crate::worker::WorkerJob::spawn("Projection permit", move |permit| {
        ready.send(()).unwrap();
        wait.recv().unwrap();
        let result =
            prepared_outline_items_checked(&source, 0..source.len(), false, false, Some(permit));
        send.send(result.err()).unwrap();
        Ok(())
    });
    started.recv().unwrap();
    drop(job);
    release.send(()).unwrap();
    assert_eq!(receive.recv().unwrap().as_deref(), Some("cancelled"));
}
