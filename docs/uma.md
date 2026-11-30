# UMA

The priority because it constrains everything under it: submission, residency and pipeline layers
built on copy-based residency get torn out if memory ownership turns out to be available. It does.

All figures below were measured on this machine — RTX 5070 12 GB, driver 620.73.04, kernel 6.18.60,
i5-12600KF — by the tools named beside them. Nothing here is a quotation from another project unless
it says so.

## The target

**One pool in host RAM at the title's own addresses, sampled directly by the card, with VRAM demoted
to a cache for the resources whose measured cost says they belong there.** The copies are deleted,
not shrunk.

Route: `VK_EXT_external_memory_host` — `vkAllocateMemory` with `VkImportMemoryHostPointerInfoEXT`
over an address we already mapped. Chosen because it puts the pool under our `mmap`, at the address
the title expects, with no privileges and no second copy. Not taken:

- **dma-buf from `/dev/dma_heap/system`** — works, but the heap node is `crw------- root` and needs
  a udev rule; the host-pointer route needs nothing the layer would not already hold.
- **exporting device memory and mapping it at a chosen address** (`VK_EXT_map_memory_placed`) —
  present on this driver and the right tool for putting *VRAM* somewhere, which is a different job.

Console facts that shape it: Series S has 10 GB of GDDR6 on a 128-bit bus, 8 GB at 224 GB/s and 2 GB
at 56 GB/s — one package with an unevenly wide split, reachable in full by both CPU and GPU. There is
no GPU-only region to emulate, and we are not bandwidth-poor. The title's working set is about 11.7
GB against 11.2 GB free on our card while playing: a 0.5 GB headwind. The copies are the cliff.

## What this machine offers

| Facility | State |
|---|---|
| `VK_EXT_external_memory_host` | present; `SAMPLED` linear image over a host allocation creatable and importable |
| Memory types | #0 12,227 MB device-local · #1 96,454 MB system · #2 246 MB device-local and visible-coherent · **#3 system visible-coherent-cached** — where anything the CPU touches belongs |
| Optimal tiling over host memory | **refused**: optimal asks for types `0x3`, host allocations offer `0xc` |
| Linear tiling over host memory | accepted, `rowPitch` exactly `width × 4` — no padding at 1024, 2048 or 4096 |
| Huge pages | anonymous + `madvise(MADV_HUGEPAGE)` gives 2 MB pages with no privileges; `shmem_enabled` is `never`, so a shared memfd does not; `MAP_HUGETLB` needs `vm.nr_hugepages` reserved, and shared huge pages need `memfd_create(MFD_HUGETLB)` |
| `userfaultfd` | refused unprivileged (`vm.unprivileged_userfaultfd = 0`); allowed for a holder of **`CAP_SYS_PTRACE`** — take the capability, leave the sysctl hardened |
| Also present | `VK_EXT_map_memory_placed`, `VK_EXT_pageable_device_local_memory`, `VK_EXT_memory_budget`, `VK_EXT_memory_priority`, buffer device address, descriptor indexing |

`setcap` sets `AT_SECURE`, which makes the loader ignore `LD_*`. Harmless for a native binary,
damaging under Wine — so the privileges and the decision to go native are one decision.

## Measured

| Quantity | Value | Tool |
|---|---|---|
| Sampling our RAM, in order | **2,240 Mtexel/s** (2.4× VRAM) | `spike/uma-texel.c` |
| Sampling our RAM, scrambled coordinates | **340 Mtexel/s** (16× VRAM, ≈1.4 GB/s) | `spike/uma-shuffle.comp` |
| Sampling VRAM | **5,500 Mtexel/s**, either tiling, either pattern | as above |
| Linear vs optimal tiling, VRAM | no measurable difference | as above |
| Boundary traffic, reference layer | **115 MB/frame at 1.39 GB/s effective** | `spike/kind-table.py` |
| Readback, reference layer | 890 KB for 20 ms — 45 MB/s, none of it waiting on the card | as above |
| Write-protect fault, 2 MB page | **4,011 ns** | `spike/uma-faults.c` |
| `SIGSEGV` handler fault, 4 KB | 2,295 ns | as above |
| `userfaultfd` MISSING fault, 2 MB | 164,497 ns — it carries the copy | as above |
| Watched write, blocking monitor thread | **20,461 ns** | `crates/watch/examples/cost.rs` |
| Watched write, `WP_ASYNC` | **7,285 ns** | `crates/watch/examples/async-scan.rs` |
| Ask whether one 2 MB page is still protected | **308 ns** | as above |
| Aliasing one memfd at two addresses | 21.9 GB/s read, 16.1 GB/s copy between views | `spike/uma-faults.c` |

