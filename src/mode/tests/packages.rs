//! Mode packages: one owner per pattern, remaps, tiers and lookup cost.

use super::*;
use package::{ModePackage, Role, Roles, Rules, Tier, overlaps};

#[test]
fn tally_is_only_in_the_test_package() {
    assert!(
        !VIEWER
            .modes
            .iter()
            .any(|mode| std::ptr::eq(*mode, &TALLY_MODE))
    );
    assert!(
        !VIEWER
            .rules
            .virtual_paths
            .iter()
            .any(|(_, mode)| std::ptr::eq(*mode, &TALLY_MODE))
    );
    assert!(std::ptr::eq(
        crate::test_fixtures::CATALOG.mode_for(Path::new(TALLY_PATH)),
        &TALLY_MODE,
    ));
}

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

/// Claims every role a catalog's callers ask for, and no pattern.
static ROLES: ModePackage = ModePackage {
    name: "test/roles",
    modes: &[&FUNDAMENTAL_MODE, &DIRECTORY_MODE, &INSPECTION_MODE],
    roles: Roles {
        fallback: Some(&FUNDAMENTAL_MODE),
        launcher: Some(&DIRECTORY_MODE),
        directory: Some(&DIRECTORY_MODE),
        inspection: Some(&INSPECTION_MODE),
    },
    ..ModePackage::EMPTY
};

/// Claims the launcher role over [`ROLES`]'s, as a later package wins.
static LATER_LAUNCHER: ModePackage = ModePackage {
    name: "test/later-launcher",
    modes: &[&TEXT_MODE],
    roles: Roles {
        launcher: Some(&TEXT_MODE),
        ..Roles::NONE
    },
    ..ModePackage::EMPTY
};

/// Claims every role but the inspection buffer's.
static NO_INSPECTION: ModePackage = ModePackage {
    name: "test/no-inspection",
    modes: &[&FUNDAMENTAL_MODE, &DIRECTORY_MODE],
    roles: Roles {
        fallback: Some(&FUNDAMENTAL_MODE),
        launcher: Some(&DIRECTORY_MODE),
        directory: Some(&DIRECTORY_MODE),
        inspection: None,
    },
    ..ModePackage::EMPTY
};

static CROSS_TIER: &[&ModePackage] = &[&PERL_SUFFIX, &RUBY_LATE];
static PLANTED: &[&ModePackage] = &[&C_PACKAGE, &CPP_CLAIMING_C];
static REMAPPED: &[&ModePackage] = &[&ROLES, &C_PACKAGE, &CPP_REMAPPING_C];
static RELAUNCHED: &[&ModePackage] = &[&ROLES, &LATER_LAUNCHER];
static UNCLAIMED: &[&ModePackage] = &[&C_PACKAGE];
static UNCLAIMED_INSPECTION: &[&ModePackage] = &[&C_PACKAGE, &NO_INSPECTION];

// Role claims evaluated at compile time over planted lists. Catalog
// construction checks the same claims when the binary is built.
const PLANTED_UNCLAIMED: Option<Role> = Role::unclaimed(UNCLAIMED);
const PLANTED_UNCLAIMED_INSPECTION: Option<Role> = Role::unclaimed(UNCLAIMED_INSPECTION);
const APPLICATION_UNCLAIMED: Option<Role> =
    Role::unclaimed(crate::test_fixtures::APPLICATION_PACKAGES);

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
    assert_eq!(overlaps(crate::test_fixtures::APPLICATION_PACKAGES), []);
    for package in crate::test_fixtures::APPLICATION_PACKAGES {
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
    for (index, mode) in builtin_modes().iter().enumerate() {
        assert!(!builtin_modes()[index + 1..].contains(mode), "{mode:?}");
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
fn the_package_roles_supply_fallback_launcher_directory_and_inspection() {
    let builtin = &crate::test_fixtures::CATALOG;
    assert_eq!(builtin.fallback(), &FUNDAMENTAL_MODE);
    assert_eq!(builtin.launcher(), &DIRECTORY_MODE);
    assert_eq!(builtin.inspection(), &INSPECTION_MODE);
    assert_eq!(
        builtin.listing_icon(Path::new("dir"), true).glyph,
        DIRECTORY_MODE.icon().glyph
    );
    // The roles come from whichever packages claim them: a later package's
    // claim wins, and a path no rule matches gets the claimed fallback.
    let relaunched = Catalog::new(RELAUNCHED);
    assert_eq!(relaunched.launcher(), &TEXT_MODE);
    assert_eq!(
        relaunched.mode_for(Path::new("unknown.document")),
        &FUNDAMENTAL_MODE
    );
    // A package list that leaves a role unclaimed is refused.
    let refused = std::panic::catch_unwind(|| Catalog::new(UNCLAIMED).fallback()).unwrap_err();
    assert_eq!(
        refused.downcast_ref::<&str>(),
        Some(&"no mode package claims the fallback role")
    );
}

#[test]
fn the_build_time_role_validator_finds_a_planted_unclaimed_role() {
    assert!(matches!(PLANTED_UNCLAIMED, Some(Role::Fallback)));
    assert!(matches!(
        PLANTED_UNCLAIMED_INSPECTION,
        Some(Role::Inspection)
    ));
    assert!(APPLICATION_UNCLAIMED.is_none());
    assert!(Role::unclaimed(REMAPPED).is_none());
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
                std::hint::black_box(crate::test_fixtures::CATALOG.mode_for_content(
                    std::hint::black_box(Path::new(path)),
                    std::hint::black_box(content),
                ));
            }
        }
    });
    assert_eq!(allocations, 0);
}

static FIRST_MINOR: pere_core::mode::MinorMode = pere_core::mode::MinorMode {
    name: Name::new(crate::command_name::Namespace::new(&["test"]), "first-mode"),
    ..pere_core::mode::MinorMode::BASE
};
static SECOND_MINOR: pere_core::mode::MinorMode = pere_core::mode::MinorMode {
    name: Name::new(
        crate::command_name::Namespace::new(&["test"]),
        "second-mode",
    ),
    ..pere_core::mode::MinorMode::BASE
};
static MINOR_PACKAGE: ModePackage = ModePackage {
    name: "test/minor",
    minor_modes: &[&FIRST_MINOR, &SECOND_MINOR],
    ..ModePackage::EMPTY
};
static WITH_MINOR: &[&ModePackage] = &[&ROLES, &MINOR_PACKAGE];

#[test]
fn the_catalog_walks_minor_modes_in_package_order() {
    let catalog = Catalog::new(WITH_MINOR);
    let names: Vec<_> = catalog
        .minor_modes()
        .map(|mode| mode.name.render(NameDisplay::Qualified))
        .collect();
    assert_eq!(names, ["test/first-mode", "test/second-mode"]);
}
