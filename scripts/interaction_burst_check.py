#!/usr/bin/env python3
"""Observe response-independent Down bursts on actual Org or source files.

Use --source FILE --binary BINARY; --expand-org sends f0 before the watermark.
A sender process admits 100 Down keys at 4ms intervals while the observer
drains the PTY. Application outcome latency, observer receipt tails, actual send
spacing and coalescing remain separate. This cannot observe physical display.
No build is started. Requires pyte, as does core_event_check.py.
"""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import json
import multiprocessing
import os
from pathlib import Path
import queue
import re
import select
import time

from core_event_check import FRAME_END
from cursor_marker_sync_check import consistent, cursor_state, marker_rows
from interaction_latency_check import TimingViewer, analyze, command_name, drain_until, percentiles
from interaction_stats_check import wait_dump

DOWN = b"\x1b[B"
HARNESS_SHA256 = hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
RAW_QUEUE_CHUNKS = 256
RAW_READ_BYTES = 65536


def drain_raw(fd, output, stop, counters):
    """Drain independently of Python screen replay; overflow remains explicit."""
    output.cancel_join_thread()
    try:
        while not stop.is_set():
            if not select.select([fd], [], [], .05)[0]:
                continue
            try:
                data = os.read(fd, RAW_READ_BYTES)
            except OSError:
                break
            if not data:
                break
            received_at = time.perf_counter_ns()
            counters[0] += 1
            counters[1] += len(data)
            try:
                output.put_nowait((received_at, data))
            except queue.Full:
                counters[2] += 1
                counters[3] += len(data)
    finally:
        output.close()


def point(view) -> dict:
    x, y, hidden = cursor_state(view.screen)
    rows = view.rows()
    counter = re.search(r"\b(\d+)/(\d+)\b", rows[-1])
    return {"x": x, "y": y, "hidden": hidden,
            "text": rows[y] if 0 <= y < view.height - 2 else None,
            "viewport_text_sha256": hashlib.sha256("\n".join(rows[1:-2]).encode()).hexdigest(),
            "source_line_notice": int(counter[1]) if counter else None,
            "marker_rows": marker_rows(view.screen)}


def point_changed(before, after):
    fields = ("x", "y", "hidden", "text", "marker_rows")
    return (any(before[field] != after[field] for field in fields)
            or (before["source_line_notice"] is not None and after["source_line_notice"] is not None
                and before["source_line_notice"] != after["source_line_notice"]))


class BurstViewer(TimingViewer):
    def __init__(self, *args, **kwargs):
        self.active_frames = None
        faces = Path(args[3]) / "faces.toml"
        faces.write_text("[faces]\nhl-line = { bg = '#262626' }\n")
        kwargs["extra_env"] = {**kwargs.get("extra_env", {}), "PERE_FACES": str(faces)}
        super().__init__(*args, **kwargs)
        context = multiprocessing.get_context("fork")
        self.raw_queue = context.Queue(maxsize=RAW_QUEUE_CHUNKS)
        self.raw_stop = context.Event()
        self.raw_counters = context.Array("Q", 4, lock=False)
        self.raw_reader = context.Process(target=drain_raw,
            args=(self.master, self.raw_queue, self.raw_stop, self.raw_counters), daemon=True)
        self.raw_reader.start()

    def raw_status(self):
        return {"queue_chunks": RAW_QUEUE_CHUNKS, "max_chunk_bytes": RAW_READ_BYTES,
                "queue_payload_budget_bytes": RAW_QUEUE_CHUNKS * RAW_READ_BYTES,
                "read_chunks": self.raw_counters[0], "read_bytes": self.raw_counters[1],
                "observer_dequeued_bytes": self.received_bytes,
                "overflow_chunks": self.raw_counters[2], "overflow_bytes": self.raw_counters[3],
                "reader_alive": self.raw_reader.is_alive()}

    def close(self):
        self.raw_stop.set()
        self.raw_reader.join(timeout=.3)
        if self.raw_reader.is_alive():
            self.raw_reader.terminate()
            self.raw_reader.join(timeout=.3)
        if self.raw_reader.is_alive():
            self.raw_reader.kill()
            self.raw_reader.join(timeout=.3)
        self.raw_queue.close()
        self.raw_queue.cancel_join_thread()
        super().close()

    def _read_frame(self, deadline):
        before = point(self)
        read = False
        while time.monotonic() < deadline:
            assert not self.raw_counters[2], f"raw receiver queue overflow: {self.raw_status()}"
            end = self.pending.find(FRAME_END)
            if end >= 0:
                end += len(FRAME_END)
                encoded = bytes(self.pending[:end])
                del self.pending[:end]
                self.stream.feed(encoded)
                self.frames += 1
                consumed = self.received_bytes - len(self.pending)
                while self.receipts and self.receipts[0][0] < consumed:
                    self.receipts.popleft()
                self.last_frame_receipt_ns = self.receipts[0][1]
                read = True
                break
            try:
                received_at, data = self.raw_queue.get(timeout=min(.1, max(0, deadline - time.monotonic())))
            except queue.Empty:
                if not self.raw_reader.is_alive():
                    assert self.process.poll() is not None, "raw receiver exited while viewer remained alive"
                    break
                continue
            self.received_bytes += len(data)
            self.receipts.append((self.received_bytes, received_at))
            self.raw_tail.append(data)
            self.pending.extend(data)
        if read and self.active_frames is not None:
            after = point(self)
            self.active_frames.append({"frame": self.frames, "receipt_ns": self.last_frame_receipt_ns,
                                       "visible_point_changed": point_changed(before, after),
                                       "point": after,
                                       "consistent": consistent(self.screen) and not self.screen.cursor.hidden})
        return read


