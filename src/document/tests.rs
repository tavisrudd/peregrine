use crate::alloc_count::count_allocations;
use crate::document::generated::GeneratedContent;
use crate::document::literals::{LiteralSpan, Literals};
use crate::folds::Fold;
use crate::org_scan::block_ranges;
use crate::position::{Affinity, Snapshot};
use crate::test_fixtures::{CATALOG, REGION_CARD};
use crate::worker::WorkerJob;
use std::{hint::black_box, path::Path, ptr, sync::mpsc, time::Duration};

#[test]
fn outline_reads_only_published_structure() {
    let text = "* Parent\n** Child\n";
    let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
    let document = OutlineDocument::from_prepared(
        &crate::document::mode::ORG_MODE,
        resource,
        crate::resource::SharedText::from(text.to_owned()),
        Literals::default(),
    );
    assert!(document.published_structure().is_none());
    assert!(document.outline().is_none());
    assert!(document.published_structure().is_none());
    let document = document.prepare_structure().unwrap();
    let outline = document.outline().unwrap();
    assert_eq!(outline.get(1).unwrap().title, "Child");
    assert_eq!(outline.get(1).unwrap().parent, Some(0));
    assert_eq!(outline.range(0..text.len(), true).count(), 2);
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..64 {
            let outline = document.outline().unwrap();
            std::hint::black_box(outline.get(1));
            std::hint::black_box(outline.range(0..text.len(), true).count());
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn card_status_reads_only_published_structure() {
    let text = "* meta\n:PROPERTIES:\n:CARD_ID: C483\n:END:\n";
    let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
    let document = OutlineDocument::from_prepared(
        &crate::document::mode::ORG_MODE,
        resource,
        crate::resource::SharedText::from(text.to_owned()),
        Literals::default(),
    );
    assert!(!document.is_card());
    assert!(document.published_structure().is_none());
    let document = document.prepare_structure().unwrap();
    assert!(document.is_card());
}

#[test]
fn prepared_blocks_follow_the_mode() {
    use crate::command_name::Name;
    use crate::document::mode::Document;
    use pere_core::mode::MajorMode;
    use std::{borrow::Cow, sync::Arc};

    struct CustomBlocks;
    impl Document for CustomBlocks {
        fn prepared_block_ranges(&self, text: &str) -> Vec<(usize, usize)> {
            vec![(0, text.len())]
        }

        fn prepare_with<'a>(
            &self,
            source: &'a str,
            _path: Option<&Path>,
            _escapes: super::Escapes,
        ) -> crate::document::prepared_text::Projection<'a> {
            crate::document::prepared_text::Projection::plain(Cow::Owned(format!(
                "prepared:{source}"
            )))
        }
    }
    static CUSTOM: MajorMode = MajorMode {
        name: Name::core("test-prepared-blocks"),
        capabilities: pere_core::capabilities![
            dyn Document => &CustomBlocks,
        ],
        ..MajorMode::BASE
    };
    struct EmptyBlocks;
    impl Document for EmptyBlocks {}
    static EMPTY: MajorMode = MajorMode {
        name: Name::core("test-empty-blocks"),
        capabilities: pere_core::capabilities![dyn Document => &EmptyBlocks],
        ..MajorMode::BASE
    };
    let text = "#+begin_src rust\nbody\n#+end_src\n";
    let org = OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        text,
        Path::new("test.org"),
    );
    assert!(!org.facts().source_blocks.is_empty());
    let plain = OutlineDocument::from_source(
        &pere_syntax::prog::FUNDAMENTAL_MODE,
        text,
        Path::new("test"),
    );
    assert!(plain.facts().source_blocks.is_empty());
    let empty = OutlineDocument::from_source(&EMPTY, text, Path::new("test"));
    assert!(empty.facts().source_blocks.is_empty());
    let mut saw_directory = false;
    for mode in crate::test_fixtures::CATALOG.modes() {
        let Some(document) = mode.get::<dyn Document>() else {
            continue;
        };
        if document.org_source() || document.markdown_dialect() {
            let resource = crate::resource::ResourceData::new(text.as_bytes().to_vec(), None);
            let prepared = OutlineDocument::from_prepared(
                mode,
                resource,
                crate::resource::SharedText::from(text.to_owned()),
                Literals::default(),
            );
            assert_eq!(
                prepared.facts().source_blocks,
                block_ranges(text),
                "{mode:?}"
            );
            saw_directory |= std::ptr::eq(mode, &crate::mode::DIRECTORY_MODE);
        }
    }
    assert!(saw_directory);
    let custom = OutlineDocument::from_source(&CUSTOM, text, Path::new("test"));
    assert_eq!(
        custom.facts().source_blocks,
        [(0, "prepared:".len() + text.len())]
    );
    let start = custom.find("body").unwrap();
    let section = custom.section(start..custom.len());
    assert!(section.view.facts.get().is_none());
    let section_facts = section.facts();
    assert!(section.view.facts.get().is_some());
    assert_eq!(section_facts.source_blocks, [(0, section.len())]);
    assert!(Arc::ptr_eq(&section_facts, &section.clone().facts()));
    assert!(!Arc::ptr_eq(&section_facts, &custom.facts()));
    assert!(Arc::ptr_eq(&custom.facts(), &section.whole().facts()));
    section.startup_visibility();
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..128 {
            std::hint::black_box(section.facts());
            std::hint::black_box(section.text_view());
            std::hint::black_box(section.literals());
            std::hint::black_box(section.appearance());
            std::hint::black_box(section.actions());
            std::hint::black_box(section.startup_visibility());
        }
    });
    assert_eq!(allocations, 0);

    let org_start = text.find("body").unwrap();
    assert!(
        org.section(org_start..text.len())
            .facts()
            .source_blocks
            .is_empty()
    );
    // Real excerpts pinned to 757bbd91a: README.md and notes/C1037/index.org.
    let markdown = OutlineDocument::from_source(
        &crate::document::mode::MARKDOWN_MODE,
        "## Install\n\n```sh\nnix profile install .\n# or build the CLI without Nix\ncargo build --release\n```\n",
        Path::new("test.md"),
    );
    assert!(!markdown.facts().source_blocks.is_empty());
    assert_eq!(markdown.facts().source_blocks, block_ranges(&markdown));
    let card = "#+begin_src sh\npython3 -m unittest \\\n  scripts.bench_ab.RetainTargetTests.test_target_level_controls_flags_name_and_recipe\n#+end_src\n";
    let org_card = OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        card,
        Path::new("index.org"),
    );
    assert!(!org_card.facts().source_blocks.is_empty());
}

#[test]
fn startup_visibility_is_shared_and_sections_rebase_whole_file_folds() {
    let text = "#+STARTUP: overview\n* First\nbody\n* Second\nbody\n** Child\nchild body\n";
    let document = OutlineDocument::org(text);
    let start = text.find("* Second").unwrap();
    let section = document.section(start..text.len());
    let visibility = document.startup_visibility();
    assert!(ptr::eq(visibility, section.startup_visibility()));
    let folds = visibility.folds.window(section.canonical_range());
    assert_eq!(folds.get(0), Some(Fold::Subtree));
    assert!(!visibility.show_drawers);

    let open = OutlineDocument::org("#+STARTUP: showeverything\n* A\nbody\n");
    assert!(open.startup_visibility().show_drawers);
    assert!(open.startup_visibility().folds.is_empty());
    let markdown = OutlineDocument::from_source(
        CATALOG.mode_for(Path::new("test.md")),
        "#+STARTUP: overview\n# Heading\nbody\n",
        Path::new("test.md"),
    );
    assert!(markdown.startup_visibility().folds.is_empty());
}

impl super::OutlineDocument {
    fn link_target_text(&self, offset: Option<usize>, target: &str) -> Result<String, String> {
        self.link_target(offset, target)?
            .wire_text(&crate::worker::WorkerPermit::for_test())
    }
}

