//! Canonical full-source structure. The reference provider supplies proven
//! Org grammar; consumers project these records without parsing a window again.

use crate::worker::WorkerPermit;
use std::ops::Range;

pub(crate) struct Heading {
    pub(crate) offset: usize,
    pub(crate) level: usize,
    pub(crate) end: usize,
    pub(crate) parent: Option<usize>,
    pub(crate) title_range: Range<usize>,
    pub(crate) title: String,
    pub(crate) title_links: Option<std::sync::Arc<[crate::render::TitleLink]>>,
    pub(crate) keyword: Option<String>,
    pub(crate) id: Option<String>,
    pub(crate) custom_id: Option<String>,
    pub(crate) metadata: bool,
}

pub(crate) struct SourceFacts {
    pub(crate) headings: Vec<Heading>,
    /// The TODO keywords the whole text declares, shared by its sections.
    pub(crate) todo: std::sync::Arc<crate::render::TodoKeywords>,
    properties: Vec<Property>,
    len: usize,
    card: Option<(usize, Option<usize>)>,
    base_directories: Vec<BaseDirectory>,
}
struct Property {
    offset: usize,
    owner: Option<usize>,
    kind: PropertyKind,
    drawer: usize,
    value: String,
}

/// Sparse declarations keep ordinary headings and properties at their original size.
struct BaseDirectory {
    owner: Option<usize>,
    directory: Result<std::path::PathBuf, String>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum PropertyKind {
    Id,
    CustomId,
    CardId,
    TodoState,
    BaseDirectory,
}

/// Immutable buffer facts from one proven metadata drawer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CardMetadata<'a> {
    pub(crate) id: &'a str,
    pub(crate) state: Option<&'a str>,
}

/// Worker copies poll between bounded UTF-8 chunks, including long labels.
pub(crate) fn copy_text(
    text: &str,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<String, String> {
    let mut output = String::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        check()?;
        let mut end = (at + 4096).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        output.push_str(&text[at..end]);
        at = end;
    }
    Ok(output)
}

fn finish_records(
    headings: &mut [Heading],
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    let mut parents: Vec<usize> = Vec::new();
    for index in 0..headings.len() {
        check()?;
        while parents
            .last()
            .is_some_and(|parent| headings[*parent].level >= headings[index].level)
        {
            check()?;
            let ended = parents.pop().unwrap();
            headings[ended].end = headings[index].offset;
        }
        let parent = parents.last().copied();
        headings[index].parent = parent;
        headings[index].metadata |= parent.is_some_and(|parent| headings[parent].metadata);
        parents.push(index);
    }
    Ok(())
}

/// Environment expansion belongs to cold source preparation, never selection.
fn prepare_directory(value: &str) -> Result<std::path::PathBuf, String> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err("Invalid BASE-DIRECTORY: expected a nonempty directory path".to_owned());
    }
    let value = value.trim();
    if let Some(relative) = value.strip_prefix("~/") {
        let home = std::env::var_os("HOME")
            .ok_or("Invalid BASE-DIRECTORY: cannot expand home directory")?;
        Ok(std::path::PathBuf::from(home).join(relative))
    } else {
        Ok(std::path::PathBuf::from(value))
    }
}

impl SourceFacts {
    #[cfg(test)]
    fn build(source: &str, permit: Option<&WorkerPermit>) -> Result<Self, String> {
        Self::build_with_literals(source, crate::document::LiteralView::NONE, permit)
    }

    pub(crate) fn build_with_literals(
        source: &str,
        literals: crate::document::LiteralView<'_>,
        permit: Option<&WorkerPermit>,
    ) -> Result<Self, String> {
        Self::build_checked(source, literals, || {
            permit.map_or(Ok(()), WorkerPermit::check)
        })
    }

