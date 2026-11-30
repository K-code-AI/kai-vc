# UMA — the priority

Why this is first: it is the decision that **constrains the architecture**. If we build the
submission, residency and pipeline layers assuming copy-based residency and only later find we
can own memory, that work gets torn out. So the goal right now is not to build UMA, it is to
**answer the placement question cheaply before anything is built on top of it.**

## The console, verified

Series S has 10 GB of GDDR6 on a 128-bit bus, **8 GB at 224 GB/s and 2 GB at 56 GB/s** — one
physical package with an unevenly-wide split, not two kinds of memory. See
[cpu-monkey's spec](https://www.cpu-monkey.com/en/cpu-microsoft_xbox_series_s). Two things
follow:

- The two pools differ in **bandwidth**, not in who can reach them. The GPU reaches all 10 GB;
  the CPU reaches all 10 GB. There is no "GPU-only" region to emulate.
- **We are not bandwidth-poor.** The RTX 5070's 12 GB runs several times faster than 224 GB/s.
  Our problem is that the working set has to *move* between two address spaces, not that either
  side is slow. The target is to delete the copies, not to emulate slow RAM.

What the title actually expects, from the reference line's measurements: a working set around
**11.7 GB** (4.6 GB heaps + 7.1 GB pool), nearly all of it mapped into views within 20 s of
start, and **~11.2 GB free on our card while playing**. The shortfall is ~0.5 GB — a headwind,
not a cliff. The copies are the cliff.

## What this machine offers, measured 2026-11-30

| Facility | State |
|---|---|
| Kernel | 6.18.60-gentoo-dist-bin |
| `/dev/dma_heap/system` | **present** — `crw------- root root`. System-RAM dma-buf heap exists, so RAM can be allocated as a dma-buf, `mmap`'d by the CPU and imported by Vulkan. Needs a udev rule to grant access. |
| Huge pages | `HugePages_Total: 0`, THP `madvise`. 2 MB pages available but must be reserved (`vm.nr_hugepages`) — a sysctl, not a code problem. |
| `userfaultfd` | present in kallsyms. |
| `VK_EXT_external_memory_host` | **present**, and a `SAMPLED` image over a host allocation is
  supported and importable — measured, see below. |

## Measured on the driver, 2026-11-30 10:15

`spike/uma-probe.c`, run with the owner's permission and **allocating nothing** — instance and
property queries only. This overturned two things written above, both of which I had stated as
constraints:

- **`VK_EXT_external_memory_host` is present.** Not a string in a binary — the driver reports a
  `SAMPLED` image as creatable over a **host allocation**, compatible and **importable**. The
  recipe's step 2 works on this GPU.
- **`VK_EXT_map_memory_placed` is present.** I had written this off as Mesa-only, which is why
  VKtory's mechanism looked unreachable. It is here. GPU memory can be mapped at a host address
  we choose.
- Also present: `VK_EXT_pageable_device_local_memory`, `VK_EXT_memory_budget`,
  `VK_EXT_memory_priority`, `VK_KHR_buffer_device_address`, `VK_EXT_descriptor_indexing`.
  Absent: `VK_EXT_import_memory_from_fd` (Android-facing; irrelevant), `VK_NV_coherent_host_memory`.
  `VK_KHR_external_memory_capabilities` shows as absent because it is an *instance* extension and
  the probe listed device extensions — not a finding.

**Foreign handle types for a sampled image:** opaque fd yes/importable, dma-buf yes/importable,
host allocation yes/importable, host mapped foreign no. All three routes we need are open.

**Heaps and types:** #0 12,227 MB device-local; #1 96,454 MB system; #2 246 MB device-local
*and* visible-coherent. Type #2 is system visible-coherent (write-combined), **#3 is system
visible-coherent-cached** — the 25–28 GB/s class VKtory measured, which is where anything the
CPU touches should live.

**What this means for the plan:** the architecture in this file is no longer speculative at the
API level. One pool in host RAM at the title's addresses, sampled by the card, with a VRAM cache
for hot resources, is expressible on this driver today. What remains unproven is the last
centimetre — that pixels sampled through such an import are *correct* — and the fault economics.
The next spike does both.

Two corrections to the recipe this file replaces, both of which would have cost days:

- **`memfd_create` does not give a dma-buf.** It gives a shmem file. Vulkan imports a *dma_buf*
  ([`VK_EXT_external_memory_dma_buf`](https://docs.vulkan.org/refpages/latest/refpages/source/VK_EXT_external_memory_dma_buf.html)),
  so either the pool comes from `/dev/dma_heap/system` directly, or it stays a memfd and needs
  the host-pointer import instead. This is exactly why the bridge has to be chosen early: it
  decides who allocates the pool.
- **`setcap` on a binary sets `AT_SECURE`, which makes the loader ignore `LD_*` and some
  environment.** That is harmless for a native binary and *damaging under Wine*, which leans on
  the environment. The privileges UMA needs (`cap_sys_ptrace` for write-protection registration,
  `cap_sys_nice` for priority) are another argument for the layer being native rather than a
  Windows exe under Wine. It is not a reason to go native today — nothing runs yet — but the two
  decisions are linked and should be made together.

## Three bridges to the same goal

All three make one range of bytes visible to both the CPU and the card at a fixed address. They
differ in who allocates, and in whether they work on NVIDIA here.

**A. Import a host pointer** — `VK_EXT_external_memory_host`, the cheapest if it exists. Pool is
`memfd`/`MAP_FIXED`, imported whole. *Unconfirmed on this driver.*

**B. Allocate RAM as a dma-buf** — `/dev/dma_heap/system`, mmap'd by us, imported via
`VK_EXT_external_memory_dma_buf`. Kernel side is confirmed present here; the NVIDIA import side
is likely and must be tested. Needs one udev rule for access.

**C. The card allocates, we map it** — allocate `VkDeviceMemory` from a host-visible,
non-device-local type, export it with `vkGetMemoryFdKHR`, and `mmap` that fd with `MAP_FIXED` at
the address the title expects. Inverts the usual direction and sidesteps both extension
questions; whether the exported buffer is CPU-mappable is the open question.

**The pool itself is independent of which bridge wins**, so it is built first: one large
reservation, `MAP_FIXED` views at the addresses the title expects (the reference line already
reserves address space for the title and maps its memory, so this authority exists today),
huge-page backed, with fault accounting. Only the last centimetre — handing those bytes to a
`sampler2D` — depends on A, B or C.

## Proven on this machine, 2026-11-30 10:50

`spike/uma-sample.c`, run in two modes. `plain` is the control: an ordinary device-local image
through the same barriers, clear, copy-out and readback — because the first version of the test
failed and only the control showed it was my byte order, not the driver. `import` is the same
image living in an allocation the CPU made with `mmap`.

**Result: one allocation, both sides, no copies.** The card cleared an image backed by our host
memory and the copy-out was correct (65,536 of 65,536 words); then the CPU wrote a pattern into
its own allocation and the card copied exactly that pattern out **with no upload in between**.

What it took, and what the constraints are:

- **Optimal tiling cannot be host-backed.** An optimal-tiling image asks for memory types `0x3`;
  host allocations are offered in `0xc`. Empty intersection, so the driver will not put a
  block-tiled texture in our RAM.
- **Linear tiling with `SAMPLED` usage works**: requirements `0x1f`, intersected `0xc`, imported
  at **type #3 — system, visible, coherent, cached**, the 25–28 GB/s class, non-dedicated.
- So the architecture is necessarily **tiered**: hot textures stay optimal-tiling in VRAM at full
  sampling speed, and the cold tail lives linear in host RAM where the CPU can reach it without a
  copy. Not one pool for everything.
- **The open cost is layout.** Console textures are block-tiled, so putting one in host RAM means
  either sampling it linear — which the texture unit handles less well — or swizzling it on the
  way in, which is the copy we are trying to delete. How much of the working set can live linear
  without a swizzle is the next question, and it is measured, not argued.

## The texture unit reads host RAM correctly, at 41% of VRAM

`spike/uma-texel.c` with `spike/uma-texel.comp`: a compute shader `texelFetch`es every texel of a
4 MB `R32_UINT` texture and writes it to a buffer, 200 rounds, two modes.

| | texels correct | rate |
|---|---|---|
| device-local, optimal tiling (the ordinary path) | **1,048,576 / 1,048,576** | **5,264 Mtexel/s** |
| **our `mmap` allocation, linear, cached type #3** | **1,048,576 / 1,048,576** | **2,145 Mtexel/s** |

**So a texture the CPU wrote, in memory the CPU allocated, is sampled correctly by the card at
about 2.4x the cost of VRAM — not an order of magnitude.** The cold tail of a working set can
live in the pool. What the ratio means is limited by the shape of the test — one pass, no
filtering, a 4 MB working set that partly lives in cache — so treat 2.4x as a measured ratio
under a simple access pattern, not a bandwidth ceiling; the absolute figures (8.6 GB/s host,
21 GB/s VRAM) are far below what either side can do and should not be quoted as such.

Three bugs surfaced here, all invisible without the control mode, all mine: recording into a
command buffer that had already been submitted without resetting it (dispatches silently did
nothing, output all zero); comparing a 32-bit word against the **R channel of an 8-bit format**
(every texel was being read correctly and scored wrong); and expecting a clear colour's components
in the wrong byte order. The lesson is procedural and it is worth keeping: **every capability
spike ships with a control that exercises the same path through the ordinary mechanism**, because
the alternative is discovering your own harness is broken by concluding the hardware cannot do
something.

## Fault economics, measured 2026-11-30 11:20

`spike/uma-faults.c`. A frame at 30 fps is 33.3 ms, so the column worth reading is the last one.

| mechanism | granularity | ns per fault | share of a frame |
|---|---|---|---|
| `SIGSEGV` handler, resolves with `mprotect` | 4 KB | **2,295** | 6.9% |
| `userfaultfd` MISSING | 4 KB | 4,221 | 12.7% |
| `userfaultfd` WRITE-PROTECT | 4 KB | 2,397 | 7.2% |
| `userfaultfd` WRITE-PROTECT | **2 MB** | **4,011** | **1.2%** |
| `userfaultfd` MISSING | 2 MB | 164,497 | 494% — copy-bound, and that is the point |

**Write-watch at 2 MB granularity costs 4 microseconds — 1.2% of a frame.** That is affordable:
a fault that says "this 2 MB region was written" is cheap enough to take whenever it happens,
while a fault that *carries* 2 MB of copying (164 µs) is not something to take lightly. The two
columns that matter are therefore granularity and what the resolver does, not the mechanism.

At 4 KB pages a 10 GB pool is 2,621,440 faults — eleven seconds of fault time, and fifteen
faults already eat a frame. At 2 MB pages the same pool is 5,120 faults. **Huge pages are not an
optimisation here; they are what makes the scheme possible at all.**

Four things the machine told us that the plan had assumed:

- **`userfaultfd` is refused to unprivileged processes** — `vm.unprivileged_userfaultfd = 0`. As
  root it works. The kernel also allows it for a caller holding **`CAP_SYS_PTRACE`**, so the layer
  takes that capability with `setcap` and leaves the sysctl at the hardened default rather than
  turning a security setting off for the whole machine.
- **`MAP_SHARED | MAP_HUGETLB | MAP_ANONYMOUS` is refused with EINVAL.** Aliasing needs shared, so
  the huge pool must come from `memfd_create` with `MFD_HUGETLB` — which is also the route that
  hands out a descriptor for a second view, or for a device import. Verified working.
- **The huge pool has to be reserved** (`vm.nr_hugepages`) before anything asks for it; with 512
  pages reserved, requests of 8 MB, 128 MB, 256 MB and 512 MB all succeeded, so the earlier
  refusal in the spike was my flag combination and not the kernel.
- **Aliasing works exactly as the pool needs**: one memfd mapped `MAP_SHARED` at two addresses
  chosen with `MAP_FIXED`, writes through either visible at the other, 21.9 GB/s read and 16.1
  GB/s copy between views once populated. Measured cold it first read 3 GB/s, which was the cost
  of faulting pages in, not of moving bytes — the kind of number that invites a wrong conclusion
  if it is not labelled.

## The boundary is not bandwidth-limited, and that changes what to attack

`spike/kind-table.py` parses the frame line that a Victory log already writes - it carries
milliseconds *and* megabytes per kind - over the 284 frame lines of the reference run
(`victory-nvidia-play-20261130-123338-352.log`, median 12.3 fps). No new build, no card.

Busy window (the 263 frames under 20 fps, median 11.9 fps):

| | ms/frame | MB/frame | implied rate |
|---|---|---|---|
| `preparing` | 62.3 | - | host code |
| copies out | 35.6 | **60.3** | **1.7 GB/s** |
| textures uploaded | 4.7 | 54.4 | 11.7 GB/s |
| copying back | 20.1 | **0.89** | **0.04 GB/s** |
| on the card | 22.6 | - | - |

Two numbers in it are hard to argue with. **115 MB per frame crosses the boundary at an effective
1.39 GB/s**, on a card whose link does roughly twenty times that; and **890 kilobytes of readback
cost 20 ms with 0.00 ms attributed to waiting for the card**, which is 45 MB/s. Nothing in this
run is short of bandwidth. The copies are slow because of per-operation host work - staging,
bookkeeping, small pieces - not because the bytes are far away.

That does not weaken the case for the pool; it changes what the pool is buying. The win is
**deleting host-side work per operation**, so a design that merely moves the same operations
across a faster path wins nothing, and a design that batches wins most of it. It also puts a
number on the pool's own overhead, which is the question the fault measurements were for: 115 MB
per frame at 2 MB granularity is 58 faults, and a write-protect fault costs 4 microseconds, so
**watching the pool costs about 0.2 ms per frame - 0.7% of a 30 fps frame.** At 4 KB granularity
the same traffic is 29,000 faults and 70 ms, which would be fatal. The two measurements that
looked like separate questions turn out to be one argument.

One caution on the table, kept where the numbers are: the categories are per-thread times that
**overlap** - the log's own relay line says the frame line's copying-back is that thread's time
while other threads' waits for it are counted elsewhere - so the columns do not sum to the frame
and must not be quoted as if they did. What they establish is where time goes, and that none of
it is the link.

## Linear is free; residency is not, and locality multiplies it

The last open cost was layout: if a linear texture sampled slowly, the pool would need a swizzle
on every write and the design would collapse into a copy by another name. `spike/uma-texel.c` now
takes tiling, residency and size as arguments, and reads the pitch from the driver rather than
assuming it. Two shaders: `uma-texel.comp` walks texels in order, `uma-shuffle.comp` applies a
multiplicative scramble so neighbouring threads read unrelated texels - taking away the coalescing
that host memory is worst at. All thirty configurations returned every texel correct.

Mtexel/s, RTX 5070, `R32_UINT`, 200 dispatches after a warm-up:

| | 4 MB | 16 MB | 64 MB |
|---|---|---|---|
| **in order** - VRAM optimal | 5,280 | 5,476 | 5,500 |
| **in order** - VRAM linear | 5,367 | 5,556 | 5,540 |
| **in order** - **our RAM, linear** | 2,187 | 2,242 | 2,244 |
| **scattered** - VRAM optimal | 5,490 | 5,580 | 5,494 |
| **scattered** - VRAM linear | 5,226 | 5,302 | 5,396 |
| **scattered** - **our RAM, linear** | **343** | **362** | **342** |

**Linear tiling costs nothing.** In VRAM it matches optimal to within measurement noise at every
size, and the driver's linear layout came back with `rowPitch` exactly `width x 4` - **zero
padding** at 1024, 2048 and 4096. So there is no swizzle to pay for: the CPU writes rows in the
order the title already has them and the card samples them at full speed. That closes the layout
question in the pool's favour.

**Residency costs, and locality multiplies it.** Reading our RAM in order is 2.4x slower than
VRAM, flat across 16x the working set. Reading it scattered is **16x slower - 1.4 GB/s**, while
VRAM does not move at all between ordered and scattered. The tier boundary therefore has to be
drawn by **access pattern first and hotness second**: the pool holds what the CPU writes and the
card reads coherently (vertex and index data, streamed buffers, compute-style access, anything the
CPU touches at all), and anything sampled with scattered coordinates stays in VRAM regardless of
how cold it is.

Two honest limits on that. A full permutation is harsher than real texture sampling, which has
screen-space coherence, so a game sits somewhere between 2.4x and 16x and each resource kind needs
its locality estimated rather than assumed. And this qualifies the slogan this document has been
carrying: the link is not short of bandwidth, true, but **our unified memory is unified in address
space, not in access speed** - the console's GPU reads its own RAM without that cliff. A design
that treats the pool as if it were VRAM will find the 16x on the first random-access texture.

## Huge pages come free, and they do not fix the scattered case

`shmem_enabled` is `never` on this machine, so a shared `memfd` pool would get no transparent huge
pages, and `MAP_HUGETLB` needs `vm.nr_hugepages` reserved by root. That looked like a privilege
problem for the pool's backing until it was tested the other way: an **anonymous mapping, 2 MB
aligned, with `madvise(MADV_HUGEPAGE)`** - no root, no sysctl, no capability - and the kernel's own
`AnonHugePages` reported **16,384 kB of a 16 MB sample, all of it promoted**. The card imports that
mapping through `VK_EXT_external_memory_host` and samples it correctly, every texel.

So the pool's backing needs no privileges: anonymous THP at the title's addresses, imported by host
pointer. Aliasing - the second view of the same memory - is the one thing that would want a shared
file and therefore 4 KB pages or a reserved pool, and **the design does not need it**: the import
takes the very address we mapped, so one mapping serves the CPU and the card.

What huge pages do and do not buy, at 16 MB with promotion confirmed:

| | plain 4 KB | THP 2 MB | change |
|---|---|---|---|
| sampled in order | 2,147 Mtexel/s | 2,361 | **+10%** |
| sampled scattered | 328 | 335 | +2%, noise |

**Two megabyte pages do not rescue scattered sampling, so the 16x is not TLB misses** - it is the
access pattern itself, one cache line fetched from RAM per texel, which the texture cache absorbs
in VRAM and cannot absorb across the host bridge. Huge pages still matter, but for the reason the
fault measurements gave: 512x fewer faults to watch, 4 microseconds apiece instead of a storm. The
sampling cliff is answered by tiering on access pattern, and by nothing else.

## The watch: who tells us a page was written, and what it costs

Two mechanisms, both implemented in `crates/watch`, both measured on this kernel with the privilege
(`vm.unprivileged_userfaultfd` is `0`, so creating the descriptor needs `CAP_SYS_PTRACE` - take the
capability rather than relaxing the sysctl for the whole box; unprivileged, the crate says `Operation
not permitted` at startup instead of discovering it mid-frame).

| what | cost | measured |
|---|---|---|
| a watched write, blocking monitor thread | **20,461 ns** | 256 pages over 512 MB |
| a watched write, `WP_ASYNC` (kernel resolves it) | **7,285 ns** | 64 pages over 256 MB |
| ask the kernel whether one 2 MB page is still protected | **308 ns** | per page, `read_at` on pagemap |
| scan a whole 10 GB pool that way | **1.6 ms a frame** | extrapolated - don't |

The blocking watch (`watch::Watch`) hands back the addresses of the pages written, coalesced into
runs, through one monitor thread; the writer pays a wake-up to be released, which is why it costs
three times what a spinning C probe suggested. The scan (`watch::scan::Scan`) arms with
`WP_ASYNC | WP_UNPOPULATED` and answers `dirty(range)` for whatever range a frame touched: a page
that was write-protected and no longer is has been written, and re-arming returns the count to zero,
which is what makes it a frame boundary rather than a running total.

**Scanning a page is sixty-odd times cheaper than taking one fault on it.** So: scan the ranges a
frame touches - a 64 MB texture is 32 pages, about 10 microseconds to ask - and keep the blocking
watch for things written rarely, where an event stream is worth more than a poll. `take(range)`
reports and re-arms in one call so a boundary cannot be half-done.

`WP_UNPOPULATED` is the feature that makes this usable at all over a real pool: the blocking
`Watch::new` populates the range before arming, which over 10 GB is 10 GB of RAM spent before
anything has been written.

Two traps, both paid for, both now checked at construction:

- **The feature bits are not the obvious ones.** `WP_ASYNC` is `1 << 15` and `WP_UNPOPULATED` is
  `1 << 13`. Asking for `1 << 5` and `1 << 4` requests `MISSING_SHMEM` and `MISSING_HUGETLBFS`
  instead, the kernel grants them without comment, and the write-protect stays blocking - which
  presented as the pool deadlocking its first writer. The header defines these in an *enum*, so
  grepping for `#define` finds nothing; the values must be compiled out of the header
  (`spike/uffd-async.c`, `spike/uffd-nums.c`).
- **The feature mask proves nothing.** `UFFDIO_API` replies with the set the kernel *offers*
  (`0x1ffff`) whatever was asked, so "was `WP_ASYNC` granted?" cannot be answered from it. Only
  behaviour answers, so `Scan::new` writes a byte on a thread with a 200 ms deadline: if the writer
  comes back it is asynchronous; if not, the page is released and the constructor says to use the
  blocking watch. Getting this wrong is a clear error at startup, not a deadlocked renderer.

The same reasoning applies to pagemap itself: bit 57 is filled in only for a reader the kernel
trusts, so an unprivileged process would see every page as unprotected and every answer would be
fiction. `Scan::new` therefore arms a page it has made present and refuses to exist unless that page
reads back protected.

## What UMA buys, stated honestly

The reference run: **copies out 33.2 ms + copying back 18.4 ms = 51.6 ms**, against
**preparing 57.7 ms** and 20.5 ms on the card, at a 12.3 fps median.

- UMA attacks the 51.6 ms. Readback becomes on-demand — fault, copy the pages actually read,
  unlock — so the 18.4 ms mostly vanishes for the pages nobody touches, and uploads shrink to
  what the card genuinely needs resident.
- UMA does **nothing** to `preparing`, which is our own host code: 370 lock acquisitions a
  frame, refreshes that copy nothing, work pinned to one thread.
- **Deleting all 51.6 ms would take 12.3 fps to roughly 19-20 fps.** 30 fps needs UMA *and*
  `preparing`. Anyone who promises 30 from UMA alone is selling half the job.
- Fault cost is the risk that can eat the win: 4 KB pages over ~10 GB with write-protection is a
  fault storm, which is why huge pages are not an optimisation here but a requirement, and why
  write-watch belongs on a dedicated thread rather than a `SIGSEGV` handler.

## The spike, in order

1. **Enumerate** instance and device extensions on this driver: does `external_memory_host`
   exist, which host-visible memory types are offered, is `buffer_device_address` there. Ten
   minutes, and it needs the GPU, so it runs while the owner is not playing.
2. **Two-way aliasing without Vulkan**: allocate 1 GB three ways (memfd, dma_heap, huge-page
   memfd), map it at two chosen addresses, verify writes through one land in the other, measure
   the bandwidth each way and the cost of a protection fault. No GPU.
3. **The question everything hangs on**: allocate a texture-sized buffer by route A, B and C,
   bind it as a `VkImage`, sample it from a shader, and check the pixels. Whichever route
   produces correct pixels decides the architecture.
4. Only then: the pool, the fault thread, and the readback path.