#[test]
fn inherited_base_retains_declaring_source_context_across_included_origins() {
    use super::origins::{Mapping, Origins, Run};
    use std::{borrow::Cow, sync::Arc};
    let parent = "* Parent\n:PROPERTIES:\n:BASE-DIRECTORY: assets\n:END:\n";
    let child = "** Child\n[[file:item.org][Target]]\n";
    let text = format!("{parent}{child}");
    let snapshot = |path: &str, text: &str| {
        Arc::new(Snapshot {
            path: path.into(),
            resource: crate::resource::ResourceData::new(text.as_bytes().to_vec(), None),
        })
    };
    let parent_source = snapshot("/a/index.org", parent);
    let child_source = snapshot("/b/member.org", child);
    let origins = Origins::new(
        &text,
        vec![
            Run {
                prepared: 0..parent.len(),
                source: parent_source.clone(),
                mapping: Mapping::Copied { start: 0 },
            },
            Run {
                prepared: parent.len()..text.len(),
                source: child_source.clone(),
                mapping: Mapping::Copied { start: 0 },
            },
        ],
    )
    .unwrap();
    let document = OutlineDocument::from_projection(
        &crate::document::mode::ORG_MODE,
        crate::document::prepared_text::Projection {
            anchors: Default::default(),
            appearance: Vec::new(),
            actions: Default::default(),
            text: Cow::Borrowed(&text),
            literals: Default::default(),
            source_spans: Vec::new(),
            origins: Some(origins),
        },
    )
    .unwrap();
    let offset = text.find("file:item.org").unwrap();
    assert_eq!(
        document
            .link_target_text(Some(offset), "file:item.org")
            .unwrap(),
        "file:/a/assets/item.org"
    );
    assert_eq!(
        document
            .origins()
            .resolve(text.find(":BASE-DIRECTORY:").unwrap())
            .unwrap()
            .source
            .path,
        parent_source.path
    );
    assert_eq!(
        document.origins().resolve(offset).unwrap().source.path,
        child_source.path
    );
    assert!(document.org.structure.get().is_some());
}

#[test]
fn unprepared_link_context_never_scans_source_during_lookup() {
    let source = "* Node\n:PROPERTIES:\n:BASE-DIRECTORY: /base\n:END:\n[[file:child.org]]\n";
    let path = Path::new("/project/index.org");
    let resource = crate::resource::ResourceData::from_file(source.as_bytes().to_vec(), None, path);
    // Org preparation always publishes its structure (its generated rows
    // need it), so an unprepared document comes from the test constructor.
    let text = crate::resource::SharedText::prepared(
        std::borrow::Cow::Borrowed(resource.text().unwrap()),
        resource.clone(),
    );
    let prepared = super::Prepared {
        document: OutlineDocument::from_prepared(
            &crate::document::mode::ORG_MODE,
            resource,
            text,
            Literals::default(),
        ),
        runtime: crate::document::mode::ORG_MODE
            .create_runtime(path, &crate::test_fixtures::catalog()),
    };
    assert!(prepared.document.published_structure().is_none());
    assert!(
        prepared
            .document
            .link_target(
                Some(source.find("file:child.org").unwrap()),
                "file:child.org"
            )
            .unwrap_err()
            .contains("not prepared")
    );
    assert!(prepared.document.published_structure().is_none());
    let published = OutlineDocument::from_projection(
        &crate::document::mode::ORG_MODE,
        crate::test_fixtures::protected_syntax_projection(),
    )
    .unwrap();
    assert!(published.published_structure().is_some());
}

#[test]
fn base_directory_selection_needs_no_current_directory_for_unaffected_links() {
    let path = Path::new("relative/index.org");
    for mode in [
        &crate::document::mode::ORG_MODE,
        &crate::document::mode::MARKDOWN_MODE,
    ] {
        let document = OutlineDocument::from_source(mode, "* Node\n[[file:child.org]]\n", path);
        assert_eq!(
            document
                .link_target_text(Some(10), "file:child.org")
                .unwrap(),
            "file:child.org"
        );
    }
    let source = "* Node\n:PROPERTIES:\n:BASE-DIRECTORY: relative\n:END:\n[[file:child.org]]\n";
    let document = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, source, path);
    assert!(
        document
            .link_target_text(
                Some(source.find("file:child.org").unwrap()),
                "file:child.org"
            )
            .unwrap_err()
            .contains("captured absolute")
    );
    let absolute = source.replace(": relative", ": /absolute");
    let document = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, &absolute, path);
    assert_eq!(
        document
            .link_target_text(
                Some(absolute.find("file:child.org").unwrap()),
                "file:child.org"
            )
            .unwrap(),
        "file:/absolute/child.org"
    );
}

#[test]
fn base_directory_generated_context_is_not_a_physical_origin() {
    let source = "* Node\n:PROPERTIES:\n:BASE-DIRECTORY: /authored\n:END:\n[[file:child.org]]\n";
    let document = OutlineDocument::from_projection(
        &crate::document::mode::ORG_MODE,
        crate::document::prepared_text::Projection::plain(std::borrow::Cow::Borrowed(source)),
    )
    .unwrap();
    let offset = source.find("file:child.org").unwrap();
    assert!(document.origins().resolve(offset).is_none());
    assert_eq!(
        document
            .link_target_text(Some(offset), "file:child.org")
            .unwrap(),
        "file:/authored/child.org"
    );
    assert!(document.origins().resolve(offset).is_none());
    assert!(document.resource().origin.is_none());
    let relative = source.replace("/authored", "relative");
    let document = OutlineDocument::from_projection_with_navigation(
        &crate::document::mode::ORG_MODE,
        crate::document::prepared_text::Projection::plain(std::borrow::Cow::Borrowed(&relative)),
        Some(std::sync::Arc::new(crate::resource::NavigationContext {
            directory: "/launch".into(),
            project_root: None,
        })),
    )
    .unwrap();
    assert_eq!(
        document
            .link_target_text(
                Some(relative.find("file:child.org").unwrap()),
                "file:child.org"
            )
            .unwrap(),
        "file:/launch/relative/child.org"
    );

    let path = Path::new("/mounted/packet.org");
    let relative = source.replace("/authored", "relative");
    let mut resource = crate::resource::ResourceData::new(relative.as_bytes().to_vec(), None);
    std::sync::Arc::get_mut(&mut resource).unwrap().origin =
        Some(std::sync::Arc::new(crate::resource::OriginDescriptor {
            path: "/physical/index.org".into(),
            cwd: "/physical/base".into(),
            repository: Some("/physical".into()),
            link_repository: None,
        }));
    let document =
        OutlineDocument::from_resource(&crate::document::mode::ORG_MODE, resource, path).unwrap();
    assert_eq!(
        document
            .link_target_text(
                Some(relative.find("file:child.org").unwrap()),
                "file:child.org"
            )
            .unwrap(),
        "file:/physical/base/relative/child.org"
    );
    assert_eq!(
        document.resource().origin.as_ref().unwrap().path,
        Path::new("/physical/index.org")
    );
}

#[test]
fn base_directory_targets_inherit_and_preserve_identity() {
    let source = ":PROPERTIES:\n:BASE-DIRECTORY: ../base\n:END:\n* Parent\n:PROPERTIES:\n:BASE-DIRECTORY: first\n:END:\n[[file:item.org::*Target]]\n** Child\n:PROPERTIES:\n:BASE-DIRECTORY: ../second\n:END:\n[[file-rev:ABCdef12:item.org::line:17]]\n* Sibling\n[[file:item.org]]\n";
    let path = Path::new("/project/doc/index.org");
    let document = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, source, path);
    let parent = source.find("file:item.org::*Target").unwrap();
    let child = source.find("file-rev:").unwrap();
    let sibling = source.rfind("file:item.org").unwrap();
    assert_eq!(
        document
            .link_target_text(Some(parent), "file:item.org::*Target")
            .unwrap(),
        "file:/project/base/first/item.org::*Target"
    );
    assert_eq!(
        document
            .link_target_text(Some(child), "file-rev:ABCdef12:item.org::line:17")
            .unwrap(),
        "file-rev:ABCdef12:/project/base/second/item.org::line:17"
    );
    assert_eq!(
        document
            .link_target_text(Some(sibling), "file:item.org")
            .unwrap(),
        "file:/project/base/item.org"
    );
    let section =
        document.section(source.find("** Child").unwrap()..source.find("* Sibling").unwrap());
    assert_eq!(
        section
            .link_target_text(Some(child), "file:other.org")
            .unwrap(),
        "file:/project/base/second/other.org"
    );
    for target in [
        "file:/absolute/item.org",
        "file:~/item.org",
        "file:::*Parent",
        "id:org:thing",
        "https://example.test",
    ] {
        assert_eq!(
            document.link_target_text(Some(child), target).unwrap(),
            target
        );
    }
}

