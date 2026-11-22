"""Fixed, interior cursor workloads for bench_ab --motion; other modes stay separate."""
from __future__ import annotations

from contextlib import contextmanager
import argparse
import datetime as dt
from functools import lru_cache
import hashlib
import json
import math
import os
from pathlib import Path
import re
import select
import shlex
import signal
import statistics
import subprocess
import sys
import time
import unittest

if __package__:
    from .process_finalization import finalize
    from . import fixture_cache
else:
    from process_finalization import finalize
    import fixture_cache

SIZES = ((170, 48), (54, 30))
SURFACES = ("docs/context/render.org", "src/tui.rs", "*interaction-stats*")
DIRECTIONS = {"left-right": ("Left", "Right"), "up-down": ("Up", "Down")}
KEY_NAMES = {"Left": "<left>", "Right": "<right>", "Up": "<up>", "Down": "<down>"}
FRAME_END = b"\x1b[?2026l"
INTERVAL = 0.030
QUICK_CASES = tuple((surface, "left-right" if size[0] == 170 else "up-down", size)
                    for size in SIZES for surface in SURFACES)
QUICK_ORDERS = (0, 3, 4, 1, 2, 5)
QUICK_KEYS = 16
PILOT_ROUNDS = 3
FAMILY_ALPHA = 0.05
QUICK_CLAIMS = ("regression", "improvement", "equivalence")
TARGET_POWER = 0.9
EFFECT_BOUND = 0.01
NULL_BOUND = 0.005
# Pinned A/A calibration: release 62a2537607b9, Rust 1.100.0, CPU 20,
# 2026-11-19, real pinned surfaces. Preserve pairs for SD/power calculation.
PILOT_PAIRS = {
    'docs/context/render.org@170x48/left-right': ((1762088, 1762040), (1761785, 1761784), (1761794, 1762264)),
    'src/tui.rs@170x48/left-right': ((1376327, 1376244), (1376248, 1376326), (1376379, 1376581)),
    '*interaction-stats*@170x48/left-right': ((1622090, 1622041), (1621930, 1622186), (1621929, 1621928)),
    'docs/context/render.org@54x30/up-down': ((2110831, 2110832), (2110831, 2110879), (2110879, 2111807)),
    'src/tui.rs@54x30/up-down': ((2076696, 2076777), (2076778, 2076744), (2076779, 2076696)),
    '*interaction-stats*@54x30/up-down': ((1838982, 1838462), (1838461, 1838461), (1838461, 1839581)),
}


PILOT_LOG_SD = {name: statistics.stdev(math.log(n / c) for c, n in pairs)
                for name, pairs in PILOT_PAIRS.items()}
PILOT_RUN_SECONDS = {
    'docs/context/render.org@170x48/left-right': 1.483146,
    'src/tui.rs@170x48/left-right': 1.611452,
    '*interaction-stats*@170x48/left-right': 2.036149,
    'docs/context/render.org@54x30/up-down': 1.422396,
    'src/tui.rs@54x30/up-down': 1.511708,
    '*interaction-stats*@54x30/up-down': 1.933136,
}


class QuickPreset(argparse.Action):
    def __call__(self, parser, namespace, values, option_string=None):
        setattr(namespace, self.dest, True)
        namespace.motion = True
        namespace.motion_quick = True


def _beta_fraction(a, b, x):
    """Continued fraction for the regularized incomplete beta (positive a,b)."""
    tiny = 1e-300
    c = 1.0
    d = 1.0 - (a + b) * x / (a + 1)
    d = 1 / (d if abs(d) > tiny else tiny)
    value = d
    for index in range(1, 300):
        even = 2 * index
        for coefficient in (index * (b - index) * x / ((a + even - 1) * (a + even)),
                            -(a + index) * (a + b + index) * x / ((a + even) * (a + even + 1))):
            d = 1 + coefficient * d
            c = 1 + coefficient / c
            d = 1 / (d if abs(d) > tiny else tiny)
            c = c if abs(c) > tiny else tiny
            factor = c * d
            value *= factor
        if abs(factor - 1) < 1e-13:
            return value
    raise ValueError("incomplete beta did not converge")


def student_sf(value, df):
    """Student t upper tail; no normal approximation for short paired cohorts."""
    if df < 1:
        raise ValueError("Student t needs positive degrees of freedom")
    if value < 0:
        return 1 - student_sf(-value, df)
    if value == 0:
        return 0.5
    x, a, b = df / (df + value * value), df / 2, 0.5
    if x >= 1:
        return 0.5
    scale = math.exp(math.lgamma(a + b) - math.lgamma(a) - math.lgamma(b)
                     + a * math.log(x) + b * math.log1p(-x))
    beta = (scale * _beta_fraction(a, b, x) / a if x < (a + 1) / (a + b + 2)
            else 1 - scale * _beta_fraction(b, a, 1 - x) / b)
    return max(0.0, min(1.0, beta / 2))


@lru_cache(maxsize=256)
def student_critical(alpha, df):
    low, high = 0.0, 1.0
    while student_sf(high, df) > alpha:
        high *= 2
    for _ in range(60):
        middle = (low + high) / 2
        if student_sf(middle, df) > alpha:
            low = middle
        else:
            high = middle
    return (low + high) / 2


def _integrate(function, low, high, tolerance=1e-10):
    def refine(a, b, fa, fm, fb, whole, error, depth):
        middle = (a + b) / 2
        fl, fr = function((a + middle) / 2), function((middle + b) / 2)
        left = (middle - a) * (fa + 4 * fl + fm) / 6
        right = (b - middle) * (fm + 4 * fr + fb) / 6
        delta = left + right - whole
        if depth == 0 or abs(delta) <= 15 * error:
            return left + right + delta / 15
        return (refine(a, middle, fa, fl, fm, left, error / 2, depth - 1)
                + refine(middle, b, fm, fr, fb, right, error / 2, depth - 1))
    # A fixed mesh prevents a narrow noncentral-t integrand being missed when
    # the initial interval's endpoints and midpoint all have tiny density.
    total = 0.0
    for index in range(128):
        a, b = low + (high - low) * index / 128, low + (high - low) * (index + 1) / 128
        fa, fm, fb = function(a), function((a + b) / 2), function(b)
        total += refine(a, b, fa, fm, fb, (b - a) * (fa + 4 * fm + fb) / 6,
                        tolerance / 128, 16)
    return total


def paired_power(rounds, sigma, log_effect, alpha):
    """Exact one-sided noncentral-t power under normal paired log ratios.

    T=(Z+delta)/sqrt(V/df), with independent Z~N(0,1), V~chi-square(df).
    Integrate its conditional upper tail over sqrt(V/df). This is the same
    model as a one-sample/paired t power calculation, not a key-level test.
    """
    if rounds < 3 or sigma <= 0:
        raise ValueError("power needs >=3 rounds and positive paired-log SD")
    df = rounds - 1
    critical = student_critical(alpha, df)
    delta = log_effect * math.sqrt(rounds) / sigma
    normalization = math.log(2) + df / 2 * math.log(df / 2) - math.lgamma(df / 2)

    def integrand(y):
        if y == 0:
            return 0.0
        density = math.exp(normalization + (df - 1) * math.log(y) - df * y * y / 2)
        return density * math.erfc((critical * y - delta) / math.sqrt(2)) / 2

    return max(0.0, min(1.0, _integrate(integrand, 0, 8)))


@lru_cache(maxsize=128)
def required_rounds(sigma, cases=len(QUICK_CASES)):
    # Bonferroni's first Holm step is conservative for every claim. The joint
    # family contains regression, improvement and equivalence claims per case.
    alpha = FAMILY_ALPHA / (len(QUICK_CLAIMS) * cases)
    for rounds in range(3, 201):
        if paired_power(rounds, sigma, math.log1p(EFFECT_BOUND), alpha) >= TARGET_POWER:
            return rounds
    raise MotionStop("pilot variance needs more than 200 rounds; quick gate cannot be sized")


@lru_cache(maxsize=128)
def minimum_effect(rounds, sigma, cases=len(QUICK_CASES)):
    alpha = FAMILY_ALPHA / (len(QUICK_CLAIMS) * cases)
    low, high = 0.0, max(sigma, math.log1p(EFFECT_BOUND))
    while paired_power(rounds, sigma, high, alpha) < TARGET_POWER:
        high *= 2
    for _ in range(35):
        middle = (low + high) / 2
        if paired_power(rounds, sigma, middle, alpha) < TARGET_POWER:
            low = middle
        else:
            high = middle
    return math.expm1((low + high) / 2)


def holm_adjust(values):
    adjusted, previous = {}, 0.0
    for rank, (name, value) in enumerate(sorted(values.items(), key=lambda item: item[1])):
        previous = max(previous, min(1.0, value * (len(values) - rank)))
        adjusted[name] = previous
    return adjusted


def pilot_sd_upper(sd):
    """Simultaneous 95% upper SD bounds for the six 3-pair pilot cohorts.

    Under normal paired logs, 2*S^2/sigma^2 is chi-square(2). Its lower-tail
    quantile is -2*log(1-p). Bonferroni p=.05/6 covers all pilot variances.
    These bounds size the gate conservatively instead of treating 3-pair
    sample SDs as known population values. Power remains model-conditional.
    """
    if sd <= 0 or not math.isfinite(sd):
        raise MotionStop("pilot has no positive finite paired SD; power is not estimable")
    return sd * math.sqrt(2 / (-2 * math.log1p(-0.05 / len(QUICK_CASES))))


def quick_power_plan():
    result = {}
    for name, sd in PILOT_LOG_SD.items():
        sigma = pilot_sd_upper(sd)
        rounds = required_rounds(sigma)
        budget_rounds = max(3, int(480 / (3 * len(QUICK_CASES) * PILOT_RUN_SECONDS[name])) - 1)
        result[name] = {"pilot_log_sd": sd, "planning_log_sd": sigma,
                        "rounds": rounds, "power_at_1_percent": paired_power(
                            rounds, sigma, math.log1p(EFFECT_BOUND), FAMILY_ALPHA / (len(QUICK_CLAIMS) * len(QUICK_CASES))),
                        "minimum_detectable_fraction": minimum_effect(rounds, sigma),
                        "budget_round_cap": budget_rounds,
                        "budget_minimum_detectable_fraction": minimum_effect(budget_rounds, sigma)}
    return result


