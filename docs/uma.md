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
| Linear tiling over host memory | accepted, **one mip level only**; `rowPitch = align32(blocks × blockBytes)`, `size = rowPitch × blockRows` — see “What a linear image costs” |
| Huge pages | anonymous + `madvise(MADV_HUGEPAGE)` gives 2 MB pages with no privileges; `shmem_enabled` is `never`, so a shared memfd does not; `MAP_HUGETLB` needs `vm.nr_hugepages` reserved, and shared huge pages need `memfd_create(MFD_HUGETLB)` |
| `userfaultfd` | refused unprivileged (`vm.unprivileged_userfaultfd = 0`); allowed for a holder of **`CAP_SYS_PTRACE`** — take the capability, leave the sysctl hardened |
| Also present | `VK_EXT_map_memory_placed`, `VK_EXT_pageable_device_local_memory`, `VK_EXT_memory_budget`, `VK_EXT_memory_priority`, buffer device address, descriptor indexing |
| **Resizable BAR** | **off.** `nvidia-smi -q` reports BAR1 total **256 MiB**, and `lspci` shows Region 1 as 256 M. The 246 MB visible-coherent heap in the row above *is* that window, not a driver choice |
| PCIe link | capable 32 GT/s ×16, negotiated **16 GT/s ×16** (`LnkSta`, read privileged) — Gen4 speeds, and a link that downclocks when idle, so a single sample is not a measurement |

`setcap` sets `AT_SECURE`, which makes the loader ignore `LD_*`. Harmless for a native binary,
damaging under Wine — so the privileges and the decision to go native are one decision.

### What Wine's Vulkan answers, because the design has to be expressible there

If the layer runs under Wine, every Vulkan call goes through winevulkan, and an extension this driver
has is worth nothing there unless the translation offers it. Measured by asking the loader the way an
application does — `crates/pe --example vkext`, wine 11.0, 2026-11-30, device 0 = RTX 5070, 259 device
extensions offered:

| Extension | Under Wine | What we wanted it for |
| --- | --- | --- |
| `VK_EXT_external_memory_host` | **present** | sample host RAM where it lies — the whole design |
| `VK_EXT_memory_budget` | present | ask how much of the card is really ours |
| `VK_EXT_memory_priority` | present | say what must stay resident |
| `VK_EXT_pageable_device_local_memory` | present | let the driver move card memory out |
| `VK_KHR_external_memory_win32` | present | the Windows-shaped import |
| `VK_KHR_external_memory_fd` | **absent** | import by fd instead |
| `VK_EXT_external_memory_dma_buf` | **absent** | import a dma-buf instead |
| `VK_EXT_map_memory_placed` | **absent** | map a device allocation at an address we chose |

**The load-bearing one survives.** Everything else about the copy-free design can be re-planned; an
import of host memory cannot, and it is offered. The two import paths we do *not* need survive as
well, and the ones that cannot cross a Windows API boundary — fd passing, dma-buf — are gone, which is
the expected shape rather than a surprise.

What is genuinely lost is **`VK_EXT_map_memory_placed`**: letting the driver map an allocation at an
address we picked is a native-only capability here. It is not needed by the pool (the pool is mapped
by us, in our own address space, and the card is told where it lies), but it belongs on the native
side of the placement ledger next to `AT_SECURE`.

**And the remaining doubt is answered.** `spike/host-import.c` writes a pattern into ordinary process
memory, imports it as the storage of a `SAMPLED` image, has the card copy the image into a buffer and
compares the bytes. Run through wine 11.0 on 2026-12-01:

```text
ok    a SAMPLED image with a host handle was created
ok    image wants 16384 bytes, alignment 32, type mask 0x1f
ok    **vkAllocateMemory accepted a host address** — the struct survived the translation
ok    the card ran the copy
ok    **every byte matches: the card read the pages we wrote, not a copy of them**
```

So the translation layer marshals the import struct and the card reads host pages. Three details from
the same run, each of which changes the plan:

- **`minImportedHostPointerAlignment` is 4 KiB here**, not the 64 KiB the extension's usual vendors ask
  for. Any page-aligned allocation is importable.
- **A 64×64 RGBA linear image wants exactly 16,384 bytes** — width × height × 4, no padding. That is the
  same row-pitch-exact result measured natively, and it is why the pool can hold textures at the sizes
  the title computes for them.
- `vkGetPhysicalDeviceExternalImageFormatProperties` is **not reachable** under winevulkan (it returns
  `VK_ERROR_FEATURE_NOT_PRESENT` when skipped). A design that consulted that query before importing
  would conclude the import is unavailable. Do not gate on it; try the import.

#### A shader samples it, and sees the CPU's later writes

`spike/host-sample.c` renders a frame — one triangle, one fragment shader, one `SAMPLED` linear image
bound over a `VirtualAlloc`'d host allocation — and reads the result back. The texel pattern is
`R = column, G = row, B = constant`, so a wrong row pitch smears diagonally, a transpose swaps R and G,
and a half-texel offset shifts the gradient by one; nothing subtle can pass.

```text
ok    SAMPLED linear image bound over the host allocation, memory type 2, 16384 bytes
ok    nearest, clamp, texel centres: the shader saw the CPU's bytes, exactly
ok    linear, clamp, texel centres: the shader saw the CPU's bytes, exactly
ok    nearest, repeat, one width out: the shader saw the CPU's bytes, exactly
ok    after a CPU rewrite, with no flush and no copy, the next frame showed the new texels

PASS  a shader samples the title's memory and sees the CPU's later writes
```

The last line is the one the design stands on. Between the fourth and fifth checks the CPU rewrote the
host memory and **nothing** happened in Vulkan — no `vkFlushMappedMemoryRanges` (there is no Vulkan
mapping to flush), no invalidate, no copy, no re-bind, no pipeline barrier — and the next submit showed
the new texels. That is what makes "the copies are deleted, not shrunk" expressible rather than
aspirational: the title writes with its CPU, the card reads the same pages.

Two things it does not prove, both of which matter:

- **Whether a copy hides inside the translation layer.** Worth asking, because the answer is not the
  one it first looks like. winevulkan translates to the *native* Vulkan driver, not to D3D12 — D3D12
  only enters when something above builds on it. So the chain here is our code, Wine's `vulkan-1.dll`,
  winevulkan, and the vendor ICD, and for the import to work at all winevulkan must be passing the host
  pointer through: it marshals the `pNext` struct and hands the address over, and under Wine a 64-bit
  guest address **is** the host address, because Wine uses the process's own address space rather than
  relocating it. That is the reason a pointer the title holds is a pointer the native driver can import.

  Given that, the fourth check above is not merely consistent with zero-copy, it rules out the version
  of a hidden copy that could arise at bind time: **if the bytes had been uploaded when the memory was
  imported, the rewrite that happened afterwards would not have been visible.** For a copy to happen
  per submit instead, winevulkan would have to parse and rewrite command buffers, which it does not do
  — command recording is a pass-through, and there is no place in it to insert an upload.

  What that left, and what no CPU-side test can exclude, is a copy timed between the submit and the
  readback. That one is measured now, by accounting rather than timing — `spike/host-audit.c`, driver
  620.73.04, nothing else on the card:

  ```text
  64 MiB imported: baseline 10364 MiB, peak 10409 MiB, delta 45 MiB
  16 MiB imported: baseline 10364 MiB, peak 10409 MiB, delta 45 MiB
  16 MiB again:    baseline 10364 MiB, peak 10409 MiB, delta 45 MiB
  ```

  **The delta does not know how big the import was.** The second run is the whole experiment: a mirror
  costs proportionally, so 64 MiB would have moved the number about 48 MiB more than 16 MiB did. It moved
  it by exactly the same 45 MiB — the fixed price of having a device at all — flat through the bind window
  and the read window, and back to baseline when the process exits. There is no VRAM mirror.

  The pair of experiments covers the ground together. A copy at bind time is excluded by the coherency
  check: a staged copy would have gone stale when the CPU rewrote, and the rewrite was seen. A mirror in
  VRAM is excluded by the accounting above. A restage per submit would require rewriting command buffers,
  which the translation layer does not do. Native placement is still preferable for `map_memory_placed`,
  dma-buf and the fault path — but it no longer has to be justified by suspicion about this.
