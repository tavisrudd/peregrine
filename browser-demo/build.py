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
import tarfile
import urllib.request

import dependencies


HERE = Path(__file__).resolve().parent
REPO = HERE.parent
TARGET = "wasm32-wasmer-wasi"


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def tool(tools, name, destination):
    spec = json.loads((HERE / "toolchain.lock.json").read_text())[name]
    stamp = destination / ".org-view-sha256"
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
    source = source.replace('rust-version.workspace = true', 'rust-version = "1.95"')
    source = re.sub(r'path = "([^"]+)"', lambda match: f'path = "{REPO / match[1]}"', source)
    source += '\n[[bin]]\nname = "org-view"\npath = "src/main.rs"\n'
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
    parser.add_argument("--mode", choices=("probe", "viewer", "check-terminal", "memory-probe"), default="viewer")
    parser.add_argument("--cache", type=Path, default=Path.home() / ".cache/org-view/browser-demo")
    args = parser.parse_args()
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
        build(cache, args.mode)


def build(cache, mode):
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
    if mode in ("viewer", "memory-probe"):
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
        if mode == "viewer":
            manifest = viewer_manifest(cache)
            viewer_lock = HERE / "viewer.lock"
            if viewer_lock.exists():
                shutil.copyfile(viewer_lock, manifest.parent / "Cargo.lock")
    command = [str(REPO / "scripts/guarded-cargo")]
    command += ["check" if mode == "check-terminal" else "build"]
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
    if mode != "viewer" or (HERE / "viewer.lock").exists():
        command += ["--locked"]
    subprocess.run(command, cwd=REPO, env=environment, check=True)
    if mode == "check-terminal":
        return
    modules = {
        "viewer": ("org-view", "org-view.wasm"),
        "memory-probe": ("ov-wasix-memory-probe", "memory-probe.wasm"),
        "probe": ("ov-wasix-probe", "probe.wasm"),
    }
    name, filename = modules[mode]
    source = cache / "target" / TARGET / "release" / f"{name}.wasm"
    output = cache / "dist" / filename
    output.parent.mkdir(parents=True, exist_ok=True)
    lock_path = Path(environment.get("OV_BUILD_LOCK", str(Path.home() / ".cache/org-view/build.lock")))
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
    main()
