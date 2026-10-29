use super::*;

fn indexed(text: &str, files: bool, metadata: bool) -> Result<Vec<Entry>, String> {
    let path = PathBuf::from("/query/comments.org");
    let resource = crate::resource::ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
    OrgQueries.entries(
        &WorkerPermit::for_test(),
        Arc::new(Source { path, resource }),
        files,
        metadata,
    )
}

#[test]
fn comment_subtrees_remain_hidden_until_the_outer_scope_ends() {
    let text = "* COMMENT\n** Hidden first\n*** COMMENT nested\n**** Hidden deep\n*** Hidden after nested\n** Hidden sibling\n* Visible λ\n** Visible child\n* COMMENT labelled\n** Hidden last\n* COMMENTARY\n* comment lower\n* Comment mixed\n";
    let entries = indexed(text, false, true).unwrap();
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.value("@title").unwrap())
            .collect::<Vec<_>>(),
        [
            "Visible λ",
            "Visible child",
            "COMMENTARY",
            "comment lower",
            "Comment mixed"
        ]
    );
    let file = indexed(text, true, true).unwrap().pop().unwrap();
    assert_eq!(file.start, text.find("* Visible λ").unwrap());
    assert_eq!(file.value("@line"), Some("7"));
    let facts = crate::document::structure::SourceFacts::build_with_context(
        text,
        crate::document::LiteralView::NONE,
        &Origins::default(),
        Path::new("/query"),
        None,
    )
    .unwrap();
    assert_eq!(
        entries.iter().map(|entry| entry.start).collect::<Vec<_>>(),
        facts
            .headings
            .iter()
            .filter(|heading| !heading.metadata)
            .map(|heading| heading.offset)
            .collect::<Vec<_>>()
    );
}

#[test]
fn literal_comment_examples_do_not_hide_content_or_choose_file_landing() {
    let text = "#+title: Literal examples\n#+begin_example\n,* COMMENT\n,** Fake child\n#+end_example\n* COMMENT\n** Hidden\n* Visible\n#+begin_src org\n,* COMMENT labelled\n:PROPERTIES:\n:FAKE: yes\n:END:\n#+end_src\n** Visible child\n";
    let entries = indexed(text, false, true).unwrap();
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.value("@title").unwrap())
            .collect::<Vec<_>>(),
        ["Visible", "Visible child"]
    );
    assert!(entries.iter().all(|entry| entry.value("FAKE").is_none()));
    let file = indexed(text, true, true).unwrap().pop().unwrap();
    assert_eq!(file.start, text.find("* Visible\n").unwrap());
}

#[test]
fn all_hidden_files_keep_the_original_fallback_and_file_metadata_policy() {
    let text = "#+title: Hidden file\n:PROPERTIES:\n:ROOT: yes\n:END:\n* COMMENT META\n:PROPERTIES:\n:CARD_ID: C14\n:END:\n** Hidden child\n* COMMENT\n** Another hidden child\n";
    assert!(indexed(text, false, true).unwrap().is_empty());
    for metadata in [false, true] {
        let file = indexed(text, true, metadata).unwrap().pop().unwrap();
        assert_eq!(file.start, 0);
        assert_eq!(file.range, 0..text.len());
        assert_eq!(file.value("@line"), Some("1"));
        assert_eq!(file.value("ROOT"), Some("yes"));
        assert_eq!(file.value("CARD_ID"), metadata.then_some("C14"));
    }
    let ambiguous = "* COMMENT meta\n* MeTa\n";
    assert!(indexed(ambiguous, true, true)
        .err()
        .unwrap()
        .contains("ambiguous file metadata"));
    assert!(indexed(ambiguous, false, false).unwrap().is_empty());
    let duplicate = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C14\n:CARD_ID: C15\n:END:\n";
    assert!(indexed(duplicate, true, true)
        .err()
        .unwrap()
        .contains("duplicate property CARD_ID"));
}

#[test]
fn member_loading_preserves_limits_and_utf8_diagnostics() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[("member.org", b"ok")]);
    let path = fixture.path().join("member.org");
    let permit = WorkerPermit::for_test();
    assert_eq!(source_text(&load(&permit, &path).unwrap()), "ok");
    std::fs::write(&path, vec![b'x'; MAX_FILE]).unwrap();
    assert!(load(&permit, &path).is_ok());
    std::fs::write(&path, vec![b'x'; MAX_FILE + 1]).unwrap();
    assert_eq!(
        load(&permit, &path).err().unwrap(),
        format!("{}: file exceeds 4 MiB query budget", path.display())
    );
    std::fs::write(&path, [0xff]).unwrap();
    assert_eq!(
        load(&permit, &path).err().unwrap(),
        String::from_utf8(vec![0xff]).unwrap_err().to_string()
    );
    assert_eq!(
        load(&permit, fixture.path()).err().unwrap(),
        format!(
            "{}: query source is not a regular file",
            fixture.path().display()
        )
    );
}

#[test]
fn member_loading_rejects_descriptor_replacement() {
    let fixture = crate::test_fixtures::FixtureDir::new(&[
        ("member.org", b"original"),
        ("replacement.org", b"replaced"),
    ]);
    let path = fixture.path().join("member.org");
    let replacement = fixture.path().join("replacement.org");
    let saved = fixture.path().join("saved.org");
    let result = load_with(&WorkerPermit::for_test(), &path, |path, permit, limit| {
        std::fs::rename(path, &saved)?;
        std::fs::rename(&replacement, path)?;
        crate::loading::read_file_snapshot_bounded_after(path, permit, limit, || {
            std::fs::rename(&saved, path).unwrap();
        })
    });
    assert_eq!(
        result.err().unwrap(),
        format!("{}: source changed during evaluation", path.display())
    );
}

#[cfg(unix)]
#[test]
fn member_replaced_by_fifo_is_rejected_without_blocking() {
    use std::os::unix::ffi::OsStrExt;
    let fixture = crate::test_fixtures::FixtureDir::new(&[("member.org", b"original")]);
    let path = fixture.path().join("member.org");
    let fifo = fixture.path().join("pipe");
    let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    // SAFETY: name is a valid C path and the mode is restricted.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let member = path.clone();
    let job = crate::worker::WorkerJob::spawn("Reject query FIFO", move |permit| {
        load_with(permit, &member, |path, permit, limit| {
            std::fs::rename(fifo, path)?;
            crate::loading::read_file_snapshot_bounded(path, permit, limit)
        })
        .map(|_| ())
    });
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(job.wait_result());
    });
    let result = receive
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("query FIFO open blocked");
    assert_eq!(
        result.err().unwrap(),
        format!("{}: query source is not a regular file", path.display())
    );
}
