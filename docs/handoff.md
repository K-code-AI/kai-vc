# Handoff

**Last updated** 2026-11-30, the empty start.

Read `README.md`, then this file, then `docs/decisions.md`. If you are resuming after a break,
everything you need to continue is here — and if it is not, that is a gap in this file, so
write what you had to find out.

## Where things stand

The new line exists and contains documentation only. Nothing has been built yet.

| | |
|---|---|
| Branch | `foundation`, orphan, default branch of `K-code-AI/kai-vc` |
| Worktree | `/Data/Scarlet/foundation` |
| Reference line | `/Data/Scarlet/kai-vc` on `main`, tagged `reference/victory-layer-20261130` |
| Played today with | the reference build `2cee9d05`, installed at `/Data/Scarlet/game/victory.exe` |
| Started by | `/Data/Scarlet/kai-vc/scripts/kai-launch.sh` — **do not move or switch out** |
| Known result | median 12.3 fps, demanding area, no crash; card idle most of the frame |

## Standing constraints, restated because they are the easy things to forget

- **Never launch the title, never allocate the GPU.** The agent's own process holds VRAM and
  tens of GB of RAM; the human is off while playing, so anything measured with the agent awake
  is void. CPU-only work only.
- **Never ask the human to run something.** Make the ordinary log answer instead.
- **One variable per run.** No cache invalidation in a measurement run.
- When the human says they are testing: stop, revert uncommitted work, confirm installed equals
  staged, confirm nothing of ours is running, and wait.
- The agent's session goal is `goal-d3f77746-b8f1-4b0e-96c3-a7574ed1ac0c`. It is **paused**, and
  only the human can resume it; the objective already carries the open scope, the 30 fps bar and
  these rules.

## Next steps, in order

**1. The per-kind memory table** (decision 0005). For each kind of title memory: MB per frame
copied to the card, whether the CPU reads it afterwards, and whether the card reads it in place.
This is the instrument that says whether unified placement is worth anything on a card 0.5 GB
short of the working set — and it is the thing the reference line never had.
*Accept:* a table printed by a CPU-only subcommand from an existing log, no policy change.

**2. The placement spike** (decision 0003). One question: can memory we allocate be sampled as
a texture? Route A, a second `VkDevice` sharing through DMA-BUF or an opaque fd. Route B, a
patch to vkd3d-proton's allocator, in C++, contained.
*Accept:* a written answer with the code that proved it, in `docs/findings/placement-spike.md`,
and a new entry in `decisions.md` choosing own-backend or fork-vkd3d.

**3. The frame-attribution row.** Keep `preparing / copies out / copying back / on the card` in
the ordinary log for every change from now on, in either line. Without it no later decision can
be attributed.

**4. The vertical slice.** One scene, booting to something on screen at a steady 30 fps, with
screenshots compared against the reference build — not "the layer starts". VKtory's own note
that nobody had compared screenshots is the mistake not to repeat.

## Open questions worth an hour each, whenever they are cheap

- Does the 16 GB ramdisk earn anything over the page cache for the translated-shader cache,
  given ~130 GB free while playing? Tentative answer: it is a mirror, never the only home,
  because a reboot costs 11 GB of translations.
- What exactly is `preparing` doing for 57.7 ms? The reference line's breakdown points at
  refreshes that copy nothing, 370 lock acquisitions a frame, and work pinned to one thread.
  This is the cheapest big win available and it belongs to whichever line ships it first.
- Series S parity, defined concretely: which resolution, which quality flags, and what the
  screenshots must match. Nobody has pinned this down and it decides what "parity" means in
  every later argument.