#[test]
fn base_directory_invalid_and_literal_values_do_not_grant_origins() {
    let path = Path::new("/project/index.org");
    for value in ["", "   "] {
        let source =
            format!("* Node\n:PROPERTIES:\n:BASE-DIRECTORY: {value}\n:END:\n[[file:target.org]]\n");
        let document =
            OutlineDocument::from_source(&crate::document::mode::ORG_MODE, &source, path);
        let offset = source.find("file:target.org").unwrap();
        assert!(
            document
                .link_target_text(Some(offset), "file:target.org")
                .unwrap_err()
                .contains("BASE-DIRECTORY")
        );
        assert_eq!(
            document
                .link_target_text(Some(offset), "file:/target.org")
                .unwrap(),
            "file:/target.org"
        );
    }
    let source = "* Example\n#+begin_example\n:PROPERTIES:\n:BASE-DIRECTORY: /wrong\n:END:\n#+end_example\n[[file:target.org]]\n";
    let document = OutlineDocument::from_source(&crate::document::mode::ORG_MODE, source, path);
    assert_eq!(
        document
            .link_target_text(
                Some(source.find("file:target.org").unwrap()),
                "file:target.org"
            )
            .unwrap(),
        "file:target.org"
    );
    let markdown = OutlineDocument::from_source(
        &crate::document::mode::MARKDOWN_MODE,
        "# Node\n:PROPERTIES:\n:BASE-DIRECTORY: /wrong\n:END:\n",
        path,
    );
    assert_eq!(
        markdown
            .link_target_text(Some(0), "file:target.org")
            .unwrap(),
        "file:target.org"
    );
}

use super::{
    Escapes, LiteralKind, OutlineDocument, markdown_options, markdown_outline_source,
    markdown_outline_source_with_path,
};
use crate::document::OrgCapabilities as _;
use crate::document::mode::MARKDOWN_MODE;
use crate::render::StableHashMap;
use pulldown_cmark::{Event, Parser};

#[test]
fn literal_fragment_intersection_is_bounded_empty_and_allocation_free() {
    let literals = Literals::new(vec![LiteralSpan {
        start: 2,
        end: 8,
        kind: LiteralKind::Text,
    }]);
    let view = literals.view(0..10);
    assert_eq!(view.intersecting(4..4).count(), 0);
    let (spans, allocations) = crate::alloc_count::count_allocations(|| {
        let mut spans = 0;
        for _ in 0..64 {
            for span in view.intersecting(4..6) {
                assert_eq!((span.start, span.end), (4, 6));
                spans += 1;
            }
        }
        spans
    });
    assert_eq!(spans, 64);
    assert_eq!(allocations, 0);
}

#[test]
fn generated_navigation_and_producer_origins_remain_separate_authorities() {
    use super::origins;
    use std::sync::Arc;
    let text = "* Generated\nCopied body\n";
    let physical = Arc::new(Snapshot {
        path: "/producer/member.org".into(),
        resource: crate::resource::ResourceData::new(text.as_bytes().to_vec(), None),
    });
    let navigation = Arc::new(crate::resource::NavigationContext {
        directory: "/session-launch".into(),
        project_root: None,
    });
    let document = OutlineDocument::from_generated(
        &crate::mode::HELP_MODE,
        GeneratedContent {
            projection: crate::document::prepared_text::Projection {
                anchors: Default::default(),
                appearance: Vec::new(),
                actions: Default::default(),
                text: std::borrow::Cow::Borrowed(text),
                literals: Default::default(),
                source_spans: Vec::new(),
                origins: Some(
                    origins::Origins::new(
                        text,
                        vec![origins::Run {
                            prepared: 0..text.len(),
                            source: physical.clone(),
                            mapping: origins::Mapping::Copied { start: 0 },
                        }],
                    )
                    .unwrap(),
                ),
            },
            navigation: Some(navigation.clone()),
        },
    )
    .unwrap();
    let source = document.origins().resolve(14).unwrap();
    assert!(Arc::ptr_eq(&source.source, &physical));
    assert!(Arc::ptr_eq(
        document.resource().navigation.as_ref().unwrap(),
        &navigation
    ));
    assert!(document.resource().origin.is_none());
    assert!(document.resource().backing_path.is_none());
    assert!(document.resource().file_stamp.is_none());
    let section = document.section(12..text.len());
    assert!(Arc::ptr_eq(
        section.resource().navigation.as_ref().unwrap(),
        &navigation
    ));
}

#[test]
fn printed_preparation_defers_structure_but_keeps_projection_and_diagnostics() {
    // A mode without generated text; Org prepares its structure for its
    // generated rows.
    let path = Path::new("deferred.md");
    let resource =
        crate::resource::ResourceData::from_file(b"# Heading\nBody\n".to_vec(), None, path);
    let printed = OutlineDocument::prepare_resource_with_structure(
        CATALOG.mode_for(path),
        resource.clone(),
        path,
        Escapes::Dropped,
        false,
        &crate::test_fixtures::catalog(),
    )
    .unwrap();
    let viewed = OutlineDocument::prepare_resource_with_structure(
        CATALOG.mode_for(path),
        resource,
        path,
        Escapes::Dropped,
        true,
        &crate::test_fixtures::catalog(),
    )
    .unwrap();
    assert!(printed.org.structure.get().is_none());
    assert!(viewed.org.structure.get().is_some());
    assert_eq!(&**printed, &**viewed);
    assert_eq!(printed.diagnostics(), viewed.diagnostics());
}

#[test]
fn canonical_structure_is_shared_by_sections_and_warm_lookup_allocates_nothing() {
    let source = "* One\n** Child\n* Two\n";
    let document = OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        source,
        Path::new("facts.org"),
    );
    let second = source.find("* Two").unwrap();
    let section = document.section(second..source.len());
    let whole = section.whole();
    assert!(ptr::eq(document.structure(), section.structure()));
    assert!(ptr::eq(document.structure(), whole.structure()));
    assert_eq!(section.structure().headings.len(), 3);
    assert_eq!(section.canonical_range(), second..source.len());
    let ((), allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..128 {
            std::hint::black_box(section.structure().headings[1].parent);
            std::hint::black_box(
                section
                    .structure()
                    .headings
                    .partition_point(|record| record.offset < second),
            );
        }
    });
    assert_eq!(allocations, 0);
    let changed = OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        source,
        Path::new("facts.org"),
    );
    assert!(!ptr::eq(document.structure(), changed.structure()));
}

#[test]
fn c307_affinity_distinguishes_adjacent_member_boundaries() {
    use super::{
        Affinity, Literals,
        origins::{Mapping, Origins, Run},
        prepared_text::Projection,
    };
    let snapshot = |path, bytes: &str| {
        std::sync::Arc::new(Snapshot {
            path: std::path::PathBuf::from(path),
            resource: crate::resource::ResourceData::new(bytes.as_bytes().to_vec(), None),
        })
    };
    let left = snapshot("left.org", "a");
    let right = snapshot("right.org", "b");
    let origins = Origins::new(
        "ab",
        vec![
            Run {
                prepared: 0..1,
                source: left.clone(),
                mapping: Mapping::Copied { start: 0 },
            },
            Run {
                prepared: 1..2,
                source: right.clone(),
                mapping: Mapping::Copied { start: 0 },
            },
        ],
    )
    .unwrap();
    let document = OutlineDocument::from_projection(
        &crate::document::mode::ORG_MODE,
        Projection {
            anchors: Default::default(),
            appearance: Vec::new(),
            actions: Default::default(),
            text: std::borrow::Cow::Borrowed("ab"),
            literals: Literals::default(),
            source_spans: Vec::new(),
            origins: Some(origins),
        },
    )
    .unwrap();
    let before = document
        .resolve_position(&document.position(1, Affinity::Before).unwrap())
        .unwrap();
    let after = document
        .resolve_position(&document.position(1, Affinity::After).unwrap())
        .unwrap();
    assert!(std::sync::Arc::ptr_eq(
        &before.source.resource,
        &right.resource
    ));
    assert_eq!(before.offset, 0);
    assert!(std::sync::Arc::ptr_eq(
        &after.source.resource,
        &left.resource
    ));
    assert_eq!(after.offset, 1);
}

