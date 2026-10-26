//! Canonical full-source structure. The reference provider supplies proven
//! Org grammar; consumers project these records without parsing a window again.

use crate::worker::WorkerPermit;
use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) struct Heading {
    pub(crate) offset: usize,
    pub(crate) level: usize,
    pub(crate) end: usize,
    pub(crate) parent: Option<usize>,
    pub(crate) title_range: Range<usize>,
    pub(crate) title: String,
    /// The title's main part, which the outline tree and heading search
    /// show; `None` when the whole title is its main part.
    pub(crate) main: Option<MainTitle>,
    pub(crate) title_links: Option<std::sync::Arc<[crate::render::TitleLink]>>,
    pub(crate) keyword: Option<String>,
    pub(crate) id: Option<String>,
    pub(crate) custom_id: Option<String>,
    pub(crate) metadata: bool,
}

/// A heading title's main part ([`crate::org_scan::heading_main_part`]):
/// the source offset where it ends and its display label.
pub(crate) struct MainTitle {
    pub(crate) end: usize,
    pub(crate) label: String,
}

impl Heading {
    /// The source range the outline tree leaves out of this heading's line:
    /// the title after its main part, so keyword, priority and tags stay.
    pub(crate) fn title_cut(&self) -> Option<Range<usize>> {
        self.main
            .as_ref()
            .map(|main| main.end..self.title_range.end)
    }
}

/// The main part of the raw heading title `raw` at source offset `base`,
/// with its display label rendered as the whole title's is.
pub(crate) fn main_title(
    raw: &str,
    base: usize,
    literals: crate::document::LiteralView<'_>,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<Option<MainTitle>, String> {
    let literal = |range: Range<usize>| literals.overlaps(base + range.start, base + range.end);
    let Some(len) = crate::org_scan::heading_main_part(raw, literal, check)? else {
        return Ok(None);
    };
    let (label, _) = crate::render::title_label_checked(&raw[..len], base, literals, check)?;
    Ok(Some(MainTitle {
        end: base + len,
        label: copy_text(&label, check)?,
    }))
}

pub(crate) struct SourceFacts {
    pub(crate) headings: Vec<Heading>,
    /// The TODO keywords the whole text declares, shared by its sections.
    pub(crate) todo: std::sync::Arc<crate::render::TodoKeywords>,
    properties: Vec<Property>,
    len: usize,
    card: Option<CardProperties>,
    base_directories: Vec<BaseDirectory>,
}
struct Property {
    offset: usize,
    owner: Option<usize>,
    kind: PropertyKind,
    drawer: usize,
    value: String,
}

/// Immutable effective directory or authored error; cloning only retains its owner.
pub(crate) type LinkBase = Result<Option<Arc<crate::file_link::LinkDirectory>>, Arc<str>>;

/// Temporary cold keys own authored path bytes only; effective recipes share parents.
type DirectoryRecipes =
    std::collections::HashMap<(Option<usize>, PathBuf), Arc<crate::file_link::LinkDirectory>>;

