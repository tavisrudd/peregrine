//! Mode packages: one owner per pattern, remaps, tiers and lookup cost.

use super::*;
use package::{ModePackage, Rules, Tier, overlaps};

static C_PACKAGE: ModePackage = ModePackage {
    name: "test/c",
    modes: &[&C_MODE],
    rules: Rules {
        extensions: &[(Pattern::Extension("c"), &C_MODE)],
        ..Rules::NONE
    },
    ..ModePackage::EMPTY
};

/// Claims C's extension a second time, in another case.
static CPP_CLAIMING_C: ModePackage = ModePackage {
    name: "test/cpp-claim",
    modes: &[&CPP_MODE],
    rules: Rules {
        extensions: &[(Pattern::Extension("C"), &CPP_MODE)],
        ..Rules::NONE
    },
    ..ModePackage::EMPTY
};

/// Wants C's files the declared way.
static CPP_REMAPPING_C: ModePackage = ModePackage {
    name: "test/cpp-remap",
    modes: &[&CPP_MODE],
    remaps: &[(&C_MODE, &CPP_MODE)],
    ..ModePackage::EMPTY
};

static PERL_SUFFIX: ModePackage = ModePackage {
    name: "test/perl",
    modes: &[&PERL_MODE],
    rules: Rules {
        extensions: &[(Pattern::NameGlob("*.pm"), &PERL_MODE)],
        ..Rules::NONE
    },
    ..ModePackage::EMPTY
};

/// Claims the same glob in the late tier, which also admits it.
static RUBY_LATE: ModePackage = ModePackage {
    name: "test/ruby-late",
    modes: &[&RUBY_MODE],
    rules: Rules {
        late_globs: &[(Pattern::NameGlob("*.pm"), &RUBY_MODE)],
        ..Rules::NONE
    },
    ..ModePackage::EMPTY
};

static CROSS_TIER: &[&ModePackage] = &[&PERL_SUFFIX, &RUBY_LATE];
static PLANTED: &[&ModePackage] = &[&C_PACKAGE, &CPP_CLAIMING_C];
static REMAPPED: &[&ModePackage] = &[&C_PACKAGE, &CPP_REMAPPING_C];

#[test]
fn a_pattern_two_native_packages_claim_is_rejected_and_a_remap_is_not() {
    assert_eq!(
        overlaps(PLANTED),
        [package::Overlap {
            pattern: "extension c".to_owned(),
            first: "test/c",
            second: "test/cpp-claim",
        }]
    );
    assert_eq!(overlaps(REMAPPED), []);
    // One pattern has one owner whatever tier each package files it in.
    assert!(Tier::Extension.admits(&Pattern::NameGlob("*.pm")));
    assert!(Tier::Late.admits(&Pattern::NameGlob("*.pm")));
    assert_eq!(
        overlaps(CROSS_TIER),
        [package::Overlap {
            pattern: "name-glob *.pm".to_owned(),
            first: "test/perl",
            second: "test/ruby-late",
        }]
    );
    let catalog = Catalog::new(REMAPPED);
    assert_eq!(catalog.mode_for(Path::new("x.c")), &CPP_MODE);
    // The remap applies to whatever selects the mode, content included.
    assert_eq!(
        catalog.mode_for_content(Path::new("blob"), b"-*- c -*-\n"),
        &CPP_MODE
    );
    assert_eq!(catalog.mode_for_type("c").unwrap(), &CPP_MODE);
}

#[test]
fn search_globs_and_stdin_names_follow_remaps() {
    let catalog = Catalog::new(REMAPPED);
    // A C++ search covers the C files the remap gives C++ mode.
    assert!(
        catalog.file_globs(&CPP_MODE).contains(&"*.c".to_owned()),
        "{:?}",
        catalog.file_globs(&CPP_MODE)
    );
    // Standard input typed as C++ takes the remapped C rule's extension.
    let path = catalog.stdin_path(Path::new("dir"), &CPP_MODE);
    assert_eq!(path, Path::new("dir").join(format!("{STDIN_NAME}.c")));
    assert_eq!(catalog.mode_for(&path), &CPP_MODE);
    let typed = catalog.mode_for_type("c").unwrap();
    assert_eq!(
        catalog.mode_for(&catalog.stdin_path(Path::new("dir"), typed)),
        &CPP_MODE
    );
}

#[test]
fn native_packages_claim_each_pattern_once_in_its_tier() {
    assert_eq!(overlaps(PACKAGES), []);
    for package in PACKAGES {
        for (tier, (pattern, mode)) in package.rules.all() {
            assert!(
                tier.admits(pattern),
                "{} {mode:?} in {tier:?}",
                package.name
            );
            assert!(package.modes.contains(mode), "{} {mode:?}", package.name);
        }
    }
    // Each mode belongs to one package.
    for (index, mode) in MODES.iter().enumerate() {
        assert!(!MODES[index + 1..].contains(mode), "{mode:?}");
    }
}

#[test]
fn tiers_admit_only_their_kind_of_rule() {
    assert!(Tier::Extension.admits(&Pattern::NameGlob("*.pm")));
    assert!(!Tier::Extension.admits(&Pattern::NameGlob("*.conf.*")));
    assert!(!Tier::NameGlob.admits(&Pattern::Extension("rs")));
    assert!(Tier::Virtual.admits(&Pattern::Commit));
    assert!(!Tier::PathGlob.admits(&Pattern::NameGlob("*")));
}

#[test]
fn the_package_roles_supply_fallback_launcher_and_directory_icon() {
    assert_eq!(Catalog::BUILTIN.fallback(), &FUNDAMENTAL_MODE);
    assert_eq!(placeholder_mode(), &FUNDAMENTAL_MODE);
    assert_eq!(launcher_mode(), &DIRECTORY_MODE);
    // A catalog with no package claiming the fallback still answers.
    assert_eq!(
        Catalog::new(REMAPPED).mode_for(Path::new("unknown.document")),
        &FUNDAMENTAL_MODE
    );
}

#[test]
fn content_detection_allocates_nothing() {
    let probes: [(&str, &[u8]); 6] = [
        ("script", b"#!/usr/bin/env python3\n"),
        ("blob", b"\x89PNG\r\n\x1a\nrest"),
        ("app.conf", b"<?xml version=\"1.0\"?>\n<a/>\n"),
        ("notes.txt", b"-*- org -*-\n"),
        ("data", b"---\na: 1\n"),
        (
            "main.rs",
            b"fn main() {}\n# Local Variables:\n# mode: c\n# End:\n",
        ),
    ];
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        for _ in 0..100 {
            for (path, content) in probes {
                std::hint::black_box(Catalog::BUILTIN.mode_for_content(
                    std::hint::black_box(Path::new(path)),
                    std::hint::black_box(content),
                ));
            }
        }
    });
    assert_eq!(allocations, 0);
}