Three things this settles:

- **Linear is free**, and the driver adds no padding, so there is no swizzle to pay for. The CPU
  writes rows in the order the title already has them.
- **Residency is not free, and locality multiplies it.** In order 2.4×, scattered 16×, while VRAM
  does not move between the two. The tier line is drawn by **access pattern first, hotness second**.
- **The boundary is overhead-bound, not bandwidth-bound** — 1.39 GB/s on a link with twenty times the
  room. The win is deleting host work per operation; routing the same operations through a faster
  path wins nothing.

## Placement

`crates/resident` decides per resource, per frame, in steady state:

```text
pool = sample(locality, texels)
vram = sample(VRAM, texels) + copy(bytes) / write_period
```

`write_period` is measured — frames between scans reporting the resource written — because a refresh
copy only repeats when the bytes change. Promotion then has a payback, which must fit inside a
horizon (60 frames) so a resource about to leave the screen is not worth a copy for.

The two results worth knowing before writing policy by hand, both from a 4 MB RGBA8 texture:

| traffic | decision | why |
|---|---|---|
| scattered, written **every** frame | **stay in the pool** | a 4 MB copy is 3.02 ms and sampling it scattered from RAM is 3.08 ms; the refresh buys nothing |
| scattered, written once a second | **copy it to VRAM** | amortised to 0.10 ms, payback in 1.1 frames |

So "scattered means promote" is wrong, and "the CPU writes it means never" is wrong. Write frequency
is the variable.

Nothing walks the table at end of frame. Entries are touched by address — the card binding one, or a
scan reporting one written — and only those are reconsidered. The reference layer spent 9.5 ms a
frame flushing 8,947 tracked steps, 8,606 of which were known to copy nothing; a loop over everything
is that shape however cheap each iteration looks.

## Watching the pool

`crates/watch` has both mechanisms, and the choice is by cost, not fashion:

- **`scan::Scan`** — `WP_ASYNC | WP_UNPOPULATED`, armed without the pages being resident, answered by
  reading `/proc/self/pagemap` bit 57 for whatever range a frame touched. **Asking is 304 ns a page**,
  huge-backed or not: a 64 MB texture is 32 pages, about 10 µs to ask. `take(range)` reports and
  re-arms in one call.
- **`Watch`** — blocking write-protect with a monitor thread, returning page addresses as they are
  written. 20 µs per write. For things written rarely, where an event stream is worth more than a
  poll.

**Re-arming is the expensive half, and its price is the page table, not the range.** `arm()` is
`UFFDIO_WRITEPROTECT`; `crates/submit --example arm` measured it by size on a 2 GB pool of which
1,058 MB were backed by 2 MB pages:

| asked about | ns a call | ns a 2 MB page |
|---|---|---|
| 1 page | 232 | 232 |
| 32 pages, 64 MB | 950 | 30 |
| 512 pages, 1,024 MB | 12,646 | **25** |
| 576 pages, 1,152 MB | 388,548 | 675 |
| 1,024 pages, 2,048 MB | 10,181,604 | **9,943** |

Flat near 25 ns a page while the range is huge-backed, then a 400× cliff **exactly where this pool's
huge pages ran out** — past it the kernel re-protects 4 KB entries, 512 of them for every 2 MB. Two
consequences, both load-bearing:

- Re-arming a whole 10 GB pool every frame is either **0.13 ms or 51 ms**, decided entirely by whether
  the range is huge. The asking is 1.6 ms either way, so the scan stays cheap and the re-arm is what
  has to be budgeted.
- **The curve is the pool's health check.** Where `ns a page` sits near 25 the range is huge; where it
  climbs the range is 4 KB-backed and the pool has failed at the one thing it exists to promise.
  `pool::Pool::huge_bytes_in_place()` says how much is backed; the curve says what that is worth. It
  It also caught a measurement trap worth knowing about. A 2 GB pool here reported **1,058 of 2,048
  MB** huge, and filling it in 512 MB chunks did not help - but a *fresh* 512 MB pool mapped while
  that stalled pool was alive got **0 MB**, while the same fresh pool earlier in the same run got
  **100%**. The supply of 2 MB-contiguous memory is global and exhaustible, and the process doing the
  measuring was itself holding about 100 GB of it. So the cliff is real - huge-backed versus 4 KB
  backing really is 400 apart - but **a coverage figure taken while the agent is awake says nothing
  about the pool the title will get**, any more than a frame time does. `crates/pool --example huge`
  prints that verdict by itself, and it should be read before any number in this file is quoted.

