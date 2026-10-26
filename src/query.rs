//! Read-only native queries. Modes supply structure; preparation owns evaluation.
use crate::document::{LiteralSpan, Literals, Projection};
use crate::mode::mode_for;
use crate::org_node::{file_link, write_blocks, FileSpot, OrgBlock, OrgText};
use crate::worker::WorkerPermit;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

mod dependencies;
mod include;
mod provider;
pub(crate) use provider::Preparation;
mod parse;
use parse::Spec;

const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_FILE: usize = 4 * 1024 * 1024;
const MAX_FILES: usize = 10_000;
const MAX_RECORDS: usize = 100_000;

#[derive(Clone, Debug)]
pub(crate) struct Block {
    pub(crate) range: Range<usize>,
    pub(crate) header: String,
    pub(crate) line: usize,
    pub(crate) error: Option<String>,
}

/// Syntax capability: a mode only answers where query blocks occur.
pub(crate) trait QueryBlocks: Sync {
    fn blocks(&self, _text: &str, _permit: &WorkerPermit) -> Result<Vec<Block>, String> {
        Ok(Vec::new())
    }
}
/// Index capability: no matching, sorting or presentation belongs to a mode.
pub(crate) trait QueryEntries: Sync {
    fn entries(
        &self,
        permit: &WorkerPermit,
        source: Arc<Source>,
        files: bool,
        metadata: bool,
    ) -> Result<Vec<Entry>, String>;
}

type Source = crate::document::origins::Snapshot;
use crate::document::origins::{Mapping, Origins, Run};
fn source_text(source: &Source) -> &str {
    source.resource.text().expect("validated query input")
}
fn source_line(source: &Source, byte: usize) -> usize {
    source
        .resource
        .line_starts
        .partition_point(|offset| *offset <= byte)
        .max(1)
}

#[derive(Clone)]
pub(crate) struct Entry {
    source: Arc<Source>,
    start: usize,
    range: Range<usize>,
    fields: BTreeMap<String, String>,
}
impl Entry {
    fn value(&self, field: &str) -> Option<&str> {
        self.fields.get(field).map(String::as_str)
    }
}

fn has_queries(text: &str) -> bool {
    memchr::memchr_iter(b'#', text.as_bytes()).any(|byte| {
        let text = &text[byte..];
        text.get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("#+BEGIN:"))
            && text[8..]
                .trim_start()
                .get(..8)
                .is_some_and(|name| name.eq_ignore_ascii_case("ov-query"))
    })
}

#[derive(Default)]
struct QueryIndex {
    records: BTreeMap<(PathBuf, bool, bool), Arc<Vec<Entry>>>,
    sources: BTreeMap<PathBuf, Arc<Source>>,
    // Dependency checks need no keyed lookup; sources owns deduplication.
    inputs: Vec<(PathBuf, Option<dependencies::Stamp>)>,
    scopes: BTreeMap<PathBuf, Vec<PathBuf>>,
    bytes: usize,
    entries: usize,
    errors: Vec<String>,
}
impl QueryIndex {
    fn source(
        &mut self,
        permit: &WorkerPermit,
        path: &Path,
        host: &Arc<Source>,
    ) -> Result<Arc<Source>, String> {
        if path == host.path {
            return Ok(host.clone());
        }
        if let Some(source) = self.sources.get(path) {
            return Ok(source.clone());
        }
        let path = path
            .canonicalize()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if let Some(source) = self.sources.get(&path) {
            return Ok(source.clone());
        }
        let source = if path == host.path {
            host.clone()
        } else {
            self.inputs
                .push((path.clone(), dependencies::stamp(permit, &path).ok()));
            load(permit, &path)?
        };
        self.bytes += source_text(&source).len();
        if self.bytes > MAX_BYTES || self.sources.len() >= MAX_FILES {
            return Err("query snapshot input budget exceeded".into());
        }
        self.sources.insert(path, source.clone());
        Ok(source)
    }
}