#[test]
fn c307_prepared_positions_validate_boundaries_and_retain_section_identity() {
    use super::Affinity;
    let first = OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "* A\nλ界\n",
        Path::new("pos.org"),
    );
    assert!(first.position(5, Affinity::Before).is_none());
    assert!(first.position(first.len() + 1, Affinity::Before).is_none());
    let point = first.position(4, Affinity::Before).unwrap();
    let section = first.section(4..first.len());
    assert_eq!(first.revision(), section.revision());
    assert_eq!(
        section.resolve_position(&point).unwrap().line_column(),
        (2, 1)
    );
    let second = OutlineDocument::from_source(
        &crate::document::mode::ORG_MODE,
        "* A\nλ界\n",
        Path::new("pos.org"),
    );
    assert!(second.resolve_position(&point).is_none());
    let forged = point.with_byte_for_test(5);
    assert!(first.resolve_position(&forged).is_none());
}

#[test]
fn resource_borrowed_projection_and_owned_text_preserve_loaded_storage() {
    let bytes = b"* Heading\nbody\n".to_vec();
    let original = bytes.as_ptr();
    let resource = crate::resource::ResourceData::new(bytes, None);
    assert_eq!(resource.bytes.as_ptr(), original);
    let document = OutlineDocument::from_resource(
        &crate::document::mode::ORG_MODE,
        resource.clone(),
        Path::new("note.org"),
    )
    .unwrap();
    assert_eq!(
        document.as_ptr(),
        original,
        "Org projection borrows the validated resource"
    );
    let owned = String::from("already prepared text");
    let original = owned.as_ptr();
    let text = crate::resource::SharedText::prepared(std::borrow::Cow::Owned(owned), resource);
    assert_eq!(
        text.as_ptr(),
        original,
        "owned prepared text moves without a second copy"
    );
}

#[test]
fn canonical_preparation_identity_survives_sections_but_not_repreparation() {
    let resource = crate::resource::ResourceData::new(
        b"* Heading\nbody\n** Child\nchild body\n".to_vec(),
        None,
    );
    let first = OutlineDocument::from_resource(
        &crate::document::mode::ORG_MODE,
        resource.clone(),
        Path::new("note.org"),
    )
    .unwrap();
    let independent = OutlineDocument::from_resource(
        &crate::document::mode::ORG_MODE,
        resource,
        Path::new("note.org"),
    )
    .unwrap();
    assert!(first.text_view().shares_backing(&independent.text_view()));
    assert!(!first.shares_prepared(&independent));
    let section = first.section(first.find("** Child").unwrap()..first.len());
    assert!(first.shares_prepared(&section));
    assert!(first.shares_prepared(&section.whole()));
    assert!(first.shares_prepared(&first.clone()));
    assert!(std::sync::Arc::ptr_eq(&first.org, &section.org));
    assert!(std::sync::Arc::ptr_eq(
        &first.conversion_facts(),
        &section.conversion_facts()
    ));
    let weak_org = std::sync::Arc::downgrade(&first.org);
    let saved = first.position(0, super::Affinity::Before).unwrap();
    drop(section);
    drop(first);
    assert!(weak_org.upgrade().is_none());
    assert_eq!(saved.origin().unwrap().line_column(), (1, 1));
}

#[test]
fn resource_sections_share_backing_and_keep_raw_coordinates() {
    let raw = "# Heading\nA `literal` and **bold**.\n## Child\nchild body\n";
    let resource = crate::resource::ResourceData::new(
        raw.as_bytes().to_vec(),
        Some("saved-revision".to_owned()),
    );
    let document =
        OutlineDocument::from_resource(&MARKDOWN_MODE, resource.clone(), Path::new("note.md"))
            .unwrap();
    assert_ne!(&*document, raw, "prepared Markdown is not the raw resource");
    assert_eq!(document.resource().bytes.as_slice(), raw.as_bytes());
    assert_eq!(
        document.resource().revision.as_deref(),
        Some("saved-revision")
    );
    let text_view = document.text_view();
    let (_, slice_allocations) =
        crate::alloc_count::count_allocations(|| text_view.section(1..text_view.len()));
    assert_eq!(slice_allocations, 0);
    let first_end = document.find('\n').unwrap() + 1;
    let (section, allocations) =
        crate::alloc_count::count_allocations(|| document.section(first_end..document.len()));
    assert_eq!(
        allocations, 1,
        "only the section's shared lazy-facts cell allocates"
    );
    assert_eq!(section.as_ptr(), document[first_end..].as_ptr());
    assert!(section.text_view().shares_backing(&document.text_view()));
    assert!(std::sync::Arc::ptr_eq(
        section.resource(),
        document.resource()
    ));
    let owned = section;
    assert_eq!(&*owned, &document[first_end..]);
    assert!(std::sync::Arc::ptr_eq(
        owned.resource(),
        document.resource()
    ));
    let literal = owned.find("literal").unwrap();
    assert!(
        owned
            .literals()
            .view(0..owned.len())
            .overlaps(literal, literal + "literal".len())
    );
}

