//! Test-only pooled-probe experiment over a native zoxide database. Production
//! probing stays serial; this measures whether pooled workers would help.
use super::*;
use crate::worker::WorkerJob;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

type Probe = fn(&Path) -> bool;

fn existence_follow(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_dir())
}
fn existence_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}
fn project_marker(path: &Path) -> bool {
    path.join(".git").metadata().is_ok()
}

/// Probe contiguous ranges on up to `width` workers, the calling worker taking
/// the first range, and merge flags in input order. Dropping the sibling jobs on
/// an early return cancels them; a blocked syscall still runs to its end.
fn pooled(
    paths: &Arc<Vec<PathBuf>>,
    width: usize,
    probe: Probe,
    permit: &WorkerPermit,
) -> Result<Vec<bool>, String> {
    assert!((1..=4).contains(&width));
    let chunk = paths.len().div_ceil(width).max(1);
    let jobs: Vec<_> = (chunk..paths.len())
        .step_by(chunk)
        .map(|start| {
            let paths = Arc::clone(paths);
            WorkerJob::spawn("zoxide-probe-chunk", move |child| {
                let end = (start + chunk).min(paths.len());
                paths[start..end]
                    .iter()
                    .map(|path| child.check().map(|()| probe(path)))
                    .collect::<Result<Vec<bool>, String>>()
            })
        })
        .collect();
    let mut flags = Vec::with_capacity(paths.len());
    for path in &paths[..chunk.min(paths.len())] {
        permit.check()?;
        flags.push(probe(path));
    }
    for job in jobs {
        flags.extend(job.wait_result()?);
        permit.check()?;
    }
    Ok(flags)
}

/// Every lexical node of the path tree, ancestors included, in the order
/// `PathTree::from_paths` creates them.
fn tree_nodes(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut index = HashMap::<OsString, ()>::new();
    let mut nodes = Vec::new();
    for path in paths {
        let mut missing = Vec::new();
        let mut current = Some(path.as_path());
        while let Some(path) = current {
            if index.contains_key(path.as_os_str()) {
                break;
            }
            missing.push(path.to_owned());
            current = path.parent();
        }
        for path in missing.into_iter().rev() {
            index.insert(path.as_os_str().to_owned(), ());
            nodes.push(path);
        }
    }
    nodes
}

#[test]
fn pooled_probes_match_serial_order_at_every_width() {
    let fixture = tempfile::tempdir().unwrap();
    let paths: Vec<_> = (0..37)
        .map(|index| fixture.path().join(format!("entry-{index}")))
        .collect();
    for (index, path) in paths.iter().enumerate() {
        if index % 3 == 0 {
            fs::create_dir_all(path.join(".git")).unwrap();
        } else if index % 3 == 1 {
            fs::create_dir(path).unwrap();
        }
    }
    let paths = Arc::new(paths);
    let permit = WorkerPermit::for_test();
    for (probe, expected) in [(existence_follow as Probe, 25), (project_marker, 13)] {
        let serial = pooled(&paths, 1, probe, &permit).unwrap();
        assert_eq!(serial.iter().filter(|flag| **flag).count(), expected);
        for width in [2, 4] {
            assert_eq!(pooled(&paths, width, probe, &permit).unwrap(), serial);
        }
    }
}

/// One sample per fresh test process, so the first sample sees whatever cache
/// state the host has. PERE_PROBE_DB names an absolute db.zo or db.txt,
/// PERE_PROBE_WIDTH is 1, 2 or 4, PERE_PROBE_PHASE is existence or project.
/// Prints the phase wall time, probe count and a parity digest.
#[test]
#[ignore = "diagnostic pooled-probe experiment; requires an explicit database"]
fn pooled_probe_profile() {
    let path = PathBuf::from(std::env::var_os("PERE_PROBE_DB").expect("PERE_PROBE_DB"));
    let width: usize = std::env::var("PERE_PROBE_WIDTH").map_or(1, |v| v.parse().unwrap());
    let phase = std::env::var("PERE_PROBE_PHASE").unwrap_or_else(|_| "existence".into());
    let format = match path.file_name().and_then(std::ffi::OsStr::to_str) {
        Some("db.zo") => Format::Binary,
        Some("db.txt") => Format::Text,
        _ => panic!("PERE_PROBE_DB must end in db.zo or db.txt"),
    };
    let settings = Settings::capture();
    let job = WorkerJob::spawn("zoxide-probe-profile", move |permit| {
        let decoded = decode(read(&path, permit)?, format, permit).map_err(|e| format!("{e:?}"))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut ranked = decoded.rank(now, permit)?;
        decoded.exclude(
            &mut ranked,
            settings.policy().exclude.as_ref().unwrap(),
            permit,
        )?;
        let (paths, probe): (Vec<PathBuf>, Probe) = if phase == "project" {
            let eligible = decoded.eligible(&ranked, settings.resolve_symlinks(), permit)?;
            (tree_nodes(&eligible), project_marker)
        } else {
            let mut seen = HashSet::new();
            let distinct = ranked
                .iter()
                .map(|&id| decoded.path(decoded.records[id as usize]))
                .filter(|bytes| seen.insert(*bytes))
                .map(PathBuf::from)
                .collect();
            let probe: Probe = if settings.resolve_symlinks() {
                existence_link
            } else {
                existence_follow
            };
            (distinct, probe)
        };
        let paths = Arc::new(paths);
        let started = Instant::now();
        let flags = pooled(&paths, width, probe, permit)?;
        let elapsed = started.elapsed().as_micros();
        let digest = flags.iter().enumerate().fold(0u64, |hash, (id, flag)| {
            hash.wrapping_mul(31)
                .wrapping_add(if *flag { id as u64 + 1 } else { 0 })
        });
        Ok(serde_json::json!({
            "phase": phase, "width": width, "probes": paths.len(),
            "elapsed_us": elapsed, "digest": digest,
        }))
    });
    println!("PROBE_JSON {}", job.wait_result().unwrap());
}
