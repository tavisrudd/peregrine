#!/usr/bin/env python3
"""Observe in-memory interaction statistics and explicit JSON dumps in a real PTY.

The PTY observers require pyte through core_event_check.Viewer and inspect
completed synchronized frames. The overlay observer uses an explicitly named
private tmux server. Neither mode measures SSH or display latency.
"""
from __future__ import annotations

import argparse
import json
import os
from fixture_cache import arm_env_command
from pathlib import Path
import re
import shlex
import subprocess
import tempfile
import time

from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from core_event_check import Viewer


def _viewer(*args, **kwargs):
    # The private-tmux observer needs no virtual-screen dependency.
    from core_event_check import Viewer
    return Viewer(*args, **kwargs)


CAPTURE = 256
QUEUED = 8
SPANS = 512
RECENT = 64


def drain(view: Viewer, seconds: float = 0.2) -> None:
    deadline = time.monotonic() + seconds
    while view._read_frame(deadline):
        pass


def advance(view: Viewer, data: bytes, description: str) -> None:
    before = view.frames
    view.send(data)
    view.wait_for(lambda _text: view.frames > before, description, timeout=10)
    drain(view)


def find_text(view: Viewer, query: str) -> None:
    """Wait for the asynchronous current search before accepting its point."""
    view.send(b"\x13" + query.encode())
    view.wait_for(lambda text: "Isearch" in text
                  and re.search(r"[1-9]\d*/[1-9]\d*\s+Isearch", text),
                  f"ready search for {query}", timeout=10)
    view.send(b"\r")
    view.wait_for(lambda text: "Isearch" not in text,
                  f"accepted search for {query}", timeout=10)


def snapshot_version(view: Viewer) -> int | None:
    match = re.search(r"Snapshot\s+#(\d+)", " ".join(view.rows()))
    return int(match.group(1)) if match else None


def files_under(directory: Path) -> list[Path]:
    return sorted(path for path in directory.rglob("*") if path.is_file())


def wait_dump(view: Viewer, state: Path, previous: set[Path]) -> tuple[Path, dict]:
    """Wait for an explicit dump, continuing to consume the real terminal."""
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        candidates = set(state.glob("peregrine/interaction-stats-*.json")) - previous
        assert len(candidates) <= 1, candidates
        if candidates:
            path = next(iter(candidates))
            try:
                report = json.loads(path.read_text())
            except (json.JSONDecodeError, OSError):
                pass  # The worker may still be writing the explicit file.
            else:
                return path, report
        view._read_frame(min(deadline, time.monotonic() + 0.1))
    raise AssertionError(f"width {view.width}: no completed explicit dump\n{view.text()}")


def validate_report(report: dict, pid: int) -> None:
    assert report["schema_version"] == 2, report.keys()
    assert report["process_id"] == pid
    assert report["scope"] == "current process memory only"
    assert report["units"] == "microseconds"
    assert report["lifetime_records"] > RECENT

    rows = report["lifetime_counts"]
    totals: dict[str, int] = {}
    feedback = 0
    for row in rows:
        for outcome in row["outcomes"]:
            name, count = outcome["outcome"], outcome["count"]
            assert 0 <= outcome["with_first_response"] <= count
            totals[name] = totals.get(name, 0) + count
            if row["kind"] != "async_preview":
                feedback += outcome["with_first_response"]
    assert sum(totals.values()) == report["lifetime_records"], totals
    assert totals.get("presented", 0) > 0, totals
    assert totals.get("no_change", 0) > 0, totals
    histogram = report["histogram"]
    completed = histogram["completed_result_counts"]
    first_response = histogram["first_response_counts"]
    assert len(completed) == len(first_response) == 65
    assert all(isinstance(value, int) and value >= 0 for value in completed + first_response)
    preview_presented = sum(outcome["count"] for row in rows if row["kind"] == "async_preview"
                            for outcome in row["outcomes"] if outcome["outcome"] == "presented")
    assert sum(completed) == totals["presented"] - preview_presented
    assert sum(first_response) == feedback > 0

    assert report["recent_capacity"] == RECENT
    samples = report["recent_samples"]
    assert len(samples) == RECENT
    ordinals = [sample["record_ordinal"] for sample in samples]
    assert ordinals == list(range(ordinals[0], ordinals[0] + len(samples)))
    for sample in samples:
        result = sample["completed_result_us"]
        assert (result is not None) == (sample["outcome"] == "presented"), sample
        if result is not None:
            assert result == sample["outcome_elapsed_us"] >= 0, sample
        if sample["first_response_us"] is not None:
            assert 0 <= sample["first_response_us"] <= sample["outcome_elapsed_us"], sample

    memory = report["memory"]
    assert memory["metric"] == "resident_set", memory
    assert memory["unit"] == "KiB", memory
    assert memory["source"] is not None, memory
    assert memory["latest_kib"] > 0, memory
    assert any((sample["memory_kib"] or 0) > 0 for sample in samples), samples

    budget = report["memory_budget"]
    assert budget["capture_per_thread"]["effective_record_capacity"] == CAPTURE
    assert budget["capture_per_thread"]["fixed_record_capacity"] == 256
    assert budget["queued_batches"]["configured_capacity"] == QUEUED
    assert budget["queued_batches"]["payload_budget_bytes"] == QUEUED * budget["batch_bytes"]
    assert budget["retained_trace"]["configured_record_capacity"] == SPANS
    trace = report["trace"]
    records = trace["records"]
    assert trace["record_capacity"] == SPANS
    assert 0 < len(records) <= SPANS
    assert trace["total_records_received"] >= len(records)
    assert all(isinstance(record["event_id"], int) and record["event_id"] > 0
               for record in records)
    presentations = [record for record in records if record["type"] == "presentation"]
    assert presentations, "trace must retain actual presentation evidence"
    assert any(record["changed"] for record in presentations), presentations
    assert all(isinstance(record["changed"], bool) and record["rows"] >= 0
               and record["bytes"] >= 0 for record in presentations)
    flushes: dict[int, list[int]] = {}
    for record in records:
        if record["type"] == "milestone" and record["name"] == "Flushed":
            flushes.setdefault(record["event_id"], []).append(record["at_ns"])
    # An intermediate flush must end Write immediately, even when its event
    # stays open for task preparation or an intentional timer deadline.
    for record in records:
        if record["type"] != "span" or record["phase"] != "Write":
            continue
        retained = [at for at in flushes.get(record["event_id"], [])
                    if at >= record["start_ns"]]
        if retained:
            assert record["end_ns"] <= min(retained), record
    phases = {record["phase"] for record in records if record["type"] == "span"}
    assert {"Composite", "Encode", "Write"} <= phases, phases
    milestones = {record["name"] for record in records if record["type"] == "milestone"}
    assert {"ScreenUpdateReady", "Flushed", "FirstResponse"} <= milestones, milestones

    spans = [span for resource in report["resourceSpans"]
             for scope in resource["scopeSpans"] for span in scope["spans"]]
    roots = [span for span in spans if span["name"].startswith("event.")]
    assert roots, spans
    assert any(span.get("parentSpanId") for span in spans), spans
    index = {span["spanId"]: span for span in spans}
    assert len(index) == len(spans), "duplicate span IDs"
    for span in spans:
        assert re.fullmatch(r"[0-9a-f]{32}", span["traceId"]), span
        assert re.fullmatch(r"[0-9a-f]{16}", span["spanId"]), span
        assert int(span["spanId"], 16) > 0
        assert int(span["startTimeUnixNano"]) <= int(span["endTimeUnixNano"]), span
        parent = span.get("parentSpanId")
        if parent:
            assert re.fullmatch(r"[0-9a-f]{16}", parent), span
            # Bounded retention can legitimately omit a parent.
            if parent in index:
                assert index[parent]["traceId"] == span["traceId"], span
    assert any(event["name"] == "flushed" for span in roots for event in span["events"])
    commands = [record for record in records if record["type"] == "command"]
    assert commands and all(record["namespace"] == ["core"] and record["name"] for record in commands)
    assert all(sample["event_id"] > 0 for sample in samples)
    excluded = {record["event_id"] for record in records
                if record["type"] == "event_ended"
                and record.get("class") in {"animation", "diagnostic"}}
    stats_commands = {record["event_id"] for record in commands
                      if record["namespace"] == ["core"]
                      and not record["mode"]
                      and (record["name"] == "interaction-stats"
                           or record["name"].startswith("interaction-stats-"))}
    assert stats_commands, "observer must exercise statistics commands"
    sample_ids = {sample["event_id"] for sample in samples}
    assert sample_ids.isdisjoint(excluded | stats_commands), report["recent_samples"]


