"""Where the stable benchmark fixtures live.

Fixtures (corpus copies, generated directory trees, pinned source files) are
inputs that change rarely. They live on the main disk, apart from the churn
cache (``OV_PERF_CACHE``, receipts, retained binaries, per-run temp homes), and
a run writes there only when a fixture is not found.
"""
from __future__ import annotations

import os
from pathlib import Path


def root() -> Path:
    """``$OV_FIXTURE_CACHE`` when set and non-empty, else ``~/.cache/org-view-fixtures``."""
    override = os.environ.get("OV_FIXTURE_CACHE")
    return Path(override) if override else Path.home() / ".cache/org-view-fixtures"
