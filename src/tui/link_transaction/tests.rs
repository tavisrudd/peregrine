use super::*;
use crate::{
    document::mode::ORG_MODE,
    tui::{App, FileLink, SourceView},
};
use std::{fs, path::Path};

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str, extension: &str, text: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "pere-link-transaction-{name}-{}.{extension}",
            std::process::id()
        ));
        fs::write(&path, text).unwrap();
        Self(path)
    }

    fn navigation(&self) -> Navigation {
        let text = fs::read_to_string(&self.0).unwrap();
        let document = OutlineDocument::from_source(&ORG_MODE, &text, &self.0);
        Navigation::new(
            App::from_document(&document, &self.0, 80, 24),
            None,
            false,
            self.0.clone(),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn captured_owner_admits_unchanged_document_and_source_windows() {
    let document = Fixture::new("document", "org", "* Heading\nbody\n");
    let mut nav = document.navigation();
    let guard = OriginGuard::capture(&nav);
    assert!(guard.admits(&nav));

    let source = Fixture::new("source", "rs", "fn main() {}\n");
    let source_view = SourceView::open(
        &FileLink {
            path: source.0.clone(),
            revision: None,
            line: None,
            search: None,
            column: None,
        },
        80,
        24,
    )
    .unwrap();
    nav.install_initial_source(source_view);
    let guard = OriginGuard::capture(&nav);
    assert!(guard.admits(&nav));
}

#[test]
fn captured_origin_rejects_revision_identity_and_prepared_document_changes() {
    let fixture = Fixture::new("stale-origin", "org", "* Heading\nbody\n");
    let mut nav = fixture.navigation();

    let guard = OriginGuard::capture(&nav);
    nav.current_revision = Some("revision-2".into());
    assert!(!guard.admits(&nav));
    nav.current_revision = None;

    let guard = OriginGuard::capture(&nav);
    nav.displayed_identity = Some(crate::tui::buffer_store::ProviderIdentity::provisional(
        nav.key().into(),
    ));
    assert!(!guard.admits(&nav));

    // Restore a fresh navigation so the document check is independent of
    // the deliberately replaced provider identity above.
    let mut nav = fixture.navigation();
    let guard = OriginGuard::capture(&nav);
    nav.app = App::new(
        "* Replacement\nnew body\n",
        Path::new("stale-origin.org"),
        80,
        24,
    );
    assert!(!guard.admits(&nav));
}

#[test]
fn stale_failure_is_discarded_without_changing_window_history() {
    let fixture = Fixture::new("stale-failure", "org", "* Heading\nbody\n");
    let mut nav = fixture.navigation();
    let origin = OriginGuard::capture(&nav);
    let history: Vec<_> = nav.window_buffers.iter().cloned().collect();
    nav.current_revision = Some("replacement".into());
    nav.app.echo_message = Some("newer message".to_owned().into());

    let completion = Completion {
        origin,
        target: "missing.org".into(),
        editor: false,
        other: false,
        result: Err(io::Error::other("target disappeared")),
    };
    assert!(
        admit(
            &mut nav,
            &mut super::super::MessageLog::default(),
            completion
        )
        .is_none()
    );
    assert_eq!(nav.app.echo_message.as_deref(), Some("newer message"));
    assert_eq!(
        nav.window_buffers.iter().collect::<Vec<_>>(),
        history.iter().collect::<Vec<_>>()
    );

    let completion = Completion {
        origin: OriginGuard::capture(&nav),
        target: "next.org".into(),
        editor: false,
        other: false,
        result: Ok(Effect::Destination(LinkDestination::File {
            link: FileLink {
                path: PathBuf::from("next.org"),
                revision: None,
                line: None,
                search: None,
                column: None,
            },
            origin: nav.key(),
            window: nav.selected_window_ref(),
            other: false,
        })),
    };
    let origin = completion.origin;
    nav.current_revision = Some("third-revision".into());
    let completion = Completion {
        origin,
        ..completion
    };
    assert!(
        admit(
            &mut nav,
            &mut super::super::MessageLog::default(),
            completion
        )
        .is_none()
    );
    assert_eq!(nav.app.echo_message.as_deref(), Some("newer message"));
}

#[test]
fn completion_cannot_publish_in_a_peer_window_showing_the_same_buffer() {
    use crate::tui::window::{FrameId, WindowId};
    let fixture = Fixture::new("peer-origin", "org", "* Heading\nbody\n");
    let mut nav = fixture.navigation();
    let origin = OriginGuard::capture(&nav);
    let peer = WindowRef {
        frame: FrameId(0),
        window: WindowId::at(2),
    };
    assert!(nav.split_window(peer, 40, 24));
    assert!(nav.select_parked(peer));
    nav.echo("peer message".to_owned());
    assert!(
        admit(
            &mut nav,
            &mut super::super::MessageLog::default(),
            Completion {
                origin,
                target: "missing.org".to_owned(),
                editor: false,
                other: false,
                result: Err(io::Error::other("old failure")),
            }
        )
        .is_none()
    );
    assert_eq!(nav.app.echo_message.as_deref(), Some("peer message"));
}

#[test]
fn eligible_failure_retains_the_git_error_log_detail() {
    let fixture = Fixture::new("typed-failure", "org", "* Heading\nbody\n");
    let mut nav = fixture.navigation();
    let completion = Completion {
        origin: OriginGuard::capture(&nav),
        target: "missing.org".to_owned(),
        editor: false,
        other: false,
        result: Err(crate::git_resource::git_failure(
            b"fatal: path 'missing.org' does not exist in 'deadbeef'\n",
            Some("missing.org"),
            "deadbeef",
        )),
    };
    let mut messages = super::super::MessageLog::default();
    assert!(admit(&mut nav, &mut messages, completion).is_none());
    assert_eq!(
        nav.app.echo_message.as_deref(),
        Some("Link failed: missing.org not in deadbeef")
    );
    assert!(
        messages
            .org_source()
            .text
            .contains("fatal: path 'missing.org'")
    );
}

#[test]
fn admitted_destination_is_returned_without_recording_history_early() {
    let fixture = Fixture::new("success", "org", "* Heading\nbody\n");
    let mut nav = fixture.navigation();
    let origin = OriginGuard::capture(&nav);
    let history: Vec<_> = nav.window_buffers.iter().cloned().collect();
    let completion = Completion {
        origin,
        target: "next.org".into(),
        editor: false,
        other: false,
        result: Ok(Effect::Destination(LinkDestination::File {
            link: FileLink {
                path: PathBuf::from("next.org"),
                revision: None,
                line: None,
                search: None,
                column: None,
            },
            origin: nav.key(),
            window: nav.selected_window_ref(),
            other: false,
        })),
    };

    assert!(matches!(
        admit(
            &mut nav,
            &mut super::super::MessageLog::default(),
            completion
        ),
        Some(LinkDestination::File { .. })
    ));
    assert_eq!(
        nav.window_buffers.iter().collect::<Vec<_>>(),
        history.iter().collect::<Vec<_>>()
    );
}
