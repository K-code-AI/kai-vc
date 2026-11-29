# 8 GB cards: keeping the card within its budget

What this fork does differently on graphics cards of 8 GB, what helps on one,
and what is still open. Measured on a single card, which is still being
tested; the numbers below are from that card only.

| | |
|---|---|
| Card | GeForce RTX 4060 Ti 8 GB (PCIe 4.0 x8), driver 610.88 |
| DXGI budget | 6.6 to 7.2 GB (Windows 11 keeps the rest) |
| CPU, RAM | Ryzen 9 5900X (Zen 3, 12 cores), 64 GB |
| Profiles run | Series X 1080p to 1440p and 1440p, Series S 626 and 720, DLSS quality and balanced, frame generation on and off |

Nothing here depends on the CPU, and nothing is specific to NVIDIA: both
changes work from the memory figures DXGI reports and a standard Direct3D 12
call (`ID3D12Device1::SetResidencyPriority`), which the code skips without an
error where the device lacks it. On a card with memory to spare neither acts.

## Why the budget matters on these cards

Past its DXGI budget Windows pages part of the card's memory into the PC's,
and every frame then waits on the bus. On this card the frame rate follows
how far past the budget the card is, more than any setting or switch:

| Card memory past the budget | GPU per frame (median) | fps (median) |
|---|---|---|
| under the budget (Series S, an earlier build) | 2 to 3 ms | 14 to 15, the CPU limits it |
| 0 to 300 MB | 2 to 19 ms | 13 to 14 |
| 300 to 600 MB | 8 to 34 ms | 9 to 11 |
| over 600 MB | 78 to 87 ms | 5 to 6 |
| 2 to 3 GB (before the change below) | 89 to 234 ms | 3 to 5 |

(The middle rows: two runs of 8 minutes each, Series X, DLSS balanced, frame
generation off, grouped by the texture queue's room line taken just before each
fps line.)

## Change 1, on: no first uploads that keep the card over its budget

**The problem.** The black-face fix (`resource::room_for_first_upload`) lets
textures that have never had a host copy in just over the texture room line,
so faces do not stay black. On an 8 GB card the line is passed in the first
world frame and never left, and two of its cases let the card grow without
end:

- A texture object of the title's (not one placed in title memory) is weighed
  as one byte, since the pass does not know its size. One byte always fits the
  free ranges, so every such texture was admitted: 6.0 to 8.3 GB in use against
  a 6.8 GB budget in ten minutes, 34,108 first uploads allowed and 11 refused in
  five seconds.
- Past the budget, a texture that fits a free range of the texture blocks was
  admitted because it takes no new memory. But those ranges are what slot
  eviction has just given back to bring the card down, and filling them at
  once kept it over for good: 125,675 first uploads in 18 minutes while the
  card rose from 7.7 to 9.9 GB against 6.8. Streamline warned of the budget at
  every frame (5,153 times).

**The change** (`resource::first_upload_decision`). While DXGI says the card is
at or past its budget, a first upload is refused when its size is unknown, or
when the card is over by more than the free ranges hold. Under the budget, and
just past it with free ranges to spare, nothing changes; a card with memory to
spare never reaches it.

**Measured** (same card, Series X, DLSS balanced, frame generation off):

| | Before | After (four runs of 8 to 11 minutes) |
|---|---|---|
| Card memory past the budget | 2 to 3 GB | 150 to 780 MB, median 160 to 660 MB |
| Streamline budget warnings | 5,153 in 18 minutes | none |
| GPU per frame (median) | 89 to 234 ms | 8 to 81 ms |
| fps (median) | 3 to 5 | 5 to 12, by how far over the card stayed |

**The cost.** A slot refused this way shows the neutral texture (grey) or
nothing until there is room. Walking into a new place, floors and walls can
stay grey or black until eviction lets go of the textures of the place left
behind, which it does after about four seconds of not being sampled.