fn intern_directory(
    parent: Option<Arc<crate::file_link::LinkDirectory>>,
    value: PathBuf,
    recipes: &mut DirectoryRecipes,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<Arc<crate::file_link::LinkDirectory>, String> {
    check()?;
    let key = (
        parent.as_ref().map(|parent| Arc::as_ptr(parent) as usize),
        value.clone(),
    );
    let result = recipes
        .entry(key)
        .or_insert_with(|| match parent {
            Some(parent) => crate::file_link::LinkDirectory::child(parent, value),
            None => crate::file_link::LinkDirectory::root(value),
        })
        .clone();
    check()?;
    Ok(result)
}

/// Disjoint effective scopes keep ordinary headings and properties unchanged.
struct BaseDirectory {
    range: Range<usize>,
    directory: LinkBase,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum PropertyKind {
    Id,
    CustomId,
    CardId,
    TodoState,
    Groups,
    DependsOn,
    BaseDirectory,
}

/// Property indexes of the proven meta drawer.
#[derive(Clone, Copy)]
struct CardProperties {
    id: usize,
    state: Option<usize>,
    groups: Option<usize>,
    depends_on: Option<usize>,
}

/// Immutable buffer facts from one proven metadata drawer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CardMetadata<'a> {
    pub(crate) id: &'a str,
    pub(crate) state: Option<&'a str>,
    /// Raw `:GROUPS:` value; see [`card_ids`].
    pub(crate) groups: Option<&'a str>,
    /// Raw `:DEPENDS_ON:` value; see [`card_ids`].
    pub(crate) depends_on: Option<&'a str>,
}

/// The card IDs in a `:GROUPS:` or `:DEPENDS_ON:` value: whitespace or comma
/// separated, in order. A word that is not a card ID (`C` and digits, which
/// also keeps path separators out of the link target) is skipped.
pub(crate) fn card_ids(value: &str) -> impl Iterator<Item = &str> {
    value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|word| {
            word.strip_prefix('C').is_some_and(|digits| {
                !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
            })
        })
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

/// Directory validation and expansion belong to canonical cold preparation.
fn prepare_directory(
    value: &str,
    home: Option<&std::ffi::OsStr>,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<Result<PathBuf, Arc<str>>, String> {
    let mut first = None;
    let mut end = 0;
    let mut checked = 0;
    for (byte, ch) in value.char_indices() {
        if byte >= checked {
            check()?;
            checked = byte.saturating_add(4096);
        }
        if ch.is_control() {
            return Ok(Err(
                "Invalid BASE-DIRECTORY: expected a nonempty directory path".into(),
            ));
        }
        if !ch.is_whitespace() {
            first.get_or_insert(byte);
            end = byte + ch.len_utf8();
        }
    }
    let Some(first) = first else {
        return Ok(Err(
            "Invalid BASE-DIRECTORY: expected a nonempty directory path".into(),
        ));
    };
    let value = &value[first..end];
    if let Some(relative) = value.strip_prefix("~/") {
        let Some(home) = home else {
            return Ok(Err(
                "Invalid BASE-DIRECTORY: cannot expand home directory".into()
            ));
        };
        check()?;
        Ok(Ok(PathBuf::from(home).join(copy_text(relative, check)?)))
    } else {
        Ok(Ok(PathBuf::from(copy_text(value, check)?)))
    }
}

/// A declaration's origin chooses its own fallback, independently of a later link.
fn declaration_directory<'a>(
    origin: Option<&'a super::origins::Origin>,
    fallback: &'a Path,
) -> &'a Path {
    let Some(origin) = origin else {
        return fallback;
    };
    let resource = &origin.source.resource;
    resource.origin.as_ref().map_or_else(
        || {
            resource.navigation.as_ref().map_or_else(
                || origin.source.path.parent().unwrap_or(Path::new(".")),
                |navigation| navigation.directory.as_path(),
            )
        },
        |descriptor| descriptor.cwd.as_path(),
    )
}

