#!/usr/bin/env python3
"""What crosses the memory boundary per frame, by kind, from a play log.

    python3 spike/kind-table.py <log> [<log> ...]

The frame line in a Victory log already carries the shape of the problem:

    30.0 fps, 33.3 ms/frame (11.9 preparing: copies 9.0 ms 11.1 MB, textures 0.4 ms
    1.8 MB; 0.0 on the GPU; 0.7 copying back 0.0 MB (0.0 comparing 0 MB, ...))

so the table the pool design needs - how many megabytes per frame cross the boundary, in which
direction, and what they cost in milliseconds - is a parsing job, not a new build. Nothing here
touches the card.

Split by frame time rather than by clock time: the same run contains menus and the busiest scene,
and averaging across them produces a number that describes neither. The slow window is the one
the 30 fps target is measured against.
"""

import re
import statistics
import sys

FRAME = re.compile(
    r"([0-9.]+) fps, ([0-9.]+) ms/frame \("
    r"([0-9.]+) preparing: copies ([0-9.]+) ms ([0-9.]+) MB, textures ([0-9.]+) ms ([0-9.]+) MB;"
    r" ([0-9.]+) on the GPU; ([0-9.]+) copying back ([0-9.]+) MB"
    r" \(([0-9.]+) comparing ([0-9.]+) MB, ([0-9.]+) waiting for the card\)"
)

FIELDS = [
    ("preparing ms", 2),
    ("copies ms", 3),
    ("copies MB", 4),
    ("textures ms", 5),
    ("textures MB", 6),
    ("on card ms", 7),
    ("back ms", 8),
    ("back MB", 9),
    ("comparing MB", 10),
    ("back wait ms", 11),
]


def rows(path):
    with open(path, "rb") as handle:
        text = handle.read().decode("utf-8", "replace").replace("\x1b", "")
    text = re.sub(r"\[[0-9;]*m", "", text)
    out = []
    for line in text.splitlines():
        found = FRAME.search(line)
        if found:
            out.append([float(found.group(i)) for i in range(1, 13)])
    return out


def report(label, window):
    if not window:
        print(f"  {label}: no frame lines")
        return
    fps = [r[0] for r in window]
    print(f"  {label}: {len(window)} frames, median {statistics.median(fps):.1f} fps, "
          f"slowest tenth {sorted(fps)[max(0, len(fps) // 10)]:.1f} fps")
    totals = {}
    for name, index in FIELDS:
        values = [r[index] for r in window]
        mean = statistics.fmean(values)
        totals[name] = mean
        if "MB" in name:
            print(f"      {name:<12} {mean:8.2f} MB/frame   median {statistics.median(values):7.2f}"
                  f"   peak {max(values):7.1f}")
        else:
            print(f"      {name:<12} {mean:8.2f} ms/frame   median {statistics.median(values):7.2f}"
                  f"   peak {max(values):7.1f}")
    mb = totals["copies MB"] + totals["textures MB"] + totals["back MB"]
    ms = totals["copies ms"] + totals["textures ms"] + totals["back ms"] + totals["on card ms"]
    print(f"      {'TOTAL across':<12} {mb:8.2f} MB/frame in {ms:8.2f} ms/frame")
    if mb > 0 and ms > 0:
        print(f"      {'effective':<12} {mb / ms * 1000.0 / 1000.0:8.2f} GB/s of boundary traffic"
              f"  ({mb * 60.0:.0f} MB/s at 60 frames of work)")
    if totals["back ms"] > 0:
        share = totals["back wait ms"] / totals["back ms"] * 100.0
        print(f"      {'of back, wait':<12} {totals['back wait ms']:8.2f} ms of the "
              f"{totals['back ms']:.2f} ms ({share:.0f}%) - the rest is the copy itself")
        moved = totals["back MB"] - totals["comparing MB"]
        busy_ms = totals["back ms"] - totals["back wait ms"]
        if busy_ms > 0 and moved > 0:
            print(f"      {'readback rate':<12} {moved / busy_ms * 1000.0 / 1000.0:8.2f} GB/s"
                  f" while not waiting ({moved:.2f} MB in {busy_ms:.2f} ms)")
    card = totals["on card ms"]
    # Copies and textures are INSIDE preparing. The emitter says it directly - "(cpu preparing:
    # copies ..., textures ...; gpu on the GPU; back)" - and host.rs's own comment reads "Of the
    # preparing: title memory copies ... and texture ...". An earlier version of this script added
    # them to preparing as well, which counted them twice and reported 122.8 ms of host work for a
    # frame the log says ran at 11.9 fps. Host work is preparing plus copying back.
    host = totals["preparing ms"] + totals["back ms"]
    inside = totals["copies ms"] + totals["textures ms"]
    if card + host > 0:
        print(f"      host {host:.1f} ms (preparing {totals['preparing ms']:.1f}, of which copies and "
              f"textures {inside:.1f}, plus copying back {totals['back ms']:.1f}) vs card "
              f"{card:.1f} ms -> {host / (host + card) * 100.0:.0f}% of the frame outside the card")
    # The guard against this class of mistake: serial host work converted to fps should land near
    # the fps the log actually reported. If it does not, the categories are being combined wrongly.
    if host > 0:
        seen = statistics.median(fps)
        implied = 1000.0 / host
        verdict = "consistent" if abs(implied - seen) / seen < 0.25 else "INCONSISTENT, check the categories"
        print(f"      check        {implied:8.1f} fps implied by host work, log says {seen:.1f} - {verdict}")
        # What the frame would cost with the boundary traffic deleted, which is the whole design bet
        # and is worth seeing beside the frame it came from.
        after = host - inside
        print(f"      {'without them':<12} {after:8.1f} ms of host work left, {1000.0 / after:.1f} fps "
              f"if the card still overlaps")


def main(paths):
    for path in paths:
        every = rows(path)
        print(f"\n{path}")
        if not every:
            print("  no frame line in this log")
            continue
        report("whole run", every)
        busy = [r for r in every if r[0] < 20.0]
        report("frames under 20 fps", busy)
        calm = [r for r in every if r[0] >= 25.0]
        report("frames at 25 fps or better", calm)


if __name__ == "__main__":
    main(sys.argv[1:])
