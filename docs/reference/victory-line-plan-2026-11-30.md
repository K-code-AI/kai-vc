# Foundation plan: what a new start must not rediscover

Written 2026-11-30, the same day the owner opened the scope: Linux-only is fine, the
single exe may go, and a branch started from scratch with everything we have learned is
authorised. This file is the thing that makes "from scratch" mean *starting from what we
know* rather than starting over.

Read `docs/uma-foundation.md` first for the memory question in detail. This is the plan.

## The one caveat before any of it

**A rewrite does not fix the biggest number we have.** The 27-minute run of
`victory-nvidia-play-20261130-123338-352` (median 12.3 fps, no crash) broke the frame down:

| preparing | copies out | copying back | on the card |
|---|---|---|---|
| **57.7 ms** | 33.2 ms (max 233.4) | 18.4 ms | **20.5 ms** |

A new backend and a unified-memory model address the copies and the card's capacity.
`preparing` is **our own host code**, and it is larger than both copy paths put together.
The card sits idle most of every frame. Anyone who rewrites the bottom half and then
wonders why 12 fps became 15 fps has spent months on the second-biggest problem.

So the two tracks are separate, and the cheap one runs first:
`preparing`, `refreshes` (70% of the time in the command lists' steps, 6,150 of them known
to copy nothing), and `locks` (370 a frame, worst 1,306) are all inside this tree today.

## Hard-won facts a greenfield must inherit

These cost real time to learn and none of them are in any upstream's documentation.

