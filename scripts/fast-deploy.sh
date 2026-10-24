#!/usr/bin/env bash
# Install a clean retained native release as the removable preview only.
set -euo pipefail
exec python3 - "$0" "$@" <<'PY'
import csv
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile

ENTRY = "org-view-preview"
REPO = Path(sys.argv[1]).resolve().parent.parent
CACHE = Path(os.environ.get("OV_PERF_CACHE", Path.home() / ".cache/org-view"))
LOCK = Path(os.environ.get("BUILD_LOCK") or os.environ.get("OV_BUILD_LOCK")
            or Path.home() / ".cache/org-view/build.lock")
PREVIEW_LOCK = Path.home() / ".cache/org-view/fast-deploy.lock"
STORE = re.compile(r"/nix/store/[0-9a-z]{32}-[A-Za-z0-9+._?=-]+")


def run(*args, capture=True, **kwargs):
    return subprocess.run(args, check=True, text=True,
                          stdout=subprocess.PIPE if capture else None, **kwargs).stdout


def elements():
    return json.loads(run("nix", "profile", "list", "--json"))["elements"]


def remove_preview():
    before = elements()
    if ENTRY in before:
        run("nix", "profile", "remove", ENTRY, capture=False)
    after = elements()
    if ENTRY in after or before.get("org-view") != after.get("org-view"):
        raise ValueError("preview removal did not preserve the org-view entry")
    print("org-view-preview removed; org-view entry unchanged")


def store_root(path):
    match = STORE.match(str(path))
    if match is None:
        raise ValueError(f"not a Nix store runtime path: {path}")
    return match.group()


def tool(name):
    path = shutil.which(name)
    if path is None:
        raise ValueError(f"required runtime tool not found: {name}")
    return Path(path).resolve()


def native_manifest(binary, short):
    manifest = CACHE / "bin/MANIFEST.tsv"
    with manifest.open() as stream:
        rows = list(csv.DictReader(stream, delimiter="\t"))
    for row in reversed(rows):
        if row["name"] == binary.name:
            if row["rev"] != short or row["dirty"] != "clean" or row["profile"] != "release":
                raise ValueError("retained binary must have a clean release manifest")
            return row
    raise ValueError("retained binary has no manifest entry")