/// There is no I/O in the mode's normal projection or the renderer. The caller
/// must already own a worker permit and an immutable loaded host document.
fn evaluate(
    permit: &WorkerPermit,
    mode: &'static crate::mode::MajorMode,
    document: Projection<'_>,
    host: Arc<Source>,
) -> Result<(Projection<'static>, QueryIndex), String> {
    let blocks = mode
        .query_blocks()
        .ok_or("mode does not expose query blocks")?;
    let safe_host = ov_text::sanitize_text(Cow::Borrowed(&document));
    let blocks: Vec<_> = blocks
        .blocks(&safe_host, permit)?
        .into_iter()
        .filter(|block| {
            !document
                .literals
                .view(0..document.len())
                .overlaps(block.range.start, block.range.start + 1)
        })
        .collect();
    if blocks.is_empty() {
        return Ok((
            Projection {
                appearance: document.appearance,
                actions: document.actions,
                text: Cow::Owned(document.text.into_owned()),
                literals: document.literals,
                origins: document.origins,
            },
            QueryIndex::default(),
        ));
    }
    if !document.appearance.is_empty() {
        return Err("Query expansion requires an unannotated host projection".into());
    }
    if &*document != source_text(&host) || document.origins.is_some() {
        return Err("Native queries require an identity host projection".into());
    }
    let containing_source = match &host.resource.producer {
        Some(context) => context.document.clone(),
        None if crate::paths::is_stdin_buffer(&host.path)
            || (host.resource.authority.is_some() && host.resource.origin.is_none()) =>
        {
            return Err(
                "Native queries require an original-document context for generated input".into(),
            )
        }
        None => host.clone(),
    };
    if containing_source.resource.authority.is_some()
        && (containing_source.resource.origin.is_none()
            || containing_source.resource.revision.is_some())
    {
        return Err("Query filesystem scope is unavailable for this resource authority".into());
    }
    if document.len() > MAX_FILE {
        return Err("host document exceeds 4 MiB query budget".into());
    }
    if blocks.len() > 64 {
        return Err("Query block budget exceeded (64)".into());
    }
    let mut out = String::new();
    let mut literals = Vec::new();
    let mut runs = Vec::new();
    let mut last = 0;
    let mut cache = QueryIndex {
        bytes: source_text(&host).len()
            + if Arc::ptr_eq(&host.resource, &containing_source.resource) {
                0
            } else {
                source_text(&containing_source).len()
            },
        ..QueryIndex::default()
    };
    if cache.bytes > MAX_BYTES {
        return Err("Query input byte budget exceeded".into());
    }
    cache
        .sources
        .insert(containing_source.path.clone(), containing_source.clone());
    let mut generated_bytes = 0;
    for block in &blocks {
        permit.check()?;
        append_copy(&mut out, &mut runs, &host, last..block.range.start);
        let start = out.len();
        out.push('\n');
        let payload_start = out.len();
        let mut included_runs = Vec::new();
        let result = block.error.as_ref().map_or_else(
            || {
                let spec = Spec::parse(&block.header)?;
                let containing = containing(permit, &containing_source, &spec, mode)?;
                let expr = spec.expr.bind(&containing.fields)?;
                let records = records(permit, &containing_source, &spec, &mut cache, mode)?;
                let mut selected = Vec::new();
                for record in records.iter() {
                    permit.check()?;
                    if expr.matches(&record.fields) {
                        selected.push(record);
                    }
                }
                spec.order(&mut selected, permit)?;
                let total = selected.len();
                selected.truncate(spec.limit);
                let projection = if spec.format == "include" {
                    let (projection, origins) =
                        include::present(permit, &host, block, &selected, total)?;
                    included_runs = origins;
                    projection
                } else {
                    present(&spec, &selected, total)?
                };
                generated_bytes += projection.len();
                if generated_bytes > 1024 * 1024 {
                    return Err("host query output exceeds 1 MiB budget".into());
                }
                Ok(projection)
            },
            |error| Err(error.clone()),
        );
        let projection = match result {
            Ok(projection) => projection,
            Err(error) => {
                let error = format!("Query error at line {}: {error}", block.line);
                cache.errors.push(error.clone());
                included_runs.clear();
                status(&error)
            }
        };
        out.push_str(&projection.text);
        literals.extend(projection.literal_view().iter().map(|mut span| {
            span.start += payload_start;
            span.end += payload_start;
            span
        }));
        out.push('\n');
        let anchor_end = if included_runs.is_empty() {
            out.len()
        } else {
            payload_start
        };
        runs.push(Run {
            prepared: start..anchor_end,
            source: host.clone(),
            mapping: Mapping::Anchor {
                offset: block.range.start,
            },
        });
        if !included_runs.is_empty() {
            runs.extend(included_runs.into_iter().map(|mut run| {
                run.prepared.start += payload_start;
                run.prepared.end += payload_start;
                run
            }));
            runs.push(Run {
                prepared: out.len() - 1..out.len(),
                source: host.clone(),
                mapping: Mapping::Anchor {
                    offset: block.range.start,
                },
            });
        }
        last = block.range.end;
    }
    append_copy(&mut out, &mut runs, &host, last..source_text(&host).len());
    // Existing literal spans outside replaced blocks keep their semantics.
    // Org mode itself supplies none; derived modes can still supply them.
    for span in document.literals.view(0..document.len()).iter() {
        for run in &runs {
            let Mapping::Copied { start } = run.mapping else {
                continue;
            };
            if Arc::ptr_eq(&run.source, &host)
                && start <= span.start
                && span.end <= start + run.prepared.len()
            {
                literals.push(LiteralSpan {
                    start: run.prepared.start + span.start - start,
                    end: run.prepared.start + span.end - start,
                    kind: span.kind,
                });
                break;
            }
        }
    }
    for (path, expected) in &cache.inputs {
        permit.check()?;
        if dependencies::stamp(permit, path).ok() != *expected {
            return Err(format!(
                "{} changed during query preparation",
                path.display()
            ));
        }
    }
    literals.sort_by_key(|span| span.start);
    let origins = Origins::new(&out, runs)?;
    let (out, origins) = origins.sanitize(out, permit)?;
    Ok((
        Projection {
            appearance: Vec::new(),
            actions: Default::default(),
            text: Cow::Owned(out),
            literals: Literals::new(literals),
            origins: Some(origins),
        },
        cache,
    ))
}