fn prepare_bases(
    properties: &[Property],
    headings: &[Heading],
    len: usize,
    origins: &super::origins::Origins,
    fallback: &Path,
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<Vec<BaseDirectory>, String> {
    let mut declarations: Vec<&Property> = Vec::new();
    for property in properties {
        check()?;
        if property.kind != PropertyKind::BaseDirectory {
            continue;
        }
        if declarations
            .last()
            .is_some_and(|previous| previous.owner == property.owner)
        {
            *declarations.last_mut().expect("previous declaration") = property;
        } else {
            declarations.push(property);
        }
    }
    if declarations.is_empty() {
        return Ok(Vec::new());
    }
    let home = crate::paths::home_dir();
    // Each immutable source context contributes at most one captured fallback.
    let mut contexts = std::collections::HashMap::new();
    let mut recipes = DirectoryRecipes::new();
    let mut active: Vec<(usize, LinkBase)> = Vec::new();
    let mut output = Vec::with_capacity(declarations.len().saturating_mul(2));
    let mut cursor = 0;
    let emit = |output: &mut Vec<BaseDirectory>, start, end, base: &LinkBase| {
        if start < end {
            output.push(BaseDirectory {
                range: start..end,
                directory: base.clone(),
            });
        }
    };
    for declaration in declarations {
        check()?;
        let (start, end) = declaration
            .owner
            .map_or((0, len.saturating_add(1)), |owner| {
                let heading = &headings[owner];
                (
                    heading.offset,
                    if heading.end == len {
                        len.saturating_add(1)
                    } else {
                        heading.end
                    },
                )
            });
        while active.last().is_some_and(|(end, _)| *end <= start) {
            check()?;
            let (end, base) = active.pop().expect("active declaration");
            emit(&mut output, cursor, end, &base);
            cursor = end;
        }
        if let Some((_, base)) = active.last() {
            emit(&mut output, cursor, start, base);
        }
        cursor = start;
        let value = prepare_directory(
            &declaration.value,
            home.as_deref().map(Path::as_os_str),
            check,
        )?;
        let base = match value {
            Err(error) => Err(error),
            Ok(value) => {
                // Absolute declarations reset inheritance, including ancestor errors.
                let inherited = if value.is_absolute() {
                    Ok(None)
                } else {
                    active.last().map_or(Ok(None), |(_, base)| base.clone())
                };
                match inherited {
                    Err(error) => Err(error),
                    Ok(parent) => {
                        if value.is_absolute() {
                            Ok(Some(intern_directory(None, value, &mut recipes, check)?))
                        } else if let Some(parent) = parent {
                            Ok(Some(intern_directory(
                                Some(parent),
                                value,
                                &mut recipes,
                                check,
                            )?))
                        } else {
                            let origin = origins.resolve(declaration.offset);
                            let directory = declaration_directory(origin.as_ref(), fallback);
                            if !directory.is_absolute() {
                                Err("BASE-DIRECTORY requires a captured absolute resource directory".into())
                            } else {
                                let key = origin
                                    .as_ref()
                                    .map_or(0, |origin| Arc::as_ptr(&origin.source) as usize);
                                check()?;
                                let context = if let Some(context) = contexts.get(&key) {
                                    Arc::clone(context)
                                } else {
                                    let context = intern_directory(
                                        None,
                                        directory.to_owned(),
                                        &mut recipes,
                                        check,
                                    )?;
                                    contexts.insert(key, context.clone());
                                    context
                                };
                                Ok(Some(intern_directory(
                                    Some(context),
                                    value,
                                    &mut recipes,
                                    check,
                                )?))
                            }
                        }
                    }
                }
            }
        };
        active.push((end, base));
    }
    while let Some((end, base)) = active.pop() {
        check()?;
        emit(&mut output, cursor, end, &base);
        cursor = end;
    }
    Ok(output)
}

impl SourceFacts {
    #[cfg(test)]
    fn build(source: &str, permit: Option<&WorkerPermit>) -> Result<Self, String> {
        Self::build_with_literals(source, crate::document::LiteralView::NONE, permit)
    }

    #[cfg(test)]
    pub(crate) fn build_with_literals(
        source: &str,
        literals: crate::document::LiteralView<'_>,
        permit: Option<&WorkerPermit>,
    ) -> Result<Self, String> {
        Self::build_checked(source, literals, || {
            permit.map_or(Ok(()), WorkerPermit::check)
        })
    }

    #[cfg(test)]
    fn build_checked(
        source: &str,
        literals: crate::document::LiteralView<'_>,
        check: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        Self::build_context_checked(
            source,
            literals,
            &super::origins::Origins::default(),
            Path::new("/fallback"),
            check,
        )
    }

    pub(crate) fn build_with_context(
        source: &str,
        literals: crate::document::LiteralView<'_>,
        origins: &super::origins::Origins,
        fallback: &Path,
        permit: Option<&WorkerPermit>,
    ) -> Result<Self, String> {
        Self::build_context_checked(source, literals, origins, fallback, || {
            permit.map_or(Ok(()), WorkerPermit::check)
        })
    }

    fn build_context_checked(
        source: &str,
        literals: crate::document::LiteralView<'_>,
        origins: &super::origins::Origins,
        fallback: &Path,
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
                        || crate::org_scan::is_comment_title(raw_title);
                    // Markup conversion reuses the existing title converter; its
                    // internal rendering remains cooperative-cancellation debt.
                    // Unproved headings are rebuilt by the reference parser below.
                    let (title, title_links, main) = if unproved {
                        (copy_text(raw_title, &mut check)?, None, None)
                    } else {
                        let base = line.offset + parts.title.start;
                        let (title, links) = crate::render::title_label_checked(
                            raw_title, base, literals, &mut check,
                        )?;
                        (
                            copy_text(&title, &mut check)?,
                            links,
                            main_title(raw_title, base, literals, &mut check)?,
                        )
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
                        main,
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
                    } else if key.eq_ignore_ascii_case("GROUPS") {
                        PropertyKind::Groups
                    } else if key.eq_ignore_ascii_case("DEPENDS_ON") {
                        PropertyKind::DependsOn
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
                let main = main_title(raw_title, title_range.start, literals, &mut check)?;
                headings.push(Heading {
                    offset: heading.offset,
                    level: heading.level,
                    end: source.len(),
                    parent: None,
                    title_range,
                    title: copy_text(&display_title, &mut check)?,
                    main,
                    title_links,
                    keyword: parsed.headings.keyword(heading, source).map(str::to_owned),
                    id: None,
                    custom_id: None,
                    metadata: (heading.level == 1 && raw_title == "meta")
                        || crate::org_scan::is_comment_title(raw_title),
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
        let base_directories = prepare_bases(
            &properties,
            &headings,
            source.len(),
            origins,
            fallback,
            &mut check,
        )?;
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
            let mut found = CardProperties {
                id: index,
                state: None,
                groups: None,
                depends_on: None,
            };
            for (index, other) in properties.iter().enumerate() {
                check()?;
                if other.owner != property.owner || other.drawer != property.drawer {
                    continue;
                }
                let slot = match other.kind {
                    PropertyKind::TodoState => &mut found.state,
                    PropertyKind::Groups => &mut found.groups,
                    PropertyKind::DependsOn => &mut found.depends_on,
                    _ => continue,
                };
                slot.get_or_insert(index);
            }
            card = Some(found);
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

    /// Query immutable disjoint scopes without traversing headings or joining paths.
    pub(crate) fn link_base(&self, offset: usize) -> LinkBase {
        if offset > self.len {
            return Err("Link position is outside its prepared document".into());
        }
        let Some(index) = self
            .base_directories
            .partition_point(|base| base.range.start <= offset)
            .checked_sub(1)
        else {
            return Ok(None);
        };
        let base = &self.base_directories[index];
        if base.range.contains(&offset) {
            base.directory.clone()
        } else {
            Ok(None)
        }
    }

    pub(crate) fn card_metadata(&self) -> Option<CardMetadata<'_>> {
        let card = self.card?;
        let value = |index: Option<usize>| index.map(|index| self.properties[index].value.as_str());
        Some(CardMetadata {
            id: &self.properties[card.id].value,
            state: value(card.state),
            groups: value(card.groups),
            depends_on: value(card.depends_on),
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

    fn resolved_base(facts: &SourceFacts, offset: usize) -> Result<Option<PathBuf>, String> {
        facts
            .link_base(offset)
            .map_err(|error| error.to_string())?
            .map(|base| base.resolve(&WorkerPermit::for_test()))
            .transpose()
    }

    #[test]
    fn canonical_comment_classification_agrees_in_both_providers() {
        let source =
            "* COMMENT\n** Hidden\n* COMMENT label\n** Also hidden\n* Visible\nLiteral body\n";
        let literal_start = source.find("Literal body").unwrap();
        let literals = crate::document::Literals::new(vec![crate::document::LiteralSpan {
            start: literal_start,
            end: source.len(),
            kind: crate::document::LiteralKind::Text,
        }]);
        for facts in [
            SourceFacts::build(source, None).unwrap(),
            SourceFacts::build_with_literals(source, literals.view(0..source.len()), None).unwrap(),
        ] {
            assert_eq!(
                facts
                    .headings
                    .iter()
                    .map(|heading| heading.metadata)
                    .collect::<Vec<_>>(),
                [true, true, true, true, false]
            );
        }
    }

    #[test]
    fn base_directory_sparse_lookup_keeps_last_declaration_per_owner() {
        let source = ":PROPERTIES:\n:BASE-DIRECTORY: /wrong-file\n:BASE-DIRECTORY: /file\n:END:\n* Parent\n:PROPERTIES:\n:BASE-DIRECTORY: wrong-parent\n:BASE-DIRECTORY: parent\n:END:\n** Child\n:PROPERTIES:\n:BASE-DIRECTORY: wrong-child\n:BASE-DIRECTORY: ../child\n:END:\nChild body\n* Sibling\nSibling body\n";
        let facts = SourceFacts::build(source, None).unwrap();
        assert_eq!(
            resolved_base(&facts, source.find("Child body").unwrap()).unwrap(),
            Some("/file/child".into())
        );
        assert_eq!(
            resolved_base(&facts, source.find("Sibling body").unwrap()).unwrap(),
            Some("/file".into())
        );
        let absent = SourceFacts::build(
            "* Ordinary\n:PROPERTIES:\n:ID: example\n:END:\nbody\n",
            None,
        )
        .unwrap();
        assert!(absent.base_directories.is_empty());
        assert_eq!(resolved_base(&absent, 0).unwrap(), None);
    }

    #[test]
    fn identical_authored_recipes_share_prepared_identity() {
        let source = "* First\n:PROPERTIES:\n:BASE-DIRECTORY: /shared\n:END:\nFirst body\n** Left\n:PROPERTIES:\n:BASE-DIRECTORY: child\n:END:\nLeft body\n** Right\n:PROPERTIES:\n:BASE-DIRECTORY: child\n:END:\nRight body\n* Second\n:PROPERTIES:\n:BASE-DIRECTORY: /shared\n:END:\nSecond body\n";
        let facts = SourceFacts::build(source, None).unwrap();
        let at = |label| {
            facts
                .link_base(source.find(label).unwrap())
                .unwrap()
                .unwrap()
        };
        assert!(Arc::ptr_eq(&at("First body"), &at("Second body")));
        assert!(Arc::ptr_eq(&at("Left body"), &at("Right body")));
    }

    #[test]
    fn absolute_child_resets_invalid_parent_and_relative_child_keeps_error() {
        let source = "* Parent\n:PROPERTIES:\n:BASE-DIRECTORY:\n:END:\n** Relative\n:PROPERTIES:\n:BASE-DIRECTORY: child\n:END:\nRelative body\n** Absolute\n:PROPERTIES:\n:BASE-DIRECTORY: /valid\n:END:\nAbsolute body\n* Sibling\nSibling body\n";
        let facts = SourceFacts::build(source, None).unwrap();
        assert!(resolved_base(&facts, source.find("Relative body").unwrap()).is_err());
        assert_eq!(
            resolved_base(&facts, source.find("Absolute body").unwrap()).unwrap(),
            Some("/valid".into())
        );
        assert_eq!(
            resolved_base(&facts, source.find("Sibling body").unwrap()).unwrap(),
            None
        );
    }

    #[test]
    fn base_directory_home_expansion_is_retained_in_cold_facts() {
        let source = "* Node\n:PROPERTIES:\n:BASE-DIRECTORY: ~/notes\n:END:\n";
        let facts = SourceFacts::build(source, None).unwrap();
        match std::env::var_os("HOME") {
            Some(home) => assert_eq!(
                resolved_base(&facts, source.len()).unwrap(),
                Some(crate::file_link::normalize_path(
                    &PathBuf::from(home).join("notes")
                ))
            ),
            None => assert!(resolved_base(&facts, source.len()).is_err()),
        }
    }

    #[test]
    fn deep_base_lookup_allocates_nothing_and_retains_sparse_intervals() {
        let mut source = String::new();
        for depth in 1..=1024 {
            source.extend(std::iter::repeat_n('*', depth));
            source.push_str(" Node\n:PROPERTIES:\n:BASE-DIRECTORY: part\n:END:\n");
        }
        source.push_str("Target\n");
        let offset = source.find("Target").unwrap();
        let facts = SourceFacts::build(&source, None).unwrap();
        assert!(facts.base_directories.len() <= 2048);
        let expected = facts.link_base(offset).unwrap().unwrap();
        let ((), allocations) = crate::alloc_count::count_allocations(|| {
            for _ in 0..1024 {
                let actual = facts
                    .link_base(std::hint::black_box(offset))
                    .unwrap()
                    .unwrap();
                assert!(Arc::ptr_eq(&actual, &expected));
            }
        });
        assert_eq!(allocations, 0);
        let resolved = expected.resolve(&WorkerPermit::for_test()).unwrap();
        assert_eq!(resolved.components().count(), 1026);
    }

    #[test]
    fn long_base_validation_checks_cancellation_between_bounded_chunks() {
        let value = "x".repeat(32 * 1024);
        let mut checks = 0;
        let result = prepare_directory(&value, None, &mut || {
            checks += 1;
            if checks == 3 {
                Err("cancelled".to_owned())
            } else {
                Ok(())
            }
        });
        assert_eq!(result.unwrap_err(), "cancelled");
        assert_eq!(checks, 3);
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
    fn card_metadata_reads_groups_and_dependencies() {
        let text = "* COMMENT meta\n:PROPERTIES:\n:CARD_ID: C776\n:GROUPS: C779, C780 C781\n:DEPENDS_ON: C778\n:END:\n* Body\n:PROPERTIES:\n:GROUPS: C1\n:END:\n";
        let facts = SourceFacts::build(text, None).unwrap();
        let card = facts.card_metadata().unwrap();
        assert_eq!(card.state, None);
        assert_eq!(
            card_ids(card.groups.unwrap()).collect::<Vec<_>>(),
            ["C779", "C780", "C781"]
        );
        assert_eq!(
            card_ids(card.depends_on.unwrap()).collect::<Vec<_>>(),
            ["C778"]
        );
        assert_eq!(
            card_ids("C1,,C2 ../x C C3x c4").collect::<Vec<_>>(),
            ["C1", "C2"]
        );
        let plain = "* meta\n:PROPERTIES:\n:CARD_ID: C1\n:END:\n";
        let facts = SourceFacts::build(plain, None).unwrap();
        let card = facts.card_metadata().unwrap();
        assert_eq!((card.groups, card.depends_on), (None, None));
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
                    state: Some("WAITING"),
                    groups: None,
                    depends_on: None,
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
