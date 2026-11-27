//! Canonical full-source structure. The reference provider supplies proven
//! Org grammar; consumers project these records without parsing a window again.

use crate::document::copy_text;
use crate::document::literals::LiteralView;
use crate::document::mode::OutlineHeading;
use crate::position::Origin;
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
    /// Most recent heading visible with metadata hidden, including this one.
    pub(crate) visible_predecessor: usize,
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
    literals: LiteralView<'_>,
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
    pub(crate) folds: crate::org_scan::FoldFacts,
    pub(crate) headings: Vec<Heading>,
    /// The TODO keywords the whole text declares, shared by its sections.
    pub(crate) todo: std::sync::Arc<crate::render::TodoKeywords>,
    properties: Vec<Property>,
    len: usize,
    start: usize,
    card: Option<CardProperties>,
    title: Option<TitleSpan>,
    /// The title's display form ([`crate::render::title_label_checked`]).
    title_label: Option<String>,
    base_directories: Vec<BaseDirectory>,
}
impl Heading {
    pub(super) fn answer(&self) -> OutlineHeading<'_> {
        OutlineHeading {
            offset: self.offset,
            level: self.level,
            parent: self.parent,
            title_range: self.title_range.clone(),
            title: &self.title,
            main: self.main.as_ref().map(|main| main.label.as_str()),
            title_links: self.title_links.as_ref(),
            keyword: self.keyword.as_deref(),
            id: self.id.as_deref(),
            visible_predecessor: self.visible_predecessor,
            title_cut: self.title_cut(),
        }
    }
}

struct Property {
    offset: usize,
    owner: Option<usize>,
    kind: PropertyKind,
    drawer: usize,
    value: String,
    span: PropertySpan,
}

/// Where a property line's key (without its colons) and value sit in the
/// source, as byte ranges.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PropertySpan {
    pub(crate) key: (usize, usize),
    pub(crate) value: (usize, usize),
}

/// Where the document's `#+title:` line has its keyword letters (`title`,
/// after `#+`, before the colon) and its trimmed value, as byte ranges: the
/// first such line with a value, as [`crate::render::document_title`] reads it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TitleSpan {
    pub(crate) key: (usize, usize),
    pub(crate) value: (usize, usize),
}

impl TitleSpan {
    /// The title keyword on the text line `text` at `offset`, if it is one.
    fn of_line(text: &str, offset: usize) -> Option<Self> {
        let trimmed = text.trim_start();
        let lead = text.len() - trimmed.len();
        let (keyword, value) = trimmed.trim_end().split_once(':')?;
        if !keyword.eq_ignore_ascii_case("#+title") {
            return None;
        }
        let shown = value.trim();
        if shown.is_empty() {
            return None;
        }
        let key = offset + lead + 2;
        let value = offset + lead + keyword.len() + 1 + (value.len() - value.trim_start().len());
        Some(Self {
            key: (key, offset + lead + keyword.len()),
            value: (value, value + shown.len()),
        })
    }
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
    /// Raw `:GROUPS:` value; see [`is_card_id`].
    pub(crate) groups: Option<&'a str>,
    /// Raw `:DEPENDS_ON:` value; see [`is_card_id`].
    pub(crate) depends_on: Option<&'a str>,
    /// Where the `:TODO_STATE:` key and value are, for the title row.
    pub(crate) state_span: Option<PropertySpan>,
    /// Where the `:GROUPS:` and `:DEPENDS_ON:` keys and values are, for the
    /// card rows the renderer presents from those bytes.
    pub(crate) groups_span: Option<PropertySpan>,
    pub(crate) depends_on_span: Option<PropertySpan>,
}