    fn build_checked(
        source: &str,
        literals: crate::document::LiteralView<'_>,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        check()?;
        let todo = crate::render::TodoKeywords::scan_checked(source, &mut check)?;
        check()?;
        let mut headings: Vec<Heading> = Vec::new();
        let mut unproved = !literals.is_empty();
        let mut drawer_open = false;
        let mut drawer_proven = false;
        let mut drawer_start = 0;
        let mut properties = Vec::new();
        let mut drawer_properties = Vec::new();
        let mut scanner = crate::org_scan::structure(source);
        while let Some(line) = scanner.next_checked(&mut check)? {
            match line.kind {
                crate::org_scan::LineKind::Heading(scanned) => {
                    let parts = crate::org_scan::heading_parts_checked(
                        line.text,
                        scanned.level,
                        |word| Ok(todo.kind(word)),
                        &mut check,
                    )?;
                    if drawer_open {
                        unproved = true;
                    }
                    drawer_properties.clear();
                    drawer_open = false;
                    drawer_proven = false;
                    let raw_title = &line.text[parts.title.clone()];
                    let metadata = (scanned.level == 1 && raw_title == "meta")
                        || raw_title == "COMMENT"
                        || raw_title.starts_with("COMMENT ");
                    // Markup conversion reuses the existing title converter; its
                    // internal rendering remains cooperative-cancellation debt.
                    let (title, title_links) = if unproved {
                        (copy_text(raw_title, &mut check)?, None)
                    } else {
                        let (title, links) = crate::render::title_label_checked(
                            raw_title,
                            line.offset + parts.title.start,
                            literals,
                            &mut check,
                        )?;
                        (copy_text(&title, &mut check)?, links)
                    };
                    check()?;
                    let keyword = parts
                        .keyword
                        .map(|range| copy_text(&line.text[range], &mut check))
                        .transpose()?;
                    headings.push(Heading {
                        offset: line.offset,
                        level: scanned.level,
                        end: source.len(),
                        parent: None,
                        title_range: line.offset + parts.title.start..line.offset + parts.title.end,
                        title,
                        title_links,
                        keyword,
                        id: None,
                        custom_id: None,
                        metadata,
                    });
                }
                crate::org_scan::LineKind::DrawerBegin => {
                    drawer_open = true;
                    drawer_start = line.offset;
                    drawer_proven = !literals.overlaps(line.offset, line.offset + line.text.len());
                }
                crate::org_scan::LineKind::Property { key, value } => {
                    let kind = if key.eq_ignore_ascii_case("ID") {
                        PropertyKind::Id
                    } else if key.eq_ignore_ascii_case("CUSTOM_ID") {
                        PropertyKind::CustomId
                    } else if key.eq_ignore_ascii_case("CARD_ID") {
                        PropertyKind::CardId
                    } else if key.eq_ignore_ascii_case("BASE-DIRECTORY") {
                        PropertyKind::BaseDirectory
                    } else if key.eq_ignore_ascii_case("TODO_STATE") {
                        PropertyKind::TodoState
                    } else {
                        continue;
                    };
                    if drawer_proven && (!value.is_empty() || kind == PropertyKind::BaseDirectory) {
                        let key_start = key.as_ptr() as usize - source.as_ptr() as usize;
                        if literals.overlaps(key_start - 1, key_start + key.len() + 1) {
                            continue;
                        }
                        drawer_properties.push(Property {
                            offset: line.offset,
                            owner: headings.len().checked_sub(1),
                            kind,
                            drawer: drawer_start,
                            value: if kind == PropertyKind::TodoState {
                                ov_text::sanitize_label_owned(copy_text(value, &mut check)?)
                            } else {
                                copy_text(value, &mut check)?
                            },
                        });
                    }
                }
                crate::org_scan::LineKind::DrawerEnd => {
                    drawer_open = false;
                    if literals.overlaps(line.offset, line.offset + line.text.len()) {
                        drawer_properties.clear();
                    }
                    for property in drawer_properties.drain(..) {
                        check()?;
                        if let Some(owner) = property.owner {
                            let heading = &mut headings[owner];
                            if property.kind == PropertyKind::CustomId {
                                heading.custom_id = Some(copy_text(&property.value, &mut check)?);
                            } else if property.kind == PropertyKind::Id {
                                heading.id = Some(copy_text(&property.value, &mut check)?);
                            }
                        }
                        properties.push(property);
                    }
                }
                _ => {}
            }
        }
        if unproved || drawer_open {
            // A dangling structural delimiter is outside the proven scanner
            // provider. Reuse the existing reference parser for that source.
            check()?;
            let parsed = crate::render::visible_source_with_rules(
                source,
                &crate::folds::Folds::new(),
                true,
                crate::render::MarkupRules::Org,
                literals,
                Some(&todo),
            );
            check()?;
            let previous = headings;
            headings = Vec::with_capacity(parsed.headings.items.len());
            for heading in &parsed.headings.items {
                check()?;
                if literals.overlaps(heading.offset, heading.offset + heading.level + 1) {
                    continue;
                }
                let raw_title = parsed.headings.title(heading);
                let title_range = heading.title_range();
                let (display_title, title_links) = crate::render::title_label_checked(
                    raw_title,
                    title_range.start,
                    literals,
                    &mut check,
                )?;
                headings.push(Heading {
                    offset: heading.offset,
                    level: heading.level,
                    end: source.len(),
                    parent: None,
                    title_range,
                    title: copy_text(&display_title, &mut check)?,
                    title_links,
                    keyword: parsed.headings.keyword(heading, source).map(str::to_owned),
                    id: None,
                    custom_id: None,
                    metadata: (heading.level == 1 && raw_title == "meta")
                        || raw_title == "COMMENT"
                        || raw_title.starts_with("COMMENT "),
                });
            }
            let mut admitted = Vec::new();
            let mut drawer_index = 0;
            for mut property in properties {
                check()?;
                while let Some(drawer) = parsed.drawers.get(drawer_index) {
                    check()?;
                    if drawer.properties && drawer.end > property.offset {
                        break;
                    }
                    drawer_index += 1;
                }
                if !parsed.drawers.get(drawer_index).is_some_and(|drawer| {
                    drawer.start <= property.offset && property.offset < drawer.end
                }) {
                    continue;
                }
                if let Some(owner) = property.owner {
                    let Ok(mapped) = headings
                        .binary_search_by_key(&previous[owner].offset, |record| record.offset)
                    else {
                        // An omitted heading does not turn its properties into
                        // a genuine file-level drawer.
                        continue;
                    };
                    property.owner = Some(mapped);
                }
                if let Some(owner) = property.owner {
                    if property.kind == PropertyKind::CustomId {
                        headings[owner].custom_id = Some(copy_text(&property.value, &mut check)?);
                    } else if property.kind == PropertyKind::Id {
                        headings[owner].id = Some(copy_text(&property.value, &mut check)?);
                    }
                }
                admitted.push(property);
            }
            properties = admitted;
        }
        finish_records(&mut headings, &mut check)?;
        let mut base_directories = Vec::new();
        for property in &properties {
            check()?;
            if property.kind == PropertyKind::BaseDirectory {
                // Properties are in source order, hence owner order; duplicates
                // retain their order so lookup can select the final declaration.
                base_directories.push(BaseDirectory {
                    owner: property.owner,
                    directory: prepare_directory(&property.value),
                });
            }
        }
        check()?;
        let mut card = None;
        for (index, property) in properties.iter().enumerate() {
            check()?;
            let Some(owner) = property.owner else {
                continue;
            };
            let heading = &headings[owner];
            if property.kind != PropertyKind::CardId || heading.level != 1 {
                continue;
            }
            let title = &source[heading.title_range.clone()];
            if title != "meta" && title != "COMMENT meta" {
                continue;
            }
            let mut state_index = None;
            for (index, state) in properties.iter().enumerate() {
                check()?;
                if state.kind == PropertyKind::TodoState
                    && state.owner == property.owner
                    && state.drawer == property.drawer
                {
                    state_index = Some(index);
                    break;
                }
            }
            card = Some((index, state_index));
            break;
        }
        Ok(Self {
            headings,
            base_directories,
            todo: std::sync::Arc::new(todo.into_owned()),
            properties,
            len: source.len(),
            card,
        })
    }
    /// Canonical heading facts in a section; visibility does not delete facts.
    pub(crate) fn headings_in_range(
        &self,
        scope: Range<usize>,
        show_metadata: bool,
    ) -> impl Iterator<Item = &Heading> + Clone {
        let first = self
            .headings
            .partition_point(|heading| heading.offset < scope.start);
        let end = self
            .headings
            .partition_point(|heading| heading.offset < scope.end);
        self.headings[first..end]
            .iter()
            .filter(move |heading| show_metadata || !heading.metadata)
    }