[#1771](https://github.com/trustno1-coder/VIctory-NVIDIA/pull/1771) sizes
those texture objects in the admission, the better fix for the first case;
with it, that half of this rule rarely acts.

## Change 2, on: render targets stay resident first

**The problem.** Even with change 1 the card stays some hundreds of MB past
its budget, and Windows pages something out. With every resource at normal
residency priority it paged out render targets too, which every frame reads
and writes again: the GPU took 181 ms a frame at 3.4 fps.

**The change** (`host::prioritise`). Committed render targets, depth and
unordered-access memory on the card get `D3D12_RESIDENCY_PRIORITY_HIGH`
(`ID3D12Device1::SetResidencyPriority`) when they are made, so what goes
first is textures the title fills, which the next frames may not need. A hint
only: nothing reads or writes differently, and a card under its budget pages
nothing. `VICTORY_RESIDENCY_PRIORITY=0` gives them normal priority, as
before.

**Measured** (same card and build, Series X 1080p to 1440p, DLSS balanced,
frame generation off, the same places one after the other, 7 to 9 minutes
each; medians after the first two minutes):

| Run | fps | GPU per frame | CPU preparing | Past the budget (median / most) | Picture |
|---|---|---|---|---|---|
| Neither (`VICTORY_RESIDENCY_PRIORITY=0`) | 3.4 | 181 ms | 67 ms | 682 / 808 MB | clean |
| **Residency priority** | **14.9** | **2.3 ms** | 47 ms | 216 / 534 MB | clean |
| `VICTORY_CARD_WINDOWS_MB=430` alone | 4.8 | 108 ms | 54 ms | 664 / 758 MB | white shards on plants |
| Both | 7.9 | 34 ms | 56 ms | 725 / 894 MB | shadows jumping, untextured shallow water |

With the residency priority the GPU is no longer what holds the frame back:
F2's explainer names the CPU.

## Tried and left out: title memory windows on the card

`VICTORY_CARD_WINDOWS_MB` (existing) puts windows of title memory on the
card; the default gives them 9% of the budget from 8 GiB up, so an 8 GB card,
whose budget is under 8 GiB, has none. At 430 MB (6% of the budget) it took
that much more card memory, stayed past the budget, ran slower and drew plants
as white shards (the table above). It stays at its default here.

Switches go on the command line as `--set NAME=VALUE`: play mode drops
`VICTORY_*` variables set in the shell.

## Settings that help on 8 GB

- **Frame generation off** (F1). It holds 1.5 to 2 GB of the card; with it on
  the card was past its budget from the first minute.
- **Fewer pixels for the targets**: Series X with `--res 1080to1440`, the
  Series S profile, or a lower DLSS mode. The render targets held 650 to 820 MB
  in these runs.
- **Check what F1 saved.** `%LOCALAPPDATA%\victory\victory-settings.txt` wins
  over `--res`, `--dlss` and frame generation at every start; the log's first
  line shows the switches a run really had.
- **Leave the wave-wide fallback on** (`VICTORY_WAVE_WIDE_FALLBACK`, on by
  default). Off, car windows show blocks of colour: the transparent surfaces'
  temporal resolve (`CS_TemporalResolveAlpha`) is among the programs it drops.

## What is still open

- **Getting under the budget, not just near it.** With first uploads refused
  the card still stood 150 to 780 MB over (200 to 530 MB with the residency
  priority): 3.4 GB in texture copies, 0.7 GB
  kept for render targets, 1.1 GB of card copies of title buffers, and 360 to
  900 MB free but scattered in 64 MiB texture blocks that cannot be given back
  while a piece of each is in use.
- **The CPU limits the frame rate** once the GPU is no longer paging: the
  thread that prepares submissions takes 35 to 55 ms a frame (list steps,
  copies in the card's memory, the submission lock), about 15 to 20 fps.
- **New places stay grey or black for a while** (the cost above).
- Picture errors seen on this card that the change does not touch: smoke and
  exhaust particles drawn as large flat triangles, doubled reflections on car
  bodies, white patches on roads and kerbs.

## What to look for in a log

- `the texture queue's room: X MB in use ... budget of Y MB`: how far X is
  past Y.
- `first-upload room decisions: N allowed ... K at the whole-card budget`: K
  counts the uploads change 1 holds back.
- `high residency priority` once at the start: change 2 is on.
- `Exceeded VRAM budget` from Streamline: should be rare or absent.
- The fps line: `preparing` (CPU) and `on the GPU`.
