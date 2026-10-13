//! Optional definition lookup from an existing, bounded project tags file.
//! Index addresses are data, never editor commands. Fresh coherent source
//! snapshots must prove the line and unique name before a location is returned.

use super::{name_offsets, Answer, Search, SourceIndex, XrefBackend, XrefQuery};
use crate::{
    command_name::Name, loading::read_file_snapshot_bounded, mode::MajorMode, worker::WorkerPermit,
};
use std::{borrow::Cow, collections::HashSet, io, path::PathBuf};

const INDEX_LIMIT: usize = 8 << 20;
const SOURCE_LIMIT: usize = 2 << 20;
const RECORD_LIMIT: usize = 64 << 10;
const RESULT_LIMIT: usize = 80;
const CANDIDATE_LIMIT: usize = 400;

pub(crate) struct Ctags;

impl XrefBackend for Ctags {
    fn name(&self) -> Name {
        Name::core("xref-ctags")
    }

    fn applies(&self, mode: &'static MajorMode) -> bool {
        mode.document().is_none()
            && mode
                .symbols()
                .and_then(|symbols| symbols.language())
                .is_none()
    }

    fn supports(&self, search: Search) -> bool {
        search == Search::Definitions
    }

    fn definitions(&self, query: &XrefQuery, permit: &WorkerPermit) -> Result<Answer, String> {
        let index = match read_file_snapshot_bounded(&query.root.join("tags"), permit, INDEX_LIMIT)
        {
            Ok(index) => index,
            Err(error) => {
                permit.check()?;
                return if error.kind() == io::ErrorKind::NotFound {
                    Ok(Answer::Pass)
                } else {
                    Err(format!("Cannot read project tags: {error}"))
                };
            }
        };
        let text = index
            .text()
            .map_err(|_| "Project tags must be UTF-8".to_owned())?;
        let root = query
            .root
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let mut directory = root.clone();
        let mut escaped_paths = false;
        // Metadata can occur after entries in an unsorted index. Both passes
        // borrow the one snapshot and poll the initiating worker capability.
        for (at, row) in text.lines().enumerate() {
            if at % 64 == 0 {
                permit.check()?;
            }
            if row.len() > RECORD_LIMIT {
                continue;
            }
            let mut fields = row.split('\t');
            match (fields.next(), fields.next()) {
                (Some("!_TAG_PROC_CWD"), Some(value)) => {
                    if let Some(path) = unescape(value) {
                        let path = PathBuf::from(path.as_ref());
                        if path.is_absolute() {
                            directory = path;
                        }
                    }
                }
                (Some("!_TAG_OUTPUT_MODE"), Some("u-ctags")) => escaped_paths = true,
                _ => {}
            }
        }
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        let mut candidates = 0;
        for (at, row) in text.lines().enumerate() {
            if at % 64 == 0 {
                permit.check()?;
            }
            if row.len() > RECORD_LIMIT || row.starts_with("!_") {
                continue;
            }
            let mut fields = row.splitn(3, '\t');
            let (Some(name), Some(file), Some(rest)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if unescape(name).as_deref() != Some(query.identifier.as_str()) {
                continue;
            }
            let Some((address, fields)) = address(rest) else {
                continue;
            };
            // Reference extras emitted by Universal Ctags are not definitions.
            if fields.split('\t').any(|field| {
                field
                    .strip_prefix("roles:")
                    .is_some_and(|roles| !roles.split(',').any(|role| role == "def"))
            }) {
                continue;
            }
            let file = if escaped_paths {
                unescape(file)
            } else {
                Some(Cow::Borrowed(file))
            };
            let Some(file) = file.filter(|file| !file.is_empty() && !file.contains('\0')) else {
                continue;
            };
            if !seen.insert(row) {
                continue;
            }
            candidates += 1;
            if candidates > CANDIDATE_LIMIT {
                break;
            }
            let Ok(path) = directory.join(file.as_ref()).canonicalize() else {
                permit.check()?;
                continue;
            };
            if !path.starts_with(&root) {
                continue;
            }
            let snapshot = match read_file_snapshot_bounded(&path, permit, SOURCE_LIMIT) {
                Ok(source) => source,
                Err(_) => {
                    permit.check()?;
                    continue;
                }
            };
            let Ok(source) = snapshot.text() else {
                continue;
            };
            let hint = fields
                .split('\t')
                .filter_map(|field| {
                    field
                        .strip_prefix("line:")
                        .and_then(|line| line.parse::<usize>().ok())
                })
                .next_back();
            if let Some(byte) = locate(source, &address, hint, query, permit)? {
                let location = SourceIndex::from_resource(&snapshot).location(&path, byte);
                if !found.contains(&location) {
                    found.push(location);
                }
            }
            if found.len() == RESULT_LIMIT {
                break;
            }
        }
        permit.check()?;
        found.sort_by(|a, b| {
            (a.path != query.origin, &a.path, a.line, a.column).cmp(&(
                b.path != query.origin,
                &b.path,
                b.line,
                b.column,
            ))
        });
        Ok(if found.is_empty() {
            Answer::Pass
        } else {
            Answer::Found(found)
        })
    }
}

enum Address<'a> {
    Line(usize),
    Pattern { text: Cow<'a, str>, complete: bool },
}

/// The supported subset is a decimal line or a literal anchored search.
/// Compound addresses and regular expression operators are not evaluated.
fn address(rest: &str) -> Option<(Address<'_>, &str)> {
    let delimiter = rest.as_bytes().first().copied()?;
    if delimiter.is_ascii_digit() {
        let end = rest.bytes().take_while(u8::is_ascii_digit).count();
        let line = rest[..end].parse::<usize>().ok().filter(|line| *line > 0)?;
        return Some((Address::Line(line), extensions(&rest[end..])?));
    }
    if !matches!(delimiter, b'/' | b'?') {
        return None;
    }
    let mut escaped = false;
    let end = rest.bytes().enumerate().skip(1).find_map(|(at, byte)| {
        if escaped {
            escaped = false;
            None
        } else if byte == b'\\' {
            escaped = true;
            None
        } else if byte == delimiter {
            Some(at)
        } else {
            None
        }
    })?;
    let pattern = rest[1..end].strip_prefix('^')?;
    let complete = pattern.ends_with('$')
        && pattern
            .as_bytes()
            .iter()
            .rev()
            .skip(1)
            .take_while(|byte| **byte == b'\\')
            .count()
            % 2
            == 0;
    let pattern = if complete {
        &pattern[..pattern.len() - 1]
    } else {
        pattern
    };
    let text = literal_pattern(pattern, delimiter)?;
    Some((
        Address::Pattern { text, complete },
        extensions(&rest[end + 1..])?,
    ))
}

fn extensions(rest: &str) -> Option<&str> {
    if rest.is_empty() {
        Some("")
    } else {
        rest.strip_prefix(";\"")
    }
}

fn literal_pattern(pattern: &str, delimiter: u8) -> Option<Cow<'_, str>> {
    if !pattern.contains('\\') {
        return Some(Cow::Borrowed(pattern));
    }
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let next = chars.next()?;
        if matches!(next, '\\' | '^' | '$') || next as u32 == u32::from(delimiter) {
            out.push(next);
        } else {
            return None;
        }
    }
    Some(Cow::Owned(out))
}