- **Pixel correctness under real textures**: mip selection, sRGB views, block-compressed formats,
  depth-stencil. Those are per-format and belong with the resource layer, not here.

Build it with `glslc` on the two shader sources and a header of the SPIR-V bytes, then MinGW:

```sh
glslc -O spike/host-sample.vert -o /tmp/vert.spv && glslc -O spike/host-sample.frag -o /tmp/frag.spv
# …emit both as C arrays into spike/sample-shaders.h (the header is generated, not committed)…
x86_64-w64-mingw32-gcc -O2 -Wall -I/tmp/vkhdr -Ispike -o /tmp/host-sample.exe spike/host-sample.c
```

Two API details cost a build each, so they are written down: `vkCmdBindDescriptorSets` takes
`dynamicOffsetCount` **and** `pDynamicOffsets`, eight arguments, and the topology enum is
`VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST`, not `VK_PIPELINE_TOPOLOGY_*`.

And a warning about the method that came before this one: `strings` on `winevulkan.dll` yields 253
`VK_*` names, among them `VK_QCOM_render_pass_shader_resolve` and `VK_NV_optical_flow`, which Wine
does not implement. Those names come from generated registry tables. Presence of a name there means a
string was compiled in, and nothing else — it said confidently that dma-buf support was absent and
host memory absent too, both of which are wrong. Ask the loader.

#### Compressed textures, which is most of a game's texture set

The sampling proof was RGBA8, and almost nothing in a shipped title is RGBA8: the streamed textures a
title places in its own memory are block-compressed. `spike/host-import.c` had also found that **OPTIMAL
tiling is refused over host memory**, so if LINEAR were refused for BC1–BC7 the conclusion would have
been that compressed textures must be copied into VRAM after all — most of the traffic this layer exists
to delete. `spike/linear-formats.c` asks it per format, native and under Wine, and separates the two
refusals that would mean different problems (linear-not-allowed versus our-memory-not-accepted):

```text
format                      lin  opt | linear image | with a host handle: size and row pitch
R8G8B8A8_UNORM               Y    Y   | ok          | ok, 16384 B, row 256
R16G16B16A16_SFLOAT          Y    Y   | ok          | ok, 32768 B, row 512
BC1_RGB_UNORM_BLOCK          Y    Y   | ok          | ok,  2048 B, row 128
BC3_UNORM_BLOCK              Y    Y   | ok          | ok,  4096 B, row 256
BC5_UNORM_BLOCK              Y    Y   | ok          | ok,  4096 B, row 256
BC7_UNORM_BLOCK              Y    Y   | ok          | ok,  4096 B, row 256
ETC2_R8G8B8_UNORM_BLOCK      .    .   | ok          | import -2, row 0
```

**BC1, BC2, BC3, BC4, BC5, BC6H and BC7 are all LINEAR, all SAMPLED, all importable from a host
allocation — and the answers are identical native and under Wine.** The whole compressed family can be
sampled where the title put it.

**The row pitch is the natural block-packed stride, with no padding**: a 64-wide BC1 image (16 blocks
across, 8 bytes a block) reports `row 128`; BC3 reports 256; RGBA8 reports 256, which is the same
row-pitch-exact result measured byte-for-byte before. This is the number the pool has to agree with — a
title writes rows at the stride it computed, and if the driver expected a padded stride the rows would
land half a block apart, which is not a texture.

Three things this does not prove, kept in view:

- **Decode correctness** — now proven too, for BC1 and BC3, by `spike/host-sample-bc.c`. A 16×16 image
  holds sixteen 4×4 blocks, **each a different colour**, every one exactly representable in RGB565 so the
  expected byte is arithmetic (the standard top-bit replication) rather than a rounding guess. Endpoints
  are written equal and every index zero, so a block is one solid colour with no interpolation in the
  answer, and because no two blocks share a colour a row written at the wrong stride reads back as the
  wrong colour rather than a plausible gradient. Both formats, all four checks:

  ```text
  ok    nearest, clamp, texel centres: the shader saw the CPU's bytes, exactly
  ok    linear, clamp, texel centres: the shader saw the CPU's bytes, exactly
  ok    nearest, repeat, one width out: the shader saw the CPU's bytes, exactly
  ok    after a CPU rewrite, with no flush and no copy, the next frame showed the new texels
  ```

  BC3's expected alpha is 200, which is the endpoint written into the block's alpha sub-block — so that
  pass also says the alpha block was decoded from our memory rather than defaulted to opaque.

  **BC4 and BC5 pass the same four checks**, one and two single-channel blocks: the expected value is the
  endpoint byte itself, because index 0 is the first endpoint in both the 8-value and the 5-value alpha
  mode, so the answer is again arithmetic. BC5 uses deliberately different endpoints for its two channels,
  which is what makes a swapped-block error visible rather than plausible.

  All five variants — RGBA8, BC1, BC3, BC4, BC5 — pass, built from **one** shader whose image edge comes
  from a push constant. That last part was forced by a mistake worth recording: the SPIR-V header is
  generated and shared, and when the compressed spike needed a 16-texel edge while the RGBA8 spike needed
  64, the header silently carried whichever was generated last. BC1 and BC3 reported PASS while their
  build had actually failed and stale binaries ran — and once the build error was fixed, the 16×16 image
  sampled at a quarter scale, so every block but the first decoded as block zero. Baking the size into
  the shader was the bug; a constant that belongs to the draw belongs in the draw.

  What remains unproven is narrow: **BC6H and BC7 decode**. They are left deliberately — hand-encoding
  BC7's partitions and P-bits is intricate enough that a mismatch would more likely mean the test was
  wrong than the driver was, and the RGBA8 and BC1/3/4/5 results already cover import, pitch, addressing,
  alpha and unflushed CPU writes. Mip selection on a multi-level imported image is the other gap.
- **`create` succeeded for ETC2, which supports nothing.** Image creation does not validate usage against
  format features: the feature bits said no and the import said no, and the create said nothing. Do not
  read "created" as "supported" anywhere in this table.
- **Error codes are not stable across the translation layer.** The refused ETC2 import came back `-2`
  native and `-1` under Wine. Branch on which calls succeed, not on the number a failure carries.

### The window into the card is 256 MB, and that is resizable BAR

The CPU can address **256 MiB of the 12 GB at a time**. Two consequences, in opposite directions.

**The primary route does not care.** A pool in host RAM imported by host pointer never goes through the
BAR: the card is handed the host pages, which is the whole design. Everything measured so far stands.

**The VRAM tier does.** Getting title data *into* card memory cannot be done by storing to a CPU
address beyond that window, so the cache is filled by copies or by a placed mapping — not by the
pointer writes that make the host side cheap. And the reason the inspirations insist on resizable BAR is
now visible on our own hardware: without it, memory that stays in RAM is read by the card over PCIe,
and memory in the card is reachable by the CPU only through 256 MB at a time.

It also puts the two boundary rates in a different light. 1.39 GB/s out and 0.04 GB/s in were measured
across a 246 MB window; the link itself is worth roughly 25 GB/s at Gen4 ×16, so those figures are the
*window's*, not the bus's, and the inbound number that decides 23.4 versus 42.8 fps — since measured at 14.3 GB/s, settling it toward the upper end — was measured
again with the mapping pattern the design actually uses rather than assumed from a window-thrashing
access. It still needs a card allocation, so it waits with the rest of them.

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
| copying back | 20.1 ms, 0.89 MB | **0.06 ms of reading, not copying** | inbound measured at **14.3 GB/s** (`spike/host-write.c`: 256 MiB written by the card, read in place). The 0.04 GB/s was a BAR crossing, not a machine limit |
| | **60.4 ms** | **1.34 ms** | boundary traffic 115.5 MB/frame → 28.7 MB |