def paired_statistics(control, candidate, null, planning_sigma):
    if not (len(control) == len(candidate) == len(null) and len(control) >= 3):
        raise MotionStop("quick statistics require >=3 matched per-run values in every arm")
    if any(not math.isfinite(v) or v <= 0 for values in (control, candidate, null) for v in values):
        raise MotionStop("quick statistics require positive finite per-run instruction counts")
    differences = [math.log(a / c) for a, c in zip(candidate, control)]
    null_differences = [math.log(n / c) for n, c in zip(null, control)]
    mean, sd = statistics.mean(differences), statistics.stdev(differences)
    sigma = max(planning_sigma, statistics.stdev(null_differences))
    lower, upper = math.log1p(-EFFECT_BOUND), math.log1p(EFFECT_BOUND)
    if sd == 0:
        # A zero sample variance makes a t statistic undefined, not proof of
        # equivalence or a zero-uncertainty performance claim.
        regression, improvement, equivalence = 1.0, 1.0, 1.0
    else:
        error = sd / math.sqrt(len(differences))
        regression = student_sf(mean / error, len(differences) - 1)
        improvement = student_sf(-mean / error, len(differences) - 1)
        equivalence = max(student_sf((mean - lower) / error, len(differences) - 1),
                          student_sf((upper - mean) / error, len(differences) - 1))
    return {"rounds": len(differences), "mean_log_ratio": mean, "paired_log_sd": sd,
            "geometric_ratio": math.exp(mean), "null_log_sd": statistics.stdev(null_differences),
            "null_max_ratio_deviation": max(abs(math.expm1(value)) for value in null_differences),
            "planning_log_sd": planning_sigma, "mde_log_sd": sigma,
            "minimum_detectable_fraction": minimum_effect(len(differences), sigma),
            "design_minimum_detectable_fraction": minimum_effect(len(differences), planning_sigma),
            "regression_p": regression, "improvement_p": improvement, "equivalence_p": equivalence}


def cycle_statistics(control, candidate, null, cases=len(QUICK_CASES)):
    """Simultaneous paired log-ratio CIs, without instruction calibration.

    Runs, not keys, are independent units. Bonferroni covers three contrasts
    across the selected cases. Intervals assume stationary normal paired logs;
    they describe uncertainty, not equivalence or a powered gate verdict.
    """
    if not (len(control) == len(candidate) == len(null) and len(control) >= 3):
        raise MotionStop("cycle intervals require >=3 matched per-run values")
    if any(not math.isfinite(v) or v <= 0 for values in (control, candidate, null) for v in values):
        raise MotionStop("cycle intervals require positive finite counts")
    critical = student_critical(FAMILY_ALPHA / (2 * 3 * cases), len(control) - 1)
    def interval(numerator, denominator):
        logs = [math.log(a / b) for a, b in zip(numerator, denominator)]
        mean, sd = statistics.mean(logs), statistics.stdev(logs)
        # A constant short cohort cannot establish zero uncertainty.
        margin = critical * sd / math.sqrt(len(logs)) if sd else None
        return {"geometric_ratio": math.exp(mean),
                "confidence_interval": ([math.exp(mean - margin), math.exp(mean + margin)]
                                        if margin is not None else None),
                "paired_log_sd": sd}
    return {"rounds": len(control), "family_confidence": 1 - FAMILY_ALPHA,
            "method": "Bonferroni paired Student t on per-run log ratios; no equivalence verdict",
            "candidate_control": interval(candidate, control),
            "null_control": interval(null, control),
            "candidate_null": interval(candidate, null)}


def quick_verdicts(cases):
    pvalues = {(name, claim): case["statistics"][claim + "_p"]
               for name, case in cases.items() for claim in QUICK_CLAIMS}
    corrected = holm_adjust(pvalues)
    for name, case in cases.items():
        stats = case["statistics"]
        for claim in QUICK_CLAIMS:
            stats[claim + "_p_holm"] = corrected[name, claim]
        if stats["null_max_ratio_deviation"] >= NULL_BOUND:
            stats["verdict"] = "inconclusive"
            stats["reason"] = "A/A spread reaches the 0.5% diagnostic limit"
        elif stats["regression_p_holm"] < FAMILY_ALPHA:
            stats["verdict"] = "regress"
        elif stats["improvement_p_holm"] < FAMILY_ALPHA:
            stats["verdict"] = "improved"
        elif stats["minimum_detectable_fraction"] > EFFECT_BOUND:
            stats["verdict"] = "inconclusive"
            stats["reason"] = "live A/A variance no longer supports 90% power at 1%"
        elif stats["equivalence_p_holm"] < FAMILY_ALPHA:
            stats["verdict"] = "pass"
        else:
            stats["verdict"] = "inconclusive"
            stats["reason"] = "equivalence within +/-1% is not established"


def quick_overall_verdict(verdicts):
    return next((value for value in ("regress", "inconclusive", "improved")
                 if value in verdicts), "pass")


def case_name(surface, direction, size):
    return f"{surface}@{size[0]}x{size[1]}/{direction}"


def configure_quick(args, parser):
    if not getattr(args, "motion_quick", False):
        return
    if args.motion_unpinned:
        parser.error("the quick gate requires the whole viewer pinned")
    args.motion_instructions_only = True
    args.motion_keys = QUICK_KEYS
    args.timeout = min(args.timeout, 20)
    if args.motion_counter == "cycles":
        if getattr(args, "motion_pilot", False):
            parser.error("the instruction power pilot cannot calibrate cycles")
        if args.rounds < 3:
            parser.error("cycle intervals require at least three paired rounds")
        return
    if getattr(args, "motion_pilot", False):
        if args.control.resolve() != args.candidate.resolve():
            parser.error("the quick pilot requires the same control binary in both arms")
        args.rounds = PILOT_ROUNDS
    else:
        if len(PILOT_LOG_SD) != len(QUICK_CASES):
            parser.error("quick gate has no committed paired A/A pilot calibration")
        args.rounds = max(required_rounds(pilot_sd_upper(sd)) for sd in PILOT_LOG_SD.values())


def stats_frame_guard(rows, expected):
    text = "\n".join(rows)
    if re.search(r"\*interaction-(?:E\d|contributor)", text):
        raise MotionStop("Stats chart detail pane appeared during cursor motion")
    if tuple(rows[1:-2]) != expected:
        raise MotionStop("Stats body changed during cursor motion; a chart detail pane may have opened")


def add_arguments(parser):
    parser.add_argument("--motion-wait-mode", choices=("inherit", "kernel"), default="inherit",
                        help="kernel keeps the raw listener but excludes variable monitored idle slices")
    parser.add_argument("--motion-counter", choices=("instructions", "cycles"), default="instructions",
                        help="UI-thread user counter; cycles uses paired CIs, not instruction-power verdicts")
    parser.add_argument("--motion", action="store_true",
                        help="compare fixed interior cursor workloads on the UI thread only")
    parser.add_argument("--motion-quick", action=QuickPreset, nargs=0, default=False,
                        help="default per-card pinned instruction gate; power-sized cases, no latency")
    parser.add_argument("--motion-pilot", action=QuickPreset, nargs=0, default=False,
                        help="short pinned A/A calibration for the quick gate (same binary in both arms)")
    parser.add_argument("--motion-keys", type=int, default=32,
                        help="even paced motion key count (default 32)")
    parser.add_argument("--motion-socket", help="private tmux socket (pere- prefix; default unique per process)")
    parser.add_argument("--motion-instructions-only", action="store_true",
                        help="validate/count motion without collecting latency percentiles")
    parser.add_argument("--motion-unpinned", action="store_true",
                        help="restore the viewer's inherited CPU mask for placement latency; pin driver to --cpu")


def viewer_launch_cpus(args):
    if getattr(args, "motion_unpinned", False):
        cpus = getattr(args, "motion_viewer_cpus", None)
        if not cpus:
            raise MotionStop("unpinned viewer needs its original CPU mask captured before driver pinning")
        return sorted(cpus)
    return [args.cpu]


class MotionStop(RuntimeError):
    """Invalid workload: never retry it with a slower pace or a broader counter."""
    def __init__(self, message, *, worst_send_lateness_ms=None):
        super().__init__(message)
        self.worst_send_lateness_ms = worst_send_lateness_ms


@contextmanager
def driver_core(viewer_cpu, *, unpinned=False):
    original = os.sched_getaffinity(0)
    others = sorted(original - {viewer_cpu})
    if not unpinned and not others:
        raise MotionStop("driver needs an available core other than --cpu")
    if unpinned:
        if viewer_cpu not in original:
            raise MotionStop("requested driver core is outside the inherited CPU mask")
        cpu = viewer_cpu
    else:
        cpu = next((cpu for cpu in others if cpu > viewer_cpu), others[0])
    os.sched_setaffinity(0, {cpu})
    try:
        yield cpu
    finally:
        os.sched_setaffinity(0, original)


def wait_until(deadline):
    remaining = deadline - time.monotonic()
    while remaining > 0:
        time.sleep(remaining)
        remaining = deadline - time.monotonic()


def send_motion(view, keys):
    """Only pacing and send-keys RPCs belong in the counted loop."""
    started = time.monotonic()
    sent = []
    worst = 0.0
    for index, key in enumerate(keys):
        deadline = started + index * INTERVAL
        wait_until(deadline)
        submitted = time.monotonic()
        worst = max(worst, (submitted - deadline) * 1000)
        if submitted >= deadline + INTERVAL:
            raise MotionStop("driver missed a fixed 30 ms key deadline",
                             worst_send_lateness_ms=worst)
        sent.append((submitted - started) * 1000)
        view.motion_key(key)
    wait_until(started + len(keys) * INTERVAL + .060)
    return sent, worst


class FrameCompletion:
    """Observe movement frames without commands or dumps in the counted cohort."""
    def __init__(self, view):
        import pyte
        self.view = view
        self.screen = pyte.Screen(*view.size)
        self.stream = pyte.Stream(self.screen)
        self.stream.feed("\x1b[H" + view.initial)
        x, y = view.initial_cursor
        self.stream.feed(f"\x1b[{y + 1};{x + 1}H")
        self.stats_body = tuple(self.screen.display[1:-2])
        self.pending = b""
        self.source = view.raw.open("rb", buffering=0)
        self.advance()

    @property
    def position(self):
        return self.screen.cursor.x, self.screen.cursor.y

    def advance(self):
        self.pending += self.source.read()
        packets = self.pending.split(FRAME_END)
        self.pending = packets.pop()
        for packet in packets:
            self.stream.feed((packet + FRAME_END).decode("utf-8", errors="replace"))
            if getattr(self.view, "stats_case", False):
                stats_frame_guard(self.screen.display, self.stats_body)

    def completed(self, key, before, timeout=2.0):
        deadline = time.monotonic() + timeout
        while True:
            self.advance()
            x, y = self.position
            previous_x, previous_y = before
            if (x, y) != before:
                expected = {"Left": y == previous_y and x == previous_x - 1,
                            "Right": y == previous_y and x == previous_x + 1,
                            "Up": y < previous_y, "Down": y > previous_y}
                if not expected[key]:
                    raise MotionStop("completed frame cursor does not match the pending motion key")
                return
            if time.monotonic() >= deadline:
                raise MotionStop("instruction key did not complete a separate movement frame within 2 seconds")
            time.sleep(.001)

    def close(self):
        self.source.close()


def send_motion_closed(view, keys, completion, *, minimum_gap=0.0):
    """Next key waits for its predecessor's frame; timeout is only a hang guard.

    The optional minimum gap is a one-time instruction-only pilot diagnostic,
    never a fixed-deadline latency population. The final dump still checks
    exact input/interaction counts, separate changed frames and no coalescing.
    """
    started = time.monotonic()
    sent = []
    for key in keys:
        if sent and minimum_gap:
            wait_until(started + sent[-1] / 1000 + minimum_gap)
        completion.advance()
        before = completion.position
        sent.append((time.monotonic() - started) * 1000)
        view.motion_key(key)
        completion.completed(key, before)
    wait_until(time.monotonic() + .060)
    return sent, None


