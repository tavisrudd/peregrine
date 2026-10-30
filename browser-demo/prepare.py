#!/usr/bin/env python3
"""Assemble browser assets outside the checkout, using the pinned npm lockfile."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import urllib.request


HERE = Path(__file__).resolve().parent


def repository_examples():
    """Snapshot tracked source and notes without following card aliases."""
    examples = {path.name: path.read_text(encoding="utf-8")
                for path in sorted((HERE / "examples").iterdir())}
    paths = subprocess.check_output(
        ["git", "ls-files", "-z", "--", "src/", "notes/", "docs/", "AGENTS.md", "README.md", "performance.org"], cwd=HERE.parent,
    ).decode("utf-8").split("\0")
    for relative in sorted(filter(None, paths)):
        path = HERE.parent / relative
        if path.is_file() and not path.is_symlink():
            try:
                examples[relative] = path.read_bytes().decode("utf-8")
            except UnicodeDecodeError:
                print(f"Skipping non-UTF-8 sample: {relative}")
    return examples


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    module = parser.add_mutually_exclusive_group(required=True)
    module.add_argument("--probe", type=Path)
    module.add_argument("--viewer", type=Path)
    parser.add_argument("--output", type=Path, default=Path.home() / ".cache/peregrine/browser-demo/site")
    args = parser.parse_args()
    output = args.output.expanduser().resolve()
    if output.is_relative_to(HERE.parent):
        parser.error("generated assets must be outside the repository")
    binary = (args.probe or args.viewer).read_bytes()
    if binary[:8] != b"\0asm\x01\0\0\0":
        parser.error("the input must be a WebAssembly module")
    mode = "probe" if args.probe else "viewer"
    filename = "probe.wasm" if args.probe else "peregrine.wasm"
    npm = output.parent / "npm"
    npm.mkdir(parents=True, exist_ok=True)
    for name in ("package.json", "package-lock.json"):
        shutil.copyfile(HERE / name, npm / name)
    subprocess.run(["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund", "--prefix", str(npm)], check=True)
    output.mkdir(parents=True, exist_ok=True)
    vendor = output / "vendor"
    vendor.mkdir(exist_ok=True)
    sdk = npm / "node_modules/@wasmer/sdk"
    for name in ("dist", "pkg"):
        shutil.copytree(sdk / name, vendor / "wasmer" / name, dirs_exist_ok=True)
    # Patch only the pinned SDK's guest-instantiation trampoline. Its WASIX
    # clock implementation uses Date.now even for CLOCK_MONOTONIC.
    glue = vendor / "wasmer/pkg/wasmer_sdk_js.js"
    source = glue.read_text()
    constructor = "const ret = new WebAssembly.Instance(arg0, arg1);"
    if source.count(constructor) != 1:
        raise RuntimeError("Pinned SDK guest-instantiation glue changed")
    source = 'import {withMonotonicClock} from "../../../clock.js";\n' + source.replace(
        constructor, "const ret = new WebAssembly.Instance(arg0, withMonotonicClock(arg0, arg1));")
    glue.write_text(source)
    # Retain third-party notices beside the runtime artifacts.
    for name in ("LICENSE", "NOTICE"):
        if (sdk / name).exists():
            shutil.copyfile(sdk / name, vendor / "wasmer" / name)
    fonts = vendor / "fonts"
    fonts.mkdir(exist_ok=True)
    for name, spec in json.loads((HERE / "fonts.lock.json").read_text()).items():
        destination = fonts / name
        if destination.exists() and hashlib.sha256(destination.read_bytes()).hexdigest() == spec["sha256"]:
            continue
        with urllib.request.urlopen(spec["url"], timeout=60) as response:
            data = response.read()
        if hashlib.sha256(data).hexdigest() != spec["sha256"]:
            raise RuntimeError(f"Font checksum mismatch: {name}")
        destination.write_bytes(data)
    xterm = vendor / "xterm"
    xterm.mkdir(exist_ok=True)
    sources = {
        "xterm.js": "@xterm/xterm/lib/xterm.js",
        "xterm.css": "@xterm/xterm/css/xterm.css",
        "addon-fit.js": "@xterm/addon-fit/lib/addon-fit.js",
        "LICENSE": "@xterm/xterm/LICENSE",
    }
    for dest, source in sources.items():
        shutil.copyfile(npm / "node_modules" / source, xterm / dest)
    for name in ("index.html", "main.js", "clock.js"):
        shutil.copyfile(HERE / name, output / name)
    (output / filename).write_bytes(binary)
    examples = repository_examples()
    for name in ("config.toml", "faces.toml", "faces.state.toml"):
        examples[f"home/.config/peregrine/{name}"] = (HERE / "config" / name).read_text(encoding="utf-8")
    examples["home/.local/share/zoxide/demo-dirs.txt"] = "\n".join([
        "/workspace/src", "/workspace/notes", "/workspace/src/tui",
        "/workspace/src/render", "/workspace/notes/peregrine", "/workspace",
    ]) + "\n"
    (output / "examples.json").write_text(json.dumps(examples) + "\n")
    manifest = {
        "mode": mode,
        "module": filename,
        "module_sha256": hashlib.sha256(binary).hexdigest(),
        "module_bytes": len(binary),
        "sample_files": len(examples),
        "sample_bytes": sum(len(text.encode("utf-8")) for text in examples.values()),
        "sdk_version": "0.19.1",
        "ripgrep_package": "wasmer/ripgrep@=15.2.1",
    }
    (output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(json.dumps(manifest, indent=2))
    print(f"Serve with: python3 {HERE / 'serve.py'} --directory {output}")


if __name__ == "__main__":
    main()
