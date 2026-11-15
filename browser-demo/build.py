#!/usr/bin/env python3
"""Build direct WASIX modules without changing native Cargo or Rust settings."""

import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import urllib.request
from urllib.parse import unquote

import dependencies


HERE = Path(__file__).resolve().parent
REPO = HERE.parent
TARGET = "wasm32-wasmer-wasi"
FROZEN_REVISION = "7102514c2"


def rust_versions():
    """Return the workspace and pinned WASIX Rust major/minor versions."""
    workspace = (REPO / "Cargo.toml").read_text()
    match = re.search(r'(?m)^rust-version\s*=\s*"(\d+\.\d+)"\s*$', workspace)
    if match is None:
        raise RuntimeError("Could not read workspace rust-version from Cargo.toml")
    workspace_version = match.group(1)

    spec = json.loads((HERE / "toolchain.lock.json").read_text())["rust"]
    tag = unquote(spec["url"])
    match = re.search(r"\+rust-(\d+\.\d+)(?:/|$)", tag)
    if match is None:
        raise RuntimeError("Could not read Rust version from the WASIX release tag")
    return workspace_version, match.group(1)


def rust_floor_message(workspace_version, wasix_version):
    """Explain why the browser demo cannot build above its pinned Rust floor."""
    workspace = tuple(map(int, workspace_version.split(".")))
    wasix = tuple(map(int, wasix_version.split(".")))
    if workspace <= wasix:
        return None
    return (
        f"Browser build frozen at {FROZEN_REVISION}: workspace Rust "
        f"{workspace_version} exceeds WASIX Rust {wasix_version}."
    )


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def tool(tools, name, destination):
    spec = json.loads((HERE / "toolchain.lock.json").read_text())[name]
    stamp = destination / ".peregrine-sha256"
    if stamp.exists() and stamp.read_text().strip() == spec["sha256"]:
        return
    archive = tools / f"{name}.tar.gz"
    if not archive.exists() or digest(archive) != spec["sha256"]:
        print(f"Downloading {name}", flush=True)
        temporary = archive.with_suffix(".part")
        try:
            with urllib.request.urlopen(spec["url"], timeout=90) as source, temporary.open("wb") as sink:
                shutil.copyfileobj(source, sink)
            if digest(temporary) != spec["sha256"]:
                raise RuntimeError(f"Checksum mismatch for {name}")
            temporary.replace(archive)
        finally:
            temporary.unlink(missing_ok=True)
    destination.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive) as source:
        source.extractall(destination, filter="data")
    # The WASIX Rust archive omits executable bits on its native tools and
    # linker shims. Restore only files inside the tools' bin directories.
    for directory in destination.rglob("bin"):
        for path in directory.rglob("*"):
            if path.is_file():
                path.chmod(path.stat().st_mode | 0o100)
    stamp.write_text(spec["sha256"] + "\n")