fn append_copy(out: &mut String, runs: &mut Vec<Run>, source: &Arc<Source>, range: Range<usize>) {
    if range.is_empty() {
        return;
    }
    let start = out.len();
    out.push_str(&source_text(source)[range.clone()]);
    runs.push(Run {
        prepared: start..out.len(),
        source: source.clone(),
        mapping: Mapping::Copied { start: range.start },
    });
}
fn status(text: &str) -> Projection<'static> {
    write_blocks(&[OrgBlock::Paragraph(vec![text.into()])], text.len() + 8)
}

fn containing(
    permit: &WorkerPermit,
    host: &Arc<Source>,
    spec: &Spec,
    mode: &'static crate::mode::MajorMode,
) -> Result<Entry, String> {
    let source = host.clone();
    let capability = mode
        .query_entries()
        .ok_or("containing document does not expose query entries")?;
    capability
        .entries(permit, source, true, spec.metadata)?
        .pop()
        .ok_or_else(|| "missing containing document".to_owned())
}

fn load(permit: &WorkerPermit, path: &Path) -> Result<Arc<Source>, String> {
    use std::io::Read;
    permit.check()?;
    let metadata = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!(
            "{}: query source is not a regular file",
            path.display()
        ));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .take((MAX_FILE + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() > MAX_FILE {
        return Err(format!(
            "{}: file exceeds 4 MiB query budget",
            path.display()
        ));
    }
    let after = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if crate::resource::FileStamp::from_metadata(&metadata)
        != crate::resource::FileStamp::from_metadata(&after)
    {
        return Err(format!(
            "{}: source changed during evaluation",
            path.display()
        ));
    }
    let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    Ok(Arc::new(Source {
        path: path.to_owned(),
        resource: crate::resource::ResourceData::from_file_snapshot(
            text.into_bytes(),
            path,
            crate::resource::FileStamp::from_metadata(&after),
        ),
    }))
}

fn records(
    permit: &WorkerPermit,
    host: &Arc<Source>,
    spec: &Spec,
    cache: &mut QueryIndex,
    mode: &'static crate::mode::MajorMode,
) -> Result<Arc<Vec<Entry>>, String> {
    let origin = host.path.clone();
    let root = match spec.scope.as_str() {
        "file" => origin.clone(),
        "project" => {
            crate::document::project_root(&origin).ok_or("no project root for query scope")?
        }
        directory => origin
            .parent()
            .ok_or("containing document has no directory")?
            .join(directory),
    };
    let key = (root.clone(), spec.files, spec.metadata);
    if let Some(records) = cache.records.get(&key) {
        return Ok(records.clone());
    }
    let paths = if spec.scope == "file" {
        vec![origin]
    } else {
        let paths = dependencies::scan(permit, &root)?;
        cache
            .scopes
            .insert(root.clone(), dependencies::sorted(paths.clone()));
        paths
    };
    if paths.len() > MAX_FILES {
        return Err("query file budget exceeded".into());
    }
    let mut seen = BTreeSet::new();
    let mut entries = Vec::new();
    for path in paths {
        permit.check()?;
        let canonical = if path == host.path {
            host.path.clone()
        } else {
            path.canonicalize()
                .map_err(|e| format!("{}: {e}", path.display()))?
        };
        let member_mode = if canonical == host.path {
            mode
        } else {
            mode_for(&canonical)
        };
        let Some(capability) = member_mode.query_entries() else {
            continue;
        };
        if !seen.insert(canonical.clone()) {
            continue;
        }
        let source = cache.source(permit, &canonical, host)?;
        entries.extend(capability.entries(permit, source, spec.files, spec.metadata)?);
        if entries.len() > MAX_RECORDS {
            return Err("query record budget exceeded".into());
        }
    }
    let entries = Arc::new(entries);
    cache.entries += entries.len();
    if cache.entries > MAX_RECORDS {
        return Err("query snapshot record budget exceeded".into());
    }
    cache.records.insert(key, entries.clone());
    Ok(entries)
}

fn present(spec: &Spec, selected: &[&Entry], total: usize) -> Result<Projection<'static>, String> {
    let bytes: usize = selected
        .iter()
        .map(|record| {
            spec.columns
                .iter()
                .map(|field| {
                    record.value(field).map_or(0, str::len)
                        + record.source.path.as_os_str().len()
                        + 64
                })
                .sum::<usize>()
        })
        .sum();
    if bytes > 1024 * 1024 {
        return Err("query output exceeds 1 MiB budget".into());
    }
    let mut blocks = Vec::new();
    if total == 0 {
        blocks.push(OrgBlock::Paragraph(vec!["No matches".into()]));
    }
    let mut group = None;
    let mut table = vec![spec
        .columns
        .iter()
        .map(|field| OrgText::from(field.as_str()))
        .collect()];
    for record in selected {
        if let Some(field) = &spec.group {
            let value = record.value(field).unwrap_or("");
            if group != Some(value) {
                if table.len() > 1 {
                    blocks.push(OrgBlock::Table(std::mem::replace(
                        &mut table,
                        vec![spec
                            .columns
                            .iter()
                            .map(|field| OrgText::from(field.as_str()))
                            .collect()],
                    )));
                }
                blocks.push(OrgBlock::Paragraph(
                    vec![format!("{field}: {value}").into()],
                ));
                group = Some(value);
            }
        }
        let row: Vec<OrgText> = spec
            .columns
            .iter()
            .map(|field| {
                if field == "@title" {
                    file_link(
                        &record.source.path,
                        Some(FileSpot::Line(source_line(&record.source, record.start))),
                        record.value(field),
                    )
                    .into()
                } else {
                    record.value(field).unwrap_or("").into()
                }
            })
            .collect();
        if spec.format == "table" {
            table.push(row);
        } else {
            let mut text = OrgText::default();
            for (index, cell) in row.into_iter().enumerate() {
                if index > 0 {
                    text = text.with(" | ");
                }
                text = text.with(cell);
            }
            blocks.push(OrgBlock::List(vec![text]));
        }
    }
    if spec.format == "table" && table.len() > 1 {
        blocks.push(OrgBlock::Table(table));
    }
    if total > selected.len() {
        blocks.push(OrgBlock::Paragraph(vec![format!(
            "Showing {} of {total} matches (truncated)",
            selected.len()
        )
        .into()]));
    }
    Ok(write_blocks(&blocks, selected.len() * 128))
}