The categories nest, they do not add. The reference's emitter prints
`(<cpu> preparing: copies …, textures …; <gpu> on the GPU; <back>)` and its comment reads "Of the
preparing: title memory copies … and texture …" - so copies and textures are **inside** `preparing`.
Host serial work is therefore **82.4 ms**: preparing 62.3, of which copies and textures 40.3, plus
copying back 20.1. That converts to **12.1 fps against the 11.9 fps the log measured**, and
`spike/kind-table.py` now performs that conversion on every window as a guard - an earlier version of
this budget added the copies to `preparing` as well, reached 122.7 ms, and described a frame that
could not have run at the fps its own log reported.

With the copies and textures sampled where they lie, and readback carried by what the submission wrote
instead of by discovery, the submitting thread keeps **22.0 ms of preparing that was never a copy,
plus 1.3 ms** - **23.3 ms, or 42.8 fps, before the card's 22.6 ms, which overlaps.** The first time
the arithmetic clears the bar. It also moves the standing claim: **30 fps does not obviously need
`preparing` rewritten, because most of `preparing` was the copies** - 40.3 ms of its 62.3.

**That condition has now been tested, and it is met.** `spike/host-write.c` has the card write 256 MiB of
storage into imported host memory and times the CPU reading every byte of it back: **14.3 GB/s**, steady
across two passes and across both memory types that can carry a host pointer — 18.6 ms and 18.9 ms for 256
MiB, each time. Against the reference's **0.04 GB/s** that is roughly **350×**, and the reason is structural
rather than tuning: nothing crosses a BAR and nothing is copied, because the CPU reads the pages the card
wrote, where they are. At that rate the reference's 0.89 MB of readback is 0.06 ms of reading instead of
20.1 ms of copying, and the frame sits at the **42.8 fps** end of the range rather than the 23.4 end.

Two qualifications on a figure taken with this agent awake — both of which make it a floor, not a ceiling.
The loop being timed is the correctness compare, so it is read-dominated work rather than a pure copy; and
it is one thread on a machine whose memory controller is also serving this process's ~100 GB of resident
data. The equal rate across both memory types is explained rather than assumed too: the CPU's access goes
through **our own mapping** of those pages, which is always write-back cached — write-combined versus cached
in the memory type describes the **card's** view of them, not the CPU's, which is why the two runs agree to
within 2%.

So the range collapses, and what is left is what the range was covering for:

- the **22.0 ms of preparing that is not copies**, untouched by the pool and now the largest single
  thing in the frame, and unknown because the reference's log attributes only 17 of its 62 ms;
- the locality and texel counts that turn `resident` from a model with assumed inputs into a measured one.

Two things the table makes sharp rather than debatable:

- **Readback is the open one, not the settled one.** An older run of the reference (run 86, quoted in
  `victory-gpu/src/shadow.rs`) found what the card wrote by snapshotting every declared range and
  comparing it afterwards - 7,024 ranges a frame and 375 MB compared, "51 ms of snapshots and 35 ms of
  comparing, one thread, bound by one core's memory speed" - and a later run spent 26 ms comparing to
  copy 1.0 MB back. In the build we measured, `VICTORY_WIDE_BACK` has since spread that over threads
  and the frame line reports **`comparing 0 MB` and `waiting for the card 0 ms` on every frame**, so
  the 20.3 ms is the copy itself: **0.90 MB at 0.04 GB/s**, against 1.39 GB/s going the other way. Our
  layer will not compare either, since it builds the submission and knows what it wrote - but that
  removes the comparing, which this build already did, and not the 44 MB/s. **Why inbound is a
  thirtieth of outbound is unexplained, needs a card allocation to measure, and decides whether the
  frame is 23.4 or 42.8 fps.**
- **Promotion only pays when writes are rare, exactly as the cost model insists.** At 25% promoted,
  a refresh every 30 frames costs 1.34 ms a frame; the same promotion with those resources rewritten
  *every* frame costs 21.3 ms, and at 50% promoted 41.9 ms. The budget table and `crates/resident`
  agree from opposite directions: the danger is not copying, it is copying something that changed.

### What an import costs, measured, which settles the shape of the pool

`spike/import-scale.c` hands the driver host memory of increasing size and records whether the bind worked,
what the card's own used-memory counter moved by, and how long it took. Run 2026-12-01, driver 620.73.04,
**agent awake, so these are upper bounds and they are noisy** — the 4 GiB row came out at 186 ms on one run
and 534 ms on another, a factor of nearly three, which is what contention does to a number like this.

| imported | import time | card used | per MiB |
|---|---|---|---|
| 16 MiB | 0.3 ms | 0 MiB | 21 µs |
| 64 MiB | 9.6 ms | 1 MiB | 149 µs |
| 256 MiB | 18.1 ms | 1 MiB | 71 µs |
| 1 GiB | 69.6 ms | 4 MiB | 68 µs |
| 2 GiB | 142.7 ms | 8 MiB | 70 µs |
| 4 GiB | 186–534 ms | 16 MiB | 45–130 µs |
| **8 GiB** | **1000 ms** | **33 MiB** | 122 µs |

**Two things it settles.**

**The pool can be one import.** The title's memory is 7,776 MiB, and 8 GiB imports fine on this driver in a
single `vkAllocateMemory` with a host pointer. Nothing about the mechanism forces the pool into pieces, so
the split-and-rejoin machinery stays unwritten.

**An import does not mirror anything into VRAM, at any size.** The card's counter rises by about **0.4 % of
what is imported** — 33 MiB for 8 GiB — which is page-table bookkeeping, not a copy, and is the same
non-mirroring that 16 MiB and 64 MiB showed earlier as a flat 45 MiB. A pool-wide import costs roughly
30 MiB of a 12,227 MiB card.

**The number to hold on to is ~0.1 ms per MiB** — order 10 GB/s of driver work to map host pages, with a
2–3× spread under load. It matters because of the risk above: this title refreshes one 174 MiB view about
20 times a frame, and **a 174 MiB re-import is 12–26 ms**, so twenty of them is a frame budget spent
entirely inside the driver. The trade the other project made — 1 GB re-imported, card idle a second — is
exactly this rate, and it is now measured here rather than assumed.

**Why we still do not pay it.** The re-import is only needed if the thing the import points at stops being
what it described, and neither of this title's two operations does that to our pool:

- A **protection change** alters the permissions on *our* mapping. The driver pinned the pages at bind time;
  the GPU reads pages, not permissions. Nothing about the range the import covers changes.
- A **free** inside the pool returns memory to our allocator, not to the operating system. The mapping stays,
  the pages stay, the import still describes them.

So the 20 refreshes cost us nothing by design — and note the order of the argument, which is the right way
round: the design choice stands because a cost was measured and found not to apply, not because it was
convenient to assume so.

**That assumption is now measured, and it held at the harsher of the two settings.** The same host memory
that a shader is sampling from had its CPU access taken away after the bind — first `PAGE_READONLY`, then
`PAGE_NOACCESS`, in separate runs, each rendering and reading back again against the expected pattern:

```
ok    after a CPU rewrite, with no flush and no copy, the next frame showed the new texels
ok    host pages readonly to the CPU, and the card still read the same texels
ok    host pages noaccess to the CPU, and the card still read the same texels
```

Three things follow, and they are the load-bearing ones:

- **The GPU does not consult the CPU's page tables after a bind.** The driver pinned the pages then, and it
  reads pages. So **write-watch and the pool can share memory**: write-protecting a 2 MiB page to learn who
  wrote it does not take that page away from a shader sampling it, which is the single interaction that the
  fault path and the pool were assumed to survive without evidence.