    /// Inherited authored directories are independent of physical source origins.
    /// Parent indexes avoid rescanning source text on link selection.
    pub(crate) fn link_base(
        &self,
        offset: usize,
        fallback: &std::path::Path,
    ) -> Result<Option<std::path::PathBuf>, String> {
        if offset > self.len {
            return Err("Link position is outside its prepared document".to_owned());
        }
        if self.base_directories.is_empty() {
            return Ok(None);
        }
        let mut declarations = Vec::new();
        let mut owner = self
            .headings
            .partition_point(|heading| heading.offset <= offset)
            .checked_sub(1);
        while let Some(index) = owner {
            let heading = &self.headings[index];
            if let Some(directory) = self.declared_base(Some(index)) {
                declarations.push(directory);
            }
            owner = heading.parent;
        }
        if let Some(directory) = self.declared_base(None) {
            declarations.push(directory);
        }
        if declarations.is_empty() {
            return Ok(None);
        }
        let mut directory = fallback.to_owned();
        for value in declarations.into_iter().rev() {
            let value = value.as_ref().map_err(Clone::clone)?;
            directory = crate::file_link::normalize_path(&directory.join(value));
        }
        if !directory.is_absolute() {
            return Err(
                "BASE-DIRECTORY requires a captured absolute resource directory".to_owned(),
            );
        }
        Ok(Some(directory))
    }