def quantiles(values):
    if not values:
        return None
    ordered = sorted(values)
    return {f"p{p}": ordered[max(0, math.ceil(len(ordered) * p / 100) - 1)]
            for p in (10, 50, 90, 99)}


def evidence(report, after, keys, latency):
    """Use raw transactions for frame costs; samples supply only event outcomes/time."""
    records = report["trace"]["records"]
    expected = [KEY_NAMES[key] for key in keys]
    inputs = sorted((r for r in records if r["type"] == "input_key"
                     and r["event_id"] > after and r["key"] in KEY_NAMES.values()),
                    key=lambda r: r["event_id"])
    if [r["key"] for r in inputs] != expected:
        raise MotionStop("motion input count/order was lost; cannot prove one key per frame")
    ids = {r["event_id"] for r in inputs}
    samples = {s["event_id"]: s for s in report["recent_samples"] if s["event_id"] in ids}
    if len(samples) != len(keys) or any(s["outcome"] != "presented" for s in samples.values()):
        raise MotionStop("motion keys coalesced or did not present: " + str(samples))
    frames = {}
    served = set()
    for record in records:
        if record["type"] != "presentation" or record["event_id"] not in ids:
            continue
        identity = (record["frame"], record["serial"])
        if identity in frames and frames[identity]["event_id"] != record["event_id"]:
            raise MotionStop("motion keys coalesced into one presentation: " + str(identity))
        if not isinstance(record.get("kept_body_rows"), bool):
            raise MotionStop("binary lacks raw presentation kept_body_rows evidence")
        frames[identity] = record
        if record["changed"]:
            served.add(record["event_id"])
    if served != ids:
        raise MotionStop("motion key lacks a changed presentation; trace may be incomplete")
    dropped = report.get("trace", {}).get("transport_records_dropped", 0)
    if dropped:
        raise MotionStop("trace transport lost records: " + str(dropped))
    latencies = ([samples[r["event_id"]]["completed_result_us"] for r in inputs]
                 if latency else None)
    by_key = ({key: [value for actual, value in zip(keys, latencies) if actual == key]
               for key in dict.fromkeys(keys)} if latency else None)
    return {"event_ids": sorted(ids), "presentations": list(frames.values()),
            "ui_thread_usage": [r for r in records if r["type"] == "ui_thread_usage"
                                and r["event_id"] in ids],
            "latency_us": latencies, "latency_by_key_us": by_key,
            "rows_written_per_frame": [r["rows"] for r in frames.values()]}


def frame_rows(values):
    return {**quantiles(values), "mean": statistics.mean(values),
            "max": max(values), "frames": len(values)}


def direction_distribution(values):
    q = quantiles(values)
    return {"n": len(values), **{key: q[key] for key in ("p50", "p90", "p99")},
            "max": max(values)}


def direction_comparisons(samples, keys):
    """Descriptive differences against the worst observed paired A/A variation."""
    metrics = ("p50", "p90", "p99", "max")
    per_round = {arm: {key: [direction_distribution(row["latency_by_key_us"][key])
                             for row in rows] for key in keys}
                 for arm, rows in samples.items()}
    aggregate = {arm: {key: direction_distribution(
        [v for row in rows for v in row["latency_by_key_us"][key]]) for key in keys}
                 for arm, rows in samples.items()}
    noise = {key: {metric: max(abs(null[metric] - control[metric])
                  for null, control in zip(per_round["control-null"][key], per_round["control"][key]))
                   for metric in metrics} for key in keys}

    def compare(label, first, second, floor):
        delta = {metric: first[metric] - second[metric] for metric in metrics}
        flags = [metric for metric in metrics if abs(delta[metric]) > floor[metric]]
        median, tail = "p50" in flags, any(metric in flags for metric in ("p90", "p99", "max"))
        location = ("median and tail" if median and tail else "median" if median else
                    "tail" if tail else "within null")
        return {**label, "delta_us": delta, "null_floor_us": floor,
                "beyond_null": flags, "location": location}

    comparisons = [compare({"kind": "across_arms", "key": key},
                           aggregate["candidate"][key], aggregate["control"][key], noise[key])
                   for key in keys]
    first, second = keys
    floor = {metric: max(abs((null_first[metric] - null_second[metric]) -
                              (control_first[metric] - control_second[metric]))
                         for null_first, null_second, control_first, control_second in zip(
                             per_round["control-null"][first], per_round["control-null"][second],
                             per_round["control"][first], per_round["control"][second]))
             for metric in metrics}
    comparisons.extend(compare({"kind": "within_arm", "arm": arm, "keys": list(keys)},
                               aggregate[arm][first], aggregate[arm][second], floor)
                       for arm in samples)
    return {"method": "absolute aggregate delta greater than worst paired-round A/A delta; uncorrected across cases, directions and quantiles; descriptive, not a significance test",
            "null_max_abs_delta_us": noise, "comparisons": comparisons}


def counter_value(text, event="instructions:u"):
    rows = [line.split(",") for line in text.splitlines() if f",{event}," in line]
    if len(rows) != 1:
        raise MotionStop(f"UI-thread {event} counter unavailable: " + text)
    row = rows[0]
    if row[0].startswith("<") or not row[0]:
        raise MotionStop("UI-thread counter was not counted: " + text)
    if len(row) < 5 or not math.isfinite(float(row[4])) or float(row[4]) != 100.0:
        raise MotionStop("UI-thread counter was multiplexed: " + text)
    return int(float(row[0]))


def perf_control(write, ack, command):
    """Send one perf --control command and wait for its acknowledgement."""
    try:
        os.write(write, (command + "\n").encode())
        readable = select.select([ack], [], [], 5)[0]
        if not readable or b"ack" not in os.read(ack, 128):
            raise MotionStop("perf counter did not acknowledge " + command)
    except BrokenPipeError as error:
        raise MotionStop("perf counter control pipe closed") from error


class Counter:
    """One existing thread, with inheritance off; acknowledged measurement boundaries."""
    def __init__(self, pid, cpu, path, event="instructions:u"):
        if not sys.platform.startswith("linux") or not Path(f"/proc/{pid}/task/{pid}").is_dir():
            raise MotionStop("cannot identify the viewer main/UI thread")
        self.ui_affinity = sorted(os.sched_getaffinity(pid))
        if cpu is not None and self.ui_affinity != [cpu]:
            raise MotionStop("UI thread is not pinned to the requested core")
        self.path = path
        self.event = event
        read, self.write = os.pipe()
        self.ack, ack_write = os.pipe()
        self.command = ["perf", "stat", "--no-inherit", "--tid", str(pid),
                        "-e", event, "-x,", "--delay=-1",
                        "--control", f"fd:{read},{ack_write}", "-o", str(path)]
        try:
            self.process = subprocess.Popen(self.command, pass_fds=(read, ack_write),
                                            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                                            env={**os.environ, "LC_ALL": "C"})
        except BaseException:
            os.close(self.write)
            os.close(self.ack)
            raise
        finally:
            os.close(read)
            os.close(ack_write)

    def control(self, command):
        perf_control(self.write, self.ack, command)

    def finish(self):
        def stop():
            self.control("disable")
            self.process.send_signal(signal.SIGINT)

        def wait():
            _, error = self.process.communicate(timeout=5)
            if self.process.returncode not in (0, 130, -signal.SIGINT):
                raise MotionStop("UI-thread perf failed: " + error.decode(errors="replace"))

        return finalize(self, stop, wait,
                        lambda _: counter_value(self.path.read_text(), self.event),
                        lambda completed: None if completed else self.close())

    def close(self):
        if self.process.poll() is None:
            self.process.kill()
            self.process.wait()
        for name in ("write", "ack"):
            fd = getattr(self, name, None)
            if fd is not None:
                os.close(fd)
                setattr(self, name, None)


class ControlSender:
    """One control client; timed sends only write short, nonblocking commands."""
    def __init__(self, tmux, pane, root, environment, timeout):
        if not re.fullmatch(r"%[0-9]+", pane):
            raise MotionStop("unexpected tmux pane identifier")
        self.pane, self.timeout = pane, timeout
        self.path = root / "control.log"
        self.offset, self.pending, self.ends, self.sent = 0, b"", 0, 0
        self.process = None
        self.log = self.path.open("wb", buffering=0)
        try:
            self.process = subprocess.Popen(
                tmux + ["-C", "attach-session", "-t", "motion", "-f", "no-output,ignore-size"],
                env=environment, stdin=subprocess.PIPE, stdout=self.log, stderr=subprocess.STDOUT)
            os.set_blocking(self.process.stdin.fileno(), False)
            self.wait_for(1)
        except BaseException:
            self.close()
            raise

    def send(self, key):
        if key not in KEY_NAMES:
            raise MotionStop("unsupported motion key")
        command = f"send-keys -t {self.pane} {key}\n".encode()
        try:
            if os.write(self.process.stdin.fileno(), command) != len(command):
                raise MotionStop("tmux control command was partially queued")
        except (BlockingIOError, BrokenPipeError) as error:
            raise MotionStop("tmux control queue unavailable; refusing to block") from error
        self.sent += 1

    def wait_for(self, target):
        until = time.monotonic() + self.timeout
        while self.ends < target:
            data = self.path.read_bytes()
            self.pending += data[self.offset:]
            self.offset = len(data)
            while b"\n" in self.pending:
                line, self.pending = self.pending.split(b"\n", 1)
                if line.startswith(b"%error "):
                    raise MotionStop("tmux control command failed: " + data.decode(errors="replace"))
                if line.startswith(b"%end "):
                    self.ends += 1
            if self.ends >= target:
                return
            if self.process.poll() is not None or time.monotonic() >= until:
                raise MotionStop("tmux control client stopped or failed to acknowledge commands")
            time.sleep(.001)

    def drain(self):
        self.wait_for(1 + self.sent)

    def close(self):
        if self.process:
            self.process.stdin.close()
            try:
                self.process.wait(timeout=1)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()
        self.log.close()
        self.path.unlink(missing_ok=True)


