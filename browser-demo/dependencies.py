"""Prepare checksum-verified, browser-only Cargo dependency overrides."""

import fcntl
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import tomllib
import urllib.request


HERE = Path(__file__).resolve().parent
VERSIONS = {"cc": "1.2.67", "clircle": "0.6.1", "same-file": "1.0.6", "walkdir": "2.5.0"}


def _digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def prepare(cache):
    """Return crate-name -> absolute source path, without changing Cargo's cache.

    Archives match the native lockfile. Only the three explicit WASIX patches
    modify their extracted sources; cc remains exactly the upstream release.
    """
    cache = Path(cache).expanduser().resolve()
    if cache.is_relative_to(HERE.parent):
        raise ValueError("dependency cache must be outside the repository")
    packages = tomllib.loads((HERE.parent / "Cargo.lock").read_text())["package"]
    dependencies = cache / "deps"
    dependencies.mkdir(parents=True, exist_ok=True)
    result = {}
    with (dependencies / ".prepare.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        for name, version in VERSIONS.items():
            matches = [p for p in packages if p["name"] == name and p["version"] == version]
            if len(matches) != 1 or not matches[0].get("checksum"):
                raise RuntimeError(f"Expected checksum for {name} {version} in native Cargo.lock")
            checksum = matches[0]["checksum"]
            patch = HERE / "patches" / f"{name}-{version}.patch"
            patch_bytes = patch.read_bytes() if name != "cc" else b""
            identity = hashlib.sha256(checksum.encode() + patch_bytes).hexdigest()
            destination = dependencies / f"{name}-{version}-{identity[:16]}"
            marker = destination / ".peregrine-source-sha256"
            if marker.exists() and marker.read_text().strip() == identity:
                result[name] = destination
                continue
            if destination.exists():
                raise RuntimeError(f"Incomplete dependency cache: {destination}; remove it and retry")
            archive = dependencies / f"{name}-{version}.crate"
            if not archive.exists() or _digest(archive) != checksum:
                temporary = archive.with_suffix(".part")
                try:
                    url = f"https://static.crates.io/crates/{name}/{name}-{version}.crate"
                    with urllib.request.urlopen(url, timeout=90) as source, temporary.open("wb") as sink:
                        shutil.copyfileobj(source, sink)
                    if _digest(temporary) != checksum:
                        raise RuntimeError(f"Checksum mismatch for {name} {version}")
                    temporary.replace(archive)
                finally:
                    temporary.unlink(missing_ok=True)
            with tempfile.TemporaryDirectory(prefix=f".{name}-", dir=dependencies) as staging:
                with tarfile.open(archive) as source:
                    source.extractall(staging, filter="data")
                extracted = Path(staging) / f"{name}-{version}"
                if patch_bytes:
                    subprocess.run(
                        ["patch", "--batch", "--forward", "-p1", "-i", str(patch)],
                        cwd=extracted, check=True,
                    )
                (extracted / ".peregrine-source-sha256").write_text(identity + "\n")
                extracted.replace(destination)
            result[name] = destination
    return result


def cargo_config(paths):
    """Return individual --config values for Cargo's crates.io patch table."""
    return [f"patch.crates-io.{name}.path={json.dumps(str(path))}" for name, path in paths.items()]
