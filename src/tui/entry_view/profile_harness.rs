//! Cold provider measurements use the same factory and preview as the viewer.
//! Run the ignored test through the nested-tree benchmark driver.

use super::*;
use crate::directory::profile_harness::sample;
use std::time::{Duration, Instant};

#[test]
#[ignore = "manual nested-tree provider profiling"]
fn directory_provider_profile_harness() {
    // Harness settings are captured once before workers or polling begin.
    let root = PathBuf::from(std::env::var_os("OV_DIRECTORY_PROFILE_ROOT").expect("fixture root"));
    let columns = std::env::var("OV_DIRECTORY_PROFILE_COLS")
        .unwrap_or_else(|_| "100".to_owned())
        .parse::<usize>()
        .expect("columns");
    let rows = std::env::var("OV_DIRECTORY_PROFILE_ROWS")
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
    let source = &crate::directory::DirectorySource;
    let worker_root = root.clone();
    let job = WorkerJob::spawn("directory-profile", move |permit| {
        let (policy, roots) =
            sample(|| source.navigation_roots(&worker_root.join("source.org"), None, permit));
        let root_policy = policy?;
        let (metadata, selected_metadata) = sample(|| {
            super::super::file_info::selection_info(&worker_root.join("000-preview.org"), permit)
        });
        metadata?;
        let (provider, preparation) = sample(|| {
            prepare_entry_provider(
                source,
                crate::mode::launcher_mode(),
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
    let selected = buffer
        .entry_window()
        .unwrap()
        .preview_target()
        .expect("selected preview");
    let target_path = buffer
        .entry_window()
        .unwrap()
        .selected_target()
        .unwrap()
        .0
        .clone();
    assert_eq!(target_path, root.join("000-preview.org"));
    assert!(!buffer.entry_window().unwrap().projection.partial);
    let rows_projected = buffer.entry_window().unwrap().projection.rows.len();
    let matched = buffer.entry_window().unwrap().projection.matched;
    let layout = buffer.frame_layout();
    let tree = buffer.entry_window().unwrap().allocations(layout).entries;
    let mut canvas = Canvas::default();
    let (_, first_provider_draw) = sample(|| {
        canvas.begin_frame(columns, rows);
        buffer.draw_in(&mut canvas, buffer.frame_layout()).unwrap();
    });
    // Time from this local observation onward. Preview work may already have
    // finished while its main provider crossed the worker channel; this is a
    // remaining wait, not the preview worker's CPU time or end-to-end latency.
    let (_, preview_remaining_wait) = sample(|| {
        while !buffer.entry_window().unwrap().preview.ready_for(&selected) {
            buffer.poll_geometry();
            buffer.poll_background();
            let entries = buffer.entry_window().unwrap();
            assert!(entries.preview.error().is_none(), "preview failed");
            assert!(Instant::now() < deadline, "preview readiness deadline");
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let (_, first_ready_draw) = sample(|| {
        canvas.begin_frame(columns, rows);
        buffer.draw_in(&mut canvas, buffer.frame_layout()).unwrap();
    });
    // Measure a separate real directory preview after the main provider and
    // its initial preview. Preview presentation changes scan limits/layout;
    // it is never used here as a substitute for navigation without preview.
    let preview_job = WorkerJob::spawn("directory-preview-profile", move |permit| {
        let (preview, phase) = sample(|| {
            prepare_entry_provider(
                source,
                crate::mode::launcher_mode(),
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
        directory_preview
            .draw_in(&mut canvas, directory_preview.frame_layout())
            .unwrap();
    });
    println!(
        "DIRECTORY_PROVIDER_PROFILE {}",
        serde_json::json!({
            "columns": columns, "rows": rows, "matched": matched,
            "tree_columns": tree.width, "tree_rows": tree.height,
            "projected_rows": rows_projected, "selected_type": "file",
            "roots": roots, "selected_metadata": selected_metadata,
            "provider_preparation": preparation, "first_provider_draw": first_provider_draw,
            "preview_remaining_wait": preview_remaining_wait, "first_ready_draw": first_ready_draw,
            "directory_preview_preparation": directory_preview_preparation,
            "directory_preview_draw": directory_preview_draw,
            "limits": "thread CPU/allocations exclude concurrent workers; draws exclude run_core and terminal writes"
        })
    );
}
