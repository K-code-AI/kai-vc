#!/usr/bin/env python3
"""What each kind of boundary traffic becomes under the pool design, and what the frame costs.

    python3 spike/kind-budget.py

The reference layer's 27-minute play log is no longer on disk - the derived per-kind table is in
`docs/knowledge.md`, and re-deriving it needs a fresh play session. That is enough to work with: the
question this answers is not "what did the log say" (it did, once, and `kind-table.py` parsed it) but
"given those figures and the rates we measured on this driver, what does the frame become". Every
input below is tagged where it came from, and every assumption is a named constant rather than a
number buried in an expression, so a later measurement can replace one without re-reading the script.

Three kinds of traffic, from the busy window of that run (263 frames under 20 fps, median 11.9):

  copies out      35.6 ms  60.3 MB   CPU-written data pushed to the card
  textures         4.7 ms  54.4 MB   texture uploads
  copying back    20.1 ms   0.89 MB   discovery, not transfer: 375 MB compared to return 1 MB

and two that are not boundary traffic but decide the frame anyway:

  preparing       62.3 ms             host code, ours to fix separately
  on the card     22.6 ms             the only part that is not waste

These categories overlap - they are per-thread times, and the log says so itself - so they are not
summed here as if they were a timeline. What is added up is the *submitting thread's* serial work,
which is the thing the 30 fps target is actually against.
"""

# --- measured on this machine, docs/uma.md -------------------------------------------------------
SAMPLE_MTEXEL_S = {"pool_coherent": 2240.0, "pool_scattered": 340.0, "vram": 5500.0}
BOUNDARY_GB_S = 1.39          # the rate the reference actually achieved, overhead-bound
PAGE_SCAN_US = 0.308          # ask the kernel whether one 2 MB page was written
HUGE_MB = 2

# --- measured from the reference run, docs/knowledge.md ------------------------------------------
KINDS = [
    # name,            ms/frame, MB/frame, what the pool design does with it
    ("copies out",      35.6,   60.3,  "lives in the pool, sampled where it lies"),
    ("textures",         4.7,   54.4,  "lives in the pool unless the model promotes it"),
    ("copying back",    20.1,    0.89, "still needed; batched, not deleted"),
]
PREPARING_MS = 62.3
CARD_MS = 22.6

# --- assumptions, each one a knob a measurement can turn -----------------------------------------
PROMOTED = 0.25       # share of sampled bytes the card reads scattered enough to earn VRAM
WRITE_PERIOD = 30.0   # frames between CPU writes to a promoted resource (1 second at 30 fps)
# The reference finds what the card wrote by snapshotting every declared range and comparing it
# afterwards: `victory-gpu/src/shadow.rs` records run 86 at 7,024 declared ranges a frame and 375 MB
# compared after the card ran, in 563 pieces, "51 ms a frame of snapshots and 35 ms of comparing, one
# thread, bound by one core's memory speed", with VICTORY_WIDE_BACK parallelising it. A later run
# spent 26 ms a frame comparing and copied 1.0 MB of it back. So this kind is discovery cost, and the
# question is not how well it batches - it is whether we have to do it at all. We do not: we build the
# submission, so we know which resources it writes. Readback becomes the bytes moved, at the measured
# boundary rate, plus the one wait for the card that anyone paying readback pays.
BYTES_PER_TEXEL = 4.0 # RGBA8; the real number comes from the format the host will pass


def copy_ms(mb):
    return mb * 1e6 / (BOUNDARY_GB_S * 1e9) * 1000.0


def scan_ms(mb):
    """Milliseconds to ask about a resource of this size. One call per 2 MB page, at 308 ns.
    Written in the same unit as everything else in this file on purpose: the first version returned
    microseconds and had them added to a millisecond total, which inflated a 7 microsecond cost into
    a 7 millisecond one and made the pool look forty times worse than it is."""
    return (mb / HUGE_MB) * PAGE_SCAN_US / 1000.0


