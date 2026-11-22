//! Cold provider measurements use the same factory and preview as the viewer.
//! Run the ignored test through the nested-tree benchmark driver.

use super::*;
use crate::directory::DirectorySource;
use crate::directory::profile_harness::sample;
use crate::tui::highlight_excerpt;
use std::time::{Duration, Instant};

#[test]
#[ignore = "manual nested-tree provider profiling"]
fn directory_provider_profile_harness() {
    // Harness settings are captured once before workers or polling begin.
    let root =
        PathBuf::from(std::env::var_os("PERE_DIRECTORY_PROFILE_ROOT").expect("fixture root"));
    let columns = std::env::var("PERE_DIRECTORY_PROFILE_COLS")
        .unwrap_or_else(|_| "100".to_owned())
        .parse::<usize>()
        .expect("columns");
    let rows = std::env::var("PERE_DIRECTORY_PROFILE_ROWS")
        .unwrap_or_else(|_| "30".to_owned())
        .parse::<usize>()
        .expect("rows");
    let directory = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir() && !path.file_name().unwrap().to_string_lossy().starts_with('.')
        })
        .min()
        .expect("nested directory");
    let size = ScreenSize {
        width: columns,
        height: rows,
    };
    let source = &DirectorySource {
        highlighter: highlight_excerpt,
    };
    let worker_root = root.clone();
    let job = WorkerJob::spawn("directory-profile", move |permit| {
        let (policy, roots) =
            sample(|| source.navigation_roots(&worker_root.join("source.org"), None, permit));
        let root_policy = policy?;
        let (metadata, selected_metadata) =
            sample(|| super::super::file_info::selection_info(&worker_root, permit));
        metadata?;
        let (provider, preparation) = sample(|| {
            prepare_entry_provider(
                source,
                crate::test_fixtures::CATALOG.launcher(),
                &worker_root,
                EntryPolicy::default(),
                EntryProviderOptions {
                    root_policy,
                    ..EntryProviderOptions::default()
                },
                size,
                permit,
            )
        });
        let (_, buffer) = provider?;
        Ok((buffer, roots, selected_metadata, preparation))
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    let (mut buffer, roots, selected_metadata, preparation) = loop {
        if let Some(result) = job.poll() {
            break result.expect("provider preparation");
        }
        assert!(Instant::now() < deadline, "provider preparation deadline");
        std::thread::sleep(Duration::from_millis(1));
    };
    let initial_discovery_complete = buffer.entry_window().unwrap().snapshot.discovery_complete();
    let initial_rows_projected = buffer.entry_window().unwrap().projection.rows.len();
    assert_eq!(
        buffer.entry_window().unwrap().selected_target().unwrap().0,
        root
    );
    assert!(buffer.entry_window().unwrap().preview_target().is_none());
    let mut canvas = Canvas::default();
    let (_, first_provider_draw) = sample(|| {
        canvas.begin_frame(columns, rows);
        let layout = buffer.frame_layout();
        buffer.view_mut().draw_window(&mut canvas, layout).unwrap();
    });
    // Admission is now a bounded prefix. Observe full completion separately;
    // this thread's sample excludes the discovery and query workers' CPU.
    let (_, discovery_remaining_wait) = sample(|| {
        loop {
            buffer.poll_geometry(std::time::Duration::ZERO);
            buffer.poll_background(std::time::Duration::ZERO);
            let entries = buffer.entry_window().unwrap();
            let complete = entries.snapshot.discovery_complete()
                && entries.query_job.is_none()
                && entries.job.is_none();
            {
                let shared = entries.buffer.current.try_lock().expect("discovery state");
                assert!(
                    shared.discovery_error.is_none(),
                    "discovery failed: {:?}",
                    shared.discovery_error
                );
            }
            assert!(Instant::now() < deadline, "discovery readiness deadline");
            if complete {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    assert_eq!(
        buffer.entry_window().unwrap().selected_target().unwrap().0,
        root
    );
    assert!(buffer.entry_window().unwrap().preview_target().is_none());
    assert!(!buffer.entry_window().unwrap().projection.partial);
    let rows_projected = buffer.entry_window().unwrap().projection.rows.len();
    let matched = buffer.entry_window().unwrap().projection.matched;
    let layout = buffer.frame_layout();
    let tree = buffer.entry_window().unwrap().allocations(layout).entries;
    let fresh_path = root.join("000-preview.org");
    {
        let entries = buffer.entry_window().unwrap();
        let index = entries
            .selectable
            .iter()
            .position(|row| {
                entries.projection.rows[*row]
                    .target
                    .as_ref()
                    .is_some_and(|target| target.0 == fresh_path)
            })
            .expect("fresh preview file is visible");
        entries.select_index(index);
        entries.fit(layout);
    }
    let selected = buffer
        .entry_window()
        .unwrap()
        .preview_target()
        .expect("selected file preview");
    assert_eq!(
        buffer.entry_window().unwrap().selected_target().unwrap().0,
        fresh_path
    );
    // Time from this local observation onward, after explicitly selecting the
    // file. This is a remaining wait, excluding selection setup and the preview
    // worker's CPU; it is not end-to-end preview latency.
    let (_, preview_remaining_wait) = sample(|| {
        while !buffer.entry_window().unwrap().preview.ready_for(&selected) {
            buffer.poll_geometry(std::time::Duration::ZERO);
            buffer.poll_background(std::time::Duration::ZERO);
            let entries = buffer.entry_window().unwrap();
            assert!(entries.preview.error().is_none(), "preview failed");
            assert!(Instant::now() < deadline, "preview readiness deadline");
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let (_, first_ready_draw) = sample(|| {
        canvas.begin_frame(columns, rows);
        let layout = buffer.frame_layout();
        buffer.view_mut().draw_window(&mut canvas, layout).unwrap();
    });
    // Measure a separate real directory preview after the main provider and
    // its explicitly selected file preview. Preview presentation changes scan limits/layout;
    // it is never used here as a substitute for navigation without preview.
    let preview_job = WorkerJob::spawn("directory-preview-profile", move |permit| {
        let (preview, phase) = sample(|| {
            prepare_entry_provider(
                source,
                crate::test_fixtures::CATALOG.launcher(),
                &directory,
                EntryPolicy::default(),
                EntryProviderOptions {
                    presentation: EntryPresentation::Preview,
                    ..EntryProviderOptions::default()
                },
                size,
                permit,
            )
        });
        Ok((preview?.1, phase))
    });
    let (mut directory_preview, directory_preview_preparation) = loop {
        if let Some(result) = preview_job.poll() {
            break result.expect("directory preview preparation");
        }
        assert!(Instant::now() < deadline, "directory preview deadline");
        std::thread::sleep(Duration::from_millis(1));
    };
    let (_, directory_preview_draw) = sample(|| {
        canvas.begin_frame(columns, rows);
        let layout = directory_preview.frame_layout();
        directory_preview
            .view_mut()
            .draw_window(&mut canvas, layout)
            .unwrap();
    });
    println!(
        "DIRECTORY_PROVIDER_PROFILE {}",
        serde_json::json!({
            "columns": columns, "rows": rows, "matched": matched,
            "tree_columns": tree.width, "tree_rows": tree.height,
            "projected_rows": rows_projected, "selected_type": "root",
            "initial_discovery_complete": initial_discovery_complete,
            "initial_projected_rows": initial_rows_projected,
            "discovery_remaining_wait": discovery_remaining_wait,
            "fresh_selected_type": "file",
            "roots": roots, "selected_metadata": selected_metadata,
            "provider_preparation": preparation, "provider_preparation_scope": "bounded initial admission; excludes remaining discovery", "first_provider_draw": first_provider_draw,
            "preview_remaining_wait": preview_remaining_wait, "first_ready_draw": first_ready_draw,
            "directory_preview_preparation": directory_preview_preparation,
            "directory_preview_draw": directory_preview_draw,
            "limits": "thread CPU/allocations exclude concurrent workers; draws exclude run_core and terminal writes"
        })
    );
}