    fn declared_base(&self, owner: Option<usize>) -> Option<&Result<std::path::PathBuf, String>> {
        let index = self
            .base_directories
            .partition_point(|declaration| declaration.owner <= owner)
            .checked_sub(1)?;
        let declaration = &self.base_directories[index];
        (declaration.owner == owner).then_some(&declaration.directory)
    }

    pub(crate) fn card_metadata(&self) -> Option<CardMetadata<'_>> {
        let (id, state) = self.card?;
        Some(CardMetadata {
            id: &self.properties[id].value,
            state: state.map(|state| self.properties[state].value.as_str()),
        })
    }

    pub(crate) fn property_section(
        &self,
        wanted: &str,
        custom: bool,
        scope: Range<usize>,
    ) -> Result<Option<(Range<usize>, bool)>, String> {
        let mut selected = None;
        for property in &self.properties {
            if property.kind
                != if custom {
                    PropertyKind::CustomId
                } else {
                    PropertyKind::Id
                }
                || property.value != wanted
            {
                continue;
            }
            let (range, heading) = property.owner.map_or((0..self.len, false), |owner| {
                let heading = &self.headings[owner];
                (heading.offset..heading.end, true)
            });
            if range.start < scope.start || range.start >= scope.end {
                continue;
            }
            if selected.is_some() {
                return Err(format!("Org ID {wanted:?} occurs more than once"));
            }
            selected = Some((range, heading));
        }
        Ok(selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_directory_sparse_lookup_keeps_last_declaration_per_owner() {
        let source = ":PROPERTIES:\n:BASE-DIRECTORY: /wrong-file\n:BASE-DIRECTORY: /file\n:END:\n* Parent\n:PROPERTIES:\n:BASE-DIRECTORY: wrong-parent\n:BASE-DIRECTORY: parent\n:END:\n** Child\n:PROPERTIES:\n:BASE-DIRECTORY: wrong-child\n:BASE-DIRECTORY: ../child\n:END:\nChild body\n* Sibling\nSibling body\n";
        let facts = SourceFacts::build(source, None).unwrap();
        assert_eq!(
            facts
                .link_base(
                    source.find("Child body").unwrap(),
                    std::path::Path::new("/fallback")
                )
                .unwrap(),
            Some("/file/child".into())
        );
        assert_eq!(
            facts
                .link_base(
                    source.find("Sibling body").unwrap(),
                    std::path::Path::new("/fallback")
                )
                .unwrap(),
            Some("/file".into())
        );
        let absent = SourceFacts::build(
            "* Ordinary\n:PROPERTIES:\n:ID: example\n:END:\nbody\n",
            None,
        )
        .unwrap();
        assert!(absent.base_directories.is_empty());
        assert_eq!(
            absent
                .link_base(0, std::path::Path::new("relative"))
                .unwrap(),
            None
        );
    }

    #[test]
    fn base_directory_home_expansion_is_retained_in_cold_facts() {
        let source = "* Node\n:PROPERTIES:\n:BASE-DIRECTORY: ~/notes\n:END:\n";
        let facts = SourceFacts::build(source, None).unwrap();
        let captured = facts.declared_base(Some(0)).unwrap();
        match std::env::var_os("HOME") {
            Some(home) => {
                assert_eq!(
                    captured.as_ref().unwrap(),
                    &std::path::PathBuf::from(home).join("notes")
                );
                assert_eq!(
                    facts
                        .link_base(source.len(), std::path::Path::new("/fallback"))
                        .unwrap(),
                    Some(crate::file_link::normalize_path(captured.as_ref().unwrap()))
                );
            }
            None => {
                assert!(captured.is_err());
                assert!(facts
                    .link_base(source.len(), std::path::Path::new("/fallback"))
                    .is_err());
            }
        }
    }

    #[test]
    fn header_links_respect_literal_title_bytes_and_keep_explicit_generated_links() {
        let source = "* Prefix :: [[file:fake.org][fake]] [[file:real.org][real]]\n";
        let start = source.find("[[file:fake").unwrap();
        let end = source.find(" [[file:real").unwrap();
        let literals = crate::document::Literals::new(vec![
            crate::document::LiteralSpan {
                start: 2,
                end: start,
                kind: crate::document::LiteralKind::Text,
            },
            crate::document::LiteralSpan {
                start,
                end,
                kind: crate::document::LiteralKind::Text,
            },
        ]);
        let facts =
            SourceFacts::build_with_literals(source, literals.view(0..source.len()), None).unwrap();
        let heading = &facts.headings[0];
        let links = heading.title_links.as_ref().unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].target, "file:real.org");
        assert_eq!(&heading.title[links[0].plain.clone()], "real");
        assert_eq!(
            &source[links[0].offset..links[0].offset + links[0].target.len()],
            "file:real.org"
        );
    }

    #[test]
    fn card_metadata_requires_its_own_proven_meta_drawer() {
        for heading in ["meta", "COMMENT meta"] {
            let text = format!("#+title: Review\n* {heading}\n:PROPERTIES:\n:CARD_ID: C483\n:TODO_STATE: WAITING\n:END:\n* Body\n");
            let facts = SourceFacts::build(&text, None).unwrap();
            assert_eq!(
                facts.card_metadata(),
                Some(CardMetadata {
                    id: "C483",
                    state: Some("WAITING")
                })
            );
            let state = text.find(":TODO_STATE:").unwrap();
            let literal = crate::document::Literals::new(vec![crate::document::LiteralSpan {
                start: state,
                end: state + ":TODO_STATE:".len(),
                kind: crate::document::LiteralKind::Text,
            }]);
            let facts =
                SourceFacts::build_with_literals(&text, literal.view(0..text.len()), None).unwrap();
            assert_eq!(facts.card_metadata().unwrap().state, None);
        }
        for text in [
            "* Other\n:PROPERTIES:\n:CARD_ID: C483\n:TODO_STATE: DONE\n:END:\n",
            "** meta\n:PROPERTIES:\n:CARD_ID: C483\n:END:\n",
            "* COMMENT other\n:PROPERTIES:\n:CARD_ID: C483\n:END:\n",
            "* meta\n:PROPERTIES:\n:TODO_STATE: DONE\n:END:\n* Other\n:PROPERTIES:\n:CARD_ID: C483\n:END:\n",
            "* meta\n:PROPERTIES:\n:CARD_ID: C483\n:TODO_STATE: DONE\n* Other\n",
        ] {
            assert!(SourceFacts::build(text, None).unwrap().card_metadata().is_none(), "{text}");
        }
    }

    #[test]
    fn full_source_records_keep_hidden_descendants_and_properties() {
        let source = "#+TODO: NEXT | FINISHED\n* NEXT [#A] λ title :tag:\n:PROPERTIES:\n:ID: visible\n:CUSTOM_ID: local\n:END:\n** FINISHED child\n* COMMENT secret\n:PROPERTIES:\n:ID: hidden\n:END:\n** secret child\n* meta\n** bookkeeping\n";
        let facts = SourceFacts::build(source, None).unwrap();
        assert_eq!(facts.headings.len(), 6);
        let first = &facts.headings[0];
        assert_eq!(&source[first.title_range.clone()], "λ title");
        assert_eq!(first.keyword.as_deref(), Some("NEXT"));
        assert_eq!(facts.todo.kind("NEXT"), Some(false));
        assert_eq!(first.id.as_deref(), Some("visible"));
        assert_eq!(first.custom_id.as_deref(), Some("local"));
        assert_eq!(facts.headings[1].parent, Some(0));
        assert_eq!(facts.todo.kind("FINISHED"), Some(true));
        assert!(facts.headings[2..].iter().all(|heading| heading.metadata));
        assert_eq!(facts.headings[2].id.as_deref(), Some("hidden"));
    }

    #[test]
    fn scanner_provider_agrees_with_reference_heading_records() {
        for source in [
            "* TODO\n* [#A] λ title :tag:\n** DONE final\n",
            "#+TODO: NEXT(n) WAIT | FINISHED\n* NEXT [#λ] text :tag: :other:\n* FINISHED\n",
            "*\tTab heading\n**  Empty :tag:\n* COMMENT hidden\n** Descendant\n",
            "#+begin_src org\n* Block terminates here\n#+end_src\n* End\n",
            "* Parent\n:PROPERTIES:\n:ID: p\n:END:\n*** skipped level\n** Sibling\n",
        ] {
            let facts = SourceFacts::build(source, None).unwrap();
            let reference =
                crate::render::visible_source(source, &crate::folds::Folds::new(), true);
            assert_eq!(
                facts.headings.len(),
                reference.headings.items.len(),
                "{source:?}"
            );
            for (record, heading) in facts.headings.iter().zip(&reference.headings.items) {
                assert_eq!(record.offset, heading.offset, "{source:?}");
                assert_eq!(record.level, heading.level);
                if !reference.headings.title(heading).is_empty() {
                    assert_eq!(record.title_range, heading.title_range(), "{source:?}");
                }
                assert_eq!(
                    record.title,
                    crate::render::plain_title_text(reference.headings.title(heading))
                );
                assert_eq!(
                    record.keyword.as_deref(),
                    reference.headings.keyword(heading, source)
                );
            }
        }
    }

    #[test]
    fn property_lookup_keeps_file_scope_duplicates_and_custom_ids() {
        let source = ":PROPERTIES:\n:ID: file-node\n:END:\n* First\n:PROPERTIES:\n:ID: duplicate\n:CUSTOM_ID: local\n:END:\n** Child\n* Last\n:PROPERTIES:\n:ID: duplicate\n:END:\n";
        let facts = SourceFacts::build(source, None).unwrap();
        let scope = 0..source.len();
        assert_eq!(
            facts
                .property_section("file-node", false, scope.clone())
                .unwrap(),
            Some((scope.clone(), false))
        );
        assert_eq!(
            facts
                .property_section("local", true, scope.clone())
                .unwrap(),
            Some((
                source.find("* First").unwrap()..source.find("* Last").unwrap(),
                true
            ))
        );
        assert!(facts
            .property_section("duplicate", false, scope)
            .unwrap_err()
            .contains("more than once"));
        let unclosed = "* Heading\n:PROPERTIES:\n:ID: unproved\n* Next\n";
        assert!(SourceFacts::build(unclosed, None)
            .unwrap()
            .property_section("unproved", false, 0..unclosed.len())
            .unwrap()
            .is_none());
    }

    #[test]
    fn literal_syntax_cannot_create_or_reassign_properties() {
        let source = ":PROPERTIES:\n:ID: file\n:END:\n* Fake\n:PROPERTIES:\n:ID: fake\n:END:\n* Real\n:PROPERTIES:\n:ID: hidden-key\n:CUSTOM_ID: real\n:END:\n* Other\n:PROPERTIES:\n:ID: hidden-drawer\n:END:\n";
        let spans = ["* Fake", ":ID: hidden-key", ":PROPERTIES:"];
        let mut ranges = Vec::new();
        for (index, needle) in spans.iter().enumerate() {
            let start = if index == 2 {
                source.rfind(needle).unwrap()
            } else {
                source.find(needle).unwrap()
            };
            ranges.push(crate::document::LiteralSpan {
                start,
                end: start + needle.len(),
                kind: crate::document::LiteralKind::Text,
            });
        }
        ranges.sort_by_key(|span| span.start);
        let literals = crate::document::Literals::new(ranges);
        let facts =
            SourceFacts::build_with_literals(source, literals.view(0..source.len()), None).unwrap();
        assert_eq!(
            facts
                .property_section("file", false, 0..source.len())
                .unwrap(),
            Some((0..source.len(), false))
        );
        for id in ["fake", "hidden-key", "hidden-drawer"] {
            assert!(
                facts
                    .property_section(id, false, 0..source.len())
                    .unwrap()
                    .is_none(),
                "{id}"
            );
        }
        let real = facts
            .headings
            .iter()
            .find(|heading| heading.title == "Real")
            .unwrap();
        assert!(real.id.is_none());
        assert_eq!(real.custom_id.as_deref(), Some("real"));
        assert!(
            facts
                .property_section("real", true, 0..source.len())
                .unwrap()
                .unwrap()
                .1
        );
    }

    #[test]
    fn long_line_scan_and_copy_stop_on_cancellation() {
        let line = "λ".repeat(100_000);
        let mut checks = 0;
        let mut scanner = crate::org_scan::structure(&line);
        let result = scanner.next_checked(&mut || {
            checks += 1;
            if checks == 4 {
                Err("cancelled".into())
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(error) if error == "cancelled"));
        assert_eq!(checks, 4);
        checks = 0;
        let result = copy_text(&line, &mut || {
            checks += 1;
            if checks == 4 {
                Err("cancelled".into())
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(error) if error == "cancelled"));
        assert_eq!(checks, 4);
    }

    #[test]
    fn cancellation_stops_new_record_traversal_without_partial_facts() {
        let source = "* Heading\n".repeat(500);
        let mut visits = 0;
        let result =
            SourceFacts::build_checked(&source, crate::document::LiteralView::NONE, || {
                visits += 1;
                if visits == 8 {
                    Err("cancelled".into())
                } else {
                    Ok(())
                }
            });
        assert!(matches!(result, Err(error) if error == "cancelled"));
        assert_eq!(visits, 8);
    }
}