def trace_chunk(report, watermark, expected):
    records = report["trace"]["records"]
    dump_roots = [record["event_id"] for record in records
                  if record["type"] == "command" and record["event_id"] > watermark
                  and command_name(record) == "core/execute-extended-command"]
    cutoff = min(dump_roots) if dump_roots else None
    # Before the declared dump protocol the only terminal input is Down.
    samples = [sample for sample in report["recent_samples"]
               if sample["event_id"] is not None and watermark < sample["event_id"]
               and (cutoff is None or sample["event_id"] < cutoff) and sample["kind"] == "key"]
    selected_ids = {sample["event_id"] for sample in samples}
    starts = {record["event_id"] for record in records if record["type"] == "event_started"
              and record["origin"] == "key" and watermark < record["event_id"]
              and (cutoff is None or record["event_id"] < cutoff)}
    ends = {record["event_id"] for record in records if record["type"] == "event_ended"}
    commands = {record["event_id"]: command_name(record) for record in records
                if record["type"] == "command" and record["event_id"] in selected_ids}
    selected_records = [record for record in records if record["event_id"] in selected_ids]
    filtered = {**report, "trace": {**report["trace"], "records": selected_records},
                "recent_samples": samples}
    analysis = analyze([filtered], watermark, {"core/next-line"})
    changed_transactions = {(record["event_id"], record["frame"], record["serial"])
                            for record in selected_records
                            if record["type"] == "presentation" and record["changed"]}
    changed = Counter(event for event, _frame, _serial in changed_transactions)
    validity = {"expected_keys": expected, "retained_key_starts": len(starts),
                "completed_key_roots": len(samples), "dump_protocol_boundary_retained": cutoff is not None,
                "missing_root_ends": sorted(selected_ids - ends),
                "missing_commands": sorted(selected_ids - commands.keys()),
                "missing_commands_by_outcome": dict(Counter(sample["outcome"] for sample in samples
                                                              if sample["event_id"] not in commands)),
                "unexpected_commands": {event: name for event, name in commands.items()
                                        if name != "core/next-line"},
                "transport_loss": report["trace"]["transport_records_dropped"]}
    validity["valid"] = (len(starts) == expected and len(samples) == expected and cutoff is not None
                         and not validity["missing_root_ends"]
                         and not validity["unexpected_commands"] and not validity["transport_loss"])
    return {"validity": validity, "outcomes": dict(Counter(sample["outcome"] for sample in samples)),
            "command_coverage": "Named-command summaries cover explicit metadata only; all outcomes and cohort latency include every key in the declared Down-only window.",
            "key_samples": samples, "changed_presentations_by_key": dict(changed),
            "keys_with_multiple_changed_presentations": {event: count for event, count in changed.items() if count > 1},
            "presentation_limit": "Changed output may include background/style changes; this is an upper bound, not a count of cursor publications.",
            **analysis}


def send_burst(view, count, interval_ms, sent, stop, errors):
    try:
        for _ in range(count):
            if stop.is_set():
                return
            started = time.perf_counter_ns()
            view.send(DOWN)
            finished = time.perf_counter_ns()
            sent.append({"sent_ns": started, "write_completed_ns": finished})
            # No catch-up writes after a late send and no response dependency.
            stop.wait(max(0, interval_ms / 1000 - (finished - started) / 1e9))
    except BaseException as error:
        errors.append(repr(error))


