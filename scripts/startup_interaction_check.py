#!/usr/bin/env python3
"""Check launch-to-usable-frame attribution through real terminal transactions.

Parent wall time starts before Popen and includes process creation. Application
time starts at main entry. Receipt timestamps precede pyte semantic decoding;
neither clock observes physical display paint or SSH delivery.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import time

from interaction_latency_check import TimingViewer, drain_until
from interaction_stats_check import wait_dump


def startup_attribution(report: dict, target: str) -> tuple[dict, list[dict]]:
    """Validate the retained startup event through its successful flush."""
    samples = report["recent_samples"]
    launches = [sample for sample in samples if sample["kind"] == "startup"]
    assert len(launches) == 1, launches
    sample = launches[0]
    assert sample["outcome"] == "presented", sample
    assert not [sample for sample in samples if sample["kind"] == "worker"], samples
    event_id = sample["event_id"]
    records = [record for record in report["trace"]["records"]
               if record.get("event_id") == event_id]
    started = [record for record in records if record["type"] == "event_started"]
    ended = [record for record in records if record["type"] == "event_ended"]
    assert len(started) == len(ended) == 1, (started, ended)
    assert started[0]["origin"] == "startup" and started[0]["at_ns"] == 0, started
    end = ended[0]
    assert end["start_ns"] == 0, end
    assert end["end_ns"] // 1000 == sample["completed_result_us"], (end, sample)
    presentations = [record for record in records if record["type"] == "presentation"]
    assert presentations and presentations[-1]["at_ns"] == end["end_ns"], presentations
    requests = [record for record in records if record["type"] == "startup_request"]
    assert len(requests) == 1 and requests[0]["query"] == target, requests
    resources = [record for record in records if record["type"] == "resource"]
    assert any(record["role"] == "destination" for record in resources), resources
    assert any(record["type"] == "owner_mode" for record in records), records
    return sample, records


def run(binary: Path, root: Path, width: int, suffix: str) -> dict:
    root.mkdir(parents=True)
    state = root / "state"
    path = root / f"startup.{suffix}"
    if suffix == "rs":
        path.write_text("".join(f"fn before_{n}() {{}}\n" for n in range(700))
                        + 'fn startup_target() { let marker = "STARTUP_TARGET"; }\n'
                        + "".join(f"fn after_{n}() {{}}\n" for n in range(300)))
    else:
        heading = "*" if suffix == "org" else "#"
        path.write_text(f"{heading} Before\nBefore body.\n\n{heading} STARTUP_TARGET\n"
                        "Requested body.\n\n" + f"{heading} After\nAfter body.\n")
    target = "startup_target" if suffix == "rs" else "STARTUP_TARGET"
    with TimingViewer(binary, [], width, root,
                      arguments=["--fps", "auto", "--jump", target, str(path)],
                      extra_env={"XDG_STATE_HOME": str(state)}) as view:
        view.wait_for(lambda text: target in text and not view.screen.cursor.hidden
                      and "Loading source" not in text,
                      "requested usable target", timeout=15)
        receipt = view.last_frame_receipt_ns
        # A returned source viewport must contain actual syntax color, not just
        # a matching header or placeholder. No ANSI-byte matching is used here.
        if suffix == "rs":
            assert any(cell.data.isalpha() and cell.fg != "default"
                       for row in range(1, view.height - 2)
                       for cell in view.screen.buffer[row].values()), view.text()
        # Let detached full-parse completion publish and repaint before dumping.
        drain_until(view, time.monotonic() + .25)
        view.execute("interaction-stats-dump")
        _, report = wait_dump(view, state, set())
        (root / "report.json").write_text(json.dumps(report, indent=2) + "\n")
        sample, records = startup_attribution(report, target)
        presentations = [record for record in records if record["type"] == "presentation"]
        assert view.process.poll() is None
        return {"width": width, "mode": suffix,
                "main_to_usable_flush_ms": sample["completed_result_us"] / 1000,
                "launch_to_target_receipt_ms": (receipt - view.started_ns) / 1e6,
                "startup_presentations": len(presentations),
                "worker_interaction_samples": 0}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--outputdir", type=Path, required=True)
    args = parser.parse_args()
    results = []
    for width in (100, 54):
        for suffix in ("rs", "org", "md"):
            result = run(args.binary.resolve(), args.outputdir.resolve() / f"{suffix}-{width}", width, suffix)
            results.append(result)
            print(json.dumps(result), flush=True)
    (args.outputdir / "summary.json").write_text(json.dumps(results, indent=2) + "\n")


if __name__ == "__main__":
    main()
