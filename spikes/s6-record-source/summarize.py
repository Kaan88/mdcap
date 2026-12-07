"""Summarize numeric measurement traces and independently decode forced-key fragments."""

import argparse
import csv
from collections import Counter, defaultdict
import math
from pathlib import Path
import re
import statistics
import struct
import subprocess


def rows(path):
    with path.open(encoding="utf-8-sig", newline="") as stream:
        return list(csv.DictReader(stream))


def distribution(values):
    values = sorted(values)
    if not values:
        return "unavailable"
    return "/".join(f"{values[math.ceil(len(values) * q) - 1]:.3f}"
                    for q in (.50, .95, .99, 1.0))


def gpu_summary(path):
    if not path.exists():
        return
    samples = defaultdict(Counter)
    for row in rows(path):
        samples[row["utc"]][row["actor"], row["engine"]] += int(row["utilization"])
    if not samples:
        return
    engines = sorted(set().union(*(sample.keys() for sample in samples.values())))
    for actor, engine in engines:
        if actor != "sample":
            values = [sample[actor, engine] for sample in samples.values()]
            if any(values) or actor in ("probe", "motion") and engine in ("3D", "Copy"):
                print(f"  {actor:6} {engine:14} avg={statistics.mean(values):.2f} max={max(values)} engine-%")


def source_summary(directory):
    for trace in sorted(directory.glob("*.capture.csv")):
        name = trace.name.removesuffix(".capture.csv")
        print(name)
        log = (directory / f"{name}.txt").read_text(encoding="utf-8-sig")
        gpu_summary(directory / f"{name}.gpu.csv")
        if name.endswith("-hdr"):
            continue
        begin = int(re.search(r"capture_begin_hns=(\d+)", log)[1])
        end = int(re.search(r"capture_end_hns=(\d+)", log)[1])
        event_rows = [{key: int(value or 0) for key, value in row.items()} for row in rows(trace)]
        motion = [{key: int(value) for key, value in row.items()}
                  for row in rows(directory / f"{name}.motion.csv")]
        by_count = {row["present_count"]: row for row in motion}
        displayed = {}
        for row in motion:
            candidate = by_count.get(row["stats_count"])
            if candidate and row["sync_hns"] and row["present_refresh"]:
                delta = row["present_refresh"] - row["sync_refresh"]
                displayed[candidate["id"]] = row["sync_hns"] + delta * 10_000_000 / 143.975
        acquired = Counter(row["id"] for row in event_rows if row["id"])
        first_acquire = {}
        for row in event_rows:
            if row["id"]:
                first_acquire.setdefault(row["id"], row["acquired_hns"])
        ordered = sorted(first_acquire.values())
        intervals = [(b - a) / 10_000 for a, b in zip(ordered, ordered[1:])]
        cadence = 1000 / 143.975
        distinct_fps = len(acquired) * 10_000_000 / (end - begin)
        unknown = sum(row["id"] == 0 for row in event_rows if row["source_hns"] != 0)
        if motion:
            for phase in sorted({row["phase"] for row in motion}):
                # Guard two refreshes at the segment's boundaries to avoid attributing
                # phase transitions or a frame still in flight to capture loss.
                phase_rows = [row for row in motion if row["phase"] == phase]
                lo = max(begin, phase_rows[0]["submit_hns"]) + 140_000
                hi = min(end, phase_rows[-1]["submit_hns"]) - 140_000
                if hi <= lo:
                    continue
                eligible = {r["id"] for r in phase_rows if lo <= r["submit_hns"] <= hi}
                known = {i for i in eligible if i in displayed and lo <= displayed[i] <= hi}
                matched = known & acquired.keys()
                absent = known - matched
                capture_count = sum(lo <= row["acquired_hns"] <= hi and row["source_hns"] != 0
                                    for row in event_rows)
                first = {}
                for row in event_rows:
                    if row["id"] in matched:
                        first.setdefault(row["id"], row["acquired_hns"])
                lag = [(stamp - displayed[i]) / 10_000 for i, stamp in first.items()]
                longest = 0
                streak = 0
                for i in sorted(known):
                    streak = streak + 1 if i in absent else 0
                    longest = max(longest, streak)
                print(f"  phase={phase} delivered={capture_count} submitted={len(eligible)} "
                      f"submitted_seen={len(eligible & acquired.keys())} display_stats={len(known)} "
                      f"display_seen={len(matched)} display_unseen={len(absent)} longest_unseen={longest} "
                      f"seen_to_display_qpc_delta_ms={distribution(lag)}")
        print(f"  distinct={len(acquired)} distinct_fps={distinct_fps:.3f} repeats={sum(acquired.values()) - len(acquired)} "
              f"missing_marker={unknown} duplicate_source_timestamps="
              f"{len([r for r in event_rows if r['source_hns']]) - len({r['source_hns'] for r in event_rows if r['source_hns']})}")
        print(f"  distinct_interval_ms={distribution(intervals)} "
              f"distinct_abs_jitter_ms={distribution([abs(x - cadence) for x in intervals])}")
    baseline = directory / "motion-only.gpu.csv"
    if baseline.exists():
        print("motion-only")
        gpu_summary(baseline)