#[test]
fn markdown_print_is_deterministic() {
    // Repeated titles exercise the slug map, anchors and explicit IDs the
    // heading target map, and code spans the resolved-target map.
    let mut source = String::new();
    for index in 0..40 {
        source.push_str(&format!(
            "# Intro\n## Part {index} {{#part-{index}}}\nSee [intro](#intro-{index}), \
                 [part](#part-{index}) and `src/main.rs`.\n\n"
        ));
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md");
    let render = || {
        let org = MARKDOWN_MODE.prepare(&source, Some(&path));
        crate::render::render_document(
            &org,
            org.literal_view(),
            crate::render::ParagraphLayout::for_mode(&MARKDOWN_MODE),
            80,
            false,
        )
    };
    let first = render();
    assert!(first.contains("Part 39"), "{first}");
    assert_eq!(first, render());
}

/// Renders Markdown `source` at `width` columns as `--print` does, with
/// no colour.
fn render_markdown(source: &str, width: usize) -> String {
    let path = Path::new("quote.md");
    let org = MARKDOWN_MODE.prepare(source, Some(path));
    crate::render::render_document(
        &org,
        org.literal_view(),
        crate::render::ParagraphLayout::for_mode(&MARKDOWN_MODE),
        width,
        false,
    )
}

#[test]
fn wrapped_markdown_quote_rows_keep_the_quote_prefix() {
    let rendered = render_markdown(
        "# Quotes\n\n> A fairly long single quote line that certainly needs to wrap at \
             fifty-four columns, yes it does.\n",
        54,
    );
    assert_eq!(
        rendered,
        crate::render::with_bullets(
            "{1} Quotes\n\n  > A fairly long single quote line that certainly\n  \
             > needs to wrap at fifty-four columns, yes it does.\n"
        )
    );
}

#[test]
fn wrapped_nested_markdown_quote_rows_repeat_every_marker() {
    let rendered = render_markdown(
        "# Quotes\n\n> Outer quote text that is long enough to wrap around at narrow \
             widths.\n>\n> > Nested quote text that is also long enough to wrap around at \
             narrow widths.\n",
        54,
    );
    assert_eq!(
        rendered,
        crate::render::with_bullets(
            "{1} Quotes\n\n  > Outer quote text that is long enough to wrap\n  \
             > around at narrow widths.\n  >\n  > > Nested quote text that is also long \
             enough to\n  > > wrap around at narrow widths.\n"
        )
    );
}

#[test]
fn wrapped_list_item_in_a_markdown_quote_hangs_after_the_prefix() {
    let rendered = render_markdown(
        "# Quotes\n\n> Quote with list:\n>\n> - first item that is long enough to wrap \
             around at narrow widths for sure okay\n> - second\n",
        54,
    );
    assert_eq!(
        rendered,
        crate::render::with_bullets(
            "{1} Quotes\n\n  > Quote with list:\n  >\n  > - first item that is long \
             enough to wrap around at\n  >   narrow widths for sure okay\n  > - second\n"
        )
    );
}

#[test]
fn stable_hash_map_orders_keys_the_same_in_every_map() {
    // With the default randomly seeded hasher each new map gets fresh
    // keys, so two maps holding the same keys iterate in different
    // orders; that seeding is what made instruction counts vary.
    let build = || {
        let mut map = StableHashMap::default();
        for index in 0..64 {
            map.insert(format!("heading-{index}"), index);
        }
        map.into_keys().collect::<Vec<_>>()
    };
    assert_eq!(build(), build());
}

#[test]
fn markdown_headings_fences_and_lists_keep_source_lines() {
    let source = "# Top\nbody\n\nChild\n-----\n* item\n```rust\n# not a heading\n```\n## Last\n";
    let view = markdown_outline_source(source);
    assert_eq!(view.lines().count(), source.lines().count());
    assert_eq!(view.lines().next(), Some("* Top"));
    assert_eq!(view.lines().nth(3), Some("** Child"));
    assert_eq!(view.lines().nth(4), Some(""));
    assert_eq!(view.lines().nth(5), Some("- item"));
    assert_eq!(view.lines().nth(6), Some("#+begin_src rust"));
    assert_eq!(view.lines().nth(7), Some("# not a heading"));
    assert_eq!(view.lines().nth(8), Some("#+end_src"));
    assert_eq!(view.lines().nth(9), Some("** Last"));
}

#[test]
fn markdown_literals_are_not_parsed_as_org() {
    let source = "---\ntitle: T\n---\n# Doc\n```org\n* fake\n#+end_src\n```\n#+TITLE stays\n: not fixed\nIndex foo\\[0] and \\(x\\).\n\nA | B\n--|--\n1 | 2\n\nCode:\n\n    * literal\n\nEnd.\n";
    let view = markdown_outline_source(source);
    let lines: Vec<_> = view.lines().collect();
    assert_eq!(lines.len(), source.lines().count());
    assert_eq!(lines[0], "#+begin_src yaml");
    assert_eq!(lines[2], "#+end_src");
    assert_eq!(lines[3], "* Doc");
    assert_eq!(lines[4], "#+begin_src org");
    assert_eq!(lines[5], ",* fake");
    assert_eq!(lines[6], ",#+end_src");
    assert_eq!(lines[7], "#+end_src");
    assert_eq!(lines[8], "\u{200B}#+TITLE stays");
    assert_eq!(lines[9], "\u{200B}: not fixed");
    assert_eq!(lines[10], "Index foo[0] and (x).");
    assert_eq!(lines[12], "| A | B |");
    assert_eq!(lines[13], "|---+---|");
    assert_eq!(lines[17], "#+begin_example");
    assert_eq!(lines[18], ",* literal");
    assert_eq!(lines[19], "#+end_example");
}

#[test]
fn a_lazy_continuation_line_stays_in_its_list_item() {
    let source = "- first item starts here\n  indented child para\n\n  second para of first\n\
                      lazy continuation line\n- second item\n";
    let view = markdown_outline_source(source);
    assert_eq!(
        view,
        "- first item starts here\n  indented child para\n\n  second para of first\n\
             \x20 lazy continuation line\n- second item\n"
    );
    // Org's item extent now takes the line: the first item ends where
    // the second begins.
    let items = crate::org_scan::list_items(&view, 0);
    assert_eq!(items[0].end, view.find("- second").unwrap());
    // Nested items take the column of their own marker, a numbered
    // item its wider marker, and a quote inside an item is left alone.
    assert_eq!(
        markdown_outline_source("- a\n  - b\n\n    more\nlazy\n"),
        "- a\n  - b\n\n    more\n    lazy\n"
    );
    assert_eq!(
        markdown_outline_source("1. a\n\n   more\nlazy\n"),
        "1. a\n\n   more\n   lazy\n"
    );
    assert_eq!(
        markdown_outline_source("- a\n\n  > q\n> lazy\n"),
        "- a\n\n  > q\n> lazy\n"
    );
    // A line already indented to the content, or deeper, is unchanged.
    assert_eq!(
        markdown_outline_source("- a\n\n  b\n   c\n"),
        "- a\n\n  b\n   c\n"
    );
}

#[test]
fn a_fence_in_a_list_item_keeps_its_indentation() {
    let view = markdown_outline_source("- a\n  ```sh\n  ls\n  ```\n- b\n");
    assert_eq!(view, "- a\n  #+begin_src sh\n  ls\n  #+end_src\n- b\n");
}

#[test]
fn unterminated_fences_keep_their_content() {
    let at_end = markdown_outline_source("text\n```sh\necho last\n");
    assert_eq!(at_end, "text\n#+begin_src sh\necho last\n#+end_src\n");
    let before_blank = markdown_outline_source("- item\n  ```sh\n  echo in\n\nAfter.\n");
    assert!(
        before_blank.contains("  echo in\n#+end_src\nAfter."),
        "{before_blank}"
    );
    let in_list = markdown_outline_source("- item\n  ```sh\n  echo in\n- next\n");
    assert!(in_list.contains("  echo in\n"), "{in_list}");
    assert!(!in_list.contains("#+end_src"), "{in_list}");
}

#[test]
fn markdown_links_to_repeated_headings_name_the_numbered_copy() {
    let source = "# Top\n## Dup\ntext\n## Dup\ntext\n[a](#dup) [b](#dup-1) [c](#top)\n";
    let view = markdown_outline_source(source);
    assert!(view.contains("[[line:2][a]]"), "{view}");
    assert!(view.contains("[[line:4][b]]"), "{view}");
    assert!(view.contains("[[*Top][c]]"), "{view}");
}

#[test]
fn markdown_anchor_collisions_keep_first_projection_target() {
    let source = "# First {#shared}\n# Second {#shared}\n# shared\n# Later {#first}\n[one](#shared) [two](#first)\n";
    let document = OutlineDocument::from_source(&MARKDOWN_MODE, source, Path::new("test.md"));
    assert_eq!(document.anchor_line("#shared"), Some(1));
    assert_eq!(document.anchor_line("#first"), Some(1));
    assert!(document.contains("[[*First][one]]"));
    assert!(document.contains("[[*First][two]]"));
    assert_eq!(document.anchor_line("#missing"), None);
}

#[test]
fn markdown_multiline_heading_anchor_matches_projection() {
    let source = "Foo\nBar\n=======\n[go](#foobar)\n";
    let document = OutlineDocument::from_source(&MARKDOWN_MODE, source, Path::new("test.md"));
    assert_eq!(document.anchor_line("#foobar"), Some(1));
    assert_eq!(document.anchor_line("#foo-bar"), None);
    assert!(document.contains("[[*Foo Bar][go]]"));
}

#[test]
fn markdown_slugs_match_github() {
    assert_eq!(
        super::markdown_slug("snake_case  and -- dashes!"),
        "snake_case--and----dashes"
    );
    let source = "# Intro\n# Intro\n# Intro 1\n[a](#intro-1)\n";
    let document = OutlineDocument::from_source(&MARKDOWN_MODE, source, Path::new("test.md"));
    assert_eq!(document.anchor_line("#intro-1"), Some(2));
    assert_eq!(document.anchor_line("#intro-1-1"), Some(3));
    let view = markdown_outline_source("# A_b\n[x](#a_b)\n");
    assert!(view.contains("[[*A_b][x]]"), "{view}");
}

#[test]
fn quoted_markdown_tables_stay_quote_text() {
    let view = markdown_outline_source("> | a | b |\n> |---|---|\n> | 1 | 2 |\n");
    assert_eq!(view, "> | a | b |\n> |---|---|\n> | 1 | 2 |\n");
}

#[test]
fn markdown_backslash_escapes_keep_literal_backslashes() {
    assert_eq!(markdown_outline_source("a \\[0] b\n"), "a [0] b\n");
    assert_eq!(markdown_outline_source("a \\\\[0] b\n"), "a \\[0] b\n");
    assert_eq!(markdown_outline_source("a \\\\\\[0] b\n"), "a \\[0] b\n");
    assert_eq!(markdown_outline_source("path \\\\ end\n"), "path \\ end\n");
}

/// The projection of `source` and the text of each literal span.
fn literal_texts(source: &str) -> (String, Vec<(String, LiteralKind)>) {
    let (text, spans) = markdown_outline_source_with_path(source, None);
    let literals = spans
        .iter()
        .map(|span| (text[span.start..span.end].to_owned(), span.kind))
        .collect();
    (text, literals)
}

#[test]
fn markdown_code_spans_and_escapes_are_literal_spans_of_the_projection() {
    use LiteralKind::Escaped;
    // A piece and the lengths of its fences.
    let piece =
        |text: &str, open: u16, close: u16| (text.to_owned(), LiteralKind::Code { open, close });
    let code = |text: &str| piece(text, 0, 0);
    let escaped = |text: &str| (text.to_owned(), Escaped);
    let fenced = |text: &str| piece(text, 1, 1);
    let (text, literals) = literal_texts(
        "# Use `$H$` and \\*\n\n\\* a `[[x][y]]` \\$5\n\n#+not `a` keyword\n\n\
             A | `b`\n--|--\n`c` | d\n\nWrapped `one\n  two` end. `` a`b `` and `` ` ``.\n",
    );
    assert_eq!(
        literals,
        [
            code("$H$"),
            escaped("*"),
            escaped("*"),
            fenced("`[[x][y]]`"),
            escaped("$"),
            // The `+` of the Org keyword look-alike is text, not strike.
            ("+".to_owned(), LiteralKind::Text),
            fenced("`a`"),
            fenced("`b`"),
            fenced("`c`"),
            // A span over two lines: a piece per line, the opening
            // fence on the first and the closing one on the last.
            piece("`one", 1, 0),
            piece("two`", 0, 1),
            // One padding space each side belongs to the fences.
            piece("`` a`b ``", 3, 3),
            piece("`` ` ``", 3, 3),
        ],
        "{text}"
    );
    // An escaped first character, a keyword-like line and a table row
    // without its outer pipes all shift what follows; the spans follow.
    assert!(text.contains("\n\u{200B}* a `[[x][y]]` $5\n"), "{text}");
    assert!(text.contains("\n\u{200B}#+not `a` keyword\n"), "{text}");
    assert!(text.contains("\n| A | `b` |\n"), "{text}");
}

#[test]
fn markdown_titles_and_labels_share_projected_literal_coordinates() {
    let source = "Preamble λ\n\n# Use `$x$` and \\$z$\n\n[λ `$x$` \\*v* a\\|b](https://example.invalid/label)\n";
    for escapes in [Escapes::Dropped, Escapes::Typed] {
        let document = OutlineDocument::from_source_with(
            &crate::document::mode::MARKDOWN_MODE,
            source,
            Path::new("n.md"),
            escapes,
        );
        let spans: Vec<_> = document
            .literals()
            .view(0..document.len())
            .iter()
            .map(|span| (span.start, span.end, span.kind))
            .collect();
        assert!(spans.windows(2).all(|pair| pair[0].1 <= pair[1].0));
        let pieces: Vec<_> = spans
            .iter()
            .map(|&(start, end, kind)| (&document[start..end], kind))
            .collect();
        assert_eq!(
            pieces
                .iter()
                .filter(|&&(text, kind)| text == "$x$"
                    && kind == LiteralKind::Code { open: 0, close: 0 })
                .count(),
            2
        );
        let slash = if escapes == Escapes::Typed {
            "\\*"
        } else {
            "*"
        };
        assert!(
            pieces
                .iter()
                .any(|&(text, kind)| text.starts_with(slash) && kind == LiteralKind::Escaped),
            "{pieces:?}"
        );
        let pipe = if escapes == Escapes::Typed {
            "\\|"
        } else {
            "|"
        };
        assert!(
            pieces
                .iter()
                .any(|&(text, kind)| text.starts_with(pipe) && kind == LiteralKind::Escaped),
            "{pieces:?}"
        );
        let start = document.find("* Use").unwrap();
        let section = document.section(start..document.len());
        let global: Vec<_> = spans
            .iter()
            .copied()
            .filter(|span| span.0 >= start)
            .map(|(a, b, k)| (a - start, b - start, k))
            .collect();
        assert_eq!(
            section
                .literals()
                .view(0..section.len())
                .iter()
                .map(|span| (span.start, span.end, span.kind))
                .collect::<Vec<_>>(),
            global
        );
        let title = &document.structure().headings[0].title;
        let dollar = if escapes == Escapes::Typed {
            "\\$z$"
        } else {
            "$z$"
        };
        assert_eq!(title, &format!("Use $x$ and {dollar}"));
        assert_eq!(section.structure().headings[0].title, *title);
    }
}

#[test]
fn table_pipe_projection_keeps_literal_offsets_and_code_fences() {
    let source = "Form | Meaning\n---|---\n`a \\| b` | hé\\|\\|\n";
    for style in [Escapes::Typed, Escapes::Dropped] {
        let (text, spans, _, _) = super::markdown_projection(source, None, style);
        let pieces: Vec<_> = spans
            .iter()
            .map(|span| (&text[span.start..span.end], span.kind))
            .collect();
        let code = if style == Escapes::Typed {
            "`a \\| b`"
        } else {
            "`a | b`"
        };
        let pipe = if style == Escapes::Typed { "\\|" } else { "|" };
        assert_eq!(
            pieces,
            [
                (code, LiteralKind::Code { open: 1, close: 1 }),
                (pipe, LiteralKind::Escaped),
                (pipe, LiteralKind::Escaped)
            ]
        );
        assert!(text.lines().last().unwrap().ends_with(" |"), "{text}");
        assert_eq!(text.lines().count(), source.lines().count());
        for span in &spans {
            assert!(text.is_char_boundary(span.start) && text.is_char_boundary(span.end));
            assert!(!text[span.start..span.end].contains('\n'));
        }
    }
}

#[test]
fn table_link_destination_pipes_are_protected_without_being_literal() {
    let source = "| A | B |\n|---|---|\n| [x](https://e.invalid/a\\|b) | c |\n";
    for style in [Escapes::Typed, Escapes::Dropped] {
        let (text, spans, _, _) = super::markdown_projection(source, None, style);
        let pieces: Vec<_> = spans
            .iter()
            .map(|span| (&text[span.start..span.end], span.kind))
            .collect();
        assert_eq!(pieces, [("|", LiteralKind::Protected)], "{text}");
        assert!(text.contains("[[https://e.invalid/a|b][x]]"), "{text}");
    }
    let literals = Literals::new(super::markdown_projection(source, None, Escapes::Dropped).1);
    assert!(
        !literals
            .view(0..source.len() + 8)
            .overlaps(0, source.len() + 8)
    );
}

#[test]
fn table_pipe_normalization_preserves_padded_fences_and_prose_code() {
    let source = "Outside `a \\| b`.\n\n| Form | Meaning |\n|---|---|\n| `` a \\| b `` | end |\n";
    let (text, spans, _, _) = super::markdown_projection(source, None, Escapes::Dropped);
    let pieces: Vec<_> = spans
        .iter()
        .map(|span| (&text[span.start..span.end], span.kind))
        .collect();
    assert_eq!(
        pieces,
        [
            ("`a \\| b`", LiteralKind::Code { open: 1, close: 1 }),
            ("`` a | b ``", LiteralKind::Code { open: 3, close: 3 })
        ]
    );
}

#[test]
fn table_code_pipe_escapes_match_the_markdown_parser() {
    for count in 1..=3 {
        let source = format!(
            "| Form | Meaning |\n|---|---|\n| `a {}| b` | end |\n",
            "\\".repeat(count)
        );
        let parsed = Parser::new_ext(&source, markdown_options())
            .find_map(|event| {
                if let Event::Code(text) = event {
                    Some(text.into_string())
                } else {
                    None
                }
            })
            .unwrap();
        for style in [Escapes::Dropped, Escapes::Typed] {
            let (text, spans, _, _) = super::markdown_projection(&source, None, style);
            let span = spans
                .iter()
                .find(|span| matches!(span.kind, LiteralKind::Code { .. }))
                .unwrap();
            let shown = &text[span.start + 1..span.end - 1];
            if style == Escapes::Dropped {
                assert_eq!(shown, parsed, "source={source}");
            } else {
                assert_eq!(shown, format!("a {}| b", "\\".repeat(count)));
            }
        }
    }
}

#[test]
fn a_section_views_its_documents_literal_spans() {
    let source = "# A\n\n`x` one\n\n# B\n\n`y` two\n";
    let document = OutlineDocument::from_source(&MARKDOWN_MODE, source, Path::new("n.md"));
    let start = document
        .find("# B")
        .unwrap_or_else(|| document.find("* B").unwrap());
    let section = document.section(start..document.len());
    let view = section.literals().view(0..section.len());
    let spans: Vec<_> = view
        .iter()
        .map(|span| &section[span.start..span.end])
        .collect();
    assert_eq!(spans, ["`y`"]);
    let tick = section.find('`').unwrap();
    assert!(view.overlaps(tick, tick + 1));
    assert!(!view.overlaps(0, 1));
}

#[test]
fn markdown_links_become_shared_navigation_targets() {
    let source = "# Local Target\n[jump](#local-target) [other](other.md#remote-heading) [code](main.rs) [web](https://example.org/guide#install) [uri](ab:c.md#x) [colon-file](a:b.md#x)\n";
    let view = markdown_outline_source(source);
    assert!(view.contains("[[*Local Target][jump]]"));
    assert!(view.contains("[[file:other.md::#remote-heading][other]]"));
    assert!(view.contains("[[file:main.rs][code]]"));
    assert!(
        view.contains("[[https://example.org/guide#install][web]]"),
        "{view}"
    );
    assert!(view.contains("[[ab:c.md#x][uri]]"), "{view}");
    assert!(view.contains("[[file:a:b.md::#x][colon-file]]"), "{view}");
    assert_eq!(
        OutlineDocument::from_source(&MARKDOWN_MODE, "# Remote Heading\n", Path::new("test.md"))
            .anchor_line("#remote-heading"),
        Some(1)
    );
}

#[test]
fn markdown_heading_links_become_shared_navigation_targets() {
    let source =
        "# Read [the docs](https://example.org/guide) and [guides](#read-the-docs-and-guides)\n";
    let view = markdown_outline_source(source);
    assert_eq!(
        view.lines().next(),
        Some(
            "* Read [[https://example.org/guide][the docs]] and [[*Read the docs and guides][guides]]"
        )
    );
}

#[test]
fn adjacent_heading_code_labels_keep_their_literal_boundaries() {
    for style in [Escapes::Dropped, Escapes::Typed] {
        let source = "# [`a`](one)[`b`](two)\n";
        let (text, spans, _, _) = super::markdown_projection(source, None, style);
        assert_eq!(
            text.lines().next(),
            Some("* [[file:one][a]][[file:two][b]]")
        );
        let literals: Vec<_> = spans
            .iter()
            .filter(|span| matches!(span.kind, LiteralKind::Code { .. }))
            .map(|span| (&text[span.start..span.end], span.kind))
            .collect();
        assert_eq!(
            literals,
            [
                ("a", LiteralKind::Code { open: 0, close: 0 }),
                ("b", LiteralKind::Code { open: 0, close: 0 }),
            ],
            "{text}"
        );
    }
}

#[test]
fn adjacent_heading_escaped_labels_keep_their_literal_boundaries() {
    for style in [Escapes::Dropped, Escapes::Typed] {
        let source = "# [a](one)[\\*](two)\n";
        let (text, spans, _, _) = super::markdown_projection(source, None, style);
        let line = text.lines().next().unwrap();
        let label = if style == Escapes::Typed { "\\*" } else { "*" };
        let label_start = line.find(&format!("][{label}]]")).unwrap() + 2;
        let escaped = spans
            .iter()
            .find(|span| span.kind == LiteralKind::Escaped)
            .unwrap();
        assert_eq!(escaped.start, label_start);
        assert_eq!(&text[escaped.start..escaped.end], label);
    }
}

#[test]
fn markdown_dot_only_link_targets_stay_plain_text() {
    let source = "[a](.) [b](..) [c](...) [d](./) [e](../) [f](....) [g](< .. >)\n\
                      [x](./x.md) [y](../y.org) [z](../..)\n";
    let view = markdown_outline_source(source);
    let first = view.lines().next().unwrap();
    assert_eq!(first, "a b c d e f g");
    assert!(view.contains("[[file:./x.md][x]]"));
    assert!(view.contains("[[file:../y.org][y]]"));
    assert!(view.contains("[[file:../..][z]]"));
}

#[test]
fn markdown_dot_only_prose_and_backticks_are_not_links() {
    let root = std::env::temp_dir().join(format!("pere-md-dots-{}", std::process::id()));
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    // A file literally named `...` must still not turn `...` into a link.
    std::fs::write(sub.join("..."), "dots\n").unwrap();
    std::fs::write(sub.join("x.md"), "# x\n").unwrap();
    std::fs::write(root.join("y.org"), "* y\n").unwrap();
    let note = sub.join("note.md");
    let source = "Prose . and .. and ... and wait.... end.\n\
                      `.` `..` `...` `./` `../` `x.md` `../y.org`\n";
    let view = MARKDOWN_MODE.prepare(source, Some(&note)).text.into_owned();
    assert!(view.starts_with("Prose . and .. and ... and wait.... end.\n"));
    assert_eq!(view.matches("[[").count(), 2, "{view}");
    assert!(view.contains("`.` `..` `...` `./` `../` [[file:"));
    assert!(view.contains("x.md][x.md]]"));
    assert!(view.contains("y.org][../y.org]]"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn markdown_backticks_link_only_existing_files() {
    let root = std::env::temp_dir().join(format!("pere-md-links-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let note = root.join("note.md");
    std::fs::write(root.join("source.rs"), "fn main() {}\n").unwrap();
    let source = "`source.rs` and `missing.rs` and `let x = 1`\n```rust\n`source.rs`\n```\n";
    let view = MARKDOWN_MODE.prepare(source, Some(&note)).text.into_owned();
    assert_eq!(view.matches("[[file:").count(), 1);
    assert!(view.contains("[source.rs]]"));
    assert!(view.contains("`missing.rs`"));
    assert!(view.contains("`let x = 1`"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn markdown_backtick_commit_resolves_once_to_embedded_target() {
    use crate::test_fixtures::{git, git_commit};
    let root = std::env::temp_dir().join(format!("pere-md-commit-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    std::fs::write(root.join("note.md"), "test\n").unwrap();
    git(&root, &["add", "note.md"]);
    git_commit(&root, "sample");
    let head = || {
        git(&root, &["rev-parse", "--short", "HEAD"])
            .trim()
            .to_owned()
    };
    let mut sha = head();
    // A hash with no digit or no letter is not linked; commit again until
    // this repository has one that is.
    while !super::looks_like_commit(&sha) {
        git_commit(&root, "again");
        sha = head();
    }
    let source = format!("`{sha}` and `{sha}` and `not-a-sha` and `20260928`\n");
    let view = MARKDOWN_MODE
        .prepare(&source, Some(&root.join("note.md")))
        .text
        .into_owned();
    assert_eq!(view.matches("[[file:").count(), 2);
    assert!(view.contains(&format!("peregrine-commit/{sha}")));
    assert!(view.contains("`not-a-sha`"));
    assert!(view.contains("`20260928`"));
    assert!(!super::looks_like_commit("deadbeef"));
    let path = root.join("note.md");
    let cancelled_source = format!("`{sha}`\n");
    let marker = format!("peregrine-commit/{sha}");
    let (ready, started) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let (done, result) = mpsc::channel();
    let job = WorkerJob::spawn("Markdown root cancellation", move |_| {
        ready.send(()).unwrap();
        wait.recv().unwrap();
        let (projected, _) =
            super::markdown_outline_source_with_path(&cancelled_source, Some(&path));
        done.send(projected).unwrap();
        Ok(())
    });
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    job.cancel();
    resume.send(()).unwrap();
    let projected = result.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!projected.contains(&marker));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn section_elements_share_prepared_fold_indices_for_org_and_projected_markdown() {
    for (mode, source) in [
        (
            &crate::document::mode::ORG_MODE,
            "* Before\nbody\n* Tasks\n- item\n  text\n  - child\n",
        ),
        (
            &crate::document::mode::MARKDOWN_MODE,
            "# Before\nbody\n# Tasks\n- item\n  text\n  - child\n",
        ),
    ] {
        let document = OutlineDocument::from_source(mode, source, Path::new("fold-facts"));
        let heading = document.structure().headings[1].offset;
        let section = document.section(heading..document.len());
        let elements = mode.elements().unwrap();
        let item = document.find("- item").unwrap();
        assert!(ptr::eq(document.structure(), section.structure()));
        let (_, bytes) = crate::org_scan::tests::source_bytes_during(|| {
            assert_eq!(
                elements.element_at(&section, item),
                pere_core::mode::Element::Item
            );
            assert_eq!(elements.list_items(&section, item).len(), 2);
            assert!(elements.entry_shows_text(&section, heading, false));
        });
        assert_eq!(bytes, 0);
    }
}

const HTML_COMMENTS: &str = "# Title\n\nSome text with an <!-- inline\nnote --> in it.\n\n\
    <!-- A block comment\n* looks like a heading\n#+begin_src\n\n-->\n\nAfter.\n";

#[test]
fn markdown_html_comments_are_comment_spans_of_the_projection() {
    let (text, literals) = literal_texts(HTML_COMMENTS);
    let comment = |text: &str| (text.to_owned(), LiteralKind::Comment);
    assert_eq!(
        literals,
        [
            comment("<!-- inline"),
            comment("note -->"),
            comment("<!-- A block comment"),
            comment("* looks like a heading"),
            comment("#+begin_src"),
            comment("-->"),
        ],
        "{text}"
    );
    // Lines Org would read as a heading or keyword keep the prose escape.
    assert!(
        text.contains("\n\u{200B}* looks like a heading\n"),
        "{text}"
    );
    assert!(text.contains("\n\u{200B}#+begin_src\n"), "{text}");
}

#[test]
fn markdown_html_comments_render_in_the_comment_face() {
    let rendered = render_markdown(HTML_COMMENTS, 80);
    assert_eq!(
        rendered,
        crate::render::with_bullets(
            "{1} Title\n\n  Some text with an <!-- inline note --> in it.\n\n  \
             <!-- A block comment\n  * looks like a heading\n  #+begin_src\n\n  -->\n\n  After.\n"
        )
    );
    let path = Path::new("comments.md");
    let org = MARKDOWN_MODE.prepare(HTML_COMMENTS, Some(path));
    let coloured = crate::render::render_document(
        &org,
        org.literal_view(),
        crate::render::ParagraphLayout::for_mode(&MARKDOWN_MODE),
        80,
        true,
    );
    let face = crate::faces::current().face(crate::faces::ORG_COMMENT).ansi;
    for piece in ["<!-- inline", "* looks like a heading", "-->"] {
        assert!(
            coloured.contains(&format!("{face}{piece}")),
            "{piece}: {coloured:?}"
        );
    }
    assert!(!coloured.contains(&format!("{face}After.")), "{coloured:?}");
}

#[test]
fn markdown_heading_proofs_preserve_title_columns() {
    use super::Affinity;
    let path = Path::new("README.md");
    for raw in [
        "## Installation ##\n\nRun the installer.\n",
        "Installation\n============\n\nRun the installer.\n",
        "Installation\n------------\n\nRun the installer.\n",
        "## Café ##\n\nRun the installer.\n",
    ] {
        let document = OutlineDocument::from_source(CATALOG.mode_for(path), raw, path);
        let title = if raw.contains("Café") {
            "Café"
        } else {
            "Installation"
        };
        let prepared_at = document.find(title).unwrap();
        let source_at = raw.find(title).unwrap();
        for (delta, _) in title.char_indices() {
            let origin = document
                .position(prepared_at + delta, Affinity::Before)
                .unwrap()
                .copied_origin()
                .unwrap();
            assert_eq!(origin.offset, source_at + delta, "{raw:?}");
        }
        let marker = document
            .position(0, Affinity::Before)
            .unwrap()
            .copied_origin()
            .unwrap();
        assert_eq!(marker.offset, 0, "{raw:?}");
    }
}

#[test]
fn markdown_formatted_heading_does_not_gain_producer_proof() {
    let path = Path::new("README.md");
    let raw = "## *Installation* ##\n\nRun the installer.\n";
    let (_, _, _, spans) = super::markdown_projection(raw, Some(path), super::Escapes::Dropped);
    assert!(spans.is_empty());
}

#[test]
fn markdown_heading_source_positions_reverse_to_their_prepared_bytes() {
    use crate::position::Origin;
    let path = Path::new("README.md");
    let mut failures = Vec::new();
    for (raw, source_offset, prepared_offset) in [
        ("## Installation ##\n", 0, 0),
        ("## A ##\n", 0, 0),
        ("  ## Indented ##\n", 0, 0),
        ("## Title ##\r\n", 0, 0),
        ("Installation\n------------\n", 1, 4),
        ("Installation\n============\n", 0, 2),
        ("Installation\n------------\n", 0, 3),
        ("  Installation\n  ------------\n", 0, 0),
        ("  Installation\n  ============\n", 0, 0),
    ] {
        let document = OutlineDocument::from_source(CATALOG.mode_for(path), raw, path);
        let snapshot = document.origins().resolve(0).unwrap().source;
        let origin = Origin {
            source: snapshot,
            offset: source_offset,
        };
        let actual = document.origins().locate(&origin);
        if actual != Some(prepared_offset) {
            failures.push((raw, actual, prepared_offset));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn body_bounds_and_section_bases_share_the_prepared_owner() {
    let card = REGION_CARD;
    let document = OutlineDocument::org(card);
    let body = document.body_range();
    assert_eq!(document.body_text(), card);
    assert_eq!(body.len(), card.len());
    assert!(document.starts_at_body(body.start));
    let local = card.find("* Context").unwrap()..card.len();
    let section = document.section(local.clone());
    assert_eq!(section.canonical_range(), document.prepared_range(local));
    assert!(!document.starts_at_body(section.canonical_range().start));
    assert_eq!(
        &*document.section_prepared(section.canonical_range()),
        &*section
    );
    assert_eq!(document.body_offset(body.end), Some(card.len()));
    assert_eq!(document.body_offset(body.end + 1), None);
    let (_, allocations) = count_allocations(|| {
        for _ in 0..128 {
            black_box(document.starts_at_body(body.start));
            black_box(document.body_offset(body.end));
        }
    });
    assert_eq!(allocations, 0);
}

#[test]
fn generated_prefix_keeps_canonical_structure_and_source_lines() {
    let source = REGION_CARD.replace(
        "* Context\n",
        "* Context :: [[file:item.org][Linked]]\n:PROPERTIES:\n:ID: context-id\n:BASE-DIRECTORY: /project/base\n:END:\n",
    );
    let document = OutlineDocument::org(&source);
    let body = document.body_range();
    assert!(body.start > 0);
    let start = source.find("* Context").unwrap();
    let end = source.find("* Scope").unwrap();
    let canonical = document.prepared_range(start..end);
    let structure = document.structure();
    let heading = structure
        .headings
        .iter()
        .find(|h| h.offset == canonical.start)
        .unwrap();
    assert_eq!(heading.end, canonical.end);
    assert_eq!(
        &document.position_text()[heading.title_range.clone()],
        "Context :: [[file:item.org][Linked]]"
    );
    assert_eq!(
        structure
            .property_section("context-id", false, body.clone())
            .unwrap(),
        Some((canonical.clone(), true))
    );
    let target = source.find("file:item.org").unwrap();
    let target = document.prepared_range(target..target).start;
    assert_eq!(
        document
            .link_target_text(Some(target), "file:item.org")
            .unwrap(),
        "file:/project/base/item.org"
    );
    let section = document.section_prepared(canonical.clone());
    assert_eq!(section.canonical_range(), canonical);
    assert_eq!(
        section.line_column(target, || Ok(())).unwrap(),
        Some((
            source[..source.find("file:item.org").unwrap()]
                .lines()
                .count(),
            16
        ))
    );
    assert_eq!(
        document
            .position(body.end, Affinity::After)
            .unwrap()
            .copied_origin()
            .unwrap()
            .offset,
        source.len()
    );
}