def assert_publication_flushes(records: list[dict]) -> None:
    """Correlate pending-input presentations and completed async preview flushes."""
    publications = [record for record in records if record["type"] == "result_publication"]
    presentations = [record for record in records if record["type"] == "presentation"]
    for publication in publications:
        identity = tuple(publication[key] for key in ("frame", "serial", "at_ns"))
        if any(tuple(record[key] for key in ("frame", "serial", "at_ns")) == identity
               for record in presentations):
            continue
        # A preview can flush after its initiating input is complete. The
        # input timing tracker emits presentations only for pending inputs;
        # the separate preview event instead records its own flush and end.
        peers = [record for record in publications
                 if record["stage"] == "preview"
                 and tuple(record[key] for key in ("frame", "serial", "at_ns")) == identity]
        assert publication["stage"] == "preview" and len({p["event_id"] for p in peers}) >= 2, publication
        assert any(
            any(record["type"] == "event_started" and record["event_id"] == peer["event_id"]
                and record["origin"] == "async_preview" for record in records)
            and any(record["type"] == "milestone" and record["event_id"] == peer["event_id"]
                    and record["name"] == "Flushed" and record["at_ns"] == peer["at_ns"]
                    for record in records)
            and any(record["type"] == "event_ended" and record["event_id"] == peer["event_id"]
                    and record["origin"] == "async_preview" and record["outcome"] == "presented"
                    and record["end_ns"] == peer["at_ns"] for record in records)
            for peer in peers
        ), publication


def check_dispatch_context(binary: Path, width: int, root: Path) -> None:
    """Keep the prefix/adoption episode small enough for exact retained proof."""
    root.mkdir()
    source = root / "origin.rs"
    source.write_text("fn source_owner() {}\n")
    (root / "needle.org").write_text("* Needle\nUNIQUE_DIRECTORY_PREVIEW\n")
    config = root / "config/peregrine"
    config.mkdir(parents=True)
    (config / "config.toml").write_text("[telemetry]\nspan-capacity = 8192\n")
    state = root / "state"
    with _viewer(binary, [source], width, root,
                extra_env={"XDG_CONFIG_HOME": str(root / "config"),
                           "XDG_STATE_HOME": str(state)}) as view:
        view.wait_text("fn source_owner")
        view.send(b"xd")
        view.wait_for(lambda text: "Search:" in text and "needle.org" in text,
                      "physical x d directory initial content", timeout=10)
        drain(view)
        view.send(b"needle")
        view.wait_for(lambda text: "Search: needle" in text
                      and "UNIQUE_DIRECTORY_PREVIEW" in text,
                      "directory updated rows and selected preview", timeout=10)
        drain(view)
        assert not files_under(state), files_under(state)
        previous = set(state.glob("peregrine/interaction-stats-*.json"))
        view.execute("interaction-stats-dump")
        _, report = wait_dump(view, state, previous)
        records = report["trace"]["records"]
        commands = [record for record in records if record["type"] == "command"
                    and record["name"] == "directory-mode"]
        assert len(commands) == 1, commands
        event_id = commands[0]["event_id"]
        own = [record for record in records if record["event_id"] == event_id]
        sequence = sorted((record for record in own if record["type"] == "key_sequence"),
                          key=lambda record: record["offset"])
        assert [key["key"] for chunk in sequence for key in chunk["keys"]] == ["x", "d"], sequence
        assert all(chunk["total"] == 2 for chunk in sequence), sequence
        assert any(record["type"] == "input_key" and record["key"] == "d"
                   and record["modifier_bits"] == 0 for record in own), own
        assert any(record["type"] == "owner_mode" and record["name"] == "rust-mode"
                   for record in own), own
        assert any(record["type"] == "keymap" and record["kind"] == "global"
                   and record["sequence_len"] == 2 for record in own), own
        publications = [record for record in records if record["type"] == "result_publication"]
        assert {"initial_content", "updated_content", "preview"} <= {
            record["stage"] for record in publications}, publications
        assert_publication_flushes(records)
        # Publication evidence annotates existing causes; it cannot mint an
        # interaction or add an extra terminal outcome for the same event.
        ended = [record["event_id"] for record in records if record["type"] == "event_ended"]
        assert len(ended) == len(set(ended)), ended
        assert all(publication["event_id"] in {
            record["event_id"] for record in records if record["type"] == "event_started"}
            for publication in publications), publications
    print(f"PASS exact key sequence, owner/map and flushed directory publications at {width} columns",
          flush=True)



def check_pointer_context(binary: Path, width: int, root: Path) -> None:
    """Raw input and accepted producer targets must remain distinct evidence."""
    root.mkdir()
    source = root / "pointer.rs"
    source.write_text("fn pointer_owner() {}\nlet second = 2;\n")
    config = root / "config/peregrine"
    config.mkdir(parents=True)
    (config / "config.toml").write_text("[telemetry]\nspan-capacity = 8192\n")
    state = root / "state"
    with _viewer(binary, [source], width, root,
                extra_env={"XDG_CONFIG_HOME": str(root / "config"),
                           "XDG_STATE_HOME": str(state)}) as view:
        view.wait_text("fn pointer_owner")
        drain(view)
        y = next(y for y, row in enumerate(view.rows()) if "let second" in row)
        # SGR mouse coordinates are one-based; exported decoded coordinates are zero-based.
        view.send(f"\x1b[<0;5;{y + 1}M".encode())
        drain(view)
        view.send(f"\x1b[<0;5;{y + 1}m".encode())
        drain(view)
        # A complete invalid prefix has explicit dispatch evidence, not a guessed command.
        view.send(b"\x18~")
        drain(view)
        view.execute("interaction-stats-dump")
        _, report = wait_dump(view, state, set())
        records = report["trace"]["records"]
        clicks = [record for record in records if record["type"] == "input_mouse"
                  and record["kind"] == "Down(Left)"]
        assert len(clicks) == 1, clicks
        click = clicks[0]
        assert (click["column"], click["row"], click["coordinate_base"]) == (4, y, 0), click
        own = [record for record in records if record["event_id"] == click["event_id"]]
        targets = [record for record in own if record["type"] == "pointer_target"]
        assert targets and targets[-1]["region"] == "contents", own
        assert targets[-1]["point_byte"] is not None, own
        assert targets[-1]["serial"] > 0 and targets[-1]["window"] is not None, own
        assert any(record["type"] == "owner_mode" and record["name"] == "rust-mode"
                   for record in own), own
        assert any(record["type"] == "input_disposition"
                   and record["status"] == "undefined_sequence" for record in records), records
    print(f"PASS raw mouse coordinates, accepted source proof and undefined-prefix disposition at {width} columns",
          flush=True)


def check_retention_context(binary: Path, width: int, root: Path) -> None:
    """A long right-only run must keep identity after the raw trace ring wraps."""
    root.mkdir()
    state = root / "state"
    readme = Path(__file__).resolve().parents[1] / "README.md"
    with _viewer(binary, [readme], width, root,
                extra_env={"XDG_STATE_HOME": str(state)}) as view:
        view.wait_text("Org")
        drain(view)
        for step in range(400):
            before = view.frames
            view.send(b"\x1b[C")
            view.wait_for(lambda _text: view.frames > before,
                          f"right-only retention step {step}", timeout=5)
        view.execute("interaction-stats-dump")
        _, report = wait_dump(view, state, set())
        raw = report["trace"]["records"]
        contexts = report["retained_event_contexts"]["records"]
        rights = {record["event_id"] for record in contexts
                  if record["type"] == "input_key" and record["key"] == "<right>"}
        assert len(rights) == 400, len(rights)
        samples = [sample for sample in report["recent_samples"] if sample["event_id"] in rights]
        assert len(samples) == len({sample["event_id"] for sample in samples}) == 400
        assert all(sample["outcome"] == "presented" for sample in samples), samples
        commands = {record["event_id"]: record for record in contexts if record["type"] == "command"}
        modes = {record["event_id"]: record for record in contexts if record["type"] == "owner_mode"}
        assert all(commands[event_id]["name"] == "forward-char" for event_id in rights)
        assert all(modes[event_id]["name"] == "markdown-mode" for event_id in rights)
        raw_rights = {record["event_id"] for record in raw if record["type"] == "input_key"
                      and record["key"] == "<right>"}
        assert raw_rights < rights, (len(raw_rights), len(rights))
        assert report["trace"]["old_records_evicted"] > 0
        assert report["trace"]["transport_records_dropped"] == 0
        assert report["memory_budget"]["pending_event_contexts"]["events_evicted"] == 0
        before = len(samples)
        view.execute("interaction-stats")
        view.wait_text("Recent interactions", timeout=10)
        assert "By UI command (all origins)" in view.text(), view.text()
        assert re.search(r"C\d+.*\b400\b", view.text()), view.text()
        if width >= 100:
            assert "core/forward-char" in view.text(), view.text()
        assert before == 400
    print(f"PASS retained identity for 400 right-arrow samples after raw trace eviction at {width} columns",
          flush=True)