def deploy(revision):
    sha = run("git", "-C", str(REPO), "rev-parse", "--verify", "--end-of-options",
              revision + "^{commit}").strip()
    if run("git", "-C", str(REPO), "status", "--porcelain"):
        raise ValueError("fast-deploy refuses a dirty checkout; commit its changes first")
    short = run("git", "-C", str(REPO), "rev-parse", "--short=12", sha).strip()
    binary = CACHE / "bin" / f"org-view-{short}-native"
    if not binary.is_file():
        env = dict(os.environ, OV_BUILD_LOCK=str(LOCK))
        run(str(REPO / "scripts/retain-bin.sh"), sha, capture=False, env=env)
    manifest = native_manifest(binary, short)
    before = elements()
    if "org-view" not in before:
        raise ValueError("fast-deploy requires the existing org-view profile entry")

    temporary = CACHE / "tmp"
    temporary.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="fast-deploy-", dir=temporary) as directory:
        temp = Path(directory)
        stage = temp / "payload"
        (stage / "bin").mkdir(parents=True)
        (stage / "libexec").mkdir()
        program = stage / "libexec/org-view"
        shutil.copyfile(binary, program)
        program.chmod(0o755)
        with program.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        if digest != manifest["sha256"]:
            raise ValueError("retained binary does not match its manifest digest")

        dynamic = run("ldd", str(program))
        if "not found" in dynamic:
            raise ValueError("retained binary has missing runtime libraries")
        interpreter = run("readelf", "-l", str(program))
        runtime = sorted(set(STORE.findall(dynamic + interpreter)))
        if not any("-glibc-" in path for path in runtime):
            raise ValueError("cannot identify the retained binary's Nix glibc closure")
        run("nix-store", "--check-validity", *runtime)
        bash = tool("bash")
        coreutils = store_root(tool("cp"))
        version = run(str(program), "--version").strip()
        wrapper = (f"#!{bash}\n"
                   "if [ \"$#\" -eq 1 ] && { [ \"$1\" = --version ] || [ \"$1\" = -V ]; }; then\n"
                   f"  printf '%s\\n' {shlex.quote(version + ' (preview ' + sha + ')')}\n  exit 0\nfi\n"
                   f'program=$({coreutils}/bin/readlink -f "$0")\n'
                   'exec "${program%/*}/../libexec/org-view" "$@"\n')
        (stage / "bin/org-view").write_text(wrapper)
        (stage / "bin/org-view").chmod(0o755)
        (stage / "bin/ov").symlink_to("org-view")
        (stage / "revision").write_text(sha + "\n")

        # A plain add does not scan/register embedded ELF references. A tiny
        # local copy derivation registers them, without evaluating nixpkgs or
        # rebuilding Rust dependencies. Its inputs include the actual runtime.
        payload = run("nix", "store", "add", "--name", ENTRY + "-payload", str(stage)).strip()
        run("nix-store", "--add-root", str(temp / "payload-root"), "--realise", payload)
        quote = json.dumps
        runtime_nix = "[ " + " ".join(map(quote, runtime)) + " ]"
        copy_command = ('set -e; ${coreutils}/bin/cp -a ${payload} "$out"; '
                        '${coreutils}/bin/chmod u+w "$out"; '
                        'echo "$runtime" > "$out/runtime-references"')
        expression = ("let\n"
                      f" payload = builtins.storePath {quote(payload)};\n"
                      f" bash = builtins.storePath {quote(str(bash))};\n"
                      f" coreutils = builtins.storePath {quote(coreutils)};\n"
                      f" runtime = map builtins.storePath {runtime_nix};\n"
                      "in builtins.derivation {\n"
                      f" name = {quote(ENTRY)}; system = builtins.currentSystem;\n"
                      f' builder = bash; args = [ "-c" {quote(copy_command)} ];\n'
                      " inherit runtime; preferLocalBuild = true; allowSubstitutes = false;\n}\n")
        source = temp / "preview.nix"
        source.write_text(expression)
        store = run("choom", "-n", "1000", "--",
                    "nix", "build", "--offline", "--out-link", str(temp / "result"),
                    "--print-out-paths", "--file", str(source)).strip()
        references = set(run("nix-store", "-q", "--references", store).splitlines())
        if not set(runtime) <= references:
            raise ValueError("preview output does not retain its runtime closure")

        # All staging and closure checks succeed before replacing a preview.
        if ENTRY in elements():
            run("nix", "profile", "remove", ENTRY, capture=False)
        run("nix", "profile", "add", "--priority", "3", store, capture=False)
        after = elements()
        if before["org-view"] != after.get("org-view"):
            raise ValueError("org-view entry changed during preview deployment")
        if after.get(ENTRY, {}).get("storePaths") != [store]:
            raise ValueError("plain store path was not named org-view-preview")
        resolved = Path(shutil.which("ov")).resolve()
        if resolved != Path(store) / "bin/org-view":
            raise ValueError("PATH does not select the installed org-view-preview")
        print(f"org-view-preview revision {sha}: {store}")
        print(run("ov", "--version").strip())


def main():
    args = sys.argv[2:]
    if args == ["--help"]:
        print("usage: fast-deploy.sh [REV | --remove] (REV defaults to main)")
        return
    if len(args) > 1:
        raise ValueError("expected one revision or --remove")
    CACHE.mkdir(parents=True, exist_ok=True)
    PREVIEW_LOCK.parent.mkdir(parents=True, exist_ok=True)
    with PREVIEW_LOCK.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if args == ["--remove"]:
            remove_preview()
        else:
            deploy(args[0] if args else os.environ.get("REV") or "main")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"fast-deploy: {error}", file=sys.stderr)
        sys.exit(1)
PY