Scanning a page is sixty-odd times cheaper than taking one fault on it, so the scan is the default.
Nobody scans a whole 10 GB pool: that is 1.6 ms a frame.

At 2 MB granularity the title's real traffic — 115 MB a frame — is 58 faults. Huge pages are not an
optimisation; at 4 KB the same pool is 2.6 million faults and the same traffic is 70 ms.

Both constructors refuse to exist on a machine where they would report wrongly: `Scan::new` checks
that pagemap actually shows the protection bit on a page it just armed, and that the write-protect is
genuinely asynchronous by writing a byte under a deadline, because `UFFDIO_API` answers with the
features the kernel *offers* regardless of what was asked.

## What the pool removes, per kind

`spike/kind-budget.py` computes it from the busy window of the reference run - 263 frames under
20 fps, median 11.9 - and the rates above. The play log those per-kind figures came from is no longer
on disk, so the inputs are the recorded ones; re-deriving them needs one fresh play session, and the
script names every assumption so a measurement can replace one without re-reading it.

| kind | reference | our cost | why |
|---|---|---|---|
| copies out | 35.6 ms, 60.3 MB | **0.37 ms** | 45 MB sampled where it lies; 15 MB copied once a second, not once a frame |
| textures | 4.7 ms, 54.4 MB | **0.33 ms** | 41 MB in place, 14 MB refreshed on write |
| copying back | 20.1 ms, 0.89 MB | **0.64 ms** | that 20.1 ms was *discovery*, not transfer - 375 MB compared to return about 1 MB. We build the submission, so we know what it wrote and compare nothing |
| | **60.4 ms** | **1.34 ms** | boundary traffic 115.5 MB/frame → 28.7 MB |

The frame's submitting thread then has `preparing` 62.3 ms plus 1.34 ms of boundary work instead of
122.7 ms: **15.7 fps, with the card's 22.6 ms overlapping the host's.** So the pool does what it was
built for - it removes 98% of the boundary work - and **`preparing` becomes 98% of what is left.**
That is the arithmetic behind the standing claim that 30 fps needs both halves, stated as a share
rather than a hunch.

Two things the table makes sharp rather than debatable:

- **Readback was not what it looked like.** The reference finds what the card wrote by snapshotting
  every declared range and comparing it afterwards: `victory-gpu/src/shadow.rs` records run 86 at
  **7,024 declared ranges a frame and 375 MB compared after the card ran**, in 563 pieces, "51 ms of
  snapshots and 35 ms of comparing, one thread, bound by one core's memory speed", with
  `VICTORY_WIDE_BACK` - on by default - spreading it over threads. A later run spent 26 ms a frame
  comparing and copied **1.0 MB** of it back. That is discovery cost, and the answer is not to batch
  it but not to do it: our layer builds the submission, so it knows which resources were written, and
  the kind costs 0.64 ms of transfer plus the one wait for the card that any readback pays. What is
  still unknown is a question about the title rather than about us - how much of what the card writes
  the title then reads on the CPU - and the first real traffic answers it.
- **Promotion only pays when writes are rare, exactly as the cost model insists.** At 25% promoted,
  a refresh every 30 frames costs 1.34 ms a frame; the same promotion with those resources rewritten
  *every* frame costs 21.3 ms, and at 50% promoted 41.9 ms. The budget table and `crates/resident`
  agree from opposite directions: the danger is not copying, it is copying something that changed.

## Limits, stated honestly

- **Our unified memory is unified in address space, not in access speed.** The console's GPU reads its
  own RAM without the 16× cliff. A design that treats the pool as if it were VRAM finds it on the
  first random-access texture.
- The scatter measurement is a full permutation, harsher than real sampling, which has screen-space
  coherence. A real title sits between 2.4× and 16×, so **locality has to be estimated per resource
  kind from real traffic**, not assumed.
- Reference frame at 12.3 fps median: `preparing` 62 ms, copies out 35.6 ms, copying back 20.1 ms, on
  the card 22.6 ms. Those categories overlap and do not sum. **Deleting every copy reaches about 19–20
  fps; 30 fps needs `preparing` as well.**

## Open

1. **Locality per resource kind**, measured from the title's real access patterns rather than from a
   synthetic scramble.
2. **Texel counts per resource.** `resident` takes them as an argument and the tests assume 4 bytes
   per texel; the host must pass the real number from the format.
3. **The host layer above pool + gpu + watch**: answering the title's calls without reproducing
   `preparing`, and a per-frame attribution line in the ordinary log from the first commit that
   renders.
4. **VRAM as a cache under pressure**: 12 GB of card against an 11.7 GB working set, with eviction
   that does not thrash the copies the model just argued for.