/// Universal Ctags field escapes; ordinary fields remain borrowed.
fn unescape(value: &str) -> Option<Cow<'_, str>> {
    if !value.contains('\\') {
        return Some(Cow::Borrowed(value));
    }
    let mut out = Vec::with_capacity(value.len());
    let mut bytes = value.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        out.push(match bytes.next()? {
            b'\\' => b'\\',
            b't' => b'\t',
            b'r' => b'\r',
            b'n' => b'\n',
            b'a' => 7,
            b'b' => 8,
            b'v' => 11,
            b'f' => 12,
            b'x' => {
                let hex = |byte: u8| (byte as char).to_digit(16).map(|n| n as u8);
                hex(bytes.next()?)? * 16 + hex(bytes.next()?)?
            }
            _ => return None,
        });
    }
    String::from_utf8(out).ok().map(Cow::Owned)
}

fn locate(
    source: &str,
    address: &Address<'_>,
    hint: Option<usize>,
    query: &XrefQuery,
    permit: &WorkerPermit,
) -> Result<Option<usize>, String> {
    let matches = |line: &str| match address {
        Address::Line(_) => true,
        Address::Pattern { text, complete } => {
            if *complete {
                line == text.as_ref()
            } else {
                line.starts_with(text.as_ref())
            }
        }
    };
    let mut unique = None;
    let mut ambiguous = false;
    let mut base = 0;
    for (at, raw) in source.split_inclusive('\n').enumerate() {
        if at % 64 == 0 {
            permit.check()?;
        }
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let number = at + 1;
        if matches!(address, Address::Line(expected) if *expected != number) {
            base += raw.len();
            continue;
        }
        if matches(line) {
            let mut offsets =
                name_offsets(line, &query.identifier, query.mode).filter(|at| match address {
                    Address::Line(_) => true,
                    Address::Pattern { text, .. } => at + query.identifier.len() <= text.len(),
                });
            if let Some(at) = offsets.next().filter(|_| offsets.next().is_none()) {
                let byte = base + at;
                if hint == Some(number) {
                    return Ok(Some(byte));
                }
                if unique.replace(byte).is_some() {
                    ambiguous = true;
                }
            }
        }
        base += raw.len();
    }
    permit.check()?;
    Ok(if ambiguous { None } else { unique })
}