def check(binary: Path, width: int, root: Path) -> None:
    root.mkdir()
    contents = root / "files"
    contents.mkdir()
    source = contents / "start.py"
    source.write_text("".join(f"value_{row:03d} = {row}\n" for row in range(200)))
    (contents / "needle.org").write_text("* Needle\nAsynchronous preview evidence.\n")
    for row in range(30):
        (contents / f"other_{row:02d}.org").write_text(f"* Other {row}\n")
    state = root / "state"
    config = root / "config"
    (config / "peregrine").mkdir(parents=True)
    (config / "peregrine/config.toml").write_text(
        "[telemetry]\n"
        f"capture-capacity = {CAPTURE}\nqueued-batches = {QUEUED}\n"
        f"span-capacity = {SPANS}\nrecent-capacity = {RECENT}\n"
    )
    env = {"XDG_STATE_HOME": str(state), "XDG_CONFIG_HOME": str(config)}
    with _viewer(binary, [source], width, root, extra_env=env) as view:
        view.wait_text("value_000")
        view.wait_for(lambda _text: not view.screen.cursor.hidden, "initial source point")
        advance(view, b"\x1b[B", "source movement")
        before = view.frames
        view.send(b"\x1b[B" * 85)
        view.wait_for(lambda _text: view.frames > before and "value_080" in view.text(),
                      "source burst scroll", timeout=10)
        drain(view, 0.4)
        advance(view, b"\x06", "source movement away from the line boundary")
        advance(view, b"\x01", "source beginning of line")
        point = (view.screen.cursor.x, view.screen.cursor.y)
        view.send(b"\x01" * 3)
        drain(view, 0.3)
        assert (view.screen.cursor.x, view.screen.cursor.y) == point, view.text()
        assert not files_under(state), files_under(state)

        view.execute("directory-mode")
        view.wait_for(lambda text: "Search:" in text and "needle.org" in text,
                      "directory worker results", timeout=10)
        view.send(b"needle")
        view.wait_for(lambda text: "Search: needle" in text and "1 matches" in text
                      and "Asynchronous preview evidence." in text,
                      "asynchronous directory query and preview", timeout=10)
        view.execute("interaction-stats")
        view.wait_for(lambda text: "Recent interactions" in text and snapshot_version(view) is not None,
                      "generated frozen Org statistics", timeout=10)
        version = snapshot_version(view)
        assert version is not None and version > 0
        assert "*interaction-stats*" in view.text(), view.text()
        header_row = next(y for y, row in enumerate(view.rows())
                          if "Group" in row and "Count" in row)
        for token in ["Group", "Count", "min", "p50", "p75", "p95", "p99", "max"]:
            start = view.rows()[header_row].index(token)
            assert all(view.screen.buffer[header_row][x].fg == "f5f5f5"
                       for x in range(start, start + len(token))), view.text()
        unit_count = 0
        for y in range(header_row + 1, len(view.rows())):
            row = view.rows()[y]
            if not row.strip():
                break
            for match in re.finditer(r"(\d+(?:\.\d+)?)(µs|ms|s)\b", row):
                unit_count += 1
                unit_color = "aaaaaa" if match[2] == "µs" else "808080"
                assert all(view.screen.buffer[y][x].fg == unit_color
                           for x in range(match.start(2), match.end(2))), view.text()
                startup_row = (row.lstrip().startswith(("Startup", "Star…"))
                               or re.search(r"C\d+ Startup", row))
                number_colors = {"cccccc"} if startup_row else {'96cd86', 'd07638', 'cc6f37', 'af402f', 'd8843a', '6aa464', 'a32c2c', 'b74e31', 'dc8a3b', '559053', '609a5c', '9bd28a', 'bf5b33', 'ab392e', '659f60', '80b975', 'd47d39', '90c882', 'c86936', '85be79', '7bb471', 'b34730', '4f8b4f', '70a968', '75af6d', 'a7332d', '5a9558', '8bc37d', 'e0913c', 'c46235', 'bb5432', '4a864b'}
                assert all(view.screen.buffer[y][x].fg in number_colors
                           for x in range(match.start(1), match.end(1))), view.text()
        assert unit_count, view.text()
        advance(view, b"\x06", "motion inside the frozen statistics buffer")
        assert snapshot_version(view) == version, view.text()
        # Recenter is global and never replaces the frozen snapshot.
        advance(view, b"\x0c\x0c\x0c", "global recenter cycle")
        view.send(b"gs")
        view.wait_for(lambda _text: snapshot_version(view) == version,
                      "recenter preserves frozen snapshot", timeout=10)
        view.send(b"gi")
        view.wait_for(lambda _text: (snapshot_version(view) or 0) > version,
                      "global snapshot refresh", timeout=10)
        assert not files_under(state), files_under(state)
        refreshed_version = snapshot_version(view)
        drain(view)
        assert snapshot_version(view) == refreshed_version, view.text()
        advance(view, b"\x06", "motion inside refreshed statistics")
        view.send(b"gi")
        view.wait_for(lambda _text: (snapshot_version(view) or 0) > refreshed_version,
                      "refresh after an intervening command", timeout=10)
        refreshed_version = snapshot_version(view)
        view.execute("directory-mode")
        view.wait_for(lambda text: "Search:" in text and "*interaction-stats*" not in text,
                      "directory opened from refreshed statistics", timeout=10)
        view.send(b"\x07")
        view.wait_for(lambda text: "*interaction-stats*" in text and "Search:" not in text,
                      "return to retained statistics snapshot", timeout=10)
        assert snapshot_version(view) == refreshed_version, view.text()
        assert "Could not reopen file" not in view.text(), view.text()

        # Inspect actual Braille sample colors and percentile backgrounds.
        find_text(view, "Recent events")
        view.wait_for(lambda text: "Recent events" in text, "frame reference and plot", timeout=10)
        drain(view)
        cells = [cell for row in view.screen.buffer.values() for cell in row.values()]
        dots = [cell for cell in cells if len(cell.data) == 1 and 0x2801 <= ord(cell.data) <= 0x28ff]
        event_colors = {"6dbe77", "dc8bc5", "5ac3d2", "efa65c", "aa94de", "b5ca73",
                        "919aa5", "e7c464", "649fe2", "e1757c", "dcdcdc", "cccccc"}
        assert dots and all(cell.fg in event_colors for cell in dots), view.text()
        assert any(cell.bg in {"001800", "000e00", "000600"} for cell in cells), view.text()
        find_text(view, "Slowest interaction spans")
        view.wait_for(lambda text: "Slowest interaction spans" in text and "With phase evidence" in text,
                      "bottom slow-span report and evidence horizon", timeout=10)
        find_text(view, "Longest retained phases")
        view.wait_for(lambda text: "Longest retained phases" in text,
                      "retained phase ranking", timeout=10)

        # The presented distribution is drawn at both widths. First response
        # remains retained in JSON without adding a second series to this chart.
        find_text(view, "Latency breakdowns")
        view.wait_for(lambda text: "Latency breakdowns" in text and any("▁" <= char <= "█" for char in text),
                      "completed-result histogram", timeout=10)
        # All event and command breakdown bars share the aggregate's grey.
        drain(view)
        cells = [cell for row in view.screen.buffer.values() for cell in row.values()]
        bars = [cell for cell in cells if "▁" <= cell.data <= "█"]
        assert bars and all(cell.fg == "8c8c8c" for cell in bars), view.text()
        assert all(cell.bg == "default" for cell in bars), view.text()
        assert not any(char in view.text() for char in "╭╮╰╯"), view.text()

        def colored_token(token: str, color: str) -> bool:
            for y, row in enumerate(view.rows()):
                for match in re.finditer(re.escape(token), row):
                    if all(view.screen.buffer[y][x].fg == color
                           for x in range(match.start(), match.end())):
                        return True
            return False

        for token, color in [("cnt:", "808080"), ("60fps", "69919b"), ("p50", "87af87")]:
            assert colored_token(token, color), (token, view.text())
        # ASG co-located percentile dropdowns retain only their first label.
        for token, color in [("p75", "87af5f"), ("p95", "d7af87")]:
            if re.search(rf"\b{token}(?!:)", view.text()):
                assert colored_token(token, color), (token, view.text())
        assert "First response distribution" not in view.text()
        assert "First-response distribution" not in view.text()
        assert not files_under(state), files_under(state)

        # The dump can snapshot before its own command reaches the collector.
        # Older diagnostics may have aged out of the intentionally tiny raw
        # ring after the searches above. Establish one completed fresh refresh
        # before asserting exclusion; never rely on the dump retaining itself.
        view.send(b"gs")
        view.wait_for(lambda _text: snapshot_version(view) is not None,
                      "top before diagnostic retention check", timeout=10)
        version = snapshot_version(view)
        view.send(b"gi")
        view.wait_for(lambda _text: (snapshot_version(view) or 0) > version,
                      "fresh diagnostic before bounded trace dump", timeout=10)
        drain(view)
        view.send(b"d")
        first, report = wait_dump(view, state, set())
        validate_report(report, view.process.pid)
        original = first.read_bytes()
        view.wait_text("Saved interaction statistics", timeout=10)
        view.send(b"d")
        second, repeated = wait_dump(view, state, {first})
        validate_report(repeated, view.process.pid)
        assert second != first and first.read_bytes() == original
        assert set(files_under(state)) == {first, second}, files_under(state)
    print(f"PASS interaction statistics, frozen refresh, correlated dumps and bounds at {width} columns",
          flush=True)


