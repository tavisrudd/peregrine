"""Where the stable benchmark fixtures live.

Fixtures (corpus copies, generated directory trees, pinned source files) are
inputs that change rarely. They live on the main disk, apart from the churn
cache (``PERE_PERF_CACHE``, receipts, retained binaries, per-run temp homes), and
a run writes there only when a fixture is not found.
"""
from __future__ import annotations

import os
import hashlib
import subprocess
from pathlib import Path


BAT_THEME_VARIABLES = ("BAT_THEME", "BAT_THEME_DARK", "BAT_THEME_LIGHT")


def arm_environment(environment: dict) -> dict:
    """Keep the user's bat theme and configuration out of a viewer arm."""
    env = dict(environment)
    for name in BAT_THEME_VARIABLES:
        env.pop(name, None)
    env["BAT_OPTS"] = ""
    return env


def arm_env_command() -> list[str]:
    """Equivalent environment policy for commands launched by a tmux server."""
    overrides = arm_environment({name: "" for name in BAT_THEME_VARIABLES})
    return ["env", *(part for name in BAT_THEME_VARIABLES for part in ("-u", name)),
            *(f"{name}={value}" for name, value in overrides.items())]


def root() -> Path:
    """``$PERE_FIXTURE_CACHE`` when set and non-empty, else ``~/.cache/peregrine-fixtures``."""
    override = os.environ.get("PERE_FIXTURE_CACHE")
    return Path(override) if override else Path.home() / ".cache/peregrine-fixtures"


REV = "62a2537607b9"
FILES = {
    "README.md": "522d54052c56afe3c1e4fc95bea23f6613753b4449208d375ceff17391c993ba",
    "tests/corpus/agents-guide.md": "4647d2de7b25d49796c9f72416d80f1af483445f760cd3fc3b2ce3810cb03b06",
    "tests/corpus/performance.org": "31daa470e4bae12f90710e19d5dedb103be181cfe1ac83f9bdc365726aa4c6c6",
    "notes/C1/report--code-review-2026-09-28.org": "8f90dd3b1b470130d98e87f9f84942d32bac602d1e08dc99883af7c0dd4ccab3",
    "docs/window-and-position-plan-2026-09-28.org": "9ce76425a9174778428c75bb05397f764a4dcc4689f1bdfe98081ee0bf59393d",
    "docs/adr-0001-render-system.org": "621f5caadbe29dae65d7bd3554caffd1865186ca839c5181fbde5bff72a321b9",
    "notes/C600/index.org": "c4ef1978940216fca33bd5a7bfbcf709bd862db6e8bf130cc8bb2d1db80dbf2c",
    "docs/context/navigation-and-pickers.org": "eb0557e59bc94c1231b34319faf3e41a2df9cf4a26097af0de03c295110cf476",
    "docs/context/drawing-and-input.org": "d90153500bb562519913b079f76e52f40c5b6e47572ddd897a4842772dbfc476",
    "docs/context/render.org": "b66b4ae085ad1f45149d5b55ea2988a98bce9dd0ac8d4f26d4ada2a6ecb24ff7",
    "src/tui.rs": "e5125ce182f8c4a9857138749f0683692bff26031e899e09895ff87e27b65427",
    "src/tui/source_view.rs": "672faed3340cae3896fef29b08adaf41097d8aec2a8a4f7029b40ba360bdd0e1",
    "src/render.rs": "8509a74babdcfe3e18d95e672defc8dd929dec50f1f669acf0221d47328d3b98",
    "src/tui/entry_view.rs": "0226384ec34791d7f6983d9383eab7eb53d9df29cb8da8b567dd55cf0b282e38",
    "src/render/fused.rs": "9f79f9448a4d41bffa38c995ab61053fe203e479400774191a7ce15f0d7f6421",
    "src/tui/keymap.rs": "2d6d37a28003accb4ec9e91f7b5cd15406da72a235980f2e33d58b048a95f700",
    "src/tui/preview.rs": "9c97ae076631e2f11c25f34c4c95e4c7cde05e546c7ef30928a33e39e12815a2",
    "src/tui/frame_state.rs": "4dccd45f41078e98a4f012c6057c9dd9562369b888712a8ad65315694999bdb3",
    "src/tui/canvas.rs": "9181c895b623248ecf9e0914dd18b84ab713515ade7126a4bbc98c3954ab6cfb",
    "src/tui/window.rs": "bf1971f27f0c2f0640f2834c595746bfd22ccbf4298948a103da3603465d8666",
}


def pinned(rev: str, path: str, sha256: str) -> Path:
    """Materialize one Git blob, rejecting any digest or cache mismatch."""
    target = root() / "pinned" / sha256 / Path(path).name
    if not target.is_file():
        repo = Path(__file__).resolve().parent.parent
        data = subprocess.run(["git", "-C", str(repo), "show", f"{rev}:{path}"],
                              check=True, capture_output=True).stdout
        if hashlib.sha256(data).hexdigest() != sha256:
            raise ValueError(f"digest mismatch for {rev}:{path}")
        target.parent.mkdir(parents=True, exist_ok=True)
        temp = target.with_name(f".{target.name}.{os.getpid()}.tmp")
        temp.write_bytes(data)
        os.replace(temp, target)
    if hashlib.sha256(target.read_bytes()).hexdigest() != sha256:
        raise ValueError(f"cached fixture digest mismatch: {target}")
    return target