def viewer_manifest(cache):
    """Reuse the main manifest and sources, with a separate WASIX lockfile."""
    destination = cache / "viewer-build"
    destination.mkdir(parents=True, exist_ok=True)
    source = (REPO / "Cargo.toml").read_text()
    source, count = re.subn(
        r"(?ms)^\[workspace\].*?(?=^\[profile\.release\])",
        '[workspace]\nresolver = "2"\n\n',
        source,
    )
    if count != 1:
        raise RuntimeError("Main Cargo workspace layout changed; update manifest generation")
    # The browser build never runs extensions. Cargo resolves optional
    # dependencies even when no feature enables them, and the WASIX registry
    # cannot resolve Wasmtime, so drop the extension host. The `ext` feature
    # stays, empty, so `cfg(feature = "ext")` remains a known cfg.
    for pattern, replacement in (
        (r'(?m)^pere-ext = .*\n', ""),
        (r'(?m)^ext = \["dep:pere-ext".*$', "ext = []"),
    ):
        source, count = re.subn(pattern, replacement, source)
        if count != 1:
            raise RuntimeError("Main Cargo extension layout changed; update manifest generation")
    source = source.replace('rust-version.workspace = true', 'rust-version = "1.95"')
    source = re.sub(r'path = "([^"]+)"', lambda match: f'path = "{REPO / match[1]}"', source)
    (destination / "Cargo.toml").write_text(source)
    for name in ("src", "crates", "build.rs"):
        path = destination / name
        target = REPO / name
        if path.is_symlink():
            if path.resolve() != target.resolve():
                path.unlink()
                path.symlink_to(target)
        elif path.exists():
            raise RuntimeError(f"Expected a generated source symlink: {path}")
        else:
            path.symlink_to(target)
    return destination / "Cargo.toml"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--mode",
        choices=("probe", "viewer", "check", "check-terminal", "memory-probe"),
        default="viewer",
        help="check type-checks the viewer against the committed lockfile without linking",
    )
    parser.add_argument(
        "--refresh-lock",
        action="store_true",
        help="resolve the viewer without --locked and write the result back to viewer.lock",
    )
    parser.add_argument("--cache", type=Path, default=Path.home() / ".cache/peregrine/browser-demo")
    args = parser.parse_args()
    if args.refresh_lock and args.mode not in ("viewer", "check"):
        parser.error("--refresh-lock applies to the viewer and check modes")
    if args.mode in ("viewer", "probe"):
        workspace_version, wasix_version = rust_versions()
        message = rust_floor_message(workspace_version, wasix_version)
        if message is not None:
            print(message, file=sys.stderr)
            return 1
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        parser.error("the pinned cross compiler is for x86_64 Linux")
    cache = args.cache.expanduser().resolve()
    if cache.is_relative_to(REPO):
        parser.error("build caches must be outside the repository")
    cache.mkdir(parents=True, exist_ok=True)
    # Manifest symlinks and tools belong to this invocation until it finishes.
    # A shared cache may be reused from another worktree on the next run.
    with (cache / ".build.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        build(cache, args.mode, args.refresh_lock)


def build(cache, mode, refresh_lock=False):
    tools = cache / "wasix"
    tools.mkdir(parents=True, exist_ok=True)
    tool(tools, "rust", tools / "toolchain")
    tool(tools, "binaryen", tools / "binaryen")
    environment = os.environ.copy()
    environment.update({
        "RUSTC": str(tools / "toolchain/bin/rustc"),
        "CARGO_TARGET_DIR": str(cache / "target"),
        "CARGO_BUILD_JOBS": "2",
    })
    manifest = HERE / ("memory-probe/Cargo.toml" if mode == "memory-probe" else "probe/Cargo.toml")
    overrides = []
    viewer = mode in ("viewer", "check")
    if viewer or mode == "memory-probe":
        tool(tools, "wasixcc", tools / "cc")
        tool(tools, "llvm", tools / "llvm")
        tool(tools, "libc", tools / "sysroot")
        cc = tools / "cc/bin"
        subprocess.run([str(tools / "cc/wasixccenv"), "install-executables", str(cc)], check=True)
        environment.update({
            "CC_wasm32_wasmer_wasi": str(cc / "wasixcc"),
            "CXX_wasm32_wasmer_wasi": str(cc / "wasixcc++"),
            "AR_wasm32_wasmer_wasi": str(cc / "wasixar"),
            "WASIXCC_LLVM_LOCATION": str(tools / "llvm"),
            "WASIXCC_SYSROOT": str(tools / "sysroot/wasix-sysroot-eh/sysroot"),
            "WASIXCC_WASM_EXCEPTIONS": "legacy",
        })
        overrides = dependencies.cargo_config(dependencies.prepare(cache))
        if mode == "memory-probe":
            overrides = [item for item in overrides if item.startswith("patch.crates-io.cc.path=")]
        if viewer:
            manifest = viewer_manifest(cache)
            shutil.copyfile(HERE / "viewer.lock", manifest.parent / "Cargo.lock")
    command = [str(REPO / "scripts/guarded-cargo")]
    command += ["check" if mode in ("check", "check-terminal") else "build"]
    command += ["--manifest-path", str(manifest), "--target", TARGET]
    command += ["--config", 'source.crates-io.replace-with="wasix"']
    command += ["--config", 'source.wasix.registry="sparse+https://cargo-registry.wasix.org/"']
    command += ["--config", f'target.{TARGET}.rustflags=["-C","target-feature=+atomics,+simd128,-wide-arithmetic"]']
    for override in overrides:
        command += ["--config", override]
    if mode == "check-terminal":
        command += ["--features", "terminal-backend"]
    else:
        command += ["--release"]
    # A refresh keeps existing pins and adds only what the manifest now needs.
    if not refresh_lock:
        command += ["--locked"]
    subprocess.run(command, cwd=REPO, env=environment, check=True)
    if refresh_lock:
        shutil.copyfile(manifest.parent / "Cargo.lock", HERE / "viewer.lock")
        print(f"Refreshed {HERE / 'viewer.lock'}")
    if mode in ("check", "check-terminal"):
        return
    modules = {
        "viewer": ("pere", "peregrine.wasm"),
        "memory-probe": ("pere-wasix-memory-probe", "memory-probe.wasm"),
        "probe": ("pere-wasix-probe", "probe.wasm"),
    }
    name, filename = modules[mode]
    source = cache / "target" / TARGET / "release" / f"{name}.wasm"
    output = cache / "dist" / filename
    output.parent.mkdir(parents=True, exist_ok=True)
    lock_path = Path(environment.get("PERE_BUILD_LOCK", str(Path.home() / ".cache/peregrine/build.lock")))
    with lock_path.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        # Wasmer's JS backend accepts numeric function signatures. Enabling
        # GC optimizations can introduce typed references it cannot load.
        subprocess.run([
            "choom", "-n", "1000", "--",
            str(tools / "binaryen/binaryen-version_130/bin/wasm-opt"),
            str(source), "--all-features", "--disable-gc", "--disable-custom-descriptors",
            "--disable-shared-everything", "--emit-exnref", "--strip-debug", "-Oz", "-o", str(output),
        ], env={**environment, "BINARYEN_CORES": "2"}, check=True)
    print(f"{output}: {output.stat().st_size:,} bytes; sha256 {digest(output)}")


if __name__ == "__main__":
    raise SystemExit(main())