pub(crate) struct OrgQueries;
impl QueryBlocks for OrgQueries {
    fn blocks(&self, text: &str, permit: &WorkerPermit) -> Result<Vec<Block>, String> {
        Ok(dynamic_blocks(text, permit)?
            .into_iter()
            .filter(|block| {
                block
                    .header
                    .split_whitespace()
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case("ov-query"))
            })
            .collect())
    }
}
impl QueryEntries for OrgQueries {
    fn entries(
        &self,
        permit: &WorkerPermit,
        source: Arc<Source>,
        files: bool,
        metadata: bool,
    ) -> Result<Vec<Entry>, String> {
        use crate::org_scan::LineKind;
        let dynamic = dynamic_blocks(source_text(&source), permit)?;
        let mut text = ov_text::sanitize_text(Cow::Borrowed(source_text(&source)))
            .into_owned()
            .into_bytes();
        for block in dynamic {
            for chunk in text[block.range].chunks_mut(65536) {
                permit.check()?;
                for byte in chunk {
                    if *byte != b'\n' && *byte != b'\r' {
                        *byte = b' ';
                    }
                }
            }
        }
        let text = String::from_utf8(text).map_err(|e| e.to_string())?;
        let mut found_content = false;
        let mut file = Entry {
            source: source.clone(),
            start: 0,
            range: 0..source_text(&source).len(),
            fields: BTreeMap::new(),
        };
        let mut entries: Vec<Entry> = Vec::new();
        let mut levels: Vec<(usize, usize)> = Vec::new();
        let mut meta_count = 0;
        let mut in_meta = true;
        let mut current = None;
        let mut hidden_level = None;
        for line in crate::org_scan::lines(&text) {
            if line.number % 256 == 0 {
                permit.check()?;
            }
            match line.kind {
                LineKind::Heading(heading) => {
                    while levels
                        .last()
                        .is_some_and(|(_, level)| *level >= heading.level)
                    {
                        let (index, _) = levels.pop().unwrap();
                        entries[index].range.end = line.offset;
                    }
                    let name = heading
                        .title
                        .strip_prefix("COMMENT ")
                        .unwrap_or(heading.title);
                    let is_meta = heading.level == 1 && name.eq_ignore_ascii_case("meta");
                    in_meta = metadata && is_meta;
                    if in_meta {
                        meta_count += 1;
                        if meta_count > 1 {
                            return Err(format!(
                                "{}: ambiguous file metadata",
                                source.path.display()
                            ));
                        }
                    }
                    if hidden_level.is_some_and(|level| heading.level <= level) {
                        hidden_level = None;
                    }
                    if hidden_level.is_none()
                        && (is_meta || crate::org_scan::is_comment_title(heading.title))
                    {
                        hidden_level = Some(heading.level);
                    }
                    current = None;
                    if hidden_level.is_some() {
                        continue;
                    }
                    if !found_content {
                        file.start = line.offset;
                        found_content = true;
                    }
                    let mut entry = Entry {
                        source: source.clone(),
                        start: line.offset,
                        range: line.offset..source_text(&source).len(),
                        fields: BTreeMap::new(),
                    };
                    entry.fields.insert("@title".into(), heading.title.into());
                    entry
                        .fields
                        .insert("@todo".into(), heading.keyword.unwrap_or("").into());
                    entry
                        .fields
                        .insert("@depth".into(), heading.level.to_string());
                    let tags = line
                        .text
                        .split_whitespace()
                        .last()
                        .filter(|tags| tags.starts_with(':') && tags.ends_with(':'))
                        .unwrap_or("");
                    entry.fields.insert(
                        "@tags".into(),
                        tags.split(':')
                            .filter(|tag| !tag.is_empty())
                            .collect::<Vec<_>>()
                            .join(" "),
                    );
                    entries.push(entry);
                    levels.push((entries.len() - 1, heading.level));
                    current = Some(entries.len() - 1);
                }
                LineKind::Property { key, value } => {
                    let fields = if in_meta {
                        Some(&mut file.fields)
                    } else {
                        current.map(|index| &mut entries[index].fields)
                    };
                    if let Some(fields) = fields {
                        if fields
                            .insert(key.to_ascii_uppercase(), value.into())
                            .is_some()
                        {
                            return Err(format!(
                                "{}: duplicate property {key}",
                                source.path.display()
                            ));
                        }
                    }
                }
                LineKind::Text if in_meta || entries.is_empty() => {
                    if let Some((key, value)) = line.text.split_once(':') {
                        if key.eq_ignore_ascii_case("#+TITLE") {
                            file.fields.insert("@title".into(), value.trim().into());
                        }
                    }
                }
                _ => {}
            }
        }
        file.fields.entry("@title".into()).or_insert_with(|| {
            source
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into()
        });
        let mut result = if files { vec![file] } else { entries };
        for entry in &mut result {
            entry
                .fields
                .insert("@path".into(), source.path.to_string_lossy().into());
            entry.fields.insert(
                "@line".into(),
                source_line(&source, entry.start).to_string(),
            );
        }
        Ok(result)
    }
}

