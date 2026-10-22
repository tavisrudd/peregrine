#!/usr/bin/env python3
"""Observe in-memory interaction statistics and explicit JSON dumps in a real PTY.

Requires pyte, through core_event_check.Viewer. Every screen assertion observes
a completed synchronized frame; this does not measure SSH or display latency.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import tempfile
import time

from core_event_check import Viewer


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
        candidates = set(state.glob("org-view/interaction-stats-*.json")) - previous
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
            feedback += outcome["with_first_response"]
    assert sum(totals.values()) == report["lifetime_records"], totals
    assert totals.get("presented", 0) > 0, totals
    assert totals.get("no_change", 0) > 0, totals
    histogram = report["histogram"]
    completed = histogram["completed_result_counts"]
    first_response = histogram["first_response_counts"]
    assert len(completed) == len(first_response) == 65
    assert all(isinstance(value, int) and value >= 0 for value in completed + first_response)
    assert sum(completed) == totals["presented"]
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


def check_dispatch_context(binary: Path, width: int, root: Path) -> None:
    """Keep the prefix/adoption episode small enough for exact retained proof."""
    root.mkdir()
    source = root / "origin.rs"
    source.write_text("fn source_owner() {}\n")
    (root / "needle.org").write_text("* Needle\nUNIQUE_DIRECTORY_PREVIEW\n")
    config = root / "config/org-view"
    config.mkdir(parents=True)
    (config / "config.toml").write_text("[telemetry]\nspan-capacity = 8192\n")
    state = root / "state"
    with Viewer(binary, [source], width, root,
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
        previous = set(state.glob("org-view/interaction-stats-*.json"))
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
        presentations = [record for record in records if record["type"] == "presentation"]
        for publication in publications:
            assert any(record["serial"] == publication["serial"]
                       and record["frame"] == publication["frame"]
                       and record["at_ns"] == publication["at_ns"]
                       for record in presentations), publication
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
    config = root / "config/org-view"
    config.mkdir(parents=True)
    (config / "config.toml").write_text("[telemetry]\nspan-capacity = 8192\n")
    state = root / "state"
    with Viewer(binary, [source], width, root,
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
    with Viewer(binary, [readme], width, root,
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
    (config / "org-view").mkdir(parents=True)
    (config / "org-view/config.toml").write_text(
        "[telemetry]\n"
        f"capture-capacity = {CAPTURE}\nqueued-batches = {QUEUED}\n"
        f"span-capacity = {SPANS}\nrecent-capacity = {RECENT}\n"
    )
    env = {"XDG_STATE_HOME": str(state), "XDG_CONFIG_HOME": str(config)}
    with Viewer(binary, [source], width, root, extra_env=env) as view:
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
        with Viewer(binary, [source], width, case,
                    extra_env={"XDG_STATE_HOME": str(state)}) as view:
            view.wait_text("Branch_0")
            drain(view)
            view.send(b"t")
            drain(view)
            if width >= 80:
                view.send(b"\x07")  # Leave the visible companion inactive.
                drain(view)
            y = next(y for y, row in enumerate(view.rows()) if "Branch_5" in row)
            x = view.rows()[y].index("Branch_5") + 2
            view.send(f"\x1b[<0;{x + 1};{y + 1}M\x1b[<0;{x + 1};{y + 1}m".encode())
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
        with Viewer(binary, [source], width, case,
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
        config = case / "config/org-view"
        config.mkdir(parents=True)
        (config / "config.toml").write_text("[telemetry]\nspan-capacity = 8192\n")
        state = case / "state"
        with Viewer(binary, [source], width, case,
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
    with Viewer(binary, [source], width, root,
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
    with Viewer(binary, [source], width, root) as view:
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
    with Viewer(binary, [source], width, root,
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


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/org-view"))
    parser.add_argument("--width", type=int, action="append")
    args = parser.parse_args()
    cache = Path.home() / ".cache/org-view/scratch"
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