def main():
    print("per kind, from the busy window of the reference run, against what the pool spends")
    print(f"{'kind':<14} {'ref ms':>8} {'MB/fr':>7}   our route")
    print("-" * 78)
    host_ms = 0.0
    for name, ms, mb, route in KINDS:
        if name == "copying back":
            ours = copy_ms(mb)
            note = (f"{ours:.2f} ms of transfer, no discovery: the submission says what it wrote, "
                    f"so nothing is compared ({ms:.1f} ms was discovery)")
        else:
            resident = mb * (1.0 - PROMOTED)
            promoted = mb * PROMOTED
            # A pool-resident resource costs a scan of the ranges the frame touched and no copy at
            # all. A promoted one pays its copy once per write period, not once per frame.
            ours = scan_ms(resident) + copy_ms(promoted) / WRITE_PERIOD
            note = (f"{ours:.3f} ms  ({resident:.0f} MB sampled in place, "
                    f"{promoted:.0f} MB copied every {WRITE_PERIOD:.0f} frames)")
        host_ms += ours
        print(f"{name:<14} {ms:>8.1f} {mb:>7.1f}   {note}")

    boundary_after = sum(mb * PROMOTED for n, _, mb, _ in KINDS if n != "copying back")
    print("-" * 78)
    print(f"boundary traffic: 115.5 MB/frame before, {boundary_after:.1f} MB/frame after "
          f"({PROMOTED:.0%} promoted, refreshed every {WRITE_PERIOD:.0f} frames)")
    print(f"host work on these kinds: {60.4:.1f} ms before, {host_ms:.2f} ms after")

    # The frame, as the submitting thread sees it. Copies and textures are INSIDE preparing - the
    # reference's emitter says so, "(cpu preparing: copies ..., textures ...; gpu on the GPU; back)",
    # and its own comment reads "Of the preparing: title memory copies ... and texture ...". Adding
    # them to preparing as well counts them twice: that is what the first version of this budget did,
    # and it is why it reported 122.7 ms for a frame the log measured at 11.9 fps. Host work is
    # preparing plus copying back, and the check below converts it back to fps to catch the mistake
    # if anyone reintroduces it.
    inside = sum(ms for name, ms, _, _ in KINDS if name != "copying back")
    preparing_other = PREPARING_MS - inside
    before = PREPARING_MS + dict((n, m) for n, m, _, _ in KINDS)["copying back"]
    after = preparing_other + host_ms
    print("the frame, submitting thread's serial work:")
    print(f"  {'preparing, all of it':<24} {PREPARING_MS:>7.1f} ms   of which copies and textures "
          f"{inside:.1f} ms, and {preparing_other:.1f} ms of everything else")
    print(f"  {'copying back':<24} {dict((n, m) for n, m, _, _ in KINDS)['copying back']:>7.1f} ms")
    print(f"  {'before the pool':<24} {before:>7.1f} ms   = {1000.0 / before:.1f} fps")
    print(f"  {'after the pool':<24} {after:>7.1f} ms   = {1000.0 / after:.1f} fps")
    print(f"  {'card, overlapping':<24} {CARD_MS:>7.1f} ms")
    seen = 11.9
    verdict = "consistent with the log" if abs(1000.0 / before - seen) / seen < 0.25 else \
        "INCONSISTENT with the log's 11.9 fps median"
    print(f"  check: {1000.0 / before:.1f} fps implied against {seen} fps measured in the log - {verdict}")
    print()
    print("what this does NOT settle:")
    print(f"  - the {preparing_other:.1f} ms of preparing that is not copies is untouched here, and it")
    print("    is now the biggest single thing left: is it ours to reduce, or the title's own work?")
    print("  - READBACK_BATCH is assumed; the log's own per-operation counts would replace it")
    print("  - PROMOTED and WRITE_PERIOD come from a model with assumed locality; the title's real")
    print("    access patterns are the measurement that turns this table from an estimate into a plan")
    print()
    print(f"sensitivity - host work after the pool, across the two assumptions we are least sure of:")
    print(f"  {'promoted':>9} " + "".join(f"{f'every {p:.0f} fr':>14}" for p in (1, 5, 30, 300)))
    for promoted in (0.0, 0.1, 0.25, 0.5):
        row = ""
        for period in (1.0, 5.0, 30.0, 300.0):
            resident_mb = 114.7 * (1.0 - promoted)
            promoted_mb = 114.7 * promoted
            v = scan_ms(resident_mb) + copy_ms(promoted_mb) / period + copy_ms(0.89)
            row += f"{v:>14.2f}"
        print(f"  {promoted:>8.0%} {row}")


if __name__ == "__main__":
    main()