/// Dynamic-block envelopes outside literal blocks. Stored result bodies are
/// consumed as a unit, even when they contain headings or literal markers.
fn dynamic_blocks(text: &str, permit: &WorkerPermit) -> Result<Vec<Block>, String> {
    let mut result = Vec::new();
    let mut base = 0;
    let mut line_base = 0;
    let mut scanner = crate::org_scan::structure(text);
    while let Some(line) = scanner.next() {
        permit.check()?;
        let trimmed = line.text.trim();
        if !matches!(line.kind, crate::org_scan::LineKind::Text)
            || !trimmed
                .get(..8)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("#+BEGIN:"))
        {
            continue;
        }
        let start = base + line.offset;
        let mut block = Block {
            range: start..text.len(),
            header: trimmed[8..].trim().to_owned(),
            line: line_base + line.number,
            error: None,
        };
        let body = text[start..]
            .find('\n')
            .map_or(text.len(), |end| start + end + 1);
        let mut offset = body;
        let mut closed = false;
        // Stored rows are inert: never let a heading, drawer or literal
        // marker in them change the outside scanner's state.
        for raw in text[body..].split_inclusive('\n') {
            permit.check()?;
            let line = raw.trim();
            offset += raw.len();
            if line
                .get(..8)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("#+BEGIN:"))
            {
                block.error = Some("nested dynamic block".into());
            }
            if line.eq_ignore_ascii_case("#+END:") {
                block.range.end = offset;
                closed = true;
                break;
            }
        }
        if !closed {
            block.error = Some("unclosed dynamic block".into());
        }
        line_base += text[base..block.range.end]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count();
        base = block.range.end;
        result.push(block);
        scanner = crate::org_scan::structure(&text[base..]);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn indexed(text: &str, files: bool, metadata: bool) -> Result<Vec<Entry>, String> {
        let path = PathBuf::from("/query/comments.org");
        let resource =
            crate::resource::ResourceData::from_file(text.as_bytes().to_vec(), None, &path);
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
}