def check_outline_dispatch(binary: Path, width: int, root: Path) -> None:
    """Observe pre-mutation outline ownership and delegated M-x identities."""
    for suffix in ("org", "rs"):
        case = root / suffix
        case.mkdir(parents=True)
        source = case / f"outline.{suffix}"
        source.write_text("".join(
            f"* Branch_{n}\nBody {n}.\n" if suffix == "org"
            else f"fn Branch_{n}() {{ let value = {n}; }}\n"
            for n in range(10)))
        state = case / "state"
        with _viewer(binary, [source], width, case,
                    extra_env={"XDG_STATE_HOME": str(state)}) as view:
            view.wait_text("Branch_0")
            drain(view)
            view.send(b"t")
            drain(view)
            if width >= 80:
                view.send(b"\x07")  # Leave the visible companion inactive.
                drain(view)
            view.click("Branch_5", max_column=28 if width >= 80 else width)
            drain(view)
            view.execute("messages")
            drain(view)
            view.execute("interaction-stats-dump")
            _, report = wait_dump(view, state, set())
            records = report["retained_event_contexts"]["records"]
            clicks = [record["event_id"] for record in records
                      if record["type"] == "input_mouse" and record["kind"] == "Down(Left)"]
            assert len(clicks) == 1, clicks
            own = [record for record in records if record["event_id"] == clicks[0]]
            assert any(record["type"] == "owner_mode"
                       and record["name"] == ("org-mode" if suffix == "org" else "rust-mode")
                       for record in own), own
            assert any(record["type"] == "resource" and "outline." in str(record)
                       for record in own), own
            if width >= 80:
                assert any(record["type"] == "command" and record["name"] == "accept"
                           and record["mode"] == "tree" for record in own), own
            else:
                assert any(record["type"] == "input_disposition"
                           and record["handler"] == "focused-outline-pointer" for record in own), own
            accepted = [record["event_id"] for record in records
                        if record["type"] == "command" and record["name"] == "messages"]
            assert accepted, records
            assert any(record["type"] == "command_trigger" and record["name"] == "menu-accept"
                       and record["event_id"] == accepted[-1] for record in records), records
            assert len([sample for sample in report["recent_samples"]
                        if sample["event_id"] == accepted[-1]]) == 1
            print(f"outline dispatch {suffix}@{width}: owner, command/handler and delegated trigger retained")


def check_search_dispatch_owners(binary: Path, width: int, root: Path) -> None:
    """An active picker owns accepted navigation, never a passed global command."""
    for suffix in ("org", "rs"):
        case = root / suffix
        case.mkdir(parents=True)
        source = case / f"headings.{suffix}"
        source.write_text("".join(
            f"* Heading_{n}\nBody.\n" if suffix == "org" else f"fn heading_{n}() {{}}\n"
            for n in range(10)))
        state = case / "state"
        with _viewer(binary, [source], width, case,
                    extra_env={"XDG_STATE_HOME": str(state)}) as view:
            view.wait_text("Heading_0" if suffix == "org" else "heading_0")
            drain(view)
            view.execute("consult-outline")
            drain(view)
            view.send(b"\x1b[B")
            drain(view)
            view.execute("messages")
            drain(view)
            view.execute("interaction-stats-dump")
            _, report = wait_dump(view, state, set())
            records = report["retained_event_contexts"]["records"]
            navigation = [record["event_id"] for record in records
                          if record["type"] == "input_key" and record["key"] == "<down>"]
            assert len(navigation) == 1, navigation
            assert any(record["type"] == "command_implementation"
                       and record["event_id"] == navigation[0]
                       and record["name"] == "heading-search-mode" for record in records), records
            passed = {record["event_id"] for record in records
                      if record["type"] == "command" and record["name"] == "messages"}
            assert passed, records
            assert not any(record["type"] == "command_implementation"
                           and record["event_id"] in passed
                           for record in records), records
            print(f"search dispatch {suffix}@{width}: heading owner and pass-through verified")


def check_search_insertion(binary: Path, width: int, root: Path) -> None:
    """Trace actual typed insertions, with slow, cancellation and paste controls."""
    for suffix in ("org", "rs"):
        case = root / suffix
        case.mkdir(parents=True)
        source = case / f"search.{suffix}"
        source.write_text("* Search\nneedle text\n" if suffix == "org"
                          else "// needle text\nfn search() {}\n")
        config = case / "config/peregrine"
        config.mkdir(parents=True)
        (config / "config.toml").write_text("[telemetry]\nspan-capacity = 8192\n")
        state = case / "state"
        with _viewer(binary, [source], width, case,
                    extra_env={"XDG_CONFIG_HOME": str(case / "config"),
                               "XDG_STATE_HOME": str(state)}) as view:
            view.wait_text("needle text")
            drain(view)
            for delivery, finish in (("burst", b"\r"), ("slow", b"\x07")):
                view.send(b"\x13")
                view.wait_text("Isearch")
                if delivery == "burst":
                    view.send(b"needle")  # One write, six separate decoded keys.
                else:
                    for index, ch in enumerate(b"needle", 1):
                        view.send(bytes([ch]))
                        query = "needle"[:index]
                        view.wait_for(
                            lambda text, query=query: re.search(
                                r"[1-9]\d*/[1-9]\d*\s+Isearch[^\n]*: "
                                + re.escape(query) + r"\s*$", text, re.MULTILINE),
                            f"ready slow search edit {query}")
                view.send(finish)
                view.wait_for(lambda text: "Isearch" not in text,
                              f"closed {delivery} search")

            # Paste is a different event, and does not insert in native search.
            view.send(b"\x13")
            view.wait_text("Isearch")
            view.send(b"\x1b[200~PASTE\x1b[201~")
            view.send(b"\x11")  # An unrelated, unbound control key.
            drain(view)
            assert re.search(r"Isearch[^\n]*:\s*$", view.text(), re.MULTILINE), view.text()
            assert "PASTE" not in view.text(), view.text()
            view.send(b"\x07")
            view.wait_for(lambda text: "Isearch" not in text, "cancelled paste control")
            view.send(b"g~")  # Preserve prefix and undefined-sequence evidence.
            drain(view)
            view.send(b"gi")
            view.wait_text("interaction-stats")
            drain(view)
            view.execute("interaction-stats-dump")
            _, report = wait_dump(view, state, set())
            records = report["retained_event_contexts"]["records"]
            raw = report["trace"]["records"]
            keys = [record for record in records if record["type"] == "input_key"]

            def own(event_id: int, kind: str) -> list[dict]:
                return [record for record in records
                        if record["event_id"] == event_id and record["type"] == kind]

            starts = [record["event_id"] for record in keys if record["key"] == "C-s"]
            assert len(starts) == 3, starts
            all_edits: set[int] = set()
            for start, finish in zip(starts[:2], ("RET", "C-g")):
                end = next(record["event_id"] for record in keys
                           if record["event_id"] > start and record["key"] == finish)
                edits = [record for record in keys if start < record["event_id"] < end]
                assert "".join(record["key"] for record in edits) == "needle", edits
                ids = {record["event_id"] for record in edits}
                assert len(ids) == len("needle") and ids.isdisjoint(all_edits), edits
                all_edits.update(ids)
                for event_id in ids:
                    commands = own(event_id, "command")
                    assert len(commands) == 1, (event_id, commands)
                    assert commands[0]["namespace"] == ["core"], commands
                    assert commands[0]["mode"] == "minibuffer", commands
                    assert commands[0]["name"] == "self-insert", commands
                    assert any(record["status"] == "resolved_command"
                               for record in own(event_id, "input_disposition")), event_id
                    assert any(record["name"] == "isearch-mode"
                               for record in own(event_id, "command_implementation")), event_id
                commands = own(end, "command")
                assert len(commands) == 1 and commands[0]["name"] == (
                    "menu-accept" if finish == "RET" else "menu-cancel"), commands

            for event_id in all_edits:
                assert len([sample for sample in report["recent_samples"]
                            if sample["event_id"] == event_id]) == 1, event_id
                assert len([record for record in raw if record["event_id"] == event_id
                            and record["type"] == "event_ended"]) == 1, event_id
            controls = [record for record in keys if record["key"] in {"C-q", "~", "g"}]
            assert {record["key"] for record in controls} == {"C-q", "~", "g"}, controls
            for record in controls:
                assert not own(record["event_id"], "command"), record
            assert any(record["status"] == "prefix" for control in controls
                       for record in own(control["event_id"], "input_disposition")), controls
            assert any(record["status"] == "undefined_sequence" for control in controls
                       for record in own(control["event_id"], "input_disposition")), controls
            pastes = [record["event_id"] for record in raw
                      if record["type"] == "event_started" and record["origin"] == "paste"]
            assert len(pastes) == 1 and not own(pastes[0], "command"), pastes
            assert report["trace"]["transport_records_dropped"] == 0
            assert report["trace"]["old_records_evicted"] == 0
            assert report["memory_budget"]["pending_event_contexts"]["events_evicted"] == 0
        print(f"PASS search insertion {suffix}@{width}: burst, slow, cancel, paste and controls",
              flush=True)