def boxes(data):
    offset = 0
    while offset < len(data):
        size, kind = struct.unpack_from(">I4s", data, offset)
        if size == 1:
            size = struct.unpack_from(">Q", data, offset + 8)[0]
        elif size == 0:
            size = len(data) - offset
        if size < 8 or offset + size > len(data):
            raise ValueError("incomplete MP4 box")
        yield kind, data[offset:offset + size]
        offset += size


def key_summary(directory, ffmpeg=None):
    results = {}
    for path in sorted(directory.glob("*.txt")):
        text = path.read_text(encoding="utf-8-sig")
        found = re.search(r"^start_request_qpc_hns=(\d+)", text, re.M)
        if not found:
            continue
        request = int(found[1])
        markers = {}
        for label in ("process_entry", "source_armed", "first_input_credit", "admission_gate",
                      "first_capture", "first_output"):
            found = re.search(rf"^{label}_qpc_hns=(?:Ok\()?(\d+)", text, re.M)
            if found:
                markers[label] = (int(found[1]) - request) / 10_000
        for n in (1, 2):
            found = re.search(rf"^disk_append={n} flushed_qpc_hns=Ok\((\d+)\)", text, re.M)
            if found:
                markers[f"append_{n}"] = (int(found[1]) - request) / 10_000
        keys = re.findall(r"^key_result.* latency_ms=([\d.]+) pass=(true|false)", text, re.M)
        requests = len(re.findall(r"^key_request ", text, re.M))
        result = path.stem.rsplit("-", 1)[0] if path.stem.rsplit("-", 1)[-1].isdigit() else path.stem
        results.setdefault(result, []).append(markers)
        print(path.stem, " ".join(f"{k}={v:.3f}" for k, v in markers.items()),
              f"keys_passing={sum(p == 'true' for _, p in keys)}/{requests}",
              f"key_ms={distribution([float(v) for v, p in keys if p == 'true'])}")
        if ffmpeg:
            ready = re.search(r"^READY \d+ (.+\.mp4)\s*$", text, re.M)
            if not ready:
                print("  setup failed before any recording was produced")
                continue
            data = Path(ready[1]).read_bytes()
            init = bytearray()
            fragment = None
            decoded = 0
            for kind, box in boxes(data):
                if kind in (b"ftyp", b"moov"):
                    init.extend(box)
                elif kind == b"moof":
                    fragment = box
                elif kind == b"mdat" and init and fragment:
                    result = subprocess.run(
                        [ffmpeg, "-v", "error", "-xerror", "-err_detect", "explode",
                         "-i", "pipe:0", "-map", "0:v:0", "-fps_mode", "passthrough",
                         "-enc_time_base", "1:90000", "-progress", "pipe:1", "-nostats",
                         "-f", "null", "-"],
                        input=bytes(init) + fragment + box, stdout=subprocess.PIPE, check=True,
                    )
                    frames = re.findall(rb"^frame=(\d+)\r?$", result.stdout, re.M)
                    if not frames or int(frames[-1]) == 0:
                        raise ValueError(f"no decoded video in fragment {decoded + 1} of {ready[1]}")
                    decoded += 1
                    fragment = None
            if not decoded:
                raise ValueError(f"no fragments in {ready[1]}")
            print(f"  independently decoded {decoded} init+fragment pairs")
    for result, cases in results.items():
        print(result, f"n={len(cases)}")
        for key in ("source_armed", "first_input_credit", "admission_gate", "first_capture", "first_output", "append_1", "append_2"):
            print(f"  {key} {distribution([c[key] for c in cases if key in c])}")
        print("  gate_to_append_2", distribution([c["append_2"] - c["admission_gate"]
              for c in cases if "append_2" in c and "admission_gate" in c]))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["sources", "keys"])
    parser.add_argument("directory", type=Path)
    parser.add_argument("--ffmpeg", help="Executable for independent decoding of key-probe fragments")
    args = parser.parse_args()
    if args.mode == "sources":
        source_summary(args.directory)
    else:
        key_summary(args.directory, args.ffmpeg)