/// Whether `word` of a `:GROUPS:` or `:DEPENDS_ON:` value is a card ID: `C`
/// and one or more digits, which also keeps path separators out of the
/// link target.
pub(crate) fn is_card_id(word: &str) -> bool {
    word.strip_prefix('C')
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn finish_records(
    headings: &mut [Heading],
    check: &mut impl FnMut() -> Result<(), String>,
) -> Result<(), String> {
    let mut parents: Vec<usize> = Vec::new();
    let mut visible = usize::MAX;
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
        if !headings[index].metadata {
            visible = index;
        }
        headings[index].visible_predecessor = visible;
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
fn declaration_directory<'a>(origin: Option<&'a Origin>, fallback: &'a Path) -> &'a Path {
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
                                    .map_or_default(|origin| Arc::as_ptr(&origin.source) as usize);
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
    /// Publish canonical coordinates once, after the generated prefix exists.
    pub(super) fn shift(
        &mut self,
        prefix: usize,
        check: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        let Self {
            folds,
            headings,
            todo: _,
            properties,
            len,
            start,
            card: _,
            title,
            title_label: _,
            base_directories,
        } = self;
        let shift = |range: &mut Range<usize>| {
            range.start += prefix;
            range.end += prefix;
        };
        for heading in headings {
            check()?;
            heading.offset += prefix;
            heading.end += prefix;
            shift(&mut heading.title_range);
            if let Some(main) = &mut heading.main {
                main.end += prefix;
            }
            if let Some(links) = &mut heading.title_links {
                for link in Arc::make_mut(links) {
                    check()?;
                    link.offset += prefix;
                }
            }
        }
        for property in properties {
            check()?;
            property.offset += prefix;
            property.drawer += prefix;
            property.span.key.0 += prefix;
            property.span.key.1 += prefix;
            property.span.value.0 += prefix;
            property.span.value.1 += prefix;
        }
        if let Some(title) = title {
            title.key.0 += prefix;
            title.key.1 += prefix;
            title.value.0 += prefix;
            title.value.1 += prefix;
        }
        for base in base_directories {
            check()?;
            shift(&mut base.range);
        }
        *start += prefix;
        *len += prefix;
        folds.shift(prefix, check)
    }

    #[cfg(test)]
    fn build(source: &str, permit: Option<&WorkerPermit>) -> Result<Self, String> {
        Self::build_with_literals(source, LiteralView::NONE, permit)
    }

    #[cfg(test)]
    pub(crate) fn build_with_literals(
        source: &str,
        literals: LiteralView<'_>,
        permit: Option<&WorkerPermit>,
    ) -> Result<Self, String> {
        Self::build_checked(source, literals, || {
            permit.map_or(Ok(()), WorkerPermit::check)
        })
    }

    #[cfg(test)]
    fn build_checked(
        source: &str,
        literals: LiteralView<'_>,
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
        literals: LiteralView<'_>,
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
        literals: LiteralView<'_>,
        origins: &super::origins::Origins,
        fallback: &Path,
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        check()?;
        let mut todo = std::borrow::Cow::Borrowed(crate::render::TodoKeywords::builtin());
        let mut headings: Vec<Heading> = Vec::new();
        let mut unproved = !literals.is_empty();
        let mut drawer_open = false;
        let mut drawer_proven = false;
        let mut drawer_start = 0;
        let mut properties = Vec::new();
        let mut drawer_properties = Vec::new();
        let mut folds = crate::org_scan::FoldFacts::default();
        let mut title = None;
        let mut scanner = crate::org_scan::structure(source).buffered_drawers();
        while let Some(line) = scanner.next_checked(&mut check)? {
            folds.push_checked(line, &mut check)?;
            match line.kind {
                crate::org_scan::LineKind::Heading(scanned) => {
                    if drawer_open {
                        unproved = true;
                    }
                    drawer_properties.clear();
                    drawer_open = false;
                    drawer_proven = false;
                    headings.push(Heading {
                        offset: line.offset,
                        level: scanned.level,
                        end: source.len(),
                        parent: None,
                        title_range: line.offset..line.offset + line.text.len(),
                        title: String::new(),
                        main: None,
                        title_links: None,
                        keyword: None,
                        id: None,
                        custom_id: None,
                        metadata: false,
                        visible_predecessor: usize::MAX,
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
                        let key_start =
                            pere_text::checked_substr_range(source, key, "key borrows from source")
                                .start;
                        if literals.overlaps(key_start - 1, key_start + key.len() + 1) {
                            continue;
                        }
                        let value_start = pere_text::checked_substr_range(
                            source,
                            value,
                            "value borrows from source",
                        )
                        .start;
                        let span = PropertySpan {
                            key: (key_start, key_start + key.len()),
                            value: (value_start, value_start + value.len()),
                        };
                        drawer_properties.push(Property {
                            offset: line.offset,
                            owner: headings.len().checked_sub(1),
                            kind,
                            drawer: drawer_start,
                            value: if kind == PropertyKind::TodoState {
                                pere_text::sanitize_label_owned(copy_text(value, &mut check)?)
                            } else {
                                copy_text(value, &mut check)?
                            },
                            span,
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
                crate::org_scan::LineKind::Text
                    if title.is_none()
                        && !literals.overlaps(line.offset, line.offset + line.text.len()) =>
                {
                    title = TitleSpan::of_line(line.text, line.offset);
                    crate::render::TodoKeywords::admit_line(&mut todo, line);
                }
                _ => crate::render::TodoKeywords::admit_line(&mut todo, line),
            }
        }
        folds.finish_checked(&mut check)?;
        if !unproved && !drawer_open {
            for heading in &mut headings {
                let line = &source[heading.title_range.clone()];
                let parts = crate::org_scan::heading_parts_checked(
                    line,
                    heading.level,
                    |word| Ok(todo.kind(word)),
                    &mut check,
                )?;
                let raw_title = &line[parts.title.clone()];
                let base = heading.offset + parts.title.start;
                let (title, links) =
                    crate::render::title_label_checked(raw_title, base, literals, &mut check)?;
                heading.title = copy_text(&title, &mut check)?;
                heading.main = main_title(raw_title, base, literals, &mut check)?;
                heading.title_links = links;
                heading.title_range = base..heading.offset + parts.title.end;
                heading.keyword = parts
                    .keyword
                    .map(|range| copy_text(&line[range], &mut check))
                    .transpose()?;
                heading.metadata = (heading.level == 1 && raw_title == "meta")
                    || crate::org_scan::is_comment_title(raw_title);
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
                    visible_predecessor: usize::MAX,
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
        folds.finalize_bodies(headings.iter().map(|heading| heading.offset), &mut check)?;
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
        let title_label = match title {
            Some(span) => {
                let raw = &source[span.value.0..span.value.1];
                let (label, _) =
                    crate::render::title_label_checked(raw, span.value.0, literals, &mut check)?;
                Some(copy_text(&label, &mut check)?)
            }
            None => None,
        };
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
            folds,
            headings,
            base_directories,
            todo: std::sync::Arc::new(todo.into_owned()),
            properties,
            len: source.len(),
            start: 0,
            card,
            title,
            title_label,
        })
    }

    /// The document's `#+title:` line, when it has one.
    pub(crate) fn title_span(&self) -> Option<TitleSpan> {
        self.title
    }

    /// The display form of the `#+title:` value, as a heading title's.
    pub(crate) fn title_label(&self) -> Option<&str> {
        self.title_label.as_deref()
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

    pub(crate) fn is_card(&self) -> bool {
        self.card.is_some()
    }

    pub(crate) fn card_metadata(&self) -> Option<CardMetadata<'_>> {
        let card = self.card?;
        let value = |index: Option<usize>| index.map(|index| self.properties[index].value.as_str());
        let span = |index: Option<usize>| index.map(|index| self.properties[index].span);
        Some(CardMetadata {
            id: &self.properties[card.id].value,
            state: value(card.state),
            groups: value(card.groups),
            depends_on: value(card.depends_on),
            groups_span: span(card.groups),
            depends_on_span: span(card.depends_on),
            state_span: span(card.state),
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
            let (range, heading) = property
                .owner
                .map_or((self.start..self.len, false), |owner| {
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
mod tests;