**The title's own crash behaviour.** The title image carries a protected section named
`@   @.ret` that the file does not mark executable, and it is where execution goes wrong.
Two distinct failures live there: `0xC0000005` writing to 0 at `+0x23CF683`, and
`0xC000001D` illegal instruction at `+0x5084782`. The second was **our bug**: the title is
AMD code using SSE4a, which Intel cannot execute, so the layer swaps each site for a jump
— and between the CPU faulting and the handler decoding the bytes, another thread could
install a swap, so the handler saw a jump, concluded the fault was not ours, and died
(upstream #2393, fixed by their PR 3599, ours since `2cee9d05`). Any new loader that
patches instructions must snapshot bytes under the patch lock and decide from the record,
never from re-reading memory. This crash alone cost several test sessions.

**What the title believes about memory.** `GlobalMemoryStatusEx` is answered with the
title's own limit as the total and *our whole process commit* as used — so in a long run
nothing reads as available. It turned out not to matter much in steady play (0 asks in 27
minutes; it is asked at boot and near a crash), which is itself worth knowing before
anyone builds a scheme on it.

**The memory model, in three numbers.** CPU reads cost **0.02 GB/s in VRAM over large-BAR,
0.16 GB/s write-combined, 25-28 GB/s cached** (VKtory's measurement, and a rule that
transfers to any hardware). Our DirectStorage decode and texture fill *are* CPU reads,
which is the actual reason copies exist. The title's working set is about **11.7 GB**
(4.6 GB heaps + 7.1 GB pool) and it maps nearly all of it into views within 20 s of start.
The card here has **~11.2 GB** free during play. That gap is the UMA problem, and it is
smaller than it looked once the agent's own process is off.

**The wall, stated precisely.** In D3D12 a texture a shader samples must live in a
DEFAULT (VRAM) heap. Everything CPU-visible we make today is a *buffer* —
`D3D12_HEAP_TYPE_CUSTOM` with `WRITE_COMBINE`/`WRITE_BACK` in `MEMORY_POOL_L0`, in
`pool.rs`, `indirect.rs`, `host.rs`. So the 128 GB of RAM cannot be spent on texture
capacity through this API at all. That is not an opinion; it is why VKtory wrote vkback.
A spike must still prove the positive case (a host-memory texture bound as a shader
resource on NVIDIA through whatever path we choose) before the rewrite is committed to.

**Linux and Wine facts that will otherwise be re-learned.** `RLIMIT_NICE` is hard 0 here,
so thread priorities are refused and any design assuming a boosted worker is wrong (this
drove the wait-budget reasoning in `pipeline/make.rs`). GE-Proton 11-15 does not export
`GetLogicalProcessorSetInfo`, so core-ownership code silently does nothing. Wine's address
space puts allocations ~2 MB apart, which makes tests that demand far-apart mappings fail
for non-defect reasons (`clzero_loops_far_apart_are_each_replaced`). Tests must hide the
Vulkan ICD (`VK_DRIVER_FILES` to an empty directory) or they touch the real card. Going
Linux-native removes all four of these — it is one of the few parts of the owner's
permission that is unambiguously a win, and it also makes the test gate native instead of
cross-compiled-and-run-under-Wine.

**The shader cache is an asset, not an implementation detail.** ~11 GB, keyed to the
translator plus `Cargo.lock` (hashed in `victory-gpu/build.rs`). Every translator change
or dependency bump costs a full re-translation and dominates the next run. Any new backend
must either keep that key stable or plan a migration that reuses the IR, and a measurement
run must never share a launch with a cache wipe. (`/mnt/ramdisk` is 16 GB against an 11 GB
cache: it can hold it, but a ramdisk that is the cache's only home loses everything on
reboot, so it is only ever a mirror, never the store.)

**What already works, and must survive as ideas.** Submission split; the card steps' slots
moved to the sending thread (`VICTORY_OFF_LINE`, enabled 2026-11-30); remap-queue slack
(4 compactions per 100,000 records where the cap alone would allow 12); eviction's table
walk off the submitting thread; the pipeline library surviving under Wine; bounded wait
caps so a draw stops paying for an unbuilt pipeline; a release log that reports its own
baseline and a row per change (`scripts/kai-verdict.sh`). None of that is upstream's
property and none of it should be re-derived.

## Keep, port, rewrite

| Piece | Decision | Why |
|---|---|---|
| PE prepare / patch / TLS and import neutering | **keep** | title-specific and verified against the real image |
| `victory-hle` console surface | **keep, port** | this is the knowledge base — one module per console DLL, and `census` says what is missing |
| `victory-formats` (BCPack, XMA, texture layouts) | **keep** | zero dependencies |
| Shader front half: container parse → gfx10 decode → IR | **keep** | the IR is target-neutral; this is the expensive understanding |
| Shader back half: DXIL emit | **new backend** | Vulkan wants SPIR-V; a second emitter over the same IR is the right big project — and it must not disturb the existing cache key |
| Command list, submission, present | **rewrite candidate** | this is where `preparing`, `locks` and the copies live; the win is real but it is *this* code, not the driver below it |
| Memory model / placement | **rewrite** | the D3D12 heap rule is the wall; owning a `VkDevice` is the only way RAM becomes texture capacity |
| vkd3d-proton | **replace only if a measured spike wins** | it is years of work; own the memory and the device first, and keep the D3D12 surface as long as it is not the bottleneck |
| Logging, verdict, gate, launcher discipline | **keep** | it is how every decision in this file was made |

## The vertical slice that justifies the branch

Not "reimplement the layer". One measurable thing, in this order, each step gated:

1. **Memory table first** (in the current tree): MB/frame by title memory kind — GPU reads,
   CPU writes, read-back. This is the instrument that says whether in-place placement pays
   on a card 0.5 GB short of the working set. Days, not months, and it gates everything.
2. **Own a `VkDevice` beside vkd3d-proton** in this same process, no behaviour change, to
   prove the plumbing: instance, device, allocation, dma-buf export, and — the question the
   whole rewrite hangs on — **can its memory reach a texture vkd3d samples.** If the answer
   is no, the rewrite is total or it is nothing, and we should say so early.
3. **One scene, steady 30 fps, Series S parity** — the prison cell or the boat, whichever
   the current build runs worst — with screenshots compared. VKtory's own note that nobody
   had compared screenshots is the mistake not to repeat.
4. Only then widen.

## Rules for the branch

`main` keeps shipping a playable build; the greenfield lives on its own branch and never
takes the playable build away. No big-bang switch: the day the new path beats the old one
on the same scene with the same log discipline is the day it becomes default, and the
measurement that says so goes in the commit. Anything ported from an upstream is named in
its commit with the sha, as here. And the standing one: the agent never launches the title
or allocates the GPU, because the user's own runs are the only ground truth.