def check_entry_dispatch_owner(binary: Path, width: int, root: Path) -> None:
    root.mkdir(parents=True)
    source = root / "entry.org"
    source.write_text("* Entry owner\nBody.\n")
    (root / "other.org").write_text("* Other\n")
    state = root / "state"
    with _viewer(binary, [source], width, root,
                extra_env={"XDG_STATE_HOME": str(state)}) as view:
        view.wait_text("Entry owner")
        drain(view)
        view.execute("directory-mode")
        view.wait_text("Search:")
        drain(view)
        view.send(b"\x1b[B")
        drain(view)
        view.execute("messages")
        drain(view)
        view.execute("interaction-stats-dump")
        _, report = wait_dump(view, state, set())
        records = report["retained_event_contexts"]["records"]
        moved = {record["event_id"] for record in records
                 if record["type"] == "command" and record["name"] == "menu-next"}
        assert moved, records
        assert any(record["type"] == "command_implementation"
                   and record["event_id"] in moved and record["name"] == "directory-mode"
                   for record in records), records
        passed = {record["event_id"] for record in records
                  if record["type"] == "command" and record["name"] == "messages"}
        assert passed, records
        assert not any(record["type"] == "command_implementation"
                       and record["event_id"] in passed for record in records), records
        print(f"entry dispatch @{width}: accepted navigation owns scope, passed command does not")


def check_chart_point_preview(binary: Path, width: int, root: Path) -> None:
    """Keyboard point selection shares the click inspection at desktop width."""
    root.mkdir()
    source = root / "point.rs"
    source.write_text("fn point() { let value = 1; }\n" * 100)
    with _viewer(binary, [source], width, root) as view:
        view.wait_text("fn point")
        for _ in range(12):
            advance(view, b"\x1b[B", "chart sample")
        view.execute("interaction-stats")
        view.wait_text("Recent interactions", timeout=10)
        drain(view)
        bars = [cell.data for row in view.screen.buffer.values() for cell in row.values()
                if "▁" <= cell.data <= "█"]
        assert bars, view.text()
        find_text(view, bars[0])
        # Isearch accepts point after its match; move onto the glyph itself.
        advance(view, b"\x1b[D", "point onto the histogram bar")
        drain(view)
        if width > 60:
            view.wait_for(lambda text: "Record " in text or "retained contributors" in text,
                          "automatic chart inspection", timeout=10)
            # Closing at the same point must not reopen on an idle frame.
            view.send(b"\x07")
            drain(view)
            assert not view_has_inspection(view), view.text()
            view.execute("recenter-top-bottom")
            drain(view)
            assert not view_has_inspection(view), view.text()
        else:
            assert not view_has_inspection(view), view.text()
        view.send(b"\r")
        view.wait_for(lambda _text: view_has_inspection(view),
                      "explicit chart inspection", timeout=10)
        view.send(b"\x07")
        drain(view)
        find_text(view, "Recent events")
        drain(view)
        dots = [cell.data for row in view.screen.buffer.values() for cell in row.values()
                if "⠁" <= cell.data <= "⣿"]
        assert dots, view.text()
        find_text(view, dots[0])
        advance(view, b"\x1b[D", "point onto the timeline dot")
        drain(view)
        if width > 60:
            view.wait_for(lambda _text: view_has_inspection(view),
                          "automatic timeline inspection", timeout=10)
        else:
            assert not view_has_inspection(view), view.text()
            view.send(b"\r")
            view.wait_for(lambda _text: view_has_inspection(view),
                          "explicit timeline inspection", timeout=10)
    print(f"PASS chart point preview and retained activation at {width} columns", flush=True)


def view_has_inspection(view: Viewer) -> bool:
    return "Record " in view.text() or "retained contributors" in view.text()


def check_startup_population(binary: Path, width: int, root: Path) -> None:
    root.mkdir()
    state = root / "state"
    source = root / "startup.rs"
    source.write_text("".join(f"fn startup_row_{n}() {{}}\n" for n in range(100)))
    with _viewer(binary, [source], width, root,
                extra_env={"XDG_STATE_HOME": str(state)}) as view:
        view.wait_text("fn startup_row_0", timeout=15)
        drain(view)
        for _ in range(3):
            advance(view, b"\x1b[B", "source movement after startup")
        view.execute("interaction-stats")
        view.wait_text("Recent interactions", timeout=10)
        version = snapshot_version(view)
        assert version is not None, view.text()
        aggregate = next(row for row in view.rows() if row.lstrip().startswith("All"))
        count = int(re.search(r"\b(\d+)\s", aggregate)[1])
        # Read the same frozen population through the explicit diagnostic dump.
        view.execute("interaction-stats-dump")
        _, report = wait_dump(view, state, set())
        samples = [sample for sample in report["recent_samples"]
                   if sample["record_ordinal"] <= version]
        startup = [sample for sample in samples if sample["kind"] == "startup"]
        assert len(startup) == 1 and startup[0]["outcome"] == "presented", startup
        interactions = [sample for sample in samples if sample["outcome"] == "presented"
                        and sample["kind"] != "startup"]
        assert count == len(interactions), (count, samples, view.text())
    print(f"PASS startup retained separately from All interactions at {width} columns", flush=True)



