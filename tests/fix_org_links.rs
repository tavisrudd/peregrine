mod common;
#[path = "../src/test_root.rs"]
mod test_root;

use common::Sandbox;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Repo(PathBuf);

impl Repo {
    fn new() -> Self {
        let path = test_root::fixture_temp_root().join(format!(
            "pere-fix-links-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let repo = Self(path);
        repo.git(&["init", "-b", "main"]);
        repo.git(&["config", "user.email", "fixture@example.invalid"]);
        repo.git(&["config", "user.name", "Fixture"]);
        repo
    }

    fn git(&self, args: &[&str]) -> String {
        let result = Command::new("git")
            .arg("-C")
            .arg(&self.0)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn commit(&self, message: &str) -> String {
        self.git(&["add", "."]);
        self.git(&["commit", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn pere_at(&self, directory: &Path, args: &[&str]) -> Output {
        let sandbox = Sandbox::new();
        sandbox
            .viewer()
            .current_dir(directory)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap()
    }

    fn pere(&self, args: &[&str]) -> Output {
        self.pere_at(&self.0, args)
    }

    /// Check the common workflow without normalizing its final invocation mode.
    fn repair_workflow(
        &self,
        paths: &[&str],
        files: &[(&str, &str, &str)],
        status: i32,
        final_dry_run: bool,
        after_apply: impl FnOnce(),
    ) -> (Output, Output) {
        let apply_args = [&["fix-org-links"][..], paths].concat();
        let dry_args = [&["fix-org-links", "--dry-run"][..], paths].concat();
        let dry = self.pere(&dry_args);
        assert_eq!(dry.status.code(), Some(status), "{}", text(&dry));
        for (path, before, _) in files {
            assert_eq!(fs::read_to_string(self.0.join(path)).unwrap(), *before);
        }
        let applied = self.pere(&apply_args);
        assert_eq!(applied.status.code(), Some(status), "{}", text(&applied));
        assert_eq!(text(&dry), text(&applied));
        for (path, _, expected) in files {
            assert_eq!(fs::read_to_string(self.0.join(path)).unwrap(), *expected);
        }
        after_apply();
        let again = self.pere(if final_dry_run {
            &dry_args
        } else {
            &apply_args
        });
        assert_eq!(again.status.code(), Some(status), "{}", text(&again));
        assert!(text(&again).contains("0 repaired"));
        for (path, _, expected) in files {
            assert_eq!(fs::read_to_string(self.0.join(path)).unwrap(), *expected);
        }
        (applied, again)
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn text(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn repairs_are_dry_run_equivalent_conservative_and_idempotent() {
    let repo = Repo::new();
    repo.write("old.org", "* Target\n<<anchor>>\nOriginal body.\n");
    let base = repo.commit("base");
    // A detached original and a rebased successor with one identical patch.
    repo.git(&["checkout", "--detach", &base]);
    repo.write("unique.txt", "Unique patch.\n");
    let original = repo.commit("unique original");
    repo.git(&["checkout", "main"]);
    repo.write("drift.txt", "New parent.\n");
    repo.commit("parent drift");
    repo.git(&["cherry-pick", &original]);
    let successor = repo.git(&["rev-parse", "HEAD"]);
    // Another detached original has two reachable patch-ID successors.
    repo.git(&["checkout", "--detach", &base]);
    repo.write("ambiguous.txt", "Repeated patch.\n");
    let ambiguous = repo.commit("ambiguous original");
    repo.git(&["checkout", "main"]);
    repo.git(&["cherry-pick", &ambiguous]);
    repo.git(&["checkout", "-b", "duplicate", &base]);
    repo.write("other-parent.txt", "Another parent.\n");
    repo.commit("second parent");
    repo.git(&["cherry-pick", &ambiguous]);
    repo.git(&["checkout", "main"]);
    repo.git(&["mv", "old.org", "new.org"]);
    let renamed = repo.commit("rename");
    let short_rename = repo.git(&["rev-parse", "--short=8", &renamed]);
    let short_successor = repo.git(&["rev-parse", "--short=8", &successor]);
    let short_base = repo.git(&["rev-parse", "--short=8", &base]);
    let links = format!(
        "* Links\r\n\
         [[file-rev:{original}:old.org::anchor][unique λ\nlabel]]\r\n\
         [[file-rev:{ambiguous}:old.org][ambiguous]]\r\n\
         [[file-rev:{renamed}:old.org::anchor][renamed]]\r\n\
         [[file-rev:{base}:new.org][reverse rename]]\r\n\
         [[file-rev:{}:old.org][historical]]\r\n\
         [[file-rev:{renamed}:new.org::absent][missing anchor]]\r\n\
         [[file-rev:00000000:new.org][unavailable]]\r\n\
         [[file-rev:SHA:path::anchor-name][placeholder]]\r\n",
        &base[..7]
    );
    repo.write("links.org", &links);
    let negative = format!("[[file-rev:{renamed}:does-not-exist.org][negative fixture]]\n");
    repo.write("tests/fixtures/negative.org", &negative);
    repo.commit("link inputs");
    let refs = repo.git(&["show-ref"]);
    let expected = links
        .replace(
            &format!("{original}:old.org::anchor"),
            &format!("{short_successor}:old.org::anchor"),
        )
        .replace(
            &format!("{renamed}:old.org::anchor"),
            &format!("{short_rename}:new.org::anchor"),
        )
        .replace(&format!("{base}:new.org"), &format!("{short_base}:old.org"));
    let check_protected = || {
        assert_eq!(
            fs::read_to_string(repo.0.join("tests/fixtures/negative.org")).unwrap(),
            negative
        );
        assert_eq!(repo.git(&["show-ref"]), refs);
    };
    let files = [("links.org", links.as_str(), expected.as_str())];
    let (applied, _) = repo.repair_workflow(&[], &files, 1, false, check_protected);
    check_protected();
    let output = text(&applied);
    assert!(output.contains("2 patch-ID successors"), "{output}");
    assert!(
        output.contains("missing or invalid search target"),
        "{output}"
    );
    assert_eq!(output.matches("negative.org: skipped:").count(), 1);
    assert!(output.contains("3 repaired"), "{output}");
}

#[test]
fn selection_uses_tracked_files_and_subdirectory_invocation() {
    let repo = Repo::new();
    repo.write("target.org", "* Target\n");
    let pin = repo.commit("target");
    let original = format!("[[file-rev:{pin}:target.org][target]]\n");
    repo.write("a/first.org", &original);
    repo.write("b/second.org", &original);
    repo.write(
        "root-links.org",
        &format!("[[file-rev:{pin}:.][root directory]]\n"),
    );
    repo.commit("links");
    repo.write("a/untracked.org", &original);
    let applied = repo.pere_at(
        &repo.0.join("b"),
        &["fix-org-links", "../a", "../a/first.org"],
    );
    assert_eq!(
        applied.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    assert!(text(&applied).contains("1 repaired"));
    assert_eq!(
        fs::read_to_string(repo.0.join("b/second.org")).unwrap(),
        original
    );
    assert_eq!(
        fs::read_to_string(repo.0.join("a/untracked.org")).unwrap(),
        original
    );
    assert_eq!(
        repo.pere(&["fix-org-links", "a/untracked.org"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        repo.pere(&["fix-org-links", "--unknown"]).status.code(),
        Some(2)
    );
    assert_eq!(
        repo.pere(&["fix-org-links", "--dry-run", "a"])
            .status
            .code(),
        Some(0)
    );
    let directory = repo.pere(&["fix-org-links", "root-links.org"]);
    assert_eq!(directory.status.code(), Some(0), "{}", text(&directory));
    assert!(text(&directory).contains("1 repaired"));
    let help = repo.pere(&["fix-org-links", "--help"]);
    assert_eq!(help.status.code(), Some(0));
    assert!(text(&help).contains("Usage: pere fix-org-links"));
    repo.write("fix-org-links", "Literal file body.\n");
    let literal = repo.pere(&["--print", "--", "fix-org-links"]);
    assert_eq!(literal.status.code(), Some(0));
    assert!(text(&literal).contains("Literal file body."));
}

/// Org archives are Org source too: the repair covers every tracked file the
/// catalog's Org source globs match, and nothing else.
#[test]
fn tracked_org_archives_are_repaired_and_other_files_are_not() {
    let repo = Repo::new();
    repo.write("target.org", "* Target\n");
    let pin = repo.commit("target");
    let original = format!("[[file-rev:{pin}:target.org][target]]\n");
    repo.write("done.org_archive", &original);
    repo.write("notes.txt", &original);
    repo.commit("links");
    let (applied, _) = repo.repair_workflow(&[], &[], 0, true, || {});
    let output = text(&applied);
    assert!(output.contains("1 repaired"), "{output}");
    assert_ne!(
        fs::read_to_string(repo.0.join("done.org_archive")).unwrap(),
        original
    );
    assert_eq!(
        fs::read_to_string(repo.0.join("notes.txt")).unwrap(),
        original
    );
}

#[test]
fn planning_errors_do_not_apply_earlier_repairs() {
    let repo = Repo::new();
    repo.write("target.org", "* Target\n");
    let pin = repo.commit("target");
    let links = format!("[[file-rev:{pin}:target.org][target]]\n");
    repo.write("a-links.org", &links);
    fs::write(repo.0.join("z-binary.org"), [0xff, 0xfe]).unwrap();
    repo.commit("inputs");
    let output = repo.pere(&["fix-org-links"]);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        fs::read_to_string(repo.0.join("a-links.org")).unwrap(),
        links
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("not UTF-8"));
    assert!(output.stdout.is_empty());
}

#[test]
fn non_repository_usage_is_an_error() {
    let repo = Repo::new();
    let outside = repo.0.join("outside");
    fs::create_dir(&outside).unwrap();
    // Hide only this disposable fixture's Git directory.
    fs::rename(repo.0.join(".git"), repo.0.join("hidden-git")).unwrap();
    let output = repo.pere_at(&outside, &["fix-org-links"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("git rev-parse"));
}

#[test]
fn ambiguous_rename_history_never_selects_one_target() {
    let repo = Repo::new();
    repo.write("old.org", "* Shared\n");
    let base = repo.commit("base");
    repo.git(&["mv", "old.org", "first.org"]);
    repo.commit("first rename");
    repo.git(&["checkout", "-b", "other", &base]);
    repo.git(&["mv", "old.org", "second.org"]);
    repo.commit("second rename");
    repo.git(&["checkout", "main"]);
    repo.write("second.org", "* Shared\n");
    let both = repo.commit("both targets");
    let links = format!("[[file-rev:{both}:old.org][ambiguous rename]]\n");
    repo.write("links.org", &links);
    repo.commit("links");
    let result = repo.pere(&["fix-org-links", "links.org"]);
    assert_eq!(result.status.code(), Some(1));
    assert!(
        text(&result).contains("2 renamed targets"),
        "{}",
        text(&result)
    );
    assert_eq!(fs::read_to_string(repo.0.join("links.org")).unwrap(), links);
}

#[test]
fn adjacent_repository_targets_keep_their_repository_and_history() {
    let source = Repo::new();
    let target = Repo::new();
    target.write("target.org", "* Target\n<<there>>\n");
    let pin = target.commit("target");
    let target_directory = target.0.file_name().unwrap().to_str().unwrap();
    let links = format!("[[file-rev:{pin}:../{target_directory}/target.org::there][adjacent]]\n");
    source.write("links.org", &links);
    source.commit("links");
    let refs = target.git(&["show-ref"]);
    let result = source.pere(&["fix-org-links"]);
    assert_eq!(
        result.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let short = target.git(&["rev-parse", "--short=8", &pin]);
    assert_eq!(
        fs::read_to_string(source.0.join("links.org")).unwrap(),
        links.replace(&pin, &short)
    );
    assert_eq!(target.git(&["show-ref"]), refs);
    assert_eq!(target.git(&["status", "--porcelain"]), "");
}

#[test]
fn an_empty_search_suffix_is_preserved_with_and_without_a_repair() {
    let repo = Repo::new();
    repo.write("target.org", "* Target\n");
    let pin = repo.commit("target");
    let short = repo.git(&["rev-parse", "--short=8", &pin]);
    let links = format!(
        "[[file-rev:{short}:target.org::][unchanged]]\n[[file-rev:{pin}:target.org::][shortened]]\n"
    );
    repo.write("links.org", &links);
    repo.commit("links");
    let output = repo.pere(&["fix-org-links", "links.org"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(text(&output).contains("1 repaired, 1 unchanged"));
    assert_eq!(
        fs::read_to_string(repo.0.join("links.org")).unwrap(),
        links.replace(&pin, &short)
    );
    assert!(text(&repo.pere(&["fix-org-links", "links.org"])).contains("0 repaired"));
}

#[test]
fn maintenance_error_sanitizes_nested_path_on_stderr() {
    let repo = Repo::new();
    let name = "invalid-\x1b]0;C825\x07.org";
    fs::write(repo.0.join(name), [0xff]).unwrap();
    repo.commit("invalid UTF-8 fixture");
    let output = repo.pere(&["fix-org-links"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(pere_text::strip_ansi(&stderr).contains("Org file is not UTF-8"));
    assert!(
        !stderr.contains('\x1b') && !stderr.contains('\x07'),
        "{stderr:?}"
    );
    assert!(stderr.contains("invalid-?]0;C825?.org"), "{stderr:?}");
}

#[test]
fn inherited_bases_repair_historical_links_without_changing_source_offsets() {
    let repo = Repo::new();
    for path in [
        "historical/gone.org",
        "historical/child/nested.org",
        "historical/ spaced.org ",
        "historical/base::named/item.org",
        "notes/local.org",
        "plain.org",
    ] {
        repo.write(path, "* Target\n<<chosen>>\nHistorical body.\n");
    }
    for path in ["gone.org", "nested.org", "local.org"] {
        repo.write(path, "* Wrong root target\n");
    }
    let pin = repo.commit("historical targets");
    let short = repo.git(&["rev-parse", "--short=8", &pin]);
    repo.git(&["rm", "-r", "historical", "notes/local.org"]);
    repo.commit("remove historical files");
    let links = format!(
        ":PROPERTIES:\r\n:BASE-DIRECTORY: ../historical\r\n:END:\r\n\
         Preamble λ [[file-rev:{pin}:gone.org::chosen][historical]]\r\n\
         [[file-rev:{pin}: spaced.org ::chosen][filename spaces]]\r\n\
         * Parent\r\n:PROPERTIES:\r\n:BASE-DIRECTORY: child\r\n:END:\r\n\
         [[file-rev:{pin}:nested.org::chosen][nested]]\r\n\
         ** Dot override\r\n:PROPERTIES:\r\n:BASE-DIRECTORY: .\r\n:END:\r\n\
         [[file-rev:{pin}:nested.org::chosen][dot inherits parent]]\r\n\
         ** Relative override\r\n:PROPERTIES:\r\n:BASE-DIRECTORY: ..\r\n:END:\r\n\
         [[file-rev:{pin}:gone.org::chosen][back to file base]]\r\n\
         *** Delimiter base\r\n:PROPERTIES:\r\n:BASE-DIRECTORY: base::named\r\n:END:\r\n\
         [[file-rev:{pin}:item.org::chosen][typed base path]]\r\n\
         * Sibling\r\n[[file-rev:{pin}:gone.org::chosen][sibling]]\r\n\
         * Literal property\r\n#+begin_example\r\n:PROPERTIES:\r\n:BASE-DIRECTORY: /wrong\r\n:END:\r\n#+end_example\r\n\
         [[file-rev:{pin}:gone.org::chosen][literal property ignored]]\r\n"
    );
    let dot =
        format!(":PROPERTIES:\n:BASE-DIRECTORY: .\n:END:\n[[file-rev:{pin}:local.org::chosen]]\n");
    let ordinary = format!("[[file-rev:{pin}:plain.org::chosen]]\n");
    let sources = [
        ("notes/bases.org", links.as_str()),
        ("notes/dot.org", dot.as_str()),
        ("notes/plain.org", ordinary.as_str()),
    ];
    for (path, source) in sources {
        repo.write(path, source);
    }
    repo.commit("authored links");
    let expected: Vec<_> = sources
        .iter()
        .map(|(_, source)| source.replace(&pin, &short))
        .collect();
    let files: Vec<_> = sources
        .iter()
        .zip(&expected)
        .map(|((path, source), expected)| (*path, *source, expected.as_str()))
        .collect();
    repo.repair_workflow(&["notes"], &files, 0, true, || {});
}

#[test]
fn authored_base_is_authoritative_and_renames_keep_its_relative_spelling() {
    let repo = Repo::new();
    repo.write("historical/old.org", "* Target\n<<chosen>>\n");
    repo.write("only-root.org", "* Root-only target\n");
    repo.commit("targets");
    repo.git(&["mv", "historical/old.org", "historical/new.org"]);
    let pin = repo.commit("rename");
    let short = repo.git(&["rev-parse", "--short=8", &pin]);
    repo.git(&["rm", "historical/new.org"]);
    repo.commit("remove renamed target");
    let original = format!(
        ":PROPERTIES:\n:BASE-DIRECTORY: historical\n:END:\n[[file-rev:{pin}:old.org::chosen][renamed]]\n[[file-rev:{pin}:only-root.org][must stay unresolved]]\n"
    );
    let absolute = repo.0.join("only-root.org");
    let base = repo.0.join("historical");
    let original = format!(
        "{original}* Invalid declaration\n:PROPERTIES:\n:BASE-DIRECTORY:\n:END:\n[[file-rev:{pin}:only-root.org][invalid base]]\n[[file-rev:{pin}:{}][absolute bypass]]\n** Absolute override\n:PROPERTIES:\n:BASE-DIRECTORY: {}\n:END:\n[[file-rev:{pin}:old.org::chosen][valid override]]\n",
        absolute.display(),
        base.display()
    );
    repo.write("links.org", &original);
    repo.commit("links");
    let expected = original
        .replace(&format!("{pin}:old.org"), &format!("{short}:new.org"))
        .replace(
            &format!("{pin}:{}", absolute.display()),
            &format!("{short}:{}", absolute.display()),
        );
    let (_, again) = repo.repair_workflow(
        &["links.org"],
        &[("links.org", &original, &expected)],
        1,
        true,
        || {},
    );
    assert!(text(&again).contains("2 unresolved"));
    assert!(text(&again).contains("Invalid BASE-DIRECTORY"));
}