class Viewer:
    def __init__(self, args, binary, source, size, root, environment):
        self.args, self.root, self.size = args, root, size
        self.binary = binary.resolve()
        self.tmux = ["tmux", "-L", args.motion_socket or f"pere-motion-{os.getpid()}",
                     "-f", "/dev/null"]
        self.owned = False
        self.counter = None
        self.sender = None
        self.process_pid = None
        root.mkdir(parents=True)
        for directory in ("bin", "config/peregrine", "state", "data", "cache"):
            (root / directory).mkdir(parents=True)
        executable = root / "bin/pere"
        executable.symlink_to(binary)
        (root / "config/peregrine/config.toml").write_text(
            "[telemetry]\nspan-capacity = 32768\nrecent-capacity = 4096\nqueued-batches = 64\n")
        for opener in ("xdg-open", "emacsclient"):
            stub = root / "bin" / opener
            stub.write_text("#!/bin/sh\nprintf '%s\\n' \"$*\" >> "
                            + shlex.quote(str(root / "openers.log")) + "\nexit 1\n")
            stub.chmod(0o755)
        self.environment = fixture_cache.arm_environment(environment)
        for key in ("TMUX", "TMUX_PANE"):
            self.environment.pop(key, None)
        if subprocess.run(self.tmux + ["list-sessions"], env=self.environment,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0:
            raise MotionStop("private tmux socket already belongs to a running server")
        command = [*([] if args.aslr else ["setarch", "-R"]), "taskset", "-c", ",".join(map(str, viewer_launch_cpus(args))),
                   "choom", "-n", "1000", "--", "env",
                   "XDG_CONFIG_HOME=" + str(root / "config"),
                   "XDG_STATE_HOME=" + str(root / "state"),
                   "XDG_DATA_HOME=" + str(root / "data"),
                   "XDG_CACHE_HOME=" + str(root / "cache"),
                   "PATH=" + str(root / "bin") + ":" + environment["PATH"],
                   str(executable), "--fps", "none", source]
        self.owned = True
        self.pane = self.call("new-session", "-d", "-s", "motion", "-x", str(size[0]),
                              "-y", str(size[1]), "-P", "-F", "#{pane_id}",
                              "exec " + shlex.join(command)).strip()
        self.process_pid = int(self.call("display-message", "-p", "-t", self.pane, "#{pane_pid}"))
        self.wait(lambda text: "(" in text and bool(text.strip()), "initial viewport")
        if Path(f"/proc/{self.process_pid}/exe").resolve() != binary.resolve():
            raise MotionStop("pane PID is not the viewer main/UI thread")

    def call(self, *args):
        remaining = getattr(self.args, "motion_deadline", math.inf) - time.monotonic()
        if remaining <= 0:
            raise MotionStop("motion budget exhausted; comparison is inconclusive")
        result = subprocess.run(self.tmux + list(args), env=self.environment,
                                capture_output=True, text=True, timeout=min(self.args.timeout, remaining))
        if result.returncode:
            raise MotionStop("tmux failed: " + result.stderr)
        return result.stdout

    def text(self, ansi=False):
        return self.call("capture-pane", "-p", *( ["-e"] if ansi else []), "-t", self.pane)

    def wait(self, predicate, description):
        until = time.monotonic() + self.args.timeout
        while time.monotonic() < until:
            text = self.text()
            if predicate(text):
                return text
            time.sleep(.01)
        raise MotionStop("missing " + description + "\n" + text)

    def key(self, key):
        self.call("send-keys", "-t", self.pane, key)

    def start_sender(self):
        self.sender = ControlSender(self.tmux, self.pane, self.root,
                                    self.environment, self.args.timeout)
        size = tuple(map(int, self.call("display-message", "-p", "-t", self.pane,
                                        "#{pane_width} #{pane_height}").split()))
        if size != self.size:
            raise MotionStop("control client changed the requested terminal size")

    def motion_key(self, key):
        self.sender.send(key)

    def finish_sender(self):
        self.sender.drain()

    def literal(self, value):
        self.call("send-keys", "-t", self.pane, "-l", value)

    def named(self, name):
        self.call("send-keys", "-t", self.pane, "Escape", "x")
        self.wait(lambda text: "M-x" in text, "M-x command prompt")
        self.literal(name)
        self.key("Enter")

    def search(self, phrase):
        self.key("C-s")
        self.wait(lambda text: "Isearch" in text, "isearch prompt")
        self.literal(phrase)
        self.wait(lambda text: "Isearch" in text and
                  re.search(r"[1-9]\d*/[1-9]\d*\s+Isearch", text), "ready isearch")
        self.key("Enter")
        self.wait(lambda text: "Isearch" not in text, "accepted isearch")

    def dump(self):
        directory = self.root / "state"
        previous = set(directory.rglob("*.json"))
        self.named("interaction-stats-dump")
        until = time.monotonic() + self.args.timeout
        while time.monotonic() < until:
            fresh = set(directory.rglob("*.json")) - previous
            if fresh:
                path = fresh.pop()
                try:
                    report = json.loads(path.read_text())
                    path.unlink()
                    return report
                except json.JSONDecodeError:
                    pass
            time.sleep(.01)
        raise MotionStop("interaction dump did not finish")

    def cursor(self):
        return tuple(map(int, self.call("display-message", "-p", "-t", self.pane,
                                       "#{cursor_x} #{cursor_y}").split()))

    def prepare(self, surface):
        self.stats_case = surface == "*interaction-stats*"
        if self.stats_case:
            # Seed the frozen statistics with the same commands on every arm.
            for key in ("Right", "Left") * 4:
                self.key(key)
                time.sleep(.04)
            self.call("send-keys", "-t", self.pane, "g", "i")
            self.wait(lambda text: "Recent interactions" in text, "g i statistics")
            # This collector-written paragraph has no chart actions. Check its
            # preceding row too, since Up/Down alternates above the anchor.
            self.search("Lost trace records:")
        self.key("C-l")
        previous = self.settle()
        x, y = self.cursor()
        candidates = [row for row in range(3, self.size[1] - 4)
                      if len(previous.splitlines()[row].rstrip()) >= min(40, self.size[0] - 8)
                      and re.search(r"[A-Za-z]{4}", previous.splitlines()[row])
                      and not any("⠁" <= c <= "⣿" or c in "│─┄" or "▁" <= c <= "█"
                                  for c in previous.splitlines()[row])
                      and (not self.stats_case or "Lost trace records:" in previous.splitlines()[row])]
        if not candidates:
            raise MotionStop("no long ordinary displayed row inside the viewport")
        target = min(candidates, key=lambda row: abs(row - y))
        if self.stats_case:
            preceding = previous.splitlines()[target - 1].strip()
            if preceding and "Trace transport" not in preceding:
                raise MotionStop("Stats anchor is not beside the non-chart Trace transport heading")
        for _ in range(self.size[1]):
            before_cursor = self.cursor()
            if before_cursor[1] == target:
                break
            self.key("Up" if before_cursor[1] > target else "Down")
            self.wait(lambda _text: self.cursor() != before_cursor, "interior setup motion")
        else:
            raise MotionStop("could not place point on the selected interior row")
        while self.cursor()[0] < 8:
            before_cursor = self.cursor()
            self.key("Right")
            self.wait(lambda _text: self.cursor() != before_cursor, "interior setup column")
        for key in ("Right", "Left") * 2:
            before_cursor = self.cursor()
            self.key(key)
            self.wait(lambda _text: self.cursor() != before_cursor, "warm current-line paint")
        x, y = self.cursor()
        if not (2 <= x < self.size[0] - 3 and 2 <= y < self.size[1] - 3):
            raise MotionStop(f"motion point is not inside the viewport: {x},{y}")
        # A row long enough for both adjacent character positions, not a boundary no-op.
        if len(self.text().splitlines()[y].rstrip()) <= x + 1:
            raise MotionStop("motion point is not on a sufficiently long row")

    def settle(self):
        previous = self.text()
        until = time.monotonic() + self.args.timeout
        stable = time.monotonic()
        while time.monotonic() - stable < .5:
            current = self.text()
            if current != previous:
                stable, previous = time.monotonic(), current
            if time.monotonic() > until:
                raise MotionStop("viewport did not settle before motion")
            time.sleep(.02)
        return previous

    def settle_after_dump(self):
        self.wait(lambda text: "Saved interaction statistics" in text, "dump completion echo")
        # Clear buffer and frame echoes without changing the final point. Control
        # keys also keep these setup movements out of the measured arrow sequence.
        for key in ("C-b", "C-f"):
            before_cursor = self.cursor()
            self.key(key)
            self.wait(lambda _text: self.cursor() != before_cursor, "dump echo clearing motion")
        text = self.settle()
        if "Saved interaction statistics" in text:
            raise MotionStop("dump echo did not clear before counting")

    def begin_frames(self):
        self.raw = self.root / "motion.ansi"
        self.closed = self.root / "motion.closed"
        self.initial = self.text(ansi=True).rstrip("\n").replace("\n", "\r\n")
        self.initial_cursor = self.cursor()
        self.initial_top = self.text().splitlines()[1].rstrip()
        self.raw.touch()
        self.call("pipe-pane", "-O", "-t", self.pane,
                  "cat > " + shlex.quote(str(self.raw)) +
                  " && touch " + shlex.quote(str(self.closed)))

    def finish_frames(self):
        self.call("pipe-pane", "-t", self.pane)
        until = time.monotonic() + self.args.timeout
        while not self.closed.exists():
            if time.monotonic() >= until:
                raise MotionStop("terminal recording did not finish")
            time.sleep(.01)

    def replay_frames(self):
        """Replay the completed pipe stream only after counting has stopped."""
        import pyte
        screen = pyte.Screen(*self.size)
        stream = pyte.Stream(screen)
        stream.feed("\x1b[H" + self.initial)
        x, y = self.initial_cursor
        stream.feed(f"\x1b[{y + 1};{x + 1}H")
        top = screen.display[1]
        if top.rstrip() != self.initial_top:
            raise MotionStop("terminal replay could not establish the initial top row")
        packets = self.raw.read_bytes().split(FRAME_END)
        self.frames = 0
        stats_body = tuple(screen.display[1:-2])
        if getattr(self, "stats_case", False):
            stats_frame_guard(screen.display, stats_body)
        for packet in packets[:-1]:
            stream.feed((packet + FRAME_END).decode("utf-8", errors="replace"))
            self.frames += 1
            if screen.display[1] != top:
                raise MotionStop("viewport top row changed during interior motion")
            if getattr(self, "stats_case", False):
                stats_frame_guard(screen.display, stats_body)
            if not (1 < screen.cursor.y < self.size[1] - 2):
                raise MotionStop("motion reached a viewport edge")
        if packets[-1]:
            raise MotionStop("terminal recording ended with an incomplete frame")

    def close(self):
        try:
            if self.sender:
                try:
                    self.sender.close()
                except BaseException:
                    pass
            if self.counter:
                try:
                    self.counter.close()
                except BaseException:
                    pass
        finally:
            try:
                if self.owned:
                    try:
                        subprocess.run(self.tmux + ["kill-server"], env=self.environment,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                       timeout=min(getattr(self.args, "timeout", 2), 2))
                    except BaseException:
                        pass
                    if self.process_pid:
                        try:
                            if Path(f"/proc/{self.process_pid}/exe").resolve() == self.binary:
                                os.kill(self.process_pid, signal.SIGKILL)
                        except OSError:
                            pass
            finally:
                for path in self.root.glob("state/**/*.json"):
                    path.unlink(missing_ok=True)
                for name in ("motion.ansi", "motion.closed"):
                    (self.root / name).unlink(missing_ok=True)


def source_target(repo, surface):
    relative = "docs/context/render.org" if surface == "*interaction-stats*" else surface
    path = fixture_cache.pinned(fixture_cache.REV, relative, fixture_cache.FILES[relative])
    for line, text in enumerate(path.read_text().splitlines(), 1):
        if (len(text) >= 65 and
            (text.startswith("//") if path.suffix == ".rs" else
             bool(re.fullmatch(r"[A-Za-z][A-Za-z ,.;:'()/-]+", text)))):
            return f"{path}:{line}:12", {"path": str(path), "line": line,
                                         "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}
    raise MotionStop("no long ordinary row in " + str(path))


def run_case(args, binary, surface, direction, size, root, env, repo, *, capture_report=False):
    started = time.monotonic()
    target, source = source_target(repo, surface)
    view = Viewer.__new__(Viewer)
    view.owned, view.counter, view.process_pid = False, None, None
    completion = None
    try:
        view.__init__(args, binary, target, size, root, env)
        view.prepare(surface)
        view.start_sender()
        before = view.dump()
        marker = max((r["event_id"] for r in before["trace"]["records"]), default=0)
        view.settle_after_dump()
        view.begin_frames()
        counter_cpu = None if getattr(args, "motion_unpinned", False) else args.cpu
        metric = args.motion_counter
        counter = view.counter = Counter(view.process_pid, counter_cpu, root / f"{metric}.csv", metric + ":u")
        if args.motion_instructions_only:
            # Parse the initial screen outside counting, then observe only the
            # existing raw pipe stream. No extra viewer requests are measured.
            completion = FrameCompletion(view)
        counter.control("enable")
        keys = list(DIRECTIONS[direction]) * (args.motion_keys // 2)
        minimum_gap = getattr(args, "motion_pilot_gap", 0.0)
        sent, worst = (send_motion_closed(view, keys, completion, minimum_gap=minimum_gap)
                       if args.motion_instructions_only else send_motion(view, keys))
        count = counter.finish()
        view.finish_sender()
        view.finish_frames()
        view.replay_frames()
        report = view.dump()
        result = evidence(report, marker, keys, not args.motion_instructions_only)
        if view.frames < len(result["presentations"]):
            raise MotionStop("terminal stream missed motion frames; viewport proof is incomplete")
        result = {**result, metric + "_per_key": count / len(keys),
                metric: count, "ui_tid": view.process_pid,
                "counter_command": counter.command, "ui_affinity": counter.ui_affinity,
                "frames_observed": view.frames,
                "source": source, "keys": keys, "sent_offsets_ms": sent,
                "interval_ms": minimum_gap * 1000 if args.motion_instructions_only else INTERVAL * 1000,
                "pacing": "completed-frame" if args.motion_instructions_only else "fixed-deadline",
                "worst_send_lateness_ms": worst,
                "run_seconds": time.monotonic() - started,
                "stats_no_detail_pane": True if surface == "*interaction-stats*" else None,
                "top_row_unchanged": True}
        if capture_report:
            result["reports"] = [report]
        return result
    finally:
        try:
            if completion:
                completion.close()
        finally:
            view.close()


def run_motion(args, parser, common):
    configure_quick(args, parser)
    if (args.picker or args.picker_only or args.startup_only or args.control_tests
            or args.candidate_tests or args.tree or args.docs):
        parser.error("--motion runs alone; it cannot be combined with other workload modes")
    if (args.cpu < 0 or args.motion_keys < 4 or args.motion_keys % 2 or args.rounds < 1
            or not math.isfinite(args.timeout) or args.timeout <= 0):
        parser.error("motion needs a CPU, an even key count >= 4, positive rounds and timeout")
    if args.rounds < 3 and not args.motion_instructions_only:
        parser.error("comparative motion runs need >= 3 rounds; one-round instruction validation is allowed")
    if args.motion_unpinned and args.motion_instructions_only:
        parser.error("--motion-unpinned is for placement latency; instruction comparisons require a pinned viewer")
    if args.allow_diff:
        parser.error("motion stop rules cannot be bypassed with --allow-diff")
    if args.motion_socket and not re.fullmatch(r"pere-[A-Za-z0-9_-]+", args.motion_socket):
        parser.error("motion socket must be a private pere- name")
    try:
        import pyte  # noqa: F401
    except ImportError:
        parser.error("motion requires pyte; see docs/context/measurement.org")
    try:
        args.motion_viewer_cpus = sorted(os.sched_getaffinity(0))
        with driver_core(args.cpu, unpinned=args.motion_unpinned) as cpu:
            return run_pinned_motion(args, common, cpu)
    except (MotionStop, OSError) as error:
        parser.error(str(error))


def input_wait_environment(environment, mode):
    environment = dict(environment)
    if mode == "kernel":
        environment["PERE_UI_ACTIVE_WAIT"] = "on"
        # The existing nonnumeric-hint fallback retains the listener and kernel
        # socket while disabling hardware waits. No production setting changes.
        environment["PERE_UI_WAIT_HINT"] = "kernel"
    return environment


def run_pinned_motion(args, common, driver_cpu):
    started = time.monotonic()
    quick = getattr(args, "motion_quick", False)
    cycles = args.motion_counter == "cycles"
    metric = args.motion_counter + "_per_key"
    pilot = getattr(args, "motion_pilot", False)
    args.motion_deadline = started + (510 if quick else 1740)
    stamp = dt.datetime.now().strftime("%Y%m%dT%H%M%S")
    out = (args.out or common.CACHE / "ab" / f"{stamp}-{args.label}-motion").resolve()
    out.mkdir(parents=True, exist_ok=False)
    environment, faces = common.benchmark_environment(out)
    wait_mode = getattr(args, "motion_wait_mode", "inherit")
    environment = input_wait_environment(environment, wait_mode)
    arms = {"control": args.control.resolve(), "candidate": args.candidate.resolve(),
            "control-null": args.control.resolve()}
    receipt = {"mode": "motion", "sizes": SIZES, "keys_per_run": args.motion_keys,
               "input_wait": {"mode": wait_mode,
                   "active_wait": environment.get("PERE_UI_ACTIVE_WAIT"),
                   "hint": environment.get("PERE_UI_WAIT_HINT")},
               "quick_gate": quick, "pilot": pilot,
               "quick_statistics_model": ({"unit": "per-run paired log ratio",
                   "family_alpha": FAMILY_ALPHA, "claims": len(QUICK_CLAIMS) * len(QUICK_CASES),
                   "correction": "Holm across regression, improvement and equivalence claims together",
                   "planning_alpha": FAMILY_ALPHA / (len(QUICK_CLAIMS) * len(QUICK_CASES)),
                   "target_power": TARGET_POWER, "effect_bound": EFFECT_BOUND,
                   "pilot_variance_confidence": 0.95,
                   "variance_bounds": "simultaneous Bonferroni upper SD bounds from three paired A/A rounds",
                   "pilot_log_sd": PILOT_LOG_SD} if quick and not cycles else None),
               "interval_ms": None if args.motion_instructions_only else INTERVAL * 1000, "rounds": args.rounds,
               "validation_only": args.rounds < 3,
               "viewer_unpinned": args.motion_unpinned,
               "latency_percentiles_reported": not args.motion_instructions_only,
               "counter_scope": f"viewer main/UI thread only; {args.motion_counter}:u; no inheritance",
               "counter_boundary": "after dump echo clearing/settling through final drain; excludes setup/dump/replay",
               "rows_source": "unique raw presentation frame/serial, including provisional frames",
               "send_transport": "persistent tmux control client; nonblocking writes; acknowledgements after counting",
               "pacing": "completed-frame" if args.motion_instructions_only else "fixed-deadline",
               "pilot_cadence_probe": "candidate uses a response-gated 30 ms minimum gap" if pilot else None,
               "host": {"cpu": args.cpu, "driver_cpu": driver_cpu,
                        "viewer_launch_cpus": viewer_launch_cpus(args), "kernel": os.uname().release},
               "worst_send_lateness_ms": None if args.motion_instructions_only else 0.0,
               "command": sys.argv,
               "harness": {"helper_sha256": common.sha256_file(Path(__file__)),
                           "driver_sha256": common.sha256_file(Path(common.__file__))},
               "faces": faces,
               "arms": {arm: common.manifest_row(binary) for arm, binary in arms.items()},
               "cases": {}}
    if quick and not pilot and not cycles:
        receipt["power_plan"] = quick_power_plan()
        forecast = sum(3 * (plan["rounds"] + 1) * PILOT_RUN_SECONDS[name]
                       for name, plan in receipt["power_plan"].items())
        receipt["forecast_seconds_with_margin"] = 1.5 * forecast
        if 1.5 * forecast > 510:
            receipt.update(verdict="inconclusive", elapsed_seconds=time.monotonic() - started,
                           stopped="power-sized cohort exceeds the quick budget; see budget MDEs")
            (out / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")
            return 2
    serial = 0
    try:
        with (out / "raw-motion.jsonl").open("w") as raw:
            for size in SIZES:
                for surface in SURFACES:
                    for direction in DIRECTIONS:
                        if quick and (surface, direction, size) not in QUICK_CASES:
                            continue
                        name = case_name(surface, direction, size)
                        sigma = pilot_sd_upper(PILOT_LOG_SD[name]) if quick and not pilot and not cycles else None
                        rounds = (PILOT_ROUNDS if pilot else required_rounds(sigma)) if quick and not cycles else args.rounds
                        samples = {arm: [] for arm in arms}
                        loads = []
                        for round_index in range(-1, rounds):
                            order_index = QUICK_ORDERS[round_index % 6] if quick else round_index % 6
                            order = common.ARMS if round_index < 0 else common.ORDERS[order_index]
                            loads.append(os.getloadavg())
                            for arm in order:
                                if time.monotonic() - started > (510 if quick else 1740):
                                    raise MotionStop("motion budget exhausted; comparison is inconclusive")
                                args.motion_pilot_gap = INTERVAL if pilot and arm == "candidate" else 0.0
                                serial += 1
                                row = run_case(args, arms[arm], surface, direction, size,
                                               out / "runs" / f"{serial:06d}", environment, common.REPO)
                                if row["worst_send_lateness_ms"] is not None:
                                    receipt["worst_send_lateness_ms"] = max(
                                        receipt["worst_send_lateness_ms"] or 0, row["worst_send_lateness_ms"])
                                raw.write(json.dumps({"case": name, "round": round_index,
                                                      "arm": arm, **row}) + "\n")
                                raw.flush()
                                if round_index >= 0:
                                    samples[arm].append(row)
                            print(f"motion {name} round {round_index + 1}/{rounds}", file=sys.stderr)
                        by_arm = {}
                        for arm, rows in samples.items():
                            by_arm[arm] = {
                                "worst_send_lateness_ms": max(
                                    (r["worst_send_lateness_ms"] for r in rows
                                     if r["worst_send_lateness_ms"] is not None), default=None),
                                metric: common.summarize([r[metric] for r in rows]),
                                "latency_us": (quantiles([v for r in rows for v in r["latency_us"]])
                                               if not args.motion_instructions_only else None),
                                "directions": ({key: direction_distribution(
                                    [v for row in rows for v in row["latency_by_key_us"][key]])
                                    for key in DIRECTIONS[direction]}
                                    if not args.motion_instructions_only else None),
                                "rows_written_per_frame": frame_rows([v for r in rows for v in r["rows_written_per_frame"]]),
                            }
                        values = {arm: [r[metric] for r in rows] for arm, rows in samples.items()}
                        receipt["cases"][name] = {"arms": by_arm, "loadavg_per_round": loads,
                            "direction_comparisons": (direction_comparisons(samples, DIRECTIONS[direction])
                                if not args.motion_instructions_only else None),
                            ("cycle_ratio" if cycles else "instruction_ratio"): common.ratios(values["candidate"], values["control"]),
                            "null_ratio": common.ratios(values["control-null"], values["control"])}
                        if quick or cycles:
                            if cycles:
                                receipt["cases"][name]["statistics"] = cycle_statistics(
                                    values["control"], values["candidate"], values["control-null"],
                                    cases=len(QUICK_CASES) if quick else len(SIZES) * len(SURFACES) * len(DIRECTIONS))
                            elif pilot:
                                sigma = pilot_sd_upper(statistics.stdev(
                                    math.log(n / c) for n, c in zip(values["control-null"], values["control"])))
                            if not cycles:
                                receipt["cases"][name]["statistics"] = paired_statistics(
                                    values["control"], values["candidate"], values["control-null"], sigma)
                            receipt["cases"][name]["median_run_seconds"] = statistics.median(
                                row["run_seconds"] for rows in samples.values() for row in rows)
    except (MotionStop, OSError, subprocess.SubprocessError) as error:
        if isinstance(error, MotionStop) and error.worst_send_lateness_ms is not None:
            receipt["worst_send_lateness_ms"] = max(
                receipt["worst_send_lateness_ms"] or 0, error.worst_send_lateness_ms)
        receipt["stopped"] = str(error)
        receipt["elapsed_seconds"] = time.monotonic() - started
        receipt["verdict"] = "inconclusive"
        (out / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")
        print("motion STOP: " + str(error), file=sys.stderr)
        return 2 if quick else 1
    receipt["elapsed_seconds"] = time.monotonic() - started
    if quick and not pilot and not cycles:
        quick_verdicts(receipt["cases"])
        verdicts = {case["statistics"]["verdict"] for case in receipt["cases"].values()}
        receipt["verdict"] = quick_overall_verdict(verdicts)
    if cycles:
        receipt["verdict"] = "descriptive; no instruction-calibrated equivalence verdict"
    (out / "receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")
    lines = [f"Motion: UI-thread {args.motion_counter}/key; latency in microseconds; raw rows/frame.",
             f"{'Counter' if cycles else 'Instruction'}-only validation; no latency percentiles." if args.motion_instructions_only else
             "Latency: p10/p50/p90/p99 from completed interaction samples."]
    ratio_label = "cycles" if cycles else "instruction"
    for name, case in receipt["cases"].items():
        lines.append(name + f" {ratio_label} ratio=" + str(case["cycle_ratio" if cycles else "instruction_ratio"]) + " null=" + str(case["null_ratio"]))
        for arm, values in case["arms"].items():
            lines.append(arm + " " + json.dumps(values, sort_keys=True))
        if case["direction_comparisons"]:
            lines.append("direction comparisons " + json.dumps(case["direction_comparisons"], sort_keys=True))
        if quick or cycles:
            lines.append("paired statistics " + json.dumps(case["statistics"], sort_keys=True))
    if quick:
        lines.append(f"Quick {'pilot' if pilot else 'gate'}: {receipt.get('verdict', 'calibration only')}; "
                     f"{receipt['elapsed_seconds']:.1f} seconds; per-run pairs, no latency.")
    summary = "\n".join(lines) + "\n"
    (out / "summary.txt").write_text(summary)
    print(summary)
    return {"regress": 1, "inconclusive": 2}.get(receipt.get("verdict"), 0)


class MotionTests(unittest.TestCase):
    def test_kernel_counter_wait_keeps_listener_and_does_not_mutate_parent(self):
        parent = {"PERE_UI_ACTIVE_WAIT": "off", "PERE_UI_WAIT_HINT": "0x00", "PATH": "/tools"}
        self.assertEqual(input_wait_environment(parent, "inherit"), parent)
        kernel = input_wait_environment(parent, "kernel")
        self.assertEqual(kernel["PERE_UI_ACTIVE_WAIT"], "on")
        self.assertEqual(kernel["PERE_UI_WAIT_HINT"], "kernel")
        self.assertEqual(kernel["PATH"], parent["PATH"])
        self.assertEqual(parent["PERE_UI_ACTIVE_WAIT"], "off")
        self.assertEqual(parent["PERE_UI_WAIT_HINT"], "0x00")

    numerical_test_sigma = math.log1p(0.0025)
    def test_closed_loop_waits_for_each_frame_without_a_send_deadline(self):
        from types import SimpleNamespace
        from unittest.mock import patch
        pending, observed = [], []
        class Completion:
            position = (8, 8)
            def advance(self):
                pass
            def completed(self, key, before):
                self_test.assertEqual(pending, [key])
                self_test.assertEqual(before, self.position)
                pending.clear()
                observed.append(key)
                self.position = (before[0] + (-1 if key == "Left" else 1), before[1])
        def submit(key):
            self.assertEqual(pending, [])
            pending.append(key)
        self_test = self
        completion = Completion()
        # Every sample is 100 ms apart, well beyond the latency deadline, but
        # instruction validity depends only on one observed movement per key.
        with patch(__name__ + ".time.monotonic", side_effect=[0, .1, .2, .3, .4, .5]), \
             patch(__name__ + ".wait_until"):
            sent, lateness = send_motion_closed(SimpleNamespace(motion_key=submit),
                                                ["Left", "Right"] * 2, completion)
        self.assertEqual(observed, ["Left", "Right"] * 2)
        self.assertEqual(len(sent), 4)
        self.assertIsNone(lateness)

    def test_completion_observer_needs_the_expected_cursor_frame(self):
        import io
        from types import SimpleNamespace
        from unittest.mock import Mock, patch
        data = io.BytesIO()
        view = SimpleNamespace(size=(80, 24), initial="plain text", initial_cursor=(8, 8),
                               raw=Mock(), stats_case=False)
        view.raw.open.return_value = data
        observer = FrameCompletion(view)
        def append(packet):
            position = data.tell()
            data.seek(0, 2)
            data.write(packet)
            data.seek(position)
        append(b"\x1b[9;8H" + FRAME_END)
        observer.completed("Left", (8, 8))
        self.assertEqual(observer.position, (7, 8))
        with patch(__name__ + ".time.monotonic", side_effect=[0, 3]):
            with self.assertRaisesRegex(MotionStop, "within 2 seconds"):
                observer.completed("Right", (7, 8))
        append(b"\x1b[8;8H" + FRAME_END)
        with self.assertRaisesRegex(MotionStop, "does not match"):
            observer.completed("Right", (7, 8))
        observer.close()

    def test_short_cohort_student_t_and_noncentral_power(self):
        # Exact central tails: Cauchy at df=1 and the elementary df=2 CDF.
        self.assertAlmostEqual(student_sf(1, 1), 0.25, places=12)
        self.assertAlmostEqual(student_sf(2, 2), (1 - 2 / math.sqrt(6)) / 2, places=12)
        self.assertAlmostEqual(student_critical(0.05, 4), 2.13184678632665, places=10)
        # Under a zero noncentrality, independent numerical integration agrees
        # with the central-t tail, including very short pilot cohorts.
        for rounds in (3, 5, 10):
            self.assertAlmostEqual(paired_power(rounds, 0.01, 0, 0.05 / 18), 0.05 / 18, places=8)
        rounds = required_rounds(self.numerical_test_sigma)
        self.assertGreaterEqual(paired_power(rounds, self.numerical_test_sigma,
                                           math.log1p(0.01), 0.05 / 18), 0.9)
        self.assertLess(paired_power(rounds - 1, self.numerical_test_sigma,
                                    math.log1p(0.01), 0.05 / 18), 0.9)
        detectable = minimum_effect(rounds, self.numerical_test_sigma)
        self.assertAlmostEqual(paired_power(rounds, self.numerical_test_sigma,
                                           math.log1p(detectable), 0.05 / 18), 0.9, places=8)

    def test_holm_controls_the_joint_claim_family(self):
        values = holm_adjust({"a": 0.001, "b": 0.02, "c": 0.03, "d": 0.9})
        self.assertEqual(values, {"a": 0.004, "b": 0.06, "c": 0.06, "d": 0.9})

    def test_committed_pilot_preserves_run_pairs_and_sizes_each_case(self):
        self.assertEqual(set(PILOT_LOG_SD), {case_name(*case) for case in QUICK_CASES})
        self.assertAlmostEqual(pilot_sd_upper(1), 10.93157365829251)
        plan = quick_power_plan()
        self.assertEqual({name: item["rounds"] for name, item in plan.items()},
                         dict(zip(PILOT_LOG_SD, (4, 4, 4, 5, 3, 9))))
        for name, item in plan.items():
            self.assertEqual(len(PILOT_PAIRS[name]), 3)
            self.assertGreaterEqual(item["power_at_1_percent"], TARGET_POWER)
            self.assertLessEqual(item["minimum_detectable_fraction"], EFFECT_BOUND)
        with self.assertRaisesRegex(MotionStop, "not estimable"):
            pilot_sd_upper(0)

    def test_quick_gate_distinguishes_improvement_equivalence_and_uncertainty(self):
        control = [100_000] * 5
        noise = [-10, 7, -3, 13, -7]
        null = [value + delta for value, delta in zip(control, noise)]
        candidates = {"same": [v + d for v, d in zip(control, reversed(noise))],
                      "slower": [v * 1.02 + d for v, d in zip(control, noise)],
                      "faster": [v * 0.95 + d for v, d in zip(control, noise)],
                      "constant": control}
        cases = {key: {"statistics": paired_statistics(control, values, null, self.numerical_test_sigma)}
                 for key, values in candidates.items()}
        quick_verdicts(cases)
        self.assertEqual(cases["same"]["statistics"]["verdict"], "pass")
        self.assertEqual(cases["slower"]["statistics"]["verdict"], "regress")
        self.assertEqual(cases["faster"]["statistics"]["verdict"], "improved")
        self.assertEqual(cases["constant"]["statistics"]["verdict"], "inconclusive")
        self.assertEqual(quick_overall_verdict({"regress", "improved", "pass"}), "regress")
        self.assertEqual(quick_overall_verdict({"inconclusive", "improved"}), "inconclusive")
        self.assertEqual(quick_overall_verdict({"improved", "pass"}), "improved")
        self.assertEqual(quick_overall_verdict({"pass"}), "pass")
        cases["faster"]["statistics"]["null_max_ratio_deviation"] = 0.006
        quick_verdicts(cases)
        self.assertEqual(cases["faster"]["statistics"]["verdict"], "inconclusive")
        cases["same"]["statistics"]["null_max_ratio_deviation"] = 0.006
        quick_verdicts(cases)
        self.assertEqual(cases["same"]["statistics"]["verdict"], "inconclusive")

    def test_quick_preset_is_pinned_and_uses_runs_not_keys_for_power(self):
        parser = argparse.ArgumentParser()
        add_arguments(parser)
        parsed = parser.parse_args(["--motion-quick"])
        self.assertTrue(parsed.motion and parsed.motion_quick)
        self.assertEqual(len(QUICK_CASES), 6)
        self.assertEqual({case[0] for case in QUICK_CASES}, set(SURFACES))
        self.assertEqual({case[2] for case in QUICK_CASES}, set(SIZES))
        self.assertEqual({case[1] for case in QUICK_CASES}, set(DIRECTIONS))
        stats = paired_statistics([100] * 3, [100.01, 99.99, 100],
                                  [100.02, 100.01, 99.99], self.numerical_test_sigma)
        self.assertEqual(stats["rounds"], 3)

    def test_improvement_must_survive_the_joint_holm_family(self):
        cases = {str(index): {"statistics": {
            "regression_p": 1.0, "improvement_p": 0.004 if index == 0 else 1.0,
            "equivalence_p": 1.0, "null_max_ratio_deviation": 0.0001,
            "minimum_detectable_fraction": 0.005,
        }} for index in range(6)}
        quick_verdicts(cases)
        # A six-test improvement-only correction would accept this result;
        # the joint eighteen-claim family must keep it inconclusive.
        self.assertAlmostEqual(cases["0"]["statistics"]["improvement_p_holm"], 0.072)
        self.assertEqual(cases["0"]["statistics"]["verdict"], "inconclusive")

    def test_stats_guard_rejects_detail_panes_and_any_body_replacement(self):
        rows = ["header", "Lost trace records: 0", "plain body", "modeline", "echo"]
        expected = tuple(rows[1:-2])
        stats_frame_guard(rows, expected)
        replaced = rows.copy()
        replaced[2] = "*interaction-E42*"
        with self.assertRaisesRegex(MotionStop, "detail pane"):
            stats_frame_guard(replaced, expected)
        replaced[2] = "detail content without a visible modeline"
        with self.assertRaisesRegex(MotionStop, "Stats body changed"):
            stats_frame_guard(replaced, expected)

    def report(self):
        return {"recent_samples": [{"event_id": 1, "outcome": "presented", "completed_result_us": 10,
                                    "rows_written": 0, "kept_body_rows": True}],
                "trace": {"records": [
                    {"type": "input_key", "event_id": 1, "key": "<left>"},
                    {"type": "presentation", "event_id": 1, "frame": 0, "serial": 1,
                     "changed": True, "rows": 30, "kept_body_rows": False},
                    {"type": "presentation", "event_id": 1, "frame": 0, "serial": 2,
                     "changed": True, "rows": 0, "kept_body_rows": True}]}}

    def test_raw_provisional_repaint_survives_kept_final_sample(self):
        result = evidence(self.report(), 0, ["Left"], True)
        self.assertEqual(result["rows_written_per_frame"], [30, 0])
        self.assertEqual(result["latency_us"], [10])

    def test_frame_mean_includes_provisional_repaint(self):
        self.assertEqual(frame_rows([30, 0])["mean"], 15)
        self.assertEqual(frame_rows([30, 0])["max"], 30)
        self.assertEqual(frame_rows([30, 0])["frames"], 2)

    def test_terminal_replay_rejects_changed_top_row(self):
        from types import SimpleNamespace
        try:
            import pyte
        except ImportError:
            self.skipTest("pyte is required by the motion mode")
        for changed in (False, True):
            view = Viewer.__new__(Viewer)
            view.size = (54, 30)
            view.initial = "\x1b[2;1Horiginal top\x1b[6;8H"
            view.initial_cursor = (7, 5)
            view.initial_top = "original top"
            packet = (b"\x1b[?2026h" + (b"\x1b[2;1Hchanged top " if changed else b"\x1b[6;1Hbody")
                      + b"\x1b[6;8H" + FRAME_END)
            view.raw = SimpleNamespace(read_bytes=lambda: packet)
            if changed:
                with self.assertRaisesRegex(MotionStop, "top row changed"):
                    view.replay_frames()
            else:
                view.replay_frames()
                self.assertEqual(view.frames, 1)

    def test_shared_frame_or_coalesced_key_stops(self):
        for shared in (True, False):
            report = self.report()
            report["trace"]["records"].append({"type": "input_key", "event_id": 2, "key": "<right>"})
            report["recent_samples"].append({"event_id": 2, "outcome": "presented" if shared else "coalesced"})
            if shared:
                report["trace"]["records"].append({**report["trace"]["records"][1], "event_id": 2})
            with self.assertRaises(MotionStop):
                evidence(report, 0, ["Left", "Right"], True)

    def test_default_instruction_summary_keeps_its_stdout_and_file_strings(self):
        from types import SimpleNamespace
        from unittest.mock import patch
        import tempfile
        from scripts import bench_ab as common
        with tempfile.TemporaryDirectory() as directory:
            args = SimpleNamespace(motion_quick=True, motion_pilot=False, motion_counter="instructions",
                motion_keys=16, motion_instructions_only=True, motion_unpinned=False,
                cpu=18, rounds=8, out=Path(directory) / "report", label="instruction-test",
                control=Path("/control"), candidate=Path("/candidate"))
            row = {"instructions_per_key": 100, "worst_send_lateness_ms": None,
                   "rows_written_per_frame": [0], "run_seconds": .01}
            with patch(__name__ + ".run_case", return_value=row), \
                    patch.object(common, "manifest_row", return_value={}), \
                    patch("builtins.print") as output:
                # Constant synthetic values have unknown variance: inconclusive.
                self.assertEqual(run_pinned_motion(args, common, 19), 2)
            summary = (args.out / "summary.txt").read_text()
            output.assert_called_with(summary)
            self.assertIn("Instruction-only validation; no latency percentiles.", summary)
            self.assertIn(" instruction ratio=", summary)
            self.assertNotIn("Counter-only validation", summary)
            self.assertNotIn(" instructions ratio=", summary)

    def test_cycle_quick_report_never_uses_instruction_power_or_verdicts(self):
        from types import SimpleNamespace
        from unittest.mock import patch
        import tempfile
        from scripts import bench_ab as common
        with tempfile.TemporaryDirectory() as directory:
            args = SimpleNamespace(motion_quick=True, motion_pilot=False, motion_counter="cycles",
                motion_keys=16, motion_instructions_only=True, motion_unpinned=False,
                cpu=18, rounds=3, out=Path(directory) / "report", label="cycle-test",
                control=Path("/control"), candidate=Path("/candidate"))
            row = {"cycles_per_key": 100, "worst_send_lateness_ms": None,
                   "rows_written_per_frame": [0], "run_seconds": .01}
            with patch(__name__ + ".run_case", return_value=row), \
                    patch.object(common, "manifest_row", return_value={}), \
                    patch(__name__ + ".paired_statistics", side_effect=AssertionError("instruction stats")), \
                    patch(__name__ + ".quick_power_plan", side_effect=AssertionError("instruction power")), \
                    patch(__name__ + ".quick_verdicts", side_effect=AssertionError("instruction verdict")), \
                    patch("builtins.print"):
                self.assertEqual(run_pinned_motion(args, common, 19), 0)
            receipt = json.loads((args.out / "receipt.json").read_text())
            self.assertIsNone(receipt["quick_statistics_model"])
            self.assertNotIn("power_plan", receipt)
            for case in receipt["cases"].values():
                self.assertIn("cycle_ratio", case)
                self.assertNotIn("instruction_ratio", case)
                self.assertNotIn("verdict", case["statistics"])
                self.assertIn("null_control", case["statistics"])

    def test_cycles_select_the_event_and_reject_wrong_or_multiplexed_data(self):
        self.assertEqual(counter_value("456,,cycles:u,999,100.00,,\n", "cycles:u"), 456)
        for text in ("456,,instructions:u,999,100.00,,",
                     "<not counted>,,cycles:u,999,100,,", "456,,cycles:u,999,50.0,,"):
            with self.assertRaises(MotionStop):
                counter_value(text, "cycles:u")

    def test_cycle_quick_uses_explicit_rounds_without_instruction_calibration(self):
        from unittest.mock import patch
        parser = argparse.ArgumentParser()
        add_arguments(parser)
        parser.add_argument("--rounds", type=int, default=3)
        parser.add_argument("--timeout", type=float, default=120)
        args = parser.parse_args(["--motion-quick", "--motion-counter", "cycles"])
        with patch(__name__ + ".required_rounds", side_effect=AssertionError("instruction power")):
            configure_quick(args, parser)
        self.assertEqual(args.rounds, 3)
        self.assertTrue(args.motion_instructions_only)

    def test_cycle_intervals_use_paired_runs_and_include_the_null(self):
        control = [1000, 10000, 100000, 1000000]
        null = [value * ratio for value, ratio in zip(control, [1.01, .99, 1.02, .98])]
        candidate = [value * ratio for value, ratio in zip(null, [.79, .8, .81, .8])]
        stats = cycle_statistics(control, candidate, null)
        self.assertEqual(stats["rounds"], 4)
        self.assertNotIn("verdict", stats)
        self.assertNotIn("equivalence_p", stats)
        self.assertLess(stats["candidate_null"]["confidence_interval"][1], 1)
        self.assertLess(stats["null_control"]["confidence_interval"][0], 1)
        self.assertGreater(stats["null_control"]["confidence_interval"][1], 1)
        constant = cycle_statistics(control, control, control)
        self.assertIsNone(constant["candidate_control"]["confidence_interval"])
        with self.assertRaises(MotionStop):
            cycle_statistics([100, 100], [100, 100], [100, 100])

    def test_counter_is_user_mode_fully_enabled_or_fails(self):
        self.assertEqual(counter_value("123,,instructions:u,999,100.00,,\n"), 123)
        for text in ("123,,instructions,999,100.00,,", "<not counted>,,instructions:u,999,100,,",
                     "123,,instructions:u,999,50.0,,"):
            with self.assertRaises(MotionStop):
                counter_value(text)

    def test_driver_uses_another_core_and_restores_affinity_on_failure(self):
        from unittest.mock import patch
        with patch.object(os, "sched_getaffinity", return_value={18, 19}), \
                patch.object(os, "sched_setaffinity") as pin:
            with self.assertRaisesRegex(RuntimeError, "fixture"):
                with driver_core(18) as cpu:
                    self.assertEqual(cpu, 19)
                    raise RuntimeError("fixture")
            self.assertEqual([call.args for call in pin.call_args_list],
                             [(0, {19}), (0, {18, 19})])
        with patch.object(os, "sched_getaffinity", return_value={18}):
            with self.assertRaisesRegex(MotionStop, "other than"):
                with driver_core(18):
                    self.fail("must not share the viewer core")

    def test_paced_loop_records_lateness_and_stops_before_a_catchup_burst(self):
        from unittest.mock import Mock, patch
        view = Mock()
        with patch.object(time, "monotonic", side_effect=[10, 10, 10.032]), \
                patch(__name__ + ".wait_until") as wait:
            sent, worst = send_motion(view, ["Left", "Right"])
            self.assertAlmostEqual(sent[1], 32)
            self.assertAlmostEqual(worst, 2)
            for call, deadline in zip(wait.call_args_list, [10, 10.03, 10.12]):
                self.assertAlmostEqual(call.args[0], deadline)
        view.reset_mock()
        with patch.object(time, "monotonic", side_effect=[10, 10.031]), \
                patch(__name__ + ".wait_until"):
            with self.assertRaises(MotionStop) as stopped:
                send_motion(view, ["Left"])
            self.assertAlmostEqual(stopped.exception.worst_send_lateness_ms, 31)
            view.motion_key.assert_not_called()

    def test_timed_out_new_session_is_owned_and_all_xdg_paths_are_private(self):
        from types import SimpleNamespace
        from unittest.mock import MagicMock, patch
        args = SimpleNamespace(motion_socket="pere-codex-2", aslr=True, cpu=18)
        view = Viewer.__new__(Viewer)
        root = MagicMock()
        paths = {}
        root.__truediv__.side_effect = lambda name: paths.setdefault(name, MagicMock())
        with patch.object(subprocess, "run", return_value=SimpleNamespace(returncode=1)) as run, \
                patch.object(Viewer, "call", side_effect=subprocess.TimeoutExpired("tmux", 1)) as call:
            with self.assertRaises(subprocess.TimeoutExpired):
                view.__init__(args, Path("/viewer"), "source", (54, 30), root, {"PATH": "/bin"})
            self.assertTrue(view.owned)
            command = call.call_args.args[-1]
            for name in ("CONFIG", "STATE", "DATA", "CACHE"):
                self.assertIn(f"XDG_{name}_HOME=", command)
            view.close()
            self.assertEqual(run.call_args.args[0],
                             ["tmux", "-L", "pere-codex-2", "-f", "/dev/null", "kill-server"])
            (root / "motion.ansi").unlink.assert_called_once_with(missing_ok=True)

    def test_counting_starts_after_dump_echo_settles_and_replay_follows_counting(self):
        from types import SimpleNamespace
        from unittest.mock import Mock, patch
        operations = Mock()
        def initialize(view, *_args):
            for name in ("prepare", "start_sender", "dump", "settle_after_dump", "begin_frames",
                         "finish_sender", "finish_frames", "replay_frames", "close"):
                setattr(view, name, getattr(operations, name))
            view.process_pid, view.frames = 123, 4
        operations.dump.return_value = {"trace": {"records": []}}
        counter = operations.counter
        counter.finish.return_value = 400
        result = {"presentations": [1, 2, 3, 4]}
        args = SimpleNamespace(cpu=18, motion_keys=4, motion_instructions_only=True, motion_counter="cycles")
        with patch.object(Viewer, "__init__", initialize), \
                patch(__name__ + ".source_target", return_value=("source", {})), \
                patch(__name__ + ".Counter", return_value=counter), \
                patch(__name__ + ".FrameCompletion", return_value=operations.completion), \
                patch(__name__ + ".send_motion_closed", side_effect=lambda *_, **_kw: ([], None)), \
                patch(__name__ + ".send_motion") as latency_send, \
                patch(__name__ + ".evidence", return_value=result):
            row = run_case(args, Path("/viewer"), "source", "left-right", (54, 30),
                           Path("/unused"), {}, Path("/repo"))
        names = [call[0] for call in operations.mock_calls]
        self.assertLess(names.index("settle_after_dump"), names.index("counter.control"))
        self.assertLess(names.index("counter.finish"), names.index("finish_sender"))
        self.assertLess(names.index("finish_sender"), names.index("finish_frames"))
        self.assertLess(names.index("finish_frames"), names.index("replay_frames"))
        self.assertEqual(names[-1], "close")
        latency_send.assert_not_called()
        self.assertIsNone(row["worst_send_lateness_ms"])
        self.assertEqual(row["pacing"], "completed-frame")
        self.assertEqual(row["cycles_per_key"], 100)
        self.assertNotIn("instructions_per_key", row)

    def test_control_sends_are_nonblocking_and_never_spawn_or_wait(self):
        from unittest.mock import Mock, patch
        sender = ControlSender.__new__(ControlSender)
        sender.pane, sender.sent = "%7", 0
        sender.process = Mock()
        sender.process.stdin.fileno.return_value = 123
        command = b"send-keys -t %7 Left\n"
        with patch.object(os, "write", return_value=len(command)) as write, \
                patch.object(subprocess, "Popen") as spawn:
            sender.send("Left")
            write.assert_called_once_with(123, command)
            spawn.assert_not_called()
            sender.process.wait.assert_not_called()
        self.assertEqual(sender.sent, 1)
        for result in (BlockingIOError(), BrokenPipeError()):
            with patch.object(os, "write", side_effect=result):
                with self.assertRaisesRegex(MotionStop, "refusing to block"):
                    sender.send("Right")
        self.assertEqual(sender.sent, 1)
        with patch.object(os, "write", return_value=1):
            with self.assertRaisesRegex(MotionStop, "partially queued"):
                sender.send("Right")

    def test_control_stdin_is_nonblocking_and_a_real_full_pipe_fails_immediately(self):
        from unittest.mock import MagicMock, Mock, patch
        read, write = os.pipe()
        process = Mock()
        process.stdin = os.fdopen(write, "wb", buffering=0)
        sender = None
        try:
            with patch.object(subprocess, "Popen", return_value=process), \
                    patch.object(ControlSender, "wait_for"):
                sender = ControlSender(["tmux", "-L", "pere-codex-2", "-f", "/dev/null"],
                                       "%1", MagicMock(), {}, 1)
            self.assertFalse(os.get_blocking(write))
            while True:
                try:
                    os.write(write, b"x" * 4096)
                except BlockingIOError:
                    break
            with self.assertRaisesRegex(MotionStop, "refusing to block"):
                sender.send("Left")
            self.assertEqual(sender.sent, 0)
        finally:
            if sender:
                sender.close()
            else:
                process.stdin.close()
            os.close(read)

    def test_control_acknowledgements_and_errors_are_checked_outside_the_loop(self):
        from unittest.mock import Mock
        sender = ControlSender.__new__(ControlSender)
        sender.timeout, sender.offset, sender.pending = 1, 0, b""
        sender.ends, sender.sent = 0, 1
        sender.path = Mock()
        sender.path.read_bytes.return_value = b"%begin 1 1 0\n%end 1 1 0\n%begin 1 2 0\n%end 1 2 0\n"
        sender.drain()
        self.assertEqual(sender.ends, 2)
        sender.offset, sender.ends = 0, 0
        sender.path.read_bytes.return_value = b"%begin 1 1 0\n%error 1 1 0\n"
        with self.assertRaisesRegex(MotionStop, "command failed"):
            sender.drain()

    def test_unpinned_viewer_restores_original_mask_and_only_driver_is_pinned(self):
        from types import SimpleNamespace
        from unittest.mock import patch
        import argparse
        parser = argparse.ArgumentParser()
        add_arguments(parser)
        self.assertTrue(parser.parse_args(["--motion", "--motion-unpinned"]).motion_unpinned)
        self.assertFalse(parser.parse_args(["--motion"]).motion_unpinned)
        original = {0, 1, 18, 19}
        args = SimpleNamespace(cpu=18, motion_unpinned=True, motion_viewer_cpus=sorted(original))
        with patch.object(os, "sched_getaffinity", return_value=original), \
                patch.object(os, "sched_setaffinity") as pin:
            with driver_core(18, unpinned=True) as cpu:
                self.assertEqual(cpu, 18)
                self.assertEqual(viewer_launch_cpus(args), sorted(original))
            self.assertEqual([call.args for call in pin.call_args_list],
                             [(0, {18}), (0, original)])
        args.motion_unpinned = False
        self.assertEqual(viewer_launch_cpus(args), [18])
        args.motion_unpinned, args.motion_viewer_cpus = True, []
        with self.assertRaisesRegex(MotionStop, "original CPU mask"):
            viewer_launch_cpus(args)

    def test_unpinned_counter_keeps_the_exact_thread_without_requiring_a_single_core(self):
        from unittest.mock import Mock, patch
        process = Mock()
        process.poll.return_value = 0
        with patch.object(Path, "is_dir", return_value=True), \
                patch.object(os, "sched_getaffinity", return_value={0, 1}), \
                patch.object(subprocess, "Popen", return_value=process):
            counter = Counter(123, None, Path("/unused"))
            try:
                self.assertEqual(counter.ui_affinity, [0, 1])
                self.assertIn("--no-inherit", counter.command)
                self.assertEqual(counter.command[counter.command.index("--tid") + 1], "123")
            finally:
                counter.close()
            with self.assertRaisesRegex(MotionStop, "not pinned"):
                Counter(123, 18, Path("/unused"))

    def test_key_latencies_and_cpu_usage_keep_their_event_identity(self):
        report = self.report()
        usage = {"type": "ui_thread_usage", "event_id": 1, "cpu_start": 18,
                 "cpu_end": 1, "cpu_end_max_khz": 5160000, "cpu_ns": 100}
        report["trace"]["records"].extend([
            usage, {**usage, "event_id": 99},
            {"type": "input_key", "event_id": 2, "key": "<right>"},
            {"type": "presentation", "event_id": 2, "frame": 0, "serial": 3,
             "changed": True, "rows": 0, "kept_body_rows": True}])
        report["recent_samples"].insert(0, {"event_id": 2, "outcome": "presented",
                                             "completed_result_us": 90})
        result = evidence(report, 0, ["Left", "Right"], True)
        self.assertEqual(result["latency_by_key_us"], {"Left": [10], "Right": [90]})
        self.assertEqual(result["ui_thread_usage"], [usage])
        self.assertEqual(direction_distribution([10, 20, 30, 40]),
                         {"n": 4, "p50": 20, "p90": 40, "p99": 40, "max": 40})

    def test_direction_flags_separate_median_and_tail_and_respect_the_null(self):
        def row(left, right):
            return {"latency_by_key_us": {"Left": left, "Right": right}}
        base = row([10] * 16, [10] * 16)
        for candidate, expected in ((row([30] * 16, [10] * 16), "median and tail"),
                                    (row([10] * 15 + [100], [10] * 16), "tail")):
            samples = {"control": [base] * 3, "control-null": [base] * 3,
                       "candidate": [candidate] * 3}
            comparison = direction_comparisons(samples, ("Left", "Right"))
            self.assertEqual(comparison["comparisons"][0]["location"], expected)
            self.assertEqual(comparison["comparisons"][1]["location"], "within null")
            samples["control-null"] = [row([200] * 16, [10] * 16)] * 3
            comparison = direction_comparisons(samples, ("Left", "Right"))
            self.assertTrue(all(c["location"] == "within null" for c in comparison["comparisons"]))
            samples["control-null"] = [row([200] * 16, [200] * 16)] * 3
            comparison = direction_comparisons(samples, ("Left", "Right"))
            # A common-mode shift cancels from the within-arm key contrast.
            candidate_pair = next(c for c in comparison["comparisons"]
                                  if c.get("arm") == "candidate")
            self.assertEqual(candidate_pair["location"], expected)

    def test_percentiles_and_instruction_only(self):
        self.assertEqual(quantiles(list(range(1, 101))), {"p10": 10, "p50": 50, "p90": 90, "p99": 99})
        self.assertIsNone(evidence(self.report(), 0, ["Left"], False)["latency_us"])