class TmuxReportObserver:
    """An isolated real terminal for command-attribution checks, without timing."""

    def __init__(self, binary: Path, source: Path, width: int, root: Path, socket: str,
                 zoxide_paths: list[Path] | None = None):
        self.tmux = ["tmux", "-L", socket, "-f", "/dev/null"]
        self.session = f"stats-{os.getpid()}-{root.name}"
        self.state = root / "state"
        config = root / "config/peregrine"
        config.mkdir(parents=True)
        (config / "config.toml").write_text(
            "[telemetry]\nspan-capacity = 32768\nrecent-capacity = 1024\n")
        zoxide = root / "zoxide"
        zoxide.mkdir()
        (zoxide / "db.txt").write_text("".join(
            f"0\t1\t{path}\n" for path in zoxide_paths or [root]))
        stubs = root / "bin"
        stubs.mkdir()
        for name in ("xdg-open", "emacsclient"):
            path = stubs / name
            path.write_text("#!/bin/sh\nprintf '%s\\n' \"$0 $*\" >> "
                            + shlex.quote(str(root / "open.log")) + "\n")
            path.chmod(0o755)
        command = shlex.join([
            *arm_env_command(), f"_ZO_DATA_DIR={zoxide}", f"XDG_CONFIG_HOME={root / 'config'}",
            f"XDG_STATE_HOME={self.state}", f"XDG_DATA_HOME={root / 'data'}",
            f"XDG_CACHE_HOME={root / 'cache'}", f"PATH={stubs}:{os.environ['PATH']}",
            "GIT_CONFIG_GLOBAL=/dev/null",
            "GIT_CONFIG_NOSYSTEM=1", str(binary), str(source)])
        self.pane = self.call("new-session", "-d", "-s", self.session,
                              "-x", str(width), "-y", "30", "-P", "-F",
                              "#{pane_id}", command).strip()
        self.pid = int(self.call("display-message", "-p", "-t", self.pane,
                                 "#{pane_pid}").strip())
        self.binary = binary

    def call(self, *args: str) -> str:
        return subprocess.check_output([*self.tmux, *args], text=True)

    def text(self) -> str:
        return self.call("capture-pane", "-t", self.pane, "-p", "-J")

    def wait(self, predicate, description: str) -> str:
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            text = self.text()
            if predicate(text):
                return text
            time.sleep(0.02)
        raise AssertionError(f"{description}\n{text}")

    def keys(self, *keys: str) -> None:
        self.call("send-keys", "-t", self.pane, *keys)

    def type(self, text: str) -> None:
        self.call("send-keys", "-t", self.pane, "-l", "--", text)

    def execute(self, command: str) -> None:
        self.keys("M-x")
        self.wait(lambda text: "M-x:" in text, "command palette")
        self.type(command)
        self.keys("Enter")

    def dump(self) -> dict:
        previous = set(self.state.glob("peregrine/interaction-stats-*.json"))
        self.execute("interaction-stats-dump")
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            for path in set(self.state.glob("peregrine/interaction-stats-*.json")) - previous:
                try:
                    return json.loads(path.read_text())
                except json.JSONDecodeError:
                    pass
            time.sleep(0.02)
        raise AssertionError(f"no explicit dump\n{self.text()}")

    def close(self) -> None:
        subprocess.run([*self.tmux, "kill-session", "-t", self.session],
                       check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        # A vanished terminal must not leave this observer's viewer alive.
        try:
            if Path(f"/proc/{self.pid}/exe").resolve() == self.binary:
                os.kill(self.pid, 9)
        except ProcessLookupError:
            pass


def check_overlay_insertion_tmux(binary: Path, width: int, root: Path,
                                 socket: str, screenshots: Path | None) -> None:
    """Check real resolved insertions, retained owners and original outcomes."""
    root.mkdir(parents=True)
    modes = {
        "find-file": "find-file-mode", "buffer": "buffer-search-mode",
        "marks": "mark-search-mode", "palette": "command-palette-mode",
        "xref": "xref-mode", "choice": "choice-list-mode",
        "entry": "directory-search-mode", "native": "isearch-mode", "zoxide": "zoxide-mode",
    }
    for kind, mode in modes.items():
        case = root / kind
        case.mkdir()
        source = case / ("needle.rs" if kind == "xref" else "needle.org")
        source.write_text("fn needle() {}\nfn caller() { needle(); needle(); }\n"
                          if kind == "xref" else "* Needle\nneedle body\n* Other\nend body\n")
        (case / "needle-target.org").write_text("* Target\nneedle destination\n")
        subprocess.run(["git", "-C", str(case), "init", "-q"], check=True)
        view = TmuxReportObserver(binary, source, width, case, socket)
        try:
            view.wait(lambda text: "fn needle" in text if kind == "xref"
                      else "needle body" in text, "initial file")
            def open_prompt() -> str:
                if kind == "find-file":
                    view.execute("find-project-file")
                    prompt = "Find file"
                elif kind == "buffer":
                    view.keys("C-x", "b")
                    prompt = "Buffers"
                elif kind == "marks":
                    view.type("ge")
                    view.wait(lambda text: "end body" in text, "end-of-buffer mark")
                    view.type("r")
                    prompt = "Marks:"
                elif kind == "palette":
                    view.keys("M-x")
                    prompt = "M-x:"
                elif kind == "xref":
                    view.keys("C-f", "C-f", "C-f", "M-k")
                    prompt = "References:"
                elif kind == "choice":
                    view.execute("set-frame-rate")
                    prompt = "set-frame-rate:"
                elif kind == "entry":
                    view.type("xf")
                    prompt = "Search:"
                elif kind == "zoxide":
                    view.keys("M-z")
                    prompt = "Zoxide:"
                else:
                    view.keys("C-s")
                    prompt = "Isearch"
                view.wait(lambda text: prompt in text, f"{kind} prompt")
                return prompt

            prompt = open_prompt()

            def has_query(text: str, query: str) -> bool:
                return any(prompt in line and re.search(
                    re.escape(query) + r"(?:\s+\d+ matches?)?\s*$", line)
                    for line in text.splitlines())

            if kind == "xref":
                view.keys("C-u")  # The xref prompt starts with the symbol.
            view.type("needle")  # One write; six independently decoded events.
            view.wait(lambda text: has_query(text, "needle"), f"{kind} burst")
            if screenshots and kind == "palette":
                screenshots.mkdir(parents=True, exist_ok=True)
                subprocess.run(["scripts/pane-shot", socket, view.pane,
                                str(screenshots / f"picker-{width}.png")], check=True)
            if kind == "zoxide":
                view.keys("C-u")
                # Inject a real paste event even when the terminal has not enabled
                # bracketed paste. Existing sanitation drops newline/control bytes.
                view.type("\x1b[200~λ\n界\x01é\x1b[201~")
                view.wait(lambda text: has_query(text, "λ界é"), "zoxide paste payload")
            # Unicode edits and an unbound modifier retain the established editor.
            view.keys("C-u")
            view.type("λ界")
            view.keys("Left", "BSpace", "C-f", "C-q")
            view.type("é")
            view.wait(lambda text: has_query(text, "界é"), f"{kind} Unicode cursor edit")
            view.keys("C-g")
            view.wait(lambda text: prompt not in text, f"{kind} cancellation")
            view.type("Ω")  # The closed picker must no longer capture typing.
            prompt = open_prompt()
            if kind in {"find-file", "entry"}:
                view.type("target")
            elif kind == "palette":
                view.type("messages")
            elif kind == "choice":
                view.type("auto")
            view.keys("Down", "Up")  # Selection keeps the query intact.
            view.keys("Enter")
            view.wait(lambda text: prompt not in text, f"{kind} acceptance")
            if kind == "zoxide":
                view.execute("interaction-stats")
            else:
                view.type("gi")
            view.wait(lambda text: "Interaction latency" in text
                      and "*interaction-stats*" in text, "adopted frozen report")
            if screenshots and kind == "palette":
                subprocess.run(["scripts/pane-shot", socket, view.pane,
                                str(screenshots / f"report-{width}.png")], check=True)
            report = view.dump()
            records = report["retained_event_contexts"]["records"]
            raw = report["trace"]["records"]
            keys = [record for record in records if record["type"] == "input_key"]
            bursts = [keys[i:i + 6] for i in range(len(keys) - 5)
                      if "".join(record["key"] for record in keys[i:i + 6]) == "needle"]
            assert len(bursts) == 1, (kind, keys)
            for key in bursts[0]:
                event_id = key["event_id"]
                own = [record for record in records if record["event_id"] == event_id]
                commands = [record for record in own if record["type"] == "command"]
                assert len(commands) == 1, (kind, key, commands)
                assert (commands[0]["namespace"], commands[0]["mode"], commands[0]["name"]) == (
                    ["core"], "minibuffer", "self-insert"), (kind, commands)
                maps = [record for record in own if record["type"] == "keymap"]
                assert any(record.get("kind") == "self-insert fallback" and record.get("name") == mode
                           for record in maps), (kind, maps)
                assert any(record["type"] == "owner_mode"
                           and record["name"] == ("rust-mode" if kind == "xref" else
                                                  "directory-mode" if kind == "entry" else "org-mode")
                           for record in own), (kind, event_id, "missing original owner mode")
                implementation = "directory-mode" if kind in {"entry", "zoxide"} else mode
                assert any(record["type"] == "command_implementation"
                           and record["name"] == implementation for record in own), (
                               kind, "missing real shared handler")
                outcomes = [record for record in raw if record["event_id"] == event_id
                            and record["type"] == "event_ended"]
                assert len(outcomes) == 1, (kind, event_id, outcomes)
                samples = [sample for sample in report["recent_samples"]
                           if sample["event_id"] == event_id]
                assert len(samples) == 1, (kind, event_id, samples)
            if kind == "zoxide":
                pastes = [record["event_id"] for record in raw
                          if record["type"] == "event_started" and record["origin"] == "paste"]
                assert len(pastes) == 1, pastes
                commands = [record for record in records if record["type"] == "command"
                            and record["event_id"] == pastes[0]]
                assert len(commands) == 1, commands
                assert (commands[0]["namespace"], commands[0]["mode"], commands[0]["name"]) == (
                    ["core"], "minibuffer", "self-insert"), commands
            closed = [record["event_id"] for record in keys if record["key"] == "Ω"]
            assert len(closed) == 1, (kind, closed)
            assert not any(record["type"] == "command" and record["event_id"] == closed[0]
                           for record in records), (kind, closed)
            # Opening diagnostics replaces the old owner. The following palette
            # typing must resolve in that new mode, including any burst followers.
            dump_query = "interaction-stats-dump"
            replacement = [keys[i:i + len(dump_query)]
                           for i in range(len(keys) - len(dump_query) + 1)
                           if "".join(record["key"] for record in keys[i:i + len(dump_query)])
                           == dump_query]
            assert len(replacement) == 1, (kind, "missing replacement palette query")
            for key in replacement[0]:
                own = [record for record in records if record["event_id"] == key["event_id"]]
                assert any(record["type"] == "keymap" and record.get("name") == "command-palette-mode"
                           for record in own), (kind, "stale picker map")
                assert any(record["type"] == "owner_mode" and record["name"] == "interaction-stats-mode"
                           for record in own), (kind, "stale resource owner")
                commands = [record for record in own if record["type"] == "command"]
                assert len(commands) == 1 and commands[0]["name"] == "self-insert", (
                    kind, "replacement query command")
            assert report["trace"]["transport_records_dropped"] == 0
            assert report["trace"]["old_records_evicted"] == 0
            assert report["memory_budget"]["pending_event_contexts"]["events_evicted"] == 0
            print(f"PASS {kind}@{width}: named burst, owner, Unicode edits, close and accept",
                  flush=True)
        finally:
            view.close()


def selection_preview_worker_end(records: list[dict]) -> int | None:
    # Attributes export their context span ID as hex; span records retain u64.
    spans = {int(record["span_id"], 16) for record in records
             if record["type"] == "attribute" and record["key"] == "pere.task.name"
             and record["value"] == "Preview"}
    ends = [record["end_ns"] for record in records if record["type"] == "span"
            and record["phase"] == "WorkerTask" and record["span_id"] in spans]
    assert not spans or ends, "retained preview task attributes must join their spans"
    return max(ends) if ends else None


def selection_frame_sample(binary: Path, root: Path, files: Path, width: int, surface: str) -> dict:
    """Application admission-to-first-host-flush, separate from preview completion.

    The observer only drives and waits for functional markers. Application trace
    timestamps supply the latency; PTY arrival is never the application clock.
    """
    root.mkdir(parents=True)
    origin = files / "zz-origin.org"
    config = root / "config/peregrine"
    config.mkdir(parents=True)
    (config / "config.toml").write_text("[telemetry]\nspan-capacity = 8192\n")
    state = root / "state"
    from core_event_check import Viewer

    class Frames(Viewer):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            self.observed = []

        def _read_frame(self, deadline):
            ready = super()._read_frame(deadline)
            if ready:
                self.observed.append(self.text())
            return ready

    with Frames(binary, [origin], width, root, cwd=files,
                 extra_env={"XDG_CONFIG_HOME": str(root / "config"),
                            "XDG_STATE_HOME": str(state),
                            "PERE_UI_AFFINITY": "off"}) as view:
        view.wait_text("ALPHA_LINK")
        if surface == "link":
            view.execute("org-link-preview-mode")
            before = view.frames
            view.wait_for(lambda text: view.frames > before and "M-x" not in text,
                          "enabled companion")
        else:
            if surface == "find-file":
                view.send(b"\x18\x06")
            else:
                view.execute({"directory": "directory-mode", "project": "find-project-file"}[surface])
            view.wait_text("Search:" if surface != "project" else "Find file")
            if surface == "project":
                view.send(b"preview-file")
            else:
                view.wait_text("preview-file-bravo.org")
        first_fill_arrival_us = None
        if surface != "project":
            drain(view)
            assert "BODY_ALPHA" not in view.text(), "first fill starts without a provider"
            began_ns = time.monotonic_ns()
            view.send(b"\x1b[B" if surface == "link" else b"\x0e")
            view.wait_text("BODY_ALPHA")
            first_fill_arrival_us = (time.monotonic_ns() - began_ns) / 1000
        else:
            view.wait_text("BODY_ALPHA")
        drain(view)
        first = len(view.observed)
        sent_ns = time.monotonic_ns()
        view.send(b"\x1b[B" if surface == "link" else b"\x0e")
        view.wait_text("BODY_BRAVO")
        preview_arrival_us = (time.monotonic_ns() - sent_ns) / 1000
        assert all("BODY_ALPHA" in frame or "BODY_BRAVO" in frame
                   for frame in view.observed[first:]), "replacement published a blank preview"
        drain(view)
        if surface == "project":
            # The flat picker's minor map does not expose M-x. Cancel only
            # after the measured preview is complete, retaining its trace.
            view.send(b"\x07")
            view.wait_for(lambda text: "Find file" not in text, "closed flat picker")
        view.execute("interaction-stats-dump")
        _, report = wait_dump(view, state, set())
    records = report["trace"]["records"]
    inputs = [record["event_id"] for record in records
              if record["type"] == "input_key"
              and (record["key"], record["modifier_bits"]) ==
                  (("<down>", 0) if surface == "link" else ("C-n", 2))]
    assert inputs, "the measured physical movement key must be retained"

    def metrics(event: int, arrival_us: float) -> dict:
        own = [record for record in records if record["event_id"] == event]
        started = next(record["at_ns"] for record in own if record["type"] == "event_started")
        flushes = [record["at_ns"] for record in own if record["type"] == "milestone"
                   and record["name"] == "Flushed"]
        assert flushes, own
        sample = next(sample for sample in report["recent_samples"] if sample["event_id"] == event)
        assert sample["outcome"] == "presented", sample
        previews = [record["at_ns"] for record in own
                    if record["type"] == "result_publication" and record["stage"] == "preview"]
        # Window-placement and link companions do not all emit entry publication
        # records. Their existing preview worker spans give preparation completion;
        # they are reported as such, never described as a terminal publication.
        worker_end = selection_preview_worker_end(own)
        return {"host_update_to_flush_us": (min(flushes) - started) / 1000,
                "completed_host_us": sample["completed_result_us"],
                "preview_observed_pty_us": arrival_us,
                "preview_publication_us": ((max(previews) - started) / 1000 if previews else None),
                "preview_worker_us": ((worker_end - started) / 1000 if worker_end is not None else None)}


    result = metrics(max(inputs), preview_arrival_us) | {"surface": surface, "width": width}
    if first_fill_arrival_us is not None:
        assert len(inputs) == 2, inputs
        result["first_fill"] = metrics(min(inputs), first_fill_arrival_us)
    return result


def selection_frame_comparison(control: Path, candidate: Path, root: Path, rounds: int,
                               *, dry_run: bool = False) -> dict:
    """Existing rotating three-arm recipe, with one discarded warm-up per case."""
    import itertools
    import statistics
    root.mkdir(parents=True, exist_ok=True)
    files = root / "f"
    files.mkdir()
    origin = files / "zz-origin.org"
    origin.write_text("* Origin\n- [[file:preview-file-alpha.org][ALPHA_LINK]]\n"
                      "- [[file:preview-file-bravo.org][BRAVO_LINK]]\n")
    for name in ("alpha", "bravo"):
        (files / f"preview-file-{name}.org").write_text(
            f"* {name}\nBODY_{name.upper()}\n" + "Body.\n" * 100)
    import hashlib
    corpus_hash = hashlib.sha256(b"".join(path.name.encode() + path.read_bytes()
                                        for path in sorted(files.iterdir()))).hexdigest()
    arms = {"control": control, "candidate": candidate, "control-null": control}
    if dry_run:
        # Exercise every surface and decoder path without a timing comparison.
        for width in (100, 54):
            for surface in ("directory", "find-file", "project", "link"):
                for arm in ("control", "candidate"):
                    selection_frame_sample(arms[arm], root / f"dry-{surface}-{width}-{arm}",
                                           files, width, surface)
                    print(f"PASS dry run {surface}@{width} {arm}", flush=True)
        return {"validation": "selection-frame readiness dry run", "timing_claim": False}
    orders = list(itertools.permutations(arms))
    observations = []
    for width in (100, 54):
        for surface in ("directory", "find-file", "project", "link"):
            for arm, binary in arms.items():
                selection_frame_sample(binary, root / f"warm-{surface}-{width}-{arm}", files, width, surface)
            for round_index in range(rounds):
                for arm in orders[round_index % len(orders)]:
                    sample = selection_frame_sample(arms[arm], root / f"{surface}-{width}-{round_index}-{arm}",
                                                    files, width, surface)
                    observations.append(sample | {"arm": arm, "round": round_index,
                                                   "load": os.getloadavg()})
    summary = []
    for width in (100, 54):
        for surface in ("directory", "find-file", "project", "link"):
            row = {"width": width, "surface": surface}
            for arm in arms:
                values = [item["host_update_to_flush_us"] for item in observations
                          if item["width"] == width and item["surface"] == surface and item["arm"] == arm]
                fills = [item["first_fill"]["host_update_to_flush_us"] for item in observations
                         if item["width"] == width and item["surface"] == surface
                         and item["arm"] == arm and "first_fill" in item]
                completions = [item["completed_host_us"] for item in observations
                               if item["width"] == width and item["surface"] == surface and item["arm"] == arm]
                row[arm] = {"median_us": statistics.median(values), "max_us": max(values),
                            "completed_host_median_us": statistics.median(completions),
                            "first_fill_median_us": statistics.median(fills) if fills else None,
                            "first_fill_max_us": max(fills) if fills else None}
            summary.append(row)
    return {"measurement": "selection-frame readiness", "rounds": rounds,
            "binaries": {arm: str(binary) for arm, binary in arms.items()},
            "corpus_sha256": corpus_hash,
            "cpu_affinity": sorted(os.sched_getaffinity(0)),
            "application_clock": "event_started to first Flushed milestone",
            "observations": observations, "summary": summary}


def check_async_previews_tmux(binary: Path, width: int, root: Path, socket: str,
                              screenshots: Path) -> None:
    """Functional category/cause acceptance; no latency distributions are measured."""
    for surface in ("link", "directory", "find-file", "zoxide"):
        case = root / surface
        files = case / "f"
        files.mkdir(parents=True)
        origin = files / "zz-origin.org"
        origin.write_text("* Origin\n- [[file:preview-file-alpha.org][ALPHA_LINK]]\n"
                          "- [[file:preview-file-bravo.org][BRAVO_LINK]]\n")
        for name in ("alpha", "bravo"):
            (files / f"preview-file-{name}.org").write_text(f"* {name}\nBODY_{name.upper()}\n")
            choice = files / f"choices-{name}"
            choice.mkdir()
            (choice / f"CHILD_{name.upper()}.org").write_text(f"* {name} child\n")
        view = TmuxReportObserver(binary, origin, width, case, socket,
                                  [files / "choices-alpha", files / "choices-bravo"])
        try:
            view.wait(lambda text: "ALPHA_LINK" in text, "initial origin")
            if surface == "link":
                view.keys("x", "p", "Down")
                view.wait(lambda text: "BODY_ALPHA" in text, "first link preview")
                view.keys("Down")
                view.wait(lambda text: "BODY_BRAVO" in text, "changed link preview")
            else:
                if surface == "directory":
                    view.keys("x", "d")
                elif surface == "find-file":
                    view.keys("C-x", "C-f")
                else:
                    view.keys("M-z")
                prompt = "Zoxide:" if surface == "zoxide" else "Search:"
                view.wait(lambda text: prompt in text, "native host prompt")
                view.type("choices-alpha" if surface == "zoxide" else "preview-file-alpha")
                view.wait(lambda text: ("CHILD_ALPHA" if surface == "zoxide" else "BODY_ALPHA") in text,
                          "first preview")
                view.keys("C-u")
                view.type("choices-bravo" if surface == "zoxide" else "preview-file-bravo")
                view.wait(lambda text: ("CHILD_BRAVO" if surface == "zoxide" else "BODY_BRAVO") in text,
                          "query replacement preview")
            screenshots.mkdir(parents=True, exist_ok=True)
            subprocess.run(["scripts/pane-shot", socket, view.pane,
                            str(screenshots / f"{surface}-{width}.png")], check=True,
                           stdout=subprocess.DEVNULL)
            if surface != "link":
                # Select a painted host row, keeping phone's top preview out
                # of the hit search. The click changes focus without accepting.
                view.keys("C-u")
                alpha = "choices-alpha" if surface == "zoxide" else "preview-file-alpha.org"
                bravo = "choices-bravo" if surface == "zoxide" else "preview-file-bravo.org"
                def host_cells(text: str, label: str) -> list[tuple[int, int]]:
                    lines = text.splitlines()
                    # An empty root preview gives the phone host the full
                    # body. A populated top pane has its painted separator.
                    first = next((row + 1 for row, line in enumerate(lines)
                                  if re.fullmatch(r"\s*─{10,}\s*", line)), 0)
                    return [(row, line.index(label) + 1)
                        for row, line in enumerate(lines)
                        if label in line and (width > 60 or row >= first)
                        and (width <= 60 or line.index(label) < width // 2)]

                text = view.wait(lambda text: host_cells(text, alpha) and host_cells(text, bravo),
                                 "unfiltered painted host rows")
                row, column = host_cells(text, alpha)[0]
                view.type(f"\x1b[<0;{column + 1};{row + 1}M\x1b[<0;{column + 1};{row + 1}m")
                view.wait(lambda text: prompt in text and
                          ("CHILD_ALPHA" if surface == "zoxide" else "BODY_ALPHA") in text,
                          "mouse selection preserves the host")
                bravo_row = host_cells(text, bravo)[0][0]
                view.keys("C-p" if bravo_row < row else "C-n")
                view.wait(lambda text: ("CHILD_BRAVO" if surface == "zoxide" else "BODY_BRAVO") in text,
                          "keyboard selection after the mouse")
                view.keys("C-g")
                view.wait(lambda text: "ALPHA_LINK" in text and "Search:" not in text
                          and "Zoxide:" not in text, "cancel native host")
            if surface == "link":
                # Capture before exporting: returning from M-x can resume a
                # suspended companion and legitimately create a cached preview.
                view.keys("g", "i")
                view.wait(lambda text: "Recent interactions" in text, "frozen statistics")
            report = view.dump()
            (case / "report.json").write_text(json.dumps(report))
            samples = [sample for sample in report["recent_samples"]
                       if sample["kind"] == "async_preview" and sample["outcome"] == "presented"]
            assert samples, f"{surface}@{width}: distinct successful previews"
            records = report["trace"]["records"]
            contexts = report["retained_event_contexts"]["records"]
            causes = [record for record in contexts if record["type"] == "preview_cause"
                      and record["event_id"] in {sample["event_id"] for sample in samples}]
            assert any(cause["command"] is not None for cause in causes), causes
            for sample in samples:
                event = sample["event_id"]
                own = [record for record in records if record["event_id"] == event]
                ended = next(record for record in own if record["type"] == "event_ended")
                publication = next(record for record in own if record["type"] == "result_publication")
                assert publication["at_ns"] == ended["end_ns"], own
                assert any(record["type"] == "preview_owner" and record["event_id"] == event
                           and record["frame"] == publication["frame"] for record in contexts)
                cause = next((record for record in causes if record["event_id"] == event), None)
                if cause and cause["command"]:
                    assert any(record["type"] == "command"
                               and record["event_id"] == cause["initiating_event_id"]
                               and all(record[field] == cause["command"][field]
                                       for field in ("namespace", "mode", "name"))
                               for record in records), cause
            counts = report["lifetime_counts"]
            presented = sum(outcome["count"] for row in counts if row["kind"] != "async_preview"
                            for outcome in row["outcomes"] if outcome["outcome"] == "presented")
            assert sum(report["histogram"]["completed_result_counts"]) == presented
            if surface == "link":
                def find(query: str) -> None:
                    view.keys("C-s")
                    view.type(query)
                    view.wait(lambda text: "Isearch" in text and re.search(r"[1-9]\d*/[1-9]\d*\s+Isearch", text),
                              f"statistics search {query}")
                    view.keys("Enter")
                    view.wait(lambda text: "Isearch" not in text, "accepted statistics search")

                def click_cell(row: int, column: int) -> None:
                    view.type(f"\x1b[<0;{column + 1};{row + 1}M\x1b[<0;{column + 1};{row + 1}m")

                find("Latency breakdowns")
                find("Asynchronous previews")
                view.keys("C-l")
                text = view.wait(lambda text: "Asynchronous previews" in text and f"cnt:{len(samples)} " in text,
                                 "category count agrees with dump")
                subprocess.run(["scripts/pane-shot", socket, view.pane,
                                str(screenshots / f"category-{width}.png")], check=True,
                               stdout=subprocess.DEVNULL)
                rows = text.splitlines()
                start = next(index for index, line in enumerate(rows) if "Asynchronous previews" in line)
                bar = next((row, column) for row in range(start + 1, min(start + 9, len(rows)))
                           for column, cell in enumerate(rows[row]) if "▁" <= cell <= "█")
                click_cell(*bar)
                text = view.wait(lambda text: ("Record " in text and "Command: core/" in text)
                                 or "retained contributors" in text, "preview histogram inspection")
                if "retained contributors" in text:
                    row, column = next((row, match.start()) for row, line in enumerate(text.splitlines())
                                       if (match := re.search(r"#\d+ ·", line)))
                    click_cell(row, column)
                    text = view.wait(lambda text: "Record " in text and "Command: core/" in text,
                                     "individual preview details")
                assert "Command: core/" in text, text
                subprocess.run(["scripts/pane-shot", socket, view.pane,
                                str(screenshots / f"detail-{width}.png")], check=True,
                               stdout=subprocess.DEVNULL)
            assert not (case / "open.log").exists(), "selection must not invoke an external opener"
            print(f"PASS asynchronous preview category/cause/flush {surface}@{width}", flush=True)
        finally:
            view.close()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/pere"))
    parser.add_argument("--width", type=int, action="append")
    parser.add_argument("--selection-readiness-control", type=Path,
                        help="retained control for the selection-frame readiness comparison")
    parser.add_argument("--selection-readiness-dry-run", action="store_true",
                        help="validate all selection cases without a timing comparison")
    parser.add_argument("--selection-readiness-root", type=Path,
                        help="fresh private fixture directory for the comparison")
    parser.add_argument("--rounds", type=int, default=6,
                        help="rotating control/candidate/null comparison rounds")
    parser.add_argument("--overlay-tmux-socket", help="private tmux server for overlay insertion checks")
    parser.add_argument("--overlay-root", type=Path, help="fresh fixture directory for the tmux checks")
    parser.add_argument("--overlay-screenshots", type=Path)
    parser.add_argument("--async-previews-tmux-socket", help="private server for preview category acceptance")
    parser.add_argument("--async-previews-root", type=Path, help="fresh private fixture directory")
    parser.add_argument("--async-previews-screenshots", type=Path)
    args = parser.parse_args()
    if args.async_previews_tmux_socket:
        if args.async_previews_root is None or args.async_previews_screenshots is None:
            parser.error("asynchronous preview checks need a fresh root and screenshot directory")
        for width in args.width or [100, 54]:
            check_async_previews_tmux(args.binary.resolve(), width,
                args.async_previews_root / str(width), args.async_previews_tmux_socket,
                args.async_previews_screenshots)
        return
    if args.selection_readiness_control:
        if args.selection_readiness_root is None or args.rounds < 1:
            parser.error("selection comparison needs a fresh --selection-readiness-root and positive rounds")
        report = selection_frame_comparison(args.selection_readiness_control.resolve(),
                                            args.binary.resolve(), args.selection_readiness_root, args.rounds,
                                            dry_run=args.selection_readiness_dry_run)
        print(json.dumps(report, indent=2))
        return
    if args.overlay_tmux_socket:
        if args.overlay_root is None:
            parser.error("--overlay-root is required with --overlay-tmux-socket")
        for width in args.width or [100, 54]:
            check_overlay_insertion_tmux(args.binary.resolve(), width,
                                         args.overlay_root / str(width),
                                         args.overlay_tmux_socket, args.overlay_screenshots)
        return
    cache = Path.home() / ".cache/peregrine/scratch"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="interaction-stats-", dir=cache) as directory:
        for width in args.width or [100, 54, 200]:
            check_chart_point_preview(args.binary.resolve(), width, Path(directory) / f"chart-point-{width}")
            check_startup_population(args.binary.resolve(), width, Path(directory) / f"startup-{width}")
            check_entry_dispatch_owner(args.binary.resolve(), width, Path(directory) / f"entry-owner-{width}")
            check_search_dispatch_owners(args.binary.resolve(), width, Path(directory) / f"search-owner-{width}")
            check_search_insertion(args.binary.resolve(), width, Path(directory) / f"search-insertion-{width}")
            check_outline_dispatch(args.binary.resolve(), width, Path(directory) / f"outline-{width}")
            check_retention_context(args.binary.resolve(), width, Path(directory) / f"retention-{width}")
            check_dispatch_context(args.binary.resolve(), width, Path(directory) / f"context-{width}")
            check_pointer_context(args.binary.resolve(), width, Path(directory) / f"pointer-{width}")
            check(args.binary.resolve(), width, Path(directory) / str(width))


if __name__ == "__main__":
    main()