def send_on_fd(fd, count, interval_ms, stop, connection):
    # Separate process: pyte's Python/GIL work cannot postpone key admission.
    class Output:
        def send(self, data):
            os.write(fd, data)
    sent, errors = [], []
    try:
        send_burst(Output(), count, interval_ms, sent, stop, errors)
        connection.send({"sent": sent, "errors": errors})
    finally:
        connection.close()


def run(args, width):
    root = args.outputdir / str(width)
    root.mkdir(parents=True, exist_ok=True)
    state, files, chunks, operations = root / "state", set(), [], []
    source_hash = hashlib.sha256(args.source.read_bytes()).hexdigest()
    with BurstViewer(args.binary, [args.source], width, root,
                     arguments=["--fps", "auto", str(args.source)],
                     cwd=args.root, extra_env={"XDG_STATE_HOME": str(state)}) as view:
        def dump():
            view.execute("interaction-stats-dump")
            path, report = wait_dump(view, state, files)
            files.add(path)
            view.wait_text("Saved interaction statistics", timeout=10)
            drain_until(view, time.monotonic() + .03)
            return report

        def save_failure(error):
            view.active_frames = None
            (root / "failure-screen.txt").write_text(view.text())
            (root / "failure-output.raw").write_bytes(b"".join(view.raw_tail))
            failure = {"error": str(error), "operations": operations, "chunks": chunks,
                       "harness_sha256": HARNESS_SHA256,
                       "raw_receiver": view.raw_status(),
                       "intervention": "Workload stopped; C-g and diagnostic dump follow measurement."}
            try:
                view.send(b"\x07")
                drain_until(view, time.monotonic() + .1)
                failure["diagnostic_trace"] = dump()
            except (AssertionError, OSError) as dump_error:
                failure["diagnostic_error"] = str(dump_error)
            (root / "failure.json").write_text(json.dumps(failure, indent=2))

        view.wait_for(lambda text: args.source.name in text and any(view.rows()[1:-2]),
                      "source filename and body", timeout=20)
        if args.expand_org:
            view.send(b"f0")
            drain_until(view, time.monotonic() + .3)
        view.send(DOWN)
        view.wait_for(lambda _: not view.screen.cursor.hidden and consistent(view.screen)
                      and bool(marker_rows(view.screen)), "primed proved point")
        drain_until(view, time.monotonic() + .15)
        baseline = dump()
        watermark = max(record["event_id"] for record in baseline["trace"]["records"])
        for burst in range(args.bursts):
            frames = []
            context = multiprocessing.get_context("fork")
            stop = context.Event()
            receiver, send_connection = context.Pipe(duplex=False)
            initial = point(view)
            view.active_frames = frames
            sender = context.Process(target=send_on_fd,
                                     args=(view.master, args.keys, args.interval_ms, stop, send_connection), daemon=True)
            sender.start()
            send_connection.close()
            try:
                deadline = time.monotonic() + args.keys * args.interval_ms / 1000 + 8
                sent_result = None
                while sender.is_alive() and time.monotonic() < deadline:
                    if sent_result is None and receiver.poll():
                        # Receive before joining: the sender may need us to
                        # drain its timestamp payload before it can exit.
                        sent_result = receiver.recv()
                    view._read_frame(min(deadline, time.monotonic() + .05))
                if sent_result is None:
                    assert receiver.poll(.1), "sender did not return timestamp evidence"
                    sent_result = receiver.recv()
                sender.join(timeout=.1)
                sent, errors = sent_result["sent"], sent_result["errors"]
                assert not sender.is_alive() and not errors and len(sent) == args.keys, errors
                # Drain until 300ms without a cursor/marker change. Background
                # frames do not extend the movement-settled boundary.
                quiet_since = time.monotonic()
                seen_changes = sum(frame["visible_point_changed"] for frame in frames)
                while time.monotonic() < min(deadline, quiet_since + .3):
                    view._read_frame(min(deadline, quiet_since + .3))
                    changes = sum(frame["visible_point_changed"] for frame in frames)
                    if changes != seen_changes:
                        quiet_since, seen_changes = time.monotonic(), changes
                final = point(view)
                view.active_frames = None
                changes = [frame for frame in frames if frame["visible_point_changed"]
                           and frame["receipt_ns"] >= sent[0]["sent_ns"]]
                gaps = [(right["sent_ns"] - left["sent_ns"]) / 1e6 for left, right in zip(sent, sent[1:])]
                operation = {"burst": burst, "sent": sent, "frames": frames, "initial_point": initial,
                             "final_point": final, "actual_send_gap_ms": percentiles(gaps),
                             "raw_receiver": view.raw_status(),
                             "visible_point_publications": len(changes), "background_or_unchanged_point_frames": len(frames) - len(changes),
                             "pre_input_receipt_frames": sum(frame["receipt_ns"] < sent[0]["sent_ns"] for frame in frames),
                             "last_send_to_last_point_receipt_ms": max(0, (changes[-1]["receipt_ns"] - sent[-1]["sent_ns"]) / 1e6) if changes else None,
                             "first_send_to_first_point_receipt_ms": (changes[0]["receipt_ns"] - sent[0]["sent_ns"]) / 1e6 if changes else None,
                             "displacement_evidence": "Visible cursor/marker/text, optional physical-line notice and final viewport text displacement; no claimed source-byte or exact displayed-row proof."}
                operations.append(operation)
                assert all(frame["consistent"] for frame in frames), "completed cursor/marker mismatch"
                assert 0 < len(changes) <= len(sent), f"cursor publications {len(changes)} for {len(sent)} keys"
                # Repeated wrapped continuations can keep the same cursor text and
                # cells while the viewport advances. This extra witness applies only
                # to final displacement, never to cursor-publication counting.
                assert (
                    point_changed(initial, final)
                    or initial["viewport_text_sha256"] != final["viewport_text_sha256"]
                ), "no observable point or viewport displacement (possibly EOF)"
                report = dump()
                chunk = trace_chunk(report, watermark, args.keys)
                chunks.append(chunk)
                assert chunk["validity"]["valid"], chunk["validity"]
                watermark = max(record["event_id"] for record in report["trace"]["records"])
            except BaseException as error:
                stop.set()
                sender.join(timeout=2)
                save_failure(error)
                raise
            finally:
                stop.set()
                sender.join(timeout=2)
                if sender.is_alive():
                    sender.kill()
                    sender.join(timeout=2)
                receiver.close()
        (root / "final-screen.txt").write_text(view.text())
    source_after = hashlib.sha256(args.source.read_bytes()).hexdigest()
    result = {"binary": str(args.binary), "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest(),
              "source": str(args.source), "source_sha256": source_hash, "source_sha256_after": source_after,
              "harness_sha256": HARNESS_SHA256, "width": width, "expand_org": args.expand_org,
              "keys_per_burst": args.keys, "bursts": args.bursts, "requested_interval_ms": args.interval_ms,
              "raw_receiver": view.raw_status(),
              "fps_policy": "auto", "operations": operations, "chunks": chunks,
              "outcomes": dict(sum((Counter(chunk["outcomes"]) for chunk in chunks), Counter())),
              "completed_visible_ms": percentiles([sample["completed_result_us"] / 1000 for chunk in chunks
                  for sample in chunk["key_samples"] if sample["completed_result_us"] is not None]),
              "valid": source_hash == source_after and not view.raw_counters[2]
                       and HARNESS_SHA256 == hashlib.sha256(Path(__file__).read_bytes()).hexdigest()}
    (root / "summary.json").write_text(json.dumps(result, indent=2))
    assert result["valid"], "source or harness changed during measurement"
    print(json.dumps({key: result[key] for key in ("width", "outcomes", "completed_visible_ms", "valid")}), flush=True)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--root", type=Path)
    parser.add_argument("--expand-org", action="store_true", help="Send f0 before measurement; explicitly select for an Org buffer.")
    parser.add_argument("--width", type=int, choices=(100, 54), action="append")
    parser.add_argument("--keys", type=int, default=100)
    parser.add_argument("--bursts", type=int, default=10)
    parser.add_argument("--interval-ms", type=float, default=4)
    parser.add_argument("--outputdir", type=Path, required=True)
    args = parser.parse_args()
    if not 1 <= args.keys <= 100 or args.bursts < 1 or args.interval_ms < 0:
        parser.error("keys must be 1..100, bursts positive, and interval-ms nonnegative")
    args.binary, args.source, args.outputdir = args.binary.resolve(), args.source.resolve(), args.outputdir.resolve()
    args.root = args.root.resolve() if args.root else args.source.parent
    args.outputdir.mkdir(parents=True, exist_ok=True)
    results = [run(args, width) for width in args.width or [100, 54]]
    (args.outputdir / "summary.json").write_text(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