- **Nothing is being read back through our mapping at draw time.** If the driver were doing CPU-side reads
  through the host pointer to feed the card, a `PAGE_NOACCESS` range would have failed the frame or returned
  stale data. It did neither. This is the no-hidden-copy result again, arrived at from the opposite direction.
- **The remaining invalidation is the one that is real.** Removing *access* changes nothing; removing the
  *mapping* is what an import cannot survive. So the teardown rule the pool needs is narrow — drop the
  import when pages are about to go away — and protection is not on that list at all.

Two honest bounds on it. The runs are under Wine and winevulkan, where a guest address is the host address;
the pinning is done by the same kernel and driver either way, but the native case has not been run and
should be, since the placement decision is still open. And this covers a `SAMPLED` image read by a shader;
a storage write from a shader into imported host memory is a different access path and is not covered by it.

`spike/host-sample.c` carries the check, with the protection to strip taken from `argv` so each run changes
one thing and the default run is the original four checks unchanged.

### The card can write into the CPU's memory, so readback is not a copy

Everything proven about host imports up to now ran one way: CPU writes, card reads. That covers textures.
The other half was the last real copy in the design — **readback**, the `copying back` line at 20.1 ms a
frame in the reference log, inbound at **0.04 GB/s** on this box — and it had never been tested, because
testing it means a shader writing to memory the driver does not own, which is exactly what the Vulkan
specification is warm about and precise about not at all.

`spike/host-write.c` binds a storage buffer over imported host memory, dispatches a compute shader that
stamps predictable values, waits for idle, and asks the CPU what it sees. Run 2026-12-01, driver 620.73.04,
native:

```
note  types that can carry a host pointer: 2 host-visible write-combined  3 host-visible cached
ok    memory type 3 can carry the pointer: host-visible host-coherent host-cached
ok    16777216 bytes of the CPU's memory imported as a VkDeviceMemory
ok    storage buffer bound over it (alignment 16, size 16777216)
ok    pass 0: after idle, with nothing flushed or copied, the CPU read what the shader wrote, all 4194304 words
ok    pass 1: after idle, with nothing flushed or copied, the CPU read what the shader wrote, all 4194304 words
```

**It works, and the direction that was missing is the expensive one.** Two dispatches with different seeds,
so a mechanism that landed once and then served stale bytes would fail the second. At **16 MiB rather than
16 KiB**, so the result is not the CPU's cache showing it a write that never reached DRAM. And on **both**
types that can carry a host pointer — the write-combined one and the **cached** one, which is the point: a
coherent *cached* mapping is where a CPU read belongs, at 25–28 GB/s rather than through a write-combined
window. The candidate types are printed rather than picked silently, because the choice between those two is
the whole difference in speed.

**What that does to the budget.** Inbound traffic stops being a transfer. The reference reads the card's
output back by copying it across a 256 MiB BAR, which is why its inbound figure is 0.04 GB/s — that is a
property of the path chosen, not of the machine. If a shader writes the result somewhere the CPU already
owns, there is no inbound copy to be slow and no BAR window to cross, and the `copying back` line is not
reduced but **removed**. With the sampling result on the way out, the pool is bidirectional: the CPU writes
and the card reads; the card writes and the CPU reads; neither direction passes through a copy, a flush, or
an invalidate.

**What is not proven, as precisely as what is.** The first result was a *compute* shader and a *storage
buffer*. An image is the shape a rendered readback takes, and an image brings three things a buffer does not:
a tiling the driver chooses, a row stride it may pad, and a layout the descriptor carries — any one of which
could be why the trick survives on a buffer and not on a frame. **`spike/host-write-image.c` tested that and
it survives**: a 512x512 `R32_UINT` image, `LINEAR`, `GENERAL` initial layout so no transition is done, bound
over imported host memory and written by a shader, with `rowPitch 2048` — exactly width×4, no padding — read
back texel-exact on both passes, **native and under Wine**. `R32_UINT` rather than a UNORM format so a written
uint is a read uint with no rounding in between, and a mismatch indicts the mechanism rather than the format
conversion.

**And then the whole loop was run.** `spike/host-frame.c` does what the layer does every frame, in
miniature: **one host allocation imported once as one `VkDeviceMemory`, holding two resources at different
offsets** — the pool, in two lines — with the CPU writing a pattern into the first, a **fragment shader**
sampling it and storing a derived value into the second, and the CPU reading the second back and checking
every texel. Three frames, each with a different pattern:

```
ok    two resources in it: source at 0, result at 262144 (rowPitch 1024 and 1024, alignment 32 and 32)
ok    pipeline built: one triangle, sampling host memory, storing to host memory
ok    frame 0: the CPU wrote 65536 texels … every one of them was right
ok    frame 1: …
ok    frame 2: …
PROVEN  one import, two resources, three frames, both directions, no copy, no flush, no transition
```

Native and under Wine, same source. The value written includes the **frame number**, so a result computed
from the previous frame's bytes fails the check rather than looking plausible — which is the only way a
single-frame test can pass and a frame loop still be wrong. Both images are `LINEAR` with `GENERAL` initial
layout and **no transition is recorded anywhere in the file**, so a host-backed resource needs none: one
fewer thing the title's command list has to be translated into. The render pass has **no attachments at
all** — the frame's output is memory the CPU owns, so there is nothing to resolve, transition or store. **The Wine case has since been run and holds** (below). The CPU read happens
after the queue is idle, so coherence is proven and concurrency is not: reading while the card is still
writing is a hazard that needs ordinary pipelining to order it — a barrier or an event, cheap, not a copy.
And the two directions were proven in separate programs, never interleaved in one loop.

**The same binary under winevulkan, and it holds at the setting the design wants.** Built with mingw and run
in the private prefix, unchanged source: the import, the bind, and both passes, at **16 MiB on the cached
type** as well as the default one.

```
note  types that can carry a host pointer: 2 host-visible write-combined  3 host-visible cached
ok    16777216 bytes of the CPU's memory imported as a VkDeviceMemory
ok    pass 1: after idle, with nothing flushed or copied, the CPU read what the shader wrote, all 4194304 words
PROVEN
```

That matters for a decision that has been open for weeks and could not be argued to conclusion: **the
readback path does not force the layer to be native.** Wine had already been shown to carry the outbound
direction — a shader sampling imported host memory, pixel-exact — and inbound was the case where it might
have differed, because a write has to reach memory the guest believes it owns and winevulkan sits in between.
It reaches it. So placement can be weighed on what it actually turns on — `map_memory_placed` for the
pool's addresses, dma-buf, the fault path, and the `AT_SECURE` consequence of `setcap` — rather than on a
fear that the copies come back if the layer is not in the process.

Which is not the same as saying the choice is made. It says one of the arguments against Wine is gone, and
names what the remaining ones are.

### Two lessons from getting that test to run, because they will recur

**A NULL instance answers five commands and no others** — `vkGetInstanceProcAddr`, `vkCreateInstance`, and
the three `vkEnumerateInstance*` entry points. Everything else comes back null, and calling null is a
segfault rather than an error code. `spike/host-write.c` fell into that trap three times
(`vkDestroyInstance`, `vkEnumeratePhysicalDevices`, `vkCreateDevice`) because the lookup is written once per
call site and every site looks like the last one. In the layer, entry points are resolved once into a table,
which is the only reason this bug class cannot exist there.

**A spike must be unbuffered.** The crash printed nothing at all: stdout into a pipe is fully buffered and a
segfault skips the flush, so the run reported nothing and the only evidence was a signal number. Adding
`setvbuf(stdout, NULL, _IONBF, 0)` at the top, with stderr progress markers while localising, turned an
undiagnosable crash into a two-line answer. Every spike here should start that way.


### What importing someone else's memory does to them, and why we can answer it

An import is not a passive view. Two consequences of it are recorded in the audit of the working layer, and
neither appears in our notes until now, which is worth more than the agreement on increments:

- **Pages an import holds cannot be freed or protected by their owner.** The audit's own route table lists
  it against the in-place route without qualification: the title cannot free or protect them, and the
  failure it produces is `ERROR_INVALID_PARAMETER` (87) — a generic rejection, arriving far from the call
  that caused it.
- **A protection change inside an import splits it.** Issue 1905 of the other project: one import covers
  one committed run, a protection change lands inside it, and the range must be re-imported — which cost
  that project roughly 1 GB re-imported with the card idle for a second. **And this title refreshes one
  174 MB view about 20 times a frame.** If each refresh were a protection change inside an import, the
  in-place design would trade 51 ms of copies for seconds of re-import, which is the opposite trade.

**Why we are not stuck the same way.** The audit states this as a property of the route, but it is a
property of *where the layer sits*. A console title does not change its memory's protection behind its own
back — it says so, through the API it is built against. Of the thirteen names this title imports from the
memory module, two are the ones that matter here: `XMemFree` (with `XMemFreeDefault` and
`XMemFreePhysicalPages`), and `XMemMapPhysicalPages`, which is the call that *sets* protection on console
physical pages. **We already export both.** So the layer sees every free and every protection change on
console memory before the operating system does, in a call where it can tear the import down first and
re-make it lazily afterwards, on the next sample rather than in the title's call.

That is the whole answer, and it is only available because this is a console title rather than a PC one —
the same interception that makes the pool possible makes it safe. It has one condition to verify rather than
assume: that the title actually uses those calls for the ranges we import, and does not reach for raw
`VirtualProtect`. Every `XMem*` call is logged, so the first ordinary launch says whether the ranges match;
if a range we imported is protected by a route we do not see, that shows up as the title's own call failing
with 87, which is the failure mode above, and we would know what it means.

**Two numbers from the same audit that change the cache policy, not just the prose:**

- The title's own code touches **2.5 to 5.5 %** of declared pages a frame — about 65 of 1,900 — with more
  writes than reads, and three code sites account for half of them. The *layer's* reads touch **30 to 44 %**,
  almost all through `copy_mapped`. So the thing making pages hot is the layer copying, not the title
  writing: a policy tuned on "which pages does the title touch" would tune the wrong actor, and the fix is
  the copy's absence rather than a better guess about it.
- A census of the other title found about **96 % of the card's stores overwritten before any CPU read them**.
  Readback is therefore waste by default, and our readback-on-demand should stay closed unless the title's
  code actually reads — which is the 2.5 to 5.5 % above, not the 96 %. The granularity waste goes the same
  way: that layer fetches 98 MB to put 16 MB, because a landing piece is 64 KiB whatever the write was;
  sampling in place has no piece to round up.


### What the short runs on disk do and do not say

`/Data/Scarlet/kai/logs/` holds 43 runs from 2026-11-26 and 27, all **before the driver change to
620.73.04** (they record 615.78.08), and all of them smoke tests rather than play sessions: 210 frame
lines in total, most runs a few seconds at a menu. The play log the per-kind table above came from is
still not on disk.

What they establish, because it bounds the problem:

- **At a menu the reference layer sits at the 30 fps cap with `preparing` at 0.5–1.1 ms** (median frame
  33.3 ms, 4–28 draws). There is no fixed 60 ms floor in the layer. Everything bad is scene-driven
  traffic, so the work is to remove traffic, not to shave a constant.
- **In the frames that did real work** — the only three with 50+ draws, all cold — `copies + textures`
  was **78–80% of `preparing`**, against the 65% (40.3 of 62.3) the busy-window table records. The two
  agree in direction from independent data: most of `preparing` is the traffic the pool deletes.
- Runs at 0.1 fps with thousands of ms a frame are **shader compilation**, and the log says so:
  "dropped 2,603 without a host pipeline (735 being made)". A cold run is not a measurement of anything
  except the compiler.

Anyone re-deriving the per-kind table needs one fresh play session; nothing on disk can substitute.


### What a linear image costs, measured, and why it gets exactly one mip

`GetResourceAllocationInfo` is a slot the layer refuses, and refusing it is not neutral: the title calls it to
decide how big to make an allocation. The refusal was honest — answering needs a footprint rule, and a rule
recalled from how tiled console layouts work would be wrong in a way only a corrupted texture reveals. But a
`LINEAR` footprint is something the **driver can be asked about directly**: `spike/linear-footprint.c` created
ten formats across ten shapes and read `vkGetImageMemoryRequirements` and `vkGetImageSubresourceLayout` without
binding anything. Two lines, and every measurement matched them:

```
rowPitch = align32( ceil(width / blockW) * blockBytes )
size     = rowPitch * ceil(height / blockH)
```

Rows count **blocks**, not texels — skipping that is a 16x error on the pitch of every BC texture — and the row
is then padded to 32 bytes, which is what 129 texels of `rgba8` showed (516 → 544) and what a power-of-two
width hides. The pad is a *minimum* as well as a rounding: a 1x1 image of anything, `r8` or BC3, costs 32
bytes. That is the tail of a mip chain, a few hundred bytes a `width × height × bpp` estimate does not predict.
`xg::linear_footprint` and `xg::linear_chain` carry the rule, with the measured numbers as their test vectors
rather than recomputed expectations.

**A `LINEAR` image may have exactly one mip level.** `mipLevels = 2` is `VK_ERROR_FORMAT_NOT_SUPPORTED` for
every format tried, under initial layouts `GENERAL`, `UNDEFINED` and `SHADER_READ_ONLY_OPTIMAL` alike, so it is
the mip count and not the state we asked for; the control that makes the finding mean something is that the
same call with `OPTIMAL` tiling accepts seven levels. Two consequences, both already designed around. A chain
is **several images at successive offsets** in one import — which is what `linear_chain` lays out, and what
makes the pool's one-import-many-resources shape not a flourish but a requirement.

**And the shader can be made to choose between them.** `spike/host-lod.c` puts three levels (64, 32, 16 texels
a side) into one import and indexes them from the fragment stage with a **per-fragment** index —
`levels[nonuniformEXT(level)]`, the hard case, not a push constant read under uniform control flow — writing
the result into a fourth host-backed image the CPU then checks. Every output texel came from the level its own
coordinate asked for, on three draws that each asked differently, **native and under Wine**:

```
ok    levels inside one import: 64x64@0(pitch 256) 32x32@65536(pitch 128) 16x16@98304(pitch 64)
ok    base 0: every one of 4096 output texels came from the level its own x asked for
PROVEN  three linear images in one import are a mip chain a shader can choose between, per fragment
```

**Where that leaves the design, stated exactly.** The *memory* is capable: a chain of host-backed levels is a
workable thing, so a mip-mapped texture need not be exiled to VRAM on memory grounds. What is not settled is
**semantics**: a title's shader writes `texture(t, uv)` and lets hardware pick the level of a *real* chain, and
there is no real chain here to pick from. Serving it means the layer's shader compiler lowering implicit LOD
into an image-array index plus a computed blend of two levels — which the spike shows the runtime can execute,
not that the compiler will produce. Until that lowering exists, the residency rule's answer stands for
mip-mapped sampled textures: they are VRAM material. The finding changes the *reason* — not because host memory
cannot hold a chain, but because nothing yet translates the question into one.

The layer answers with the linear sum, smaller than the driver's own tiled answer for the same texture (21504
against 23552 for a 64x64 `rgba8` chain). Deliberate: we are describing memory the CPU can walk, and paying for
a tiling we cannot read would be paying twice.


## Getting the watch: one capability, and the order it has to be taken in

The write-watch needs `userfaultfd`, and `vm.unprivileged_userfaultfd` is `0` here, so an ordinary process is
refused. The gate is not only the sysctl: the kernel also lets a holder of **`CAP_SYS_PTRACE`** open the
descriptor. Measured on this machine — `cargo build --offline --example who-watches -p watch`, then
`sudo setcap cap_sys_ptrace+ep` on the built binary (logged in `SUDO.md`; removed again afterwards) — taking the
capability on our own binary works and the sysctl stays hardened.