#[cfg(test)]
mod tests {
    use super::super::Location;
    use super::*;
    use crate::{mode::FUNDAMENTAL_MODE, test_fixtures::FixtureDir};
    use std::path::Path;

    fn query(root: &Path, name: &str) -> XrefQuery {
        XrefQuery {
            identifier: name.to_owned(),
            origin: root.join("caller.txt"),
            origin_line: 1,
            mode: &FUNDAMENTAL_MODE,
            root: root.to_owned(),
            source: None,
            point: None,
        }
    }

    fn lookup(root: &Path, name: &str) -> Vec<Location> {
        match Ctags
            .definitions(&query(root, name), &WorkerPermit::for_test())
            .unwrap()
        {
            Answer::Found(found) => found,
            Answer::Pass => Vec::new(),
            answer => panic!("unexpected answer: {answer:?}"),
        }
    }

    #[test]
    fn numeric_and_pattern_addresses_prove_exact_unicode_columns() {
        let fixture = FixtureDir::new(&[
            ("defs.txt", "λ := 0\n  λ := alpha\r\nalpha = 1\n".as_bytes()),
            ("tags", b"alpha\tdefs.txt\t2;\"\tf\nalpha\tdefs.txt\t/^alpha = 1$/;\"\tline:1\nalpha\tdefs.txt\t/^alpha = 1$/;\"\tf\n"),
        ]);
        let found = lookup(fixture.path(), "alpha");
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].line, found[0].column), (2, Some(8)));
        assert_eq!((found[1].line, found[1].column), (3, Some(1)));
        assert_eq!(found[0].snippet, "λ := alpha");
    }

    #[test]
    fn malformed_stale_and_ambiguous_entries_do_not_hide_valid_definitions() {
        let fixture = FixtureDir::new(&[
            ("defs.txt", b"alpha = 1\nalpha = 1\nalphabeta = alpha\nalpha = alpha\nunique alpha\n"),
            ("tags", b"alpha\tdefs.txt\t1;quit\nalpha\tdefs.txt\t/^alpha = 1$/\nalpha\tdefs.txt\t/^alpha/\nalpha\tdefs.txt\t4\nalpha\tdefs.txt\t99\nalpha\tmissing\t1\nalpha\tdefs.txt\t/^unique alpha$/;\"\troles:reference\nalpha\tdefs.txt\t/^unique alpha$/;\"\troles:def\n"),
        ]);
        let found = lookup(fixture.path(), "alpha");
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].line, found[0].column), (5, Some(8)));
        std::fs::write(
            fixture.path().join("tags"),
            b"alpha\tdefs.txt\t/^alpha = 1$/;\"\tline:2\n",
        )
        .unwrap();
        assert_eq!(lookup(fixture.path(), "alpha")[0].line, 2);
    }

    #[test]
    fn escaped_paths_generator_directory_and_literal_prefixes_are_supported() {
        let fixture = FixtureDir::new(&[("sub/a\tb.txt", b"  alpha / path\\value\n")]);
        let index = format!("!_TAG_OUTPUT_MODE\tu-ctags\t//\n!_TAG_PROC_CWD\t{}\t//\nalpha\ta\\tb.txt\t/^  alpha \\/ path\\\\value/;\"\tf\n", fixture.path().join("sub").display());
        std::fs::write(fixture.path().join("tags"), index).unwrap();
        let found = lookup(fixture.path(), "alpha");
        assert_eq!(found.len(), 1);
        assert!(found[0].path.ends_with("a\tb.txt"));
        assert_eq!(found[0].column, Some(3));
        for pattern in [
            "1;quit",
            "/alpha/",
            "/^alpha\\+/",
            "/^alpha/;1",
            "0",
            "99999999999999999999999999999",
        ] {
            assert!(address(pattern).is_none(), "{pattern}");
        }
    }

    #[test]
    fn file_replacement_is_read_fresh_and_cancelled_workers_cannot_answer() {
        let fixture =
            FixtureDir::new(&[("defs.txt", b"alpha\n"), ("tags", b"alpha\tdefs.txt\t1\n")]);
        assert_eq!(lookup(fixture.path(), "alpha").len(), 1);
        std::fs::write(fixture.path().join("new"), b"other\n").unwrap();
        std::fs::rename(fixture.path().join("new"), fixture.path().join("defs.txt")).unwrap();
        assert!(lookup(fixture.path(), "alpha").is_empty());
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let query = query(fixture.path(), "alpha");
        let job =
            crate::worker::WorkerJob::spawn_service("Cancelled tags fixture", move |permit| {
                ready_tx.send(()).unwrap();
                resume_rx.recv().unwrap();
                result_tx.send(Ctags.definitions(&query, permit)).unwrap();
                Ok(())
            });
        ready_rx.recv().unwrap();
        drop(job);
        resume_tx.send(()).unwrap();
        assert_eq!(result_rx.recv().unwrap(), Err("cancelled".to_owned()));
    }

    #[test]
    fn index_source_and_result_bounds_are_enforced() {
        let fixture =
            FixtureDir::new(&[("defs.txt", b"alpha\n"), ("tags", b"alpha\tdefs.txt\t1\n")]);
        let index = std::fs::OpenOptions::new()
            .write(true)
            .open(fixture.path().join("tags"))
            .unwrap();
        index.set_len(INDEX_LIMIT as u64 + 1).unwrap();
        assert!(Ctags
            .definitions(&query(fixture.path(), "alpha"), &WorkerPermit::for_test())
            .is_err());
        let source = "alpha\n".repeat(100);
        let records = (1..=100)
            .map(|line| format!("alpha\tdefs.txt\t{line}\n"))
            .collect::<String>();
        std::fs::write(fixture.path().join("tags"), records).unwrap();
        std::fs::write(fixture.path().join("defs.txt"), source).unwrap();
        assert_eq!(lookup(fixture.path(), "alpha").len(), RESULT_LIMIT);
        let source = std::fs::OpenOptions::new()
            .write(true)
            .open(fixture.path().join("defs.txt"))
            .unwrap();
        source.set_len(SOURCE_LIMIT as u64 + 1).unwrap();
        assert!(lookup(fixture.path(), "alpha").is_empty());
    }

    #[test]
    fn duplicate_index_records_do_not_crowd_out_a_later_definition() {
        let fixture = FixtureDir::new(&[("defs.txt", b"alpha\nalpha\n"), ("tags", b"")]);
        let mut index = "alpha\tdefs.txt\t1\n".repeat(CANDIDATE_LIMIT * 2);
        index.push_str("alpha\tdefs.txt\t2\n");
        std::fs::write(fixture.path().join("tags"), index).unwrap();
        assert_eq!(lookup(fixture.path(), "alpha").len(), 2);
    }

    #[test]
    fn reference_roles_do_not_consume_the_definition_candidate_budget() {
        let fixture = FixtureDir::new(&[("defs.txt", b"alpha\n"), ("tags", b"")]);
        let mut index = (1..=CANDIDATE_LIMIT + 1)
            .map(|line| format!("alpha\tdefs.txt\t{line};\"\troles:reference\n"))
            .collect::<String>();
        index.push_str("alpha\tdefs.txt\t1;\"\troles:def\n");
        std::fs::write(fixture.path().join("tags"), index).unwrap();
        assert_eq!(lookup(fixture.path(), "alpha").len(), 1);
    }

    #[test]
    fn unmatched_index_rows_do_not_allocate_per_record() {
        let fixture = FixtureDir::new(&[("tags", b"")]);
        let request = query(fixture.path(), "missing");
        let permit = WorkerPermit::for_test();
        let measured = |rows| {
            std::fs::write(
                fixture.path().join("tags"),
                "unrelated\tunused.txt\t1\n".repeat(rows),
            )
            .unwrap();
            let (answer, allocations) = crate::alloc_count::count_allocations(|| {
                Ctags.definitions(&request, &permit).unwrap()
            });
            assert_eq!(answer, Answer::Pass);
            allocations
        };
        let small = measured(1000);
        let large = measured(10000);
        assert!(
            large <= small + 12,
            "per-record allocations: {small} -> {large}"
        );
    }

    /// Fresh index/snapshot lookup cost; setup is outside the timed rounds.
    #[test]
    #[ignore]
    fn ctags_cost() {
        let rows = std::env::var("OV_CTAGS_ROWS").map_or(10000, |v| v.parse().unwrap());
        let rounds = std::env::var("OV_CTAGS_ROUNDS").map_or(100, |v| v.parse().unwrap());
        let fixture = FixtureDir::new(&[("defs.txt", b"  alpha\n"), ("tags", b"")]);
        let mut index = "unrelated\tunused.txt\t1\n".repeat(rows);
        index.push_str("alpha\tdefs.txt\t1\n");
        std::fs::write(fixture.path().join("tags"), index).unwrap();
        let request = query(fixture.path(), "alpha");
        let permit = WorkerPermit::for_test();
        let start = std::time::Instant::now();
        for _ in 0..rounds {
            let answer = Ctags.definitions(&request, &permit).unwrap();
            assert!(
                matches!(answer, Answer::Found(found) if found.len() == 1 && found[0].column == Some(3))
            );
        }
        println!(
            "ctags {rows} rows x {rounds}: {:.3} ms",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }

    #[test]
    fn only_grammarless_source_modes_offer_index_definitions_and_no_references() {
        assert!(Ctags.applies(&FUNDAMENTAL_MODE));
        assert!(!Ctags.applies(&crate::mode::RUST_MODE));
        assert!(!Ctags.applies(&crate::mode::ORG_MODE));
        assert!(super::super::available(
            &FUNDAMENTAL_MODE,
            Search::Definitions
        ));
        assert!(!super::super::available(
            &FUNDAMENTAL_MODE,
            Search::References
        ));
    }
}