**Then it fails one step later, for a reason nobody would guess.** A binary loaded with file capabilities is
`secureexec`, which makes the process **non-dumpable**, which takes `/proc/self/pagemap` away — and the scan
reads pagemap to see the write-protect bit. The two halves of the mechanism refuse each other:

```
without cap_sys_ptrace : open userfaultfd  REFUSED (EPERM)      pagemap  ok
with cap_sys_ptrace    : open userfaultfd  ok                    pagemap  REFUSED (EACCES)
```

The fix is an order, not a permission: **open the user fault descriptor first, while the capability is live,
then `prctl(PR_SET_DUMPABLE, 1)`, then open the pagemap.** The descriptor is already ours and does not ask for
the capability again. `watch::scan::Scan::new` does exactly this and says so at the line where it happens.

The cost is stated rather than skipped: a dumpable process holding a capability can be **ptraced by its own
user**. For a layer whose threat model is a game and its own launcher that is the trade being made; a shipped
product would weigh it differently, and the alternative — the sysctl — is a system-wide weakening instead of a
per-binary one.

Two operational facts worth knowing before anyone spends an afternoon on this:

- **A rebuild clears file capabilities.** `cargo build` writes a new inode, so the `setcap` has to be re-applied
  after every build. That is why the ordinary test run is unprivileged and why the tests assert both modes:
  watched reports what the scan saw, unwatched reports declared writes and prints `watch NONE`.
- With the capability applied, the host suite passes with the watch **on** — including the test that a write
  before a bind is seen by that frame, which cannot pass without a real scan. The probe prints the whole chain
  and ends with the question the design asks:

```
open userfaultfd (WP, async)       ok
open /proc/self/pagemap            ok
UFFDIO_REGISTER + arm the range    ok
write one page, then take()        1 dirty range(s) at +6 MiB (huge page 3)
```

## What the live watch costs, and what it costs the huge pages

Two runs of `host/examples/frames`, differing in one thing — whether the binary carries `cap_sys_ptrace`, and
therefore whether the scan is live. The shape is the reference's: 256 resources, a fifth of them bound each
frame, and the CPU rewriting **112 MiB every frame**, which is the ~115 MB a frame the copy table puts through
the host. Agent awake, so treat the times as a floor.

| | watch off | watch live |
|---|---|---|
| host bookkeeping per frame | 1.1 µs median, 4.0 µs worst | **65–110 µs median, 78–231 µs worst** |
| share of a 33.3 ms frame | 0.00% | **0.20–0.33% median, 0.23–0.69% worst** |
| huge pages in place in the pool | 112 MB of 1024 MB | **0 MB** |

Two watched runs of the same build are reported rather than the better one, because they differed by that much:
65 µs median on a quiet machine, 110 µs with the agent doing other work. The cost is affordable either way: at the
reference's own traffic our per-frame host bookkeeping is **two to three tenths of one percent** of the frame
budget, against the reference's 62,000 µs of `preparing`. That is the number the design needs to be
able to say, and it says it.

**The second row is the finding, and it is not a cost we chose.** Registering the pool for write-protect
`UFFDIO_WRITEPROTECT` leaves the kernel with **no transparent huge pages in the range at all** — 112 MB became 0
MB with the only change being the watch. uffd-wp on anonymous memory installs protection per 4 KiB page, which
means breaking any huge page it finds and preventing new ones. So the sentence "we watch in 2 MiB pages" is
about how *we reason and report*, while the kernel's actual protection granularity under the watch is 4 KiB:

- the fault-economics numbers measured at 2 MiB (4 µs a page, 58 faults for the title's real traffic) are the
  **unwatched-page-granularity** story and do not automatically carry over;
- the card sampling the pool loses the TLB reach huge pages would have given it.

The way through is a pool the kernel already hands out in huge pages — `MAP_HUGETLB`, where uffd-wp operates at
huge-page granularity rather than by splitting them — which needs `nr_hugepages` reserved, so it is a privileged
setup step and the next experiment after this one. What must not happen is shipping the current arrangement and
describing it as huge-page watching.

The run also shows the credit behaving as specified rather than flatteringly: of 6 720 MiB written across the
run, **70 MiB was credited as never copied**, because the 22 resources the card binds every frame are written
every frame and residency **promotes** them into the VRAM cache after its hysteresis — and a promoted resource's
writes genuinely do cross the link, so they stop earning credit. Worth noting for whoever argues with the
placement later: that decision sits directly on the measured **1.39 GB/s** outbound copy rate, which is exactly
what changes when resizable BAR is switched on.

### The watch over a hugetlb pool: it works, and the reporting is really 2 MiB

The follow-up ran the same day (`watch/examples/hugetlb-watch`; reservation and capability applied for the run
and given back afterwards, logged in `SUDO.md`): reserve `vm.nr_hugepages=256`, map 64 MiB with `MAP_HUGETLB`,
register it with the same `Scan::new` at a 2 MiB page, write three pages, `take()`.

| | before the watch | while watched | after three writes |
|---|---|---|---|
| `KernelPageSize` | 2048 kB | 2048 kB | 2048 kB |
| `Private_Hugetlb` | 0 kB | 4 096 kB | 8 192 kB |
| what `take()` reported | — | — | **3 ranges, each 2 097 152 bytes, at exactly the pages written** |

So the answer is that the split-the-page problem belongs to **transparent** huge pages specifically. A pool taken
from the reserved hugetlb pool keeps its 2 MiB mapping under `UFFDIO_WRITEPROTECT`, and the watch reports one
range per huge page — the granularity the fault-economics numbers were measured at, rather than a story about it.

Three costs, so nobody adopts this without them:

- **The pages have to be reserved before the run**, which is a privileged setup step: a 10 GiB pool is 5 120
  pages pinned out of the machine, not reclaimable, and a large reservation on a box that already has most of
  its RAM spoken for can fail or fragment. This is a launcher-installation decision, not a runtime one.
- **`Rss` reads `0 kB` for a fully resident hugetlb mapping** on this kernel — the accounting lives in
  `Private_Hugetlb`. Anything monitoring the pool by RSS would believe it empty. (Discovered here because the
  first version of this experiment read the wrong field name and reported nothing at all.)
  `Pool::huge_bytes_in_place()` now sums `AnonHugePages`, `Private_Hugetlb` and `Shared_Hugetlb`, and
  `reserved_pages_are_counted_as_huge_pages_by_the_kernel` pins it: with a reservation, touching two of four
  huge pages moves the kernel's count by exactly `2 * HUGE`, which the old `AnonHugePages`-only reading reported
  as zero.
- The reservation is not ours to grant, so the pool asks rather than assumes: `MapHint::hugetlb` maps with
  `MAP_HUGETLB`, and when the kernel refuses — no reservation, or too fragmented — the pool says so on stderr
  once and maps anonymous memory instead, recording the difference in `Pool::backing()` as `Backing::Hugetlb` or
  `Backing::AnonThp`. Refusing to start would make the layer unusable on a box nobody finished installing;
  starting quietly on 4 KB pages would make it slow where nobody was looking. The label is reported because
  residency and the watch need to know which world they are in, not which one was wished for.

## Limits, stated honestly

- **Our unified memory is unified in address space, not in access speed.** The console's GPU reads its
  own RAM without the 16× cliff. A design that treats the pool as if it were VRAM finds it on the
  first random-access texture.
- The scatter measurement is a full permutation, harsher than real sampling, which has screen-space
  coherence. A real title sits between 2.4× and 16×, so **locality has to be estimated per resource
  kind from real traffic**, not assumed.
- Reference frame, **a distribution now, not one window**. The reference layer writes a per-frame line
  (`fps, ms/frame (N preparing: copies A ms B MB, textures C ms D MB; E on the GPU; F copying back G MB)`)
  and the title's own play logs are on this machine, under
  `C:\users\kaida\AppData\Local\victory\logs\` (Linux: `/Data/Scarlet/prefix/drive_c/…`) — the two
  richest are `victory-nvidia-play-20261129-220932-352.log` and `…-20261130-123338-352.log`, 716 parsed
  frames, each log naming driver 620.73.0 in its own header, so these are post-2026-11-29 baselines:

  | | p10 | median | p90 |
  |---|---|---|---|
  | fps | 10.9 | **13.9** | 18.5 |
  | ms/frame | 54.0 | 71.8 | 91.6 |
  | preparing | 35.2 | 52.1 | 65.6 |
  | copies out | 15.3 | 26.6 | 39.0 |
  | on the card | 0.5 | **3.4** | 7.7 |
  | copying back | 11.7 | 18.8 | 23.2 |

  **The named parts sum to `preparing` per line** (mean difference 1.6 ms over 716 lines), so copies are
  *inside* it and not additional to it — which is the arithmetic error this section used to make. Deleting
  every copy leaves a median **25.2 ms frame, about 40 fps**, and **87% of logged frames would clear 30
  fps** (the p90 frame lands at 28). What is left outside copies is a median **19.3 ms** of title and
  present work, which our own translation must not add to. The bar is a **copy-deletion** problem, not a
  `preparing` problem. The line this replaces — "deleting every copy reaches 19–20 fps; 30 fps needs
  `preparing` as well" — came from adding nested categories twice, and stays withdrawn; the single busy
  window quoted before this (11.9 fps, 22.8 ms on the card) is the tail of the distribution, not its shape.
- **One caveat on that distribution, and it matters for acceptance.** Those runs had DLSS quality
  upscaling on (`VICTORY_DLSS=1`, frame generation off), so "3.4 ms on the card" is a card rendering below
  display resolution. Acceptance is 30 fps *as rendered, not frame-generated*, with Series S visual parity:
  upscaling is not generation, but the card headroom in the table above is not available at full internal
  resolution, and nothing here says what it costs. The copy arithmetic stands either way — copies do not
  get smaller by rendering fewer pixels.

## The copies, by kind, from the same logs

The frame line names three kinds of host traffic, and they are not the same problem. Medians over the 716
frames of the two logs above:

| kind | ms | MB | effective rate | share of the 71.8 ms frame |
|---|---|---|---|---|
| buffer copies out | **26.6** | 48.6 | 1.79 GB/s | **37.0%** |
| texture uploads | 3.8 | 28.2 | 7.17 GB/s | 5.4% |
| copying back | **18.8** | 1.0 | 0.05 GB/s | **26.2%** |

Deleting them one at a time, from the same medians: buffer copies alone → 22.1 fps; readback alone → 18.9;
texture uploads alone → 14.7; all three → **37.8 fps**. So the copy problem is *two* problems worth 26 ms and
19 ms, and a third worth 4 ms that we have spent effort on because textures are what a memory design naturally
thinks about.

**What each row actually is.**

- **Buffer copies out, 1.79 GB/s.** That is the BAR-bound class: outbound through the 256 MiB window was
  measured at 1.39 GB/s with ReBAR off. 48.6 MB per frame of CPU-written buffers — constants, vertex streams,
  indirect args — pushed through a 256 MiB aperture is the largest single item in the frame, and it is exactly
  what `spike/host-frame.c` deletes: the card reads the CPU's buffer, no copy, no flush.
- **Texture uploads, 7.17 GB/s.** Most of the bytes (28.2 MB) and almost none of the time. Host-sampled
  textures are still right — they remove 28 MB of traffic and the VRAM they would occupy — but the frame is not
  waiting on them, and a plan that reaches for texture streaming first spends its effort on 5% of the frame.
- **Copying back, 0.05 GB/s, which is not a bandwidth figure at all.** One megabyte in 18.8 ms is no memory
  rate this machine has; the reference's own relay line says so: *"that thread waited 8.3 ms for the card with
  nothing to land … (the frame line's 'copying back' is its time)"*. It is a thread's wait on a flight, priced
  as a copy. Our design removes the thing waited for — the card writes into host memory outright
  (`spike/host-write-image.c`), so there is no landing, no relay and no wait — which is why this row is worth
  attacking even though its bytes are negligible.

**One honest qualifier on the first row.** The reference's `VICTORY_COPIES_IN_PLACE` line shows it reading a
median 7 constants in place and handling 21.6 KB of 72.4 KB of copies in place per frame — a trickle next to
48.6 MB. So the 26.6 ms is the *un-optimised* bulk, not the residue after trying in-place reads; nobody has
yet measured how much of it the title tolerates being read where it lies. That is our log's first job once we
render, and it needs a finer split than these three names: "buffer copies" lumps constants, vertex streams,
meshlets and streaming uploads into one number, and they have different lives.

## The vertex path over host memory, proven

The big row in the table above is buffer copies, and buffers are not images: vertex fetch, index fetch and
constant reads are a different path through the hardware. `spike/host-buffer.c` closes that gap. One 64 MiB
host allocation, imported once, holding six resources at offsets — a 64x64 `R32_UINT` LINEAR output image, a
vertex buffer of 4096 x {float2, uint}, an index buffer shuffled so the walk order proves the index path, a
uniform buffer, a storage buffer of 4096 uint, and a 32 MiB scan buffer — and three frames in which the CPU
rewrites every one of them and does nothing else: no flush, no copy, no barrier, no transition. All 4096 pixels
match what C computed, **native and under Wine**. Points rather than triangles, and `flat` rather than
interpolated, so which vertex lands on which pixel is arithmetic instead of a question about the rasteriser.

**The number that matters:** reading a 32 MiB host-backed storage buffer straight through a compute dispatch
cost **1.82 ms best of 7 = 17.2 GiB/s** native, **2.44 ms = 12.8 GiB/s** under Wine, and 12.0–17.2 GiB/s across
runs. With this agent awake those are floors. The copy path they replace is **1.79 GB/s** — so the card consumes
CPU-written buffers somewhere between seven and ten times faster than the layer used to push them, which is what
turns "delete the copies" from a memory argument into a frame-time one.

**Three ways this spike is more correct than the ones before it**, all found by running it under
`VK_LAYER_KHRONOS_validation`, which the earlier spikes were not:

- A resource bound to imported host memory must declare it: `VkExternalMemoryImageCreateInfo` /
  `VkExternalMemoryBufferCreateInfo` with the host-allocation handle type (VUID-vkBindImageMemory-memory-02989,
  VUID-vkBindBufferMemory-memory-02985). `host-frame.c` and `host-write-image.c` skip this and NVIDIA let them;
  that is tolerated, not legal, and a driver that checked would break the design's foundation.
- `initialLayout` may not be `GENERAL` — only `UNDEFINED`, `PREINITIALIZED` or the newer
  `ZERO_INITIALIZED_EXT` (VUID-VkImageCreateInfo-initialLayout-00993). The transition to `GENERAL` belongs in a
  barrier, and now has one.
- `vkGetMemoryHostPointerPropertiesEXT` takes a **`VkDevice`**, not a physical device, so the memory type can
  only be chosen after the device exists.

**Two things the card taught rather than confirmed.** `std140` on a buffer with a scalar array pads each element
to a 16-byte stride, so `table[id]` read `table[4 * id]` against my CPU layout — `spirv-dis` showed
`ArrayStride 16`, the driver was right and my expectation was wrong; buffers want `std430`. And with a
positive-height viewport, `gl_FragCoord.y` came out mirrored against the way the points were placed: vertex
1216, computed at (0,0), wrote linear index 4032 = (0,63), and 3650 from (10,1) to (10,62). The spike now
follows the measured convention and says so where it does it.

Also measured: `minImportedHostPointerAlignment` is **4096 B** on this driver, not 2 MiB — the driver asks only
for page alignment of the pointer we hand it. Huge pages remain our own business (they are what keeps the watch
cheap), not an import requirement.

## What the host spikes were getting away with

`host-buffer.c` was written under `VK_LAYER_KHRONOS_validation` and the three spikes before it had not been. Running
the older ones under the layer turned up that their proofs rested on driver tolerance in five places. All four
spikes — `host-frame`, `host-write-image`, `host-lod`, `host-buffer` — now carry the fixes and are **clean under
validation apart from the object leaks a spike deliberately leaves at exit**, and all four still print PROVEN.

- **External handle types.** A resource bound to imported host memory must declare them
  (`VkExternalMemoryImageCreateInfo`, `VkExternalMemoryBufferCreateInfo`); VUID-vkBindImageMemory-memory-02989 and
  VUID-vkBindBufferMemory-memory-02985. NVIDIA accepted them missing.
- **Command pool flags.** Re-recording one command buffer per frame is an implicit reset, which the pool has to
  agree to (VUID-vkBeginCommandBuffer-commandBuffer-00050).
- **`fragmentStoresAndAtomics`.** Writing a storage image from the fragment stage is a *feature*; the driver built
  the pipelines without it (VUID-RuntimeSpirv-NonWritable-06340).
- **Descriptor indexing.** `host-lod`'s per-fragment choice between images declares
  `RuntimeDescriptorArray` and `SampledImageArrayNonUniformIndexing`. Neither was enabled. The mip-chain result is
  real, and it is now real *and* enabled.
- **`initialLayout`** may not be `GENERAL`.

**The last one has a consequence for the design, not just for the spikes.** The obvious replacement for `GENERAL`
is `PREINITIALIZED`, the layout whose whole purpose is "the bytes in here are already authored, keep them". For an
image over an imported handle that is **forbidden**: VUID-VkImageCreateInfo-pNext-01443 says that with a non-zero
external `handleType`, `initialLayout` must be `UNDEFINED` — and `UNDEFINED` is the spec's permission to treat the
contents as garbage. So:

> An image created over memory the title has already filled cannot promise, under the spec, to still hold what the
> title wrote.

On this driver the bytes survive — every spike depends on it and they pass. But the safe ordering, which the layer
should adopt rather than discover at first launch, is to create the image **at reservation time, before the title
has written to those pages**, so that no promise about pre-existing content is ever being made. That is exactly what
`CreateResourceAtAddress` threatens, since there the bytes are already there. Where the ordering cannot be honoured,
prefer a **buffer**: the rule above is about images, and the vertex-path spike shows the buffer path is the one that
carries the traffic anyway.

One open oddity, recorded rather than smoothed over: `host-buffer` **crashes inside the validation layer**
(deterministic, no message, still crashes with `object_lifetimes` and `gpuav` disabled), and it is the only spike
using a render pass with zero attachments. Its proof comes from the unvalidated run. Worth revisiting when we build
a real render pass, because a layer that dies under validation is a layer that cannot be developed with validation
on, and that is a tax on every later change.

## The pool's two granularities, and the number the title was promised

`crates/pool` places resources on **64 KiB** and watches memory in **2 MiB** pages, and the two numbers answer
to different authorities. The watch granule is ours: at 4 KiB, write-protecting a pool of several gigabytes is a
fault storm, and 2 MiB is what makes the fault count track the title's real traffic instead of its byte count.

The placement granule is **not** ours to choose. Device slot 25, `GetResourceAllocationInfo`, answers every
resource with an alignment, and a title uses that number twice over: it rounds each resource's size up to it and
it starts each resource on a multiple of it. A pool that places on something *finer* is not being conservative —
the title writes the size it was told, which runs past the small granule into whatever the pool placed next.
That is a corrupted texture with no error anywhere in the log. Placing on something **coarser** is fine, because
the title never starts a resource except on a multiple of the promise.

So the number is stated once, in `xg::DEFAULT_RESOURCE_ALIGNMENT`, in the crate that already owns what a
resource *is*:

- `crates/device` answers slot 25 with it;
- `pool::Resources::for_title(base, len, watch)` places on it, and is the constructor the host layer is meant to
  call — `Resources::new` remains the general form for experiments and carries the obligation in its doc;
- a pool test asserts the **behaviour** matches: reserve twice, and the second resource's base must sit exactly
  one promised alignment along.

Before this, both sides carried their own `64 << 10` literal and nothing connected them, which is the kind of
agreement that survives review and fails on screen.

## Open

1. **Scale and shape, not mechanism.** The memory mechanism is now demonstrated end to end —
   `spike/host-frame.c` runs one import, two resources inside it, three frames, CPU→fragment→storage→CPU,
   exact on every texel, native and under Wine, with no copy, flush or transition. What remains on this
   thread is whether it holds at the pool's scale (7.7 GiB of imports rather than 512 KiB) and for the
   formats the title really uses, both of which are first-launch questions rather than bench ones.
   And 14.3 GB/s was taken with this agent holding ~100 GB of the machine and its own GPU context, so it is
   a floor — a clean re-run belongs alongside the first measurement that matters.
2. **Locality per resource kind**, measured from the title's real access patterns rather than from a
   synthetic scramble.
3. **Texel counts per resource, plumbed through.** What the format costs is no longer unknown —
   `xg::format_info` gives bytes and block edge for a `DXGI_FORMAT`, and `xg::linear_allocation` turns a
   description into bytes — so `resident`'s assumed 4 bytes per texel is now a wire problem rather than a
   research one. It waits on item 4, the host layer that has a description in hand to pass along.
4. **The host layer above pool + gpu + watch**: answering the title's calls without reproducing
   `preparing`, and a per-frame attribution line in the ordinary log from the first commit that
   renders.
5. **A VRAM mapping that lies.** On another line's NVIDIA card, driver 615 with resizable BAR, a dma-buf
   mapping of VRAM showed the *wrong pages* past the first physically contiguous run — ~1.4 MiB into a
   16 MiB allocation — while `vkMapMemory`'s mapping was correct. System RAM was unaffected, which is
   why our host-pointer pools should be safe from it and a VRAM cache is not. Whether driver 620 still
   does this decides how much of the cache can be mapped at all; it needs a card allocation, so it waits
   with item 1.
6. **`CreateResourceAtAddress`, slot 133, is where the two halves meet.** The title asks the device for a
   resource *at an address it chose*, and `D3D12ConfigureVirtualMemoryX` has already told it that graphics
   addresses are its own CPU addresses. So the answer is a placement in the pool, and it is the one device
   method the memory design can serve better than an emulated console address space could. Refused today.
   Slots 78 to 81 — frame pacing — are where "steady 30 fps as rendered" is decided, and are refused today
   for the same reason: answering them with a promise rather than the frame's real timing is how a layer
   ends up frame-generating.
7. **Does the title honour a linear answer?** `crates/xg` answers `XGSuggestSwizzleMode` with linear
   for streamed assets and the card's modes for targets, and prints one line per distinct question —
   `xg: 1024x1024 dims 3 flags 0x0 -> linear (mode 0)`. Whether the title accepts that, or overrides it
   in its own description, is the difference between the upload copies being deletable and being ours
   to implement. It answers itself in the first ordinary log; the fallback is `XG_SWIZZLE=console`, and
   behind that, `XGCreateTextureComputer`, which is refused today rather than guessed at because a wrong
   layout does not fail, it draws scrambled geometry minutes later.
8. **Pipeline cost, which nothing here has measured yet.** On an RTX 4070 this title's pipelines take a
   median of 0.4 s and a p90 of 10 s across roughly 94,000 of them, and some 600 recompile in every
   process whatever the cache holds. A 30 fps target with that ahead of it needs a policy — a wait
   budget per frame, unready draws dropped rather than stalled on — settled before the first frame is
   timed, or the timing measures compilation.
9. **VRAM as a cache under pressure**: 12 GB of card against an 11.7 GB working set, with eviction
   that does not thrash the copies the model just argued for.
