# What we know

Facts, each with how it was learned, current as of the commit that touches it last. Where a number
is another project's it is named; where it is ours it says which log or which tool. Design direction
is not here — that is `docs/uma.md`, and the reasoning behind any of it is in the git log.

## The xmem contract, taken from two implementations that run this title

`Valhalla-xmem` and `foxhound` both export `xmem.dll`, so the shapes below come from code that works
rather than from a guess. They are what `crates/xmem` is built to answer.

- **Signatures**: `XMemAlloc(size: usize, attributes: u64) -> *mut c_void`, `XMemFree(address,
  attributes)`, `XMemAllocDefault` and `XMemFreeDefault` in the same shape,
  `XMemIsToolsMemAvailable() -> BOOL`, `XMemAllocatePhysicalPages(...)`,
  `XMemFreePhysicalPages(count: usize, pages: *const usize) -> BOOL`, `XMemMapPhysicalPages(...)`,
  `XMemMapPhysicalPagesScatter(...)`, `XMemVirtualAlloc(...)`,
  `XMemGetWorkingSetStatistics(which: u32, out: *mut WorkingSet) -> BOOL`, and
  `XMemTransferMemory(kind: u32, size: usize) -> BOOL`. Physical pages are 2 MiB throughout, which
  is the huge-page requirement arriving as an API rule.
- **`WorkingSet` is an ABI, not a struct we may reorder**: `title_limit`, `title_used`,
  `tools_limit`, `tools_used` (usize), `stack_used`, `physical_pages` (u32), `gpu_optimal_limit`,
  `gpu_optimal_used`, `tools_gpu_optimal_limit`, `tools_gpu_optimal_used` (usize), `kernel_pool_used`,
  `kernel_pool_limit` (u32) — 80 bytes, offsets pinned by a test. Newer titles pass other values in
  `which` and read the same leading fields.
- **`XMemGetWorkingSetStatistics` decides how the game looks.** A title budgets streaming, mip levels
  and level of detail from these two numbers. The inspiration line reports the *process* commit as
  `title_used`, and says what follows: 27 GB of use against a limit of 13.5, so the title believes
  itself far over budget and stops bringing in distant detail — which reads as a rendering bug and
  gets debugged as one. Ours answers from a ledger of the title's own allocations, never our
  process's, and puts **our card tier in the `gpu_optimal` fields**, so the title sees a
  console-shaped picture and its streaming decisions become feedback for our residency.
- **`XMemTransferMemory`'s real case is kind 0, title memory back to the system**, in whole 2 MiB
  pages, and it **lowers the limit the title is told** rather than raising our free RAM: a title that
  handed 4 GB back expects 4 GB less. Refusing a transfer that would push the limit under the
  current use is the safe answer; allowing one makes every later allocation fail.
- **"Bound and never touched by the CPU" is not a special case for us, and the reason is worth the
  detail.** VIctory-xmem added it as its own promotion class because its policy is heat-based: heat
  counts CPU writes, so card-only pages fell through it. Our `resident` model takes `bound` and
  `write_period` as inputs, and a resource never written has `write_period = INFINITY`, which makes
  the amortised refresh cost zero and lets the ordinary cost comparison decide - no new class, and no
  threshold to tune. What their work exposed was a defect of ours: `note_bound` resolved bindings
  through a map keyed by each resource's **base address**, while `note_written` walked the page table.
  A bind names a *view*, and views start wherever the title's allocator put them - `base + 0x1000`, a
  tile inside an atlas, an element offset - so the normal case marked nothing, and an entry nothing
  ever bound is the one input that guarantees `PoolDirect` with an infinite payback. Binding now
  walks the page table as writes do, and covers every resource a range spans.

### The two front doors of unified memory, and what comes in through them

Two slots in the device table are where the console's memory model actually enters the layer, and they
are not the same door. Both were read out of the reference's own table, so the slot numbers and offsets
are its numbers, which match ours.

**Slot 133, offset 0x428 — `CreateResourceAtAddress`.**

```c
HRESULT CreateResourceAtAddress(this, uint64_t address, const RESOURCE_DESC *desc,
                                uint32_t layout, const void *clear,
                                REFIID iid, void **out);
```

The title names an address it already owns and asks for a resource whose storage *is* that memory. The
reference does exactly that — `hand_out_at(desc, Backing::Address(address))` — and its comment is the
whole idea: *"GPU addresses are CPU addresses, so the resource is a view of that memory."* It validates
a null description and a zero address as bad arguments, hands out a default heap of kind 1 with no CPU
pages and no pool, and logs the address, dimension, width and layout.

For us this is not a view of arbitrary memory but a view of **the pool**, at the address the pool gave
the title, which is what makes it worth doing properly rather than refusing: `spike/host-sample.c`
showed a fragment shader sampling host-imported memory gets the right texels, and that a CPU rewrite
with nothing flushed in between is visible on the next submit. Both doors below can be served by an
imported image, in place.

**Slots 70 and 71, offsets 0x230 and 0x238 — `CreatePlacedSRV`, `CreatePlacedUAV`.**

The bigger door, and easy to miss because it never mentions a resource. The title streams a texture into
its own memory and then asks for a *view* at that address with a description, **without ever creating a
resource object** — the reference's own comment: *"Textures the title placed in its own memory and views
without a resource object (device 0x230, the title's streamed and interface textures), by address and
description: a resource at that address, made the first time a draw reads one."*

Two consequences worth designing around:

- **The resource is lazy.** The reference keeps `PLACED_TEXTURES`, a map keyed by `(address, description)`
  — the description as fourteen `u32`s — and materialises the resource only when a draw first reads it.
  A title that streams textures and never draws them costs nothing, and one that re-uses an address with
  a different description gets a different entry. Keying on the address alone would be wrong.
- **The description is the only metadata.** There is no object to ask, so the layer must interpret the
  description — dimension, width, height, depth, mip count, format, layout — and the layout field is what
  decides whether a linear image over host memory is even legal for that format. Block-compressed formats
  with linear tiling are the case to find early, because they are the case where "sample it in place" may
  have to fall back to a copy, and the per-kind table should say so per kind rather than discover it in
  the first play session.

**The signature, now read** — and it is not the shape the slot number suggests:

```c
void CreatePlacedSRV(this, const uint32_t resource[14], const uint32_t view[16], uint64_t handle);
void CreatePlacedUAV(this, const uint32_t resource[14], const uint32_t view[16], uint64_t handle);
```

Three consequences, none visible from the table:

- **There is no return value.** A refusal cannot be expressed, so this is not somewhere the layer can
  export the name and decline the work the way `crates/xcrd` and the root-signature deserializer are
  declined. Either the view ends up right or it is silently wrong, and wrong arrives as a misdrawn frame
  with no error to follow. The cheapest door in the table carries the highest bar.
- **The 14 words are the `RESOURCE_DESC` itself** — 56 bytes, the structure slot 133 takes by pointer — so
  the two front doors are one implementation problem: one description decoder serves
  `CreateResourceAtAddress`, `CreatePlacedSRV` and `CreatePlacedUAV`. Word 0 is the dimension tag, and a
  buffer is the case that is not a texture.
- **The result lands in a descriptor handle**, a `u64`, with the words **kept raw** and interpreted at draw
  time (`View::Placed(is_uav, resource_words, view_words)` in the reference). Decoding late takes the cost
  off the streaming path and puts it on a frame that caches the answer anyway. Worth copying.

And one thing the reference has to do here that our design does not: a placed view can **start at a mip
level other than zero**, and because the reference copies a placed texture into a host resource, that copy
can lack a level a later view asks for. Its answer is machinery — `want_level`, a `REPLACED` list, a `HELD`
byte counter, a `KNOWN` cache keyed by `(description, first mip)` — to rebuild and swap the copy while
descriptors still show the old one. **An imported image holds every level its memory holds**, so a non-zero
first mip is a subresource range and none of that exists. The clearest case so far of the copies costing
code as well as time.

### The layout field: linear is 1, and zero is something else

`D3D12_RESOURCE_DESC.layout` on the console carries the swizzle mode, and the encoding has three cases,
not two:

| value | meaning |
| --- | --- |
| bare `0` | **no mode given — infer one from the flags**: a plain texture becomes a 4 KB swizzle, a depth buffer a 64 KB Z, a render target a 64 KB R |
| bare `1` | linear |
| `0x100 \| n` | swizzle `n` explicitly, the low byte passed straight through as the swizzle number |

Both readings agree that **the number for linear is 1**. Our `crates/xg` had `MODE_LINEAR = 0`, so
`XGSuggestSwizzleMode` answered `0x100` for every streamed texture, believed it had said linear, and logged
"linear" — while `0x100` asks for swizzle zero, a tiled layout. The title would write textures in tiles and
our imported image would read them as rows: every streamed texture scrambled, nothing erroring, the
pipeline healthy, and a launch test spent on pixels.

Now `MODE_LINEAR = 1`, and a test pins the **wire value** rather than the constant — `0x101`, with the mode
byte asserted as 1 — because the old tests compared against `MODE_LINEAR` itself and so would have passed
either way. A test that restates the constant it checks is not a test of it.

Two related facts from the same reading, both of which constrain work that has not happened yet:

- **The console's `format` field is `DXGI_FORMAT`.** An earlier version of this note said the opposite, and
  it is worth keeping the shape of the mistake: the observation was correct — this field does put
  `R8_TYPELESS` at 60 and `R8_UNORM` at 61 — and it was checked against a remembered DXGI numbering that
  placed them at 51 and 52, which is wrong. `dxgiformat.h`, on this machine under the MinGW toolchain, says
  `DXGI_FORMAT_R8_TYPELESS = 0x3c` and `R8_UNORM = 0x3d`: **60 and 61**, exactly the console's numbers. The
  reference agrees, and its `element(format)` table is a set of `DXGI_FORMAT` ranges (`70..=72` is BC1
  typeless/unorm/srgb at 8 bytes over a 4x4 block; `94..=99` is BC7 at 16), which is the check that settles
  it rather than a second opinion.
  The cost of the wrong note was a blocked path: with the field treated as a private numbering, the format
  table had to be reverse-engineered from the title, so `GetResourceAllocationInfo` and per-resource texel
  counts stayed open. They are now answered by `xg::format_info`, whose tests quote the header's values.
  The lesson is not *distrust memory*, it is *memory of an enum is not evidence*: one `grep` on a header the
  compiler already uses cost seconds, and had been the answer the whole time.
- **Computing a resource's footprint in the console's tiled swizzle layouts means implementing those
  layouts**, which is what the reference's `texture` module actually is (dimensions, swizzle, planes,
  per-level regions). It is *not* needed for the answer this layer intends to give: a `LINEAR` footprint is
  two lines of arithmetic and the driver is the authority on it, so `xg::linear_footprint` and
  `xg::linear_chain` answer `GetResourceAllocationInfo` for anything placed in a linear layout — measured
  against the driver in `spike/linear-footprint.c`, not recalled. The layout table is only needed if the
  title turns out to insist on a swizzled one, which is a first-launch question. A size that is too small
  is silent corruption either way, which is why the rule is quoted from a probe rather than written down.

### What the title links against, checked rather than assumed

`foundation/stage/bindings.txt` is the title's import table (1153 lines, `dll<TAB>function`;
`all-bindings.txt` is identical). Against the DLLs staged for our layer, with the exports read back out of
the built binaries by `objdump -p` rather than from the source:

All seven DLLs the layer stages are imported by name and fully satisfied — **39 imports, 39 exports, none
missing**: `AcpHal.dll` 9, `chad.dll` 5, `XCRDAPI.dll` 1, `d3d12_xs.dll` 4, `xapu.dll` 5, `xg_xs.dll` 2,
`xmem.dll` 13. `xg_xs.dll` is exactly two names, `XGSuggestSwizzleMode` and `XGCreateTextureComputer`, and
both are exported: a title that imports a name we never wrote would fail at load, before a single frame, and
this is the ten-second check that catches it.

So the loader will resolve our DLLs. Two facts in the same table are worth carrying forward, because they
are the kind that costs a launch day:

- **Four console-flavoured imports are not ours to provide in stage**: `GameInput.dll!#1`,
  `XAudio2_9.dll!#1`, `d3d12.dll!#101` and `d3d12.dll!D3D12SerializeRootSignature`, `dxgi.dll!CreateDXGIFactory`.
  Someone provides them today (the reference runs the title); deciding *who* — Wine, DXVK, or a stub of ours —
  is an open launch-path question, not a rendering one.
- **Three of those are ordinal imports** (`#1`, `#101`). An ordinal import cannot be satisfied by a
  name-only export: the export table needs the ordinal. Our crates export by name with ordinal base 1, which
  is fine for the 39 name imports above and would silently fail for these. Any DLL we take over that is
  imported by ordinal needs `.def`-style ordinal exports, decided before the first launch and not during it.

### Audited against the implementation that runs this title: two agreements, one divergence

Every slot we answer was compared with what the working layer answers. Not to copy it — to know, before a
launch, where we differ and what that will show up as.

**Descriptor increments: identical.** `[32, 16, 128, 128]` by heap type, 0 for an unknown kind. Worth
stating because PC D3D12 says `32, 64, 32, 32` — the second *smaller*, the last two *four times larger* —
so a title, or a layer, that sized a heap with PC's numbers would write past the end of one laid out with
ours, and the corruption would surface as a resource reading back wrong rather than as a call that failed.

**Page pools: identical, and it confirms an inference.** The reference validates exactly what we validate —
a null out pointer, `pages == 0`, an address that is not a multiple of 64 KiB — returns `E_INVALIDARG` in
those cases, hands back a 1-based handle, records the pool and returns `S_OK`. Our `PAGE = 65_536` was
derived from the alignment requirement a registration had to satisfy, with no source saying so; here it is
spelled `KIB_64` in an implementation that has run the title. Two derivations agreeing on a page size is
worth more than one derivation, and it is the kind of thing that only looks obvious afterwards.

**`CheckFeatureSupport`: the divergence, and it is deliberate.** The reference answers five queries —
options, architecture (16 bytes: a node index in, then *not tile-based, cache-coherent, unified*), feature
levels, format support and multisample — each with its size checked. **We refuse all of them with
`DXGI_UNSUPPORTED`**, because answering a struct we have not read ourselves is worse than declining it.

What that could cost is worth naming rather than discovering later:

- **Architecture** is the query that tells a title the device is unified and cache-coherent — the exact
  property the whole pool rests on. Declining it does not make the title do anything *different* in our
  layer, but it may make the title take a conservative path in its own code: more staging, explicit
  transitions, a fallback resource model.
- **Feature levels** and **format support** can gate startup. A title that cannot settle on a level, or
  concludes no format it wants is supported, may fail to initialise at all.
- The reference's format-support answer is itself a shortcut ("every use of every format"), which is the
  pragmatic choice when the host driver will say no to little. If the first launch shows the title asking,
  that shortcut is a reasonable thing to port — and it is porting a *decision*, not a struct layout.

The refusal now prints **once per distinct feature** instead of once per call. A title that probes format
support per texture would otherwise bury the log the refusal exists to write, and I/O in that path costs
frames on a layer whose whole problem is per-frame overhead. Whether a query was already seen is returned,
so the deduplication has a test rather than a comment.

The first ordinary launch answers the rest by itself: the log lists which feature queries the title makes,
with the size it passed, once each — which is exactly the shortlist of what must be implemented, in the
order the title actually cares.


### Two build directions, and the command that means each

The workspace holds crates for both sides of the layer, and **`cargo xwin build --workspace` fails** —
34 errors in `pool` and `win64`, both of which `mmap`, name `PROT_READ`/`MAP_FIXED`, and would need to
be rewritten rather than recompiled to exist on Windows. That is the shape of the project, not a
regression.

What ships on Windows is the eight crates carrying a `dll` feature — `acphal chad com d3d12x xapu
xcrd xg xmem` — and the command is:

```sh
export PATH="$HOME/.cargo/bin:$PATH"   # the Windows-capable toolchain; /usr/bin/cargo is Linux-only
cargo xwin build --release --offline --target x86_64-pc-windows-msvc \
  -p acphal -p chad -p com -p d3d12x -p xapu -p xcrd -p xg -p xmem \
  --features dll --lib --examples
```

That set builds with **zero warnings and zero errors**, which is the claim worth making; `scripts/
stage.sh` uses it. The Linux side is checked with `cargo test --workspace`, where the Windows-only
crates compile as plain libraries and their tests run.

Recorded because a report here once said "the cross-build is clean" about a command nobody had run, and
it was both wrong and one command from being right.


## What the title asks a loader for, read out of its image

`cargo run -p pe --example imports` parses `game_scarlett_master.exe` without running it. The
numbers below came from that and are the plan's floor, not an estimate.

- **68 DLLs, 587 functions** asked for in total. Who provides them splits unevenly: **14 modules
  (263 functions) are already there** - the title ships MSVCP140, libHttpClient.GDK, Bink2Scarlett,
  XboxBvhBuilder, the FidelityFX loader, and Wine has the rest of the CRT and sockets; **47 modules
  (287 functions) are API sets**, resolved by ntdll from a table rather than by a file, so their
  absence from `system32` means nothing; **7 modules, 37 functions, are ours to write from nothing.**
- **The unified memory API is 12 functions, and it is the whole subject of this project**:
  `xmem.dll` → XMemAlloc, XMemAllocDefault, XMemAllocatePhysicalPages, XMemFree, XMemFreeDefault,
  XMemFreePhysicalPages, XMemGetWorkingSetStatistics, XMemIsToolsMemAvailable, XMemMapPhysicalPages,
  XMemMapPhysicalPagesScatter, XMemTransferMemory, XMemVirtualAlloc. That is the pool (`Alloc`,
  `Free`, `VirtualAlloc`), the physical backing (`AllocatePhysicalPages`, `MapPhysicalPages`, and a
  *scatter* variant, which is the 2.4×-versus-16× locality question made concrete), the copy into
  card memory (`TransferMemory`), and a budget the title polls (`GetWorkingSetStatistics`,
  `IsToolsMemAvailable`). Our crates already model each of those; none of them has a caller until
  this DLL exists. Both inspirations named "xmem" implement these.
- **The graphics entry point is three functions**: `d3d12_xs.dll` → D3D12XboxCreateDevice,
  D3D12SerializeVersionedRootSignature, D3D12ConfigureVirtualMemoryX. Everything else in D3D12
  arrives through COM vtables off the device, which is why a count of import-table entries
  understates the job and a count of interfaces overstates what is called. Note the third one: the
  title configures virtual memory through D3D12 as well as through xmem.
- **The audio stack is 19 functions across three modules** we would otherwise not have guessed at:
  `AcpHal.dll` (ApuCreateHeap, ApuAlloc, ApuMapApuAddress, ApuMapVirtualAddress, AcpHalCreate,
  shape contexts), `chad.dll` (XDspSubmitCommand and four more), `xapu.dll` (XApuEnqueueCommand and
  four more). Address mapping appears here too: the audio heap is addressed the same unified way.
- **`xg_xs.dll` asks for two texture functions**, `XGCreateTextureComputer` and
  `XGSuggestSwizzleMode`. Swizzle choice is ours to answer and it bears directly on whether the
  card can sample pool memory directly.
- **`XCRDAPI.dll` asks for one**, `DStorageGetFactory` - DirectStorage, so the title streams assets
  through it and our working set arrives by that path too.
- **Seven of the API sets are Xbox-only** and Wine cannot be assumed to have them:
  `ext-ms-win-rtcore-ntuser-window-ansi` (3), `-message-ansi` (2), `-message` (1), `-window` (1),
  `api-ms-win-core-processtopology` (2) and two `psm-appnotify` sets (2 each). The `rtcore-ntuser`
  sets mean the title calls the kernel's windowing directly rather than through `user32.dll`,
  which is how GDK titles work and is a place a Wine-based layer has to meet them.
- Image facts worth having: PE32+ AMD64, GUI subsystem, base `0x140000000`, **185 MB of virtual
  image**, 95 MB of `.text`, 71 MB of `.data`, ASLR and high-entropy VA on, DEP compatible, a
  3.6 MB exception directory and a 1.2 MB relocation table. Sections named `.retplne`, `.voltbl`
  and two `.xbld` blocks are DevKit tooling, not anything the MSVC docs describe. The load config
  is 312 bytes and its `GuardFlags` offset is not one we can confirm offline, so `pe` reports the
  words and names none of them - an earlier draft guessed and reported CET and XFG as on.

The static table is not the whole surface: anything loaded with `LoadLibrary` at run time is
invisible here, and the title ships `sl.reflex.dll` and `sl.interposer.dll`, which are almost
certainly loaded that way - an interposer is by definition something injected into the import path.

## The frame, measured

From the reference line's best long run — `victory-nvidia-play-20261130-123338-352`,
27 minutes, 87,530 lines, no crash:

| preparing | copies out | copying back | work actually on the card |
|---|---|---|---|
| **57.7 ms** | 33.2 ms (max 233.4) | 18.4 ms | **20.5 ms** |

**Median 12.3 fps**, p90 18.6, **zero samples at or above 25**. Per-minute medians 11.5 →
13.6 → 5.8 → 8.7: the demand is area-dependent, and a 0.3 fps cluster at world load was a
compile storm, not steady state.

Two conclusions that survive any rewrite:

- **The card is idle most of every frame.** ~110 ms of host work against 20.5 ms of GPU
  work. The ceiling here is CPU-side, and it is the layer's own code, not the driver below.
- Inside that host time, the reference line's own breakdown was **refreshes 70% of the
  command-list step time** (6,150 of them known to copy nothing), **370 lock acquisitions a
  frame** (worst 1,306), and 217 draws a frame not drawn at all (worst 2,374), of which
  10,660,780 were ray-tracing hits shaded without a BVH.

- **Per-operation host work is the enemy, and someone else has measured it independently.**
  foxhound (readmet3xt-lab, commit `dd8c48a`, RTX 4070 + Ryzen 5 5600X, Series S) had each refresh
  of a guarded view-memory range take the guard's lock on its own: 156 guards a frame, 20 ms of
  guarding and 5 ms of publishing. Having one submission guard the ranges its steps refresh in a
  single asking, and letting the refreshers read a journal without a lock, took it to 60 guards,
  7 ms and 1 ms, with lock waits on the submitting thread down from 6.2% to 2.6% of its time.
  Same shape as our own conclusion from the reference line's 8,947 tracked steps: ask once about
  what changed, never once per thing.

## Memory

- **CPU reads of card memory cost 0.02 GB/s over large-BAR, 0.16 GB/s write-combined,
  25–28 GB/s cached.** (VKtory, measured.) One rule follows: anything the CPU reads must
  not be in VRAM. Our copies exist *because* the decode and texture-fill paths are CPU
  readers.
- **The title's working set is about 11.7 GB** — 4.6 GB of heaps plus a 7.1 GB pool — and it
  maps nearly all of it into views within 20 s of start (72,567 views / 7.1 GB). (VKtory,
  same image.)
- **The card has about 11.2 GB free while the game runs** (`card 11196 MB free of 12227`).
  The gap is therefore ~0.5 GB. Measurements taken while the agent's own process is awake see about
  1.6 GB free and are void.
- **Unified memory on this title has been done, on AMD, and it is fast.** VIctory-xmem (lobomfz,
  Mesa 26.3.1 patch `radv_um.h`) wraps the title's memory in **GTT-domain BOs** so the GPU's page
  tables point at system RAM, exports them by dma-buf, and skips per-boundary L2 writebacks behind
  `RADV_LAZY_L2_WRITEBACK`, with `RADV_VUM_AUDIT` to check that nothing stale was read. Reported
  **about 44 fps at 1080p, Series X profile, ray tracing off, as rendered** - no frame generation -
  on a Ryzen 9 5950X with an RX 9070 XT and 32 GB. Faster card than ours and a different profile, so
  it is not a forecast for this machine; it is evidence that the architecture, not the idea, is what
  was missing. Its AMD successor fork documents the residue: flickering, black distant buildings,
  missing sign parts.
- **D3D12 requires a texture a shader samples to live in a DEFAULT (VRAM) heap.** Everything
  CPU-visible we could make in the reference line was a *buffer* (`D3D12_HEAP_TYPE_CUSTOM`,
  `WRITE_COMBINE`/`WRITE_BACK`, `MEMORY_POOL_L0`). **Therefore the 128 GB of RAM cannot be
  spent on texture capacity through D3D12 at all.** This is why VKtory wrote their own backend,
  and it is the constraint that decides where unified memory has to be implemented.
- **That rule is escaped below the API, not at it.** VIctory-xmem's vkd3d patch is 15 lines and
  touches none of this — only descriptor-heap sizing, which no longer risks a spill once system
  RAM *is* the memory. The DEFAULT heap stays; the driver backs it with GTT. On NVIDIA the driver
  is closed, so the equivalent has to be per allocation: `VK_EXT_external_memory_host`, proven
  here to sample correctly, instead of a global page-table change.
- Host memory is not free either: the reference line's shared-memory budget read
  **96,454 MB**, and its residency rule already keeps host copies of textures for 10 minutes
  when RAM is plentiful, dropping to 5 s below a quarter of RAM and 1 s below 8 GiB.
- **What we tell the title about memory barely matters in play.** We answer
  `GlobalMemoryStatusEx` with the title's own limit as the total and our whole process
  commit as used — so in a long run nothing reads as available — and it asked **0 times in
  27 minutes**. It asks at boot and near a crash. Do not build a scheme on it.

## Running our own Windows code here, which is not the title and is allowed

`crates/xmem` builds as a Windows DLL and there is a probe for it that never touches the title:

```sh
PATH=$HOME/.cargo/bin:$PATH cargo xwin build --release --offline \
    --target x86_64-pc-windows-msvc -p xmem --features dll --lib --examples
WINEPREFIX=/Data/Scarlet/foundation/.wine-probe wine \
    target/x86_64-pc-windows-msvc/release/examples/xmem_probe.exe
```

Sixteen checks: the DLL loads, all twelve names resolve, the working set reads back the limits the
title will be told, tools memory reads unavailable, and `XMemAllocDefault` returns a **2 MB aligned**
address with both ends of it holding what was written — which is the only check in the list that cannot
be satisfied by a stub. Use a private `WINEPREFIX`, not the owner's.

`crates/com` has one too, and it is the one that matters most, because our own tests call a Rust function
directly while the title never will: it reads the first word of an object as a table address, reads a slot and
calls it. Under Wine a separate process does exactly that and the counts come out exact — AddRef 2, a successful
`QueryInterface(IUnknown)` returning the same pointer, an unknown interface refused with a null out pointer, four
releases too many stopping at zero without freeing a `static`. One trap: the library target is named `kaicom`,
because Windows and Wine both have their own `com.dll` and `LoadLibraryA` may answer with the system one.

## The console device table: what is actually needed, and what a handle costs

The console's `ID3D12Device` is 160 slots. An implementation that runs this title fills **51** of them
and lets the rest fall through to a logging stub, which makes that 51 the practical minimum for this
title — not the whole of D3D12, and not nothing either. Our `crates/device` names all 160 and answers a
few; every refusal prints the slot number, its byte offset and its name, which is what turns a first
launch from a crash into a list.

Three facts from that table worth more than the slot numbers:

- **Descriptor handles are the console's sizes, not PC's.** The four heap kinds are `32, 16, 128, 128`;
  PC D3D12 says `32, 64, 32, 32`. A title multiplies its descriptor count by this answer to size a heap,
  so getting it wrong does not fail a call — it writes past the end of a heap we laid out, and shows up
  as a resource reading back wrong somewhere far away. Which kind is which index is still inferred; the
  array is what a working implementation answers.
- **Page pools are recorded, not used.** `RegisterPagePool` / `UnregisterPagePool` (0x250, 0x258) hand the
  device a range of the title's own memory and get a handle back, and the working implementation notes it
  and does nothing. So it is not the channel the title's memory arrives through — the channel is
  **0x428 `CreateResourceAtAddress`**, whose own comment says it plainly: *GPU addresses are CPU
  addresses, so the resource is a view of that memory*. That slot is the UMA design's front door, and it
  is the largest thing still refused.
- **Page size in a pool is an inference.** The call requires the address to be 64 KiB aligned, so pages
  are read as 64 KiB. If the first launch shows pools whose implied sizes are nonsense, that is the one
  number to change.

## A COM interface is a list of numbers, and there is a tool here to read it

Every object this layer hands the title is a pointer to a pointer into a table of addresses, and the title
calls by **index**. Nothing in a vtable is self-describing: getting an order wrong does not produce a
mismatched-argument error, it produces a call to the wrong function or, if the table is *short*, a call to
whatever pointer follows it in `.rodata`. That last case is the nasty one — a crash with no name, in code that
has nothing to do with the object that built the table.

Two rules follow, and both are compile-time or test-time rather than a comment:

- `#[repr(C)]` on the struct, plus `assert!(offset_of!(Object, header) == 0)`. Without `repr(C)` Rust may put
  the header anywhere, and the title reads the vtable pointer out of offset 0. The symptom, observed:
  `add_ref` bumps one word, `refs()` reads another, the count reaches zero when it must not, and the test
  suite dies with `free(): invalid pointer` in an unrelated-looking test.
- A test that asserts the table's **length** and the function at every index we intend to serve. The length is
  part of the interface, not an implementation detail.

**The authoritative order is on this machine.** `/usr/lib/mingw64-toolchain/x86_64-w64-mingw32/include/d3d12.h`
and its siblings carry the `IFooVtbl` blocks — plain C function-pointer declarations, so the slot order falls
out of reading them in order (the pattern is `*(Name)(`). The names in `d3d12.idl` match. Do not reconstruct an
interface from memory or from a blog.

**`ID3D12Fence` has two layouts in the wild and the difference is not cosmetic.** The older one is nine slots
ending at `GetCompletedValue`, `SetEventOnCompletion`. The current header's is eleven:

```
7: GetDevice   8: GetCompletedValue   9: SetEventOnCompletion   10: Signal
```

**A different name for a slot is a different signature, and that is a memory-corruption class of difference.**
`ID3D12Object` slot 5 is `SetPrivateDataInterface(this, REFGUID, const IUnknown *)`: the third argument is the
interface being *tagged*, passed by value. `d3d12.h` contains no `GetPrivateDataInterface` at all — that name is
D3D11 and DXGI, where the slot takes an out-pointer. Our own object code was written against the DXGI shape, so
it wrote a null through what was actually the caller's object pointer, landing a null in the first word of
whatever object the title was tagging: its vtable pointer. Every object sharing slot 5 inherited the bug, and no
test noticed, because nothing had ever passed a pointer whose contents mattered afterwards. The rule that came out
of it: when porting a slot, read the argument *directions* from the header, not just the slot count — and write a
test that puts a value in the memory the callee must not touch.

The same nine-versus-eleven shift affects anything that inherits `ID3D12DeviceChild`
(`905db94b-a00c-4140-9df5-2b64ca9ea357`), which adds `GetDevice` at 7 and is the third identifier — with
`ID3D12Object` and `ID3D12Pageable` — that every device child answers; the reference answers it on all of them,
so a child that refuses it is answering a question the title has no reason to expect.

**Nesting a struct inside another one moves everything after it, so mirror the header field by field.**
`D3D12_RESOURCE_DESC1` is `D3D12_RESOURCE_DESC` plus `SamplerFeedbackMipRegion`. Writing that in Rust as
`struct ResourceDesc1 { desc: ResourceDesc, mip_region: [u32; 3] }` puts the region at 0x38 and the struct at
0x48, because `ResourceDesc` is 0x38 — it pads after `flags` at 0x30 when it is the whole struct. In the header
the fields are one flat list, so a `u32` follows `flags` immediately: the region sits at **0x34** and the struct
is 0x40. So the fields are written out flat, with `size_of` and `offset_of` asserted as the plain description's
are. Ours and the reference layer's agree on 48 / 52 / 64, which is the standard to hit: the header and a running
implementation saying the same numbers.

This title sees the eleven-slot form. The evidence is not the header alone, because the console's identifiers
are its own (`IID_ID3D12Fence` is `0a753dcf-c4d8-4b91-adf6-be5a60d95a76`, not the PC one): the reference layer
that runs the title builds a stand-in fence as `Methods<11>` with `Signal` at index 10, and its client-side
offsets agree — `ADD_REF = 0x08` bytes, `RELEASE = 0x10`, `SIGNAL = 0x50`. Header and running implementation
agreeing is the standard to hit before shipping an object; a first attempt at our own fence used the nine-slot
layout, and would have had the title index past the end on its first `SetEventOnCompletion`.

## What a Series S tells a title, and why the number is a visual one

`XMemGetWorkingSetStatistics` is not diagnostics. A title budgets streaming, mip levels and
level-of-detail switches from what it is told there, so the reported figures change the game's *look*
before a single frame is drawn.

The console's figures, from an implementation that runs this same title:

| Console | Title memory (GPU-optimal, standard) |
| --- | --- |
| Series X | 10 GiB, 3.5 GiB |
| Series S | **none**, **7,776 MiB** |

A Series S has no GPU-optimal tier at all. This layer used to report 13,824 MiB of title memory plus a
6,144 MiB card tier — two and a half times a Series S's budget, bought because it made our own memory
accounting easy. A title that believes it has that streams more, keeps higher mips and pushes detail
further, which is a visual difference dressed as an accounting choice. It now reports the console's
numbers, pinned by a test so the next change is deliberate.

**What we can back is a separate question with a separate answer**: with 128 GB of host RAM the limit is
never what stops an allocation, so reporting the console's number costs nothing but the pretence. The
ceiling still refuses, and every refusal is logged with the size asked for and where the title stood —
which is what makes an honest limit safe. If the title is stopped somewhere a Series S would have let it
pass, the log says so instead of the discrepancy being hidden by handing out more.

## The import surface is closed: 587 bindings, all of them found

The title binds **587 functions across 68 DLLs**. With the seven DLLs this layer builds staged next to it,
every one of them resolves — no function missing inside a DLL that was there, and no DLL missing. That is
the load-time gate, and it is checked by `scripts/stage.sh`, which runs the census from `stage/` as the
application directory. Ask it again after adding anything; `crates/pe --example bindings` is the census, and
it loads with `DONT_RESOLVE_DLL_REFERENCES` so no `DllMain` of ours or Wine's runs — it reads export tables,
it does not execute anything.

Three things that look like blockers and are not:

- **`api-ms-win-*` and `ext-ms-*` are not files.** About forty of the title's imports are API *sets*, and
  Wine's loader resolves them to whichever DLL implements them. Grepping `system32` for them finds nothing
  and proves nothing. Ask the loader instead; it resolves all of them here.
- **The title ships its own console DLLs.** `Bink2Scarlett.dll` (23 imports, cutscenes),
  `XboxBvhBuilder.dll` (7, ray-tracing BVHs), `libHttpClient.GDK.dll` (38), `XCurl.dll`,
  `amd_fidelityfx_{loader,upscaler}_xbox.dll` and the VC++ runtimes are all in the game directory. They are
  x64 Windows code and they are not ours to reimplement — they only have to find what *they* import.
- **What is actually ours is seven**: `xmem` (12), `AcpHal` (9), `chad` (5), `xapu` (5), `d3d12_xs` (3),
  `xg_xs` (2), `XCRDAPI` (1).

### The executable is not the whole surface, and the first census knew it

The 587 above is what **the executable** binds. Every DLL the title ships is also a binary that gets
loaded, and its imports have to resolve too. Across all of them — the exe and the 24 DLLs beside it —
the surface is **1,153 distinct bindings over 101 DLLs**, which is 566 more than the exe alone. The
reference loader's own census, which walks images rather than one file, counted 995 over 93 at a point
where the title's own console DLLs were not yet placed.

Re-running the gate over the union turned up **two functions we do not provide**, both invisible to the
exe-only check:

| missing | who asks for it | what it is |
| --- | --- | --- |
| `xmem.dll!XMemVirtualQuery` | `XboxBvhBuilder.dll` | `(process, address, out) -> BOOL`, filling a `MEMORY_BASIC_INFORMATION` plus a `u64` flags word, a `u32` tag code and a 4-byte tag — 72 bytes |
| `d3d12_xs.dll!D3D12CreateRootSignatureDeserializer` | `amd_fidelityfx_upscaler_xbox.dll` | a deserializer object over a serialized root-signature blob |

The BVH builder's need is explained by the reference in one line worth keeping: every committed page
reports **graphics** memory and no tag, "since all of it is GPU-reachable here (the title's BVH builder,
the only caller, wants graphics memory)". That is true of our pool for the same reason, and it is the
answer rather than a guess.

`scripts/stage.sh` now censuses the union, so the gate says what it covers. Until those two exist it
reports that a first launch would fail at load time, and it is right: a DLL the title ships would fail
to bind, which is a load failure and not a degradation.

What the census does **not** say is whether any of it behaves correctly. It answers "will the loader get
to `main`", which is the first question, not the first interesting one.

## Streamed audio is Opus, and it can be decoded here, offline

The title's audio arrives compressed and the coprocessor decodes it, so the question was whether to ship
silence or ship a codec. **`opus-pure` 0.2.4 — a pure-Rust Opus decoder, BSD-3-Clause — is already in this
machine's offline registry**, so a real decode costs nothing we do not already have: no C toolchain, no
vendoring, no network, and it cross-compiles to the Windows target unchanged. Reverb returning dry is a
loss; a silent game is a different product.

Two facts about Opus packets, both found by running them rather than by reasoning, that matter to anyone
testing a decode path without an encoder:

- **An all-zero packet is valid.** It is a 10 ms block of silence, and a correct decoder accepts it and
  returns 480 frames. That makes it the free end-to-end test: bytes in, samples out, counts that match.
- **Some garbage is also accepted.** A sentence of ASCII presents a TOC byte the decoder is willing to run
  with and returns frames. `0xFF` bytes are refused under every framing. So "the decoder rejected it" is not
  a thing to assert about arbitrary junk, and where the decoder *does* accept malformed input the title gets
  whatever the decoder decided — that is the codec's behaviour, not something this layer overrides.

## Audio device addresses are a numbering, not a window

`ApuMapVirtualAddress` returns a `u32` for a buffer in ordinary 64-bit host memory. That is not a window
into the address space and not an offset into one arena: it is a **numbering**, handed out by an allocator
over a 32-bit range starting above zero, kept consistent with real pointers by the layer. Both directions
have to answer for addresses *inside* a block, because a title hands the coprocessor pointers into buffers
it was given, not just their starts.

Two things a numbering makes easy to get wrong, both found while writing `crates/acphal`:

- **The byte budget drifts open if you subtract the freed span after coalescing.** Freeing joins the block
  with the alignment hole `take` left in front of it, and that hole was never counted as used — so
  subtracting the joined range under-counts on every aligned allocation until the declared limit stops
  meaning anything. Subtract what was requested; join only for the free list.
- **A notification word is a device address and the title spins on it from another thread.** `submit`
  takes a word address to set to 1 when the command is done. It has to be translated through the same map
  before it can be written, and written volatilely. A completion *message* does not release that spin — a
  title would hang with a perfectly healthy queue. It is the first thing to check when audio does not
  start.

`crates/chad` has one too, and its value is the packed descriptor: `StreamDesc` puts a `*const f32` at
byte 20, unaligned, which is a layout mistake that compiles, loads, and then follows a pointer made of the
wrong eight bytes. The probe builds the structure byte by byte in a separate process and gets a 256 x 2
stream activated, the status block read back at offsets 0, 4 and 12, and silence where the transform would
have been.

`crates/d3d12x` has the same shape (`--example d3d12x_probe`) and one result worth keeping: the address range it hands
the title comes from `GetSystemInfo` with the struct declared by hand, and under Wine the call returned
`0x10000..=0x7ffffffeffff` — the queried value, not the built-in fallback of `0x7fffffffffff`, which is how
we know the hand-declared field offsets are right. A wrong offset there compiles happily and hands the title
somebody else's struct member as its address ceiling.

Three things learned by running it, each of which wasted a round until it was written down:

- **A `DllMain` exported from a Rust cdylib is not called.** The first version installed the state at
  `DLL_PROCESS_ATTACH`; the probe resolved every name and then reported a working-set limit of zero,
  because the CRT enters at `_DllMainCRTStartup` and never calls a `DllMain` the DLL exports. The state
  installs itself on first use now, which cannot be missed.
- **`--example` does not rebuild the DLL.** The example links the rlib; the cdylib is only built when
  the lib target is in the build, so `--example xmem_probe` left the previous `xmem.dll` in place and every
  re-run faithfully tested the old file. Ask for `--lib --examples`.
- Rust's MSVC CRT needs no Windows SDK at run time here: Wine 11 runs the image as built, and
  `VirtualAlloc` through it behaves — the aligned-window-inside-a-reservation trick lands on 2 MB.


## What the NVIDIA unified-memory layer measured, on a card that is not ours

`/Data/Scarlet/sources/VIctory-xmem-nvidia`. The same title, the same idea, on NVIDIA's closed driver —
so the only line that has had to solve our driver problem rather than work around it with Mesa. **Their
card, not ours: RTX 4070 on drivers 580 and 615, against our 5070 on 620.73.04.** Every number below is
theirs and is a thing to re-measure here, not a fact about this machine.

**Their route is not ours, and the difference is the useful part.** They put a Vulkan layer between
vkd3d-proton and the driver: pools are `VkDeviceMemory` exported as dma-buf, mapped whole — **NVIDIA
maps a dma-buf only at offset 0** — and moved to the title's address with `mremap`; the card's view is
kept by binding 64 KiB pages into a *sparse* buffer made for `OpenExistingHeapFromAddress1`, with binds
going out on the layer's own queue and vkd3d waiting on a timeline semaphore. We import host RAM
straight through `VK_EXT_external_memory_host` and need none of that. **Everything we intend to put in
VRAM lands on the machinery they had to build.**

- **Sparse buffers advertise only device-local memory as bindable, and the driver binds system RAM into
  them anyway**, with the card reading and writing it. They rely on it. Undocumented behaviour on a
  closed driver is a liability; we should not take it on before the documented route is exhausted.
- **A bind costs ~25–40 µs, and contiguous pages go in one bind.** Against our re-arm cost of ~25 ns per
  huge page, binding is not the cost — *the number of binds* is.
- **Resizable BAR, driver 615: a dma-buf mapping of VRAM shows the wrong pages past the first physically
  contiguous run** (~1.4 MiB into a 16 MiB allocation). `vkMapMemory`'s mapping is right, and a piece
  moved out of it stays right only while that mapping stands, so they keep a handle per place at ~2.7 ms
  each. **RAM is unaffected** — which is precisely why our host-pointer pools should be safe from this
  and our VRAM cache is not. Nothing here has been checked on 620, and nothing of ours should trust a
  VRAM mapping until it has.
- Their cached mapping reads at 18 GB/s and the BAR writes at 8 GB/s. Same shape as our type #3 against
  the BAR, different numbers.
- **NVIDIA's descriptor heaps hold 2^20 descriptors** (`maxResourceHeapSize` 32 MiB of 32-byte ones):
  1,041,451 views, not 2^21. Anything sizing a view heap from the console's number overruns it.
- **Under Wine, winevulkan strips the host-allocation handle type** off the buffer vkd3d-proton makes for
  `OpenExistingHeapFromAddress1`, which is why their layer makes every buffer ≥1 GiB sparse. Our whole
  design depends on that handle type surviving, because the host-pointer import *is* our route. That is
  a concrete, testable reason the placement question — native loader or Wine — is a decision rather than
  a preference.
- Ubuntu 24.04's Vulkan loader 1.3.275 hands a layer no `vkMapMemory2`; Wine called the null pointer.

**12 GB is our ceiling too, and this is the warning.** With ray tracing on, minutes into the world the
card holds 3 GB of title memory, 4.5 GB of textures, 1.9 GB of BVH and the desktop's share; the driver
then migrates memory out to RAM and **the card waits ~200 ms a frame — 4 to 5 fps.** Leaving the card
*less* title memory is worse: 854 MB resident, ~300 ms a frame. With RT off, 16–21 fps for as long as
measured. Read with our own numbers, the lesson is that driver-side oversubscription is a cliff rather
than a slope, so our cache has to decide what stays resident instead of leaving it to migration.

**Pipelines, which this project had not costed at all.** NVIDIA compiles far slower than RADV: **median
0.4 s, p90 10 s**, across roughly **94,000** pipelines for this title — warming takes hours the first
time. vkd3d-proton was discarding the driver's cache data when building from a blob, so anything the
driver recompiled was recompiled every run; keeping it brings graphics pipelines to ~20 ms from their
blobs. About **600 compute pipelines (1–18 s each, ~2,200 s together) recompile in every process**, from
no setting of the driver's choosing. Their mitigations are worth taking wholesale: a per-frame budget on
waiting (100 ms across a frame's dispatches, 50 ms across its draws, against AMD's 8 s and 500 ms),
never letting a slow pipeline take the last three workers, and **dropping from the frame any draw or
dispatch whose pipeline is not ready** — a visible artefact, chosen deliberately over a stall.

Their in-game tally, for scale: 3,053 MB of title memory in VRAM and 8,986 MB in RAM, 30 pools shown at
~50,000 places, 247,000 pages bound in 840 calls (0.9 s, most of it the first flush), and 3.7 % of
submissions finding binds not yet done and waiting for them. Frame times were *not* measured, because
pipelines made at first use dominate them — which is why the pipeline numbers above are the ones to
read first.

## The title image

- **It is AMD code.** It executes SSE4a (`c4 e2 79`), which this Intel CPU cannot. Any layer
  must emulate or replace those sites.
- **A patch race is a whole class of bug.** The reference line swapped each site for a jump;
  between the CPU faulting and the handler decoding, another thread could install a
  different swap, so the handler read a jump, concluded the fault was not its own, and died
  with `0xC000001D`. **Never decode by re-reading memory: snapshot under the patch lock and
  decide from the record.** This one crash cost several test sessions (upstream issue 3775,
  their PR 3599).
- **A protected section named `@   @.ret`**, not marked executable in the file, is where
  execution goes wrong. Two distinct sites: `0xC0000005` writing to 0 at `+0x23CF683`, and
  `0xC000001D` at `+0x5084782`.
- Load-time cost is dominated by shader/pipeline creation: 298 pipelines being made at once
  during the world-load stall, and 128 pipelines spent their whole-run wait cap.

## The toolchain and the environment

- **Two Rust installs, and only one of them can build Windows code.** `/usr/bin/cargo` is the distro
  build at `/opt/rust-bin-1.98.1` and carries Linux targets only; the rustup toolchain
  `~/.rustup/toolchains/1.98.1-x86_64-unknown-linux-gnu`, reached through `~/.cargo/bin/cargo`, also
  has `x86_64-pc-windows-msvc` — 45 rlibs. Run `cargo xwin` from the distro cargo and it says *"the
  `x86_64-pc-windows-msvc` target may not be installed"* with no hint that it is installed, somewhere
  else. Everything Windows here goes through `PATH=$HOME/.cargo/bin:$PATH`. `cargo-xwin`'s SDK and CRT
  are cached at `~/.cache/cargo-xwin/xwin`, so **Windows DLLs build offline, no network, no Wine**.

- **Thread priority is refused on this machine, and the refusal is silent.** `RLIMIT_NICE`
  arrives as soft 0 / hard 0, so nothing may raise a priority. The fix is already installed —
  `/etc/security/limits.d/10-gamemode.conf` grants `@gamemode - nice -10` and the user is in
  that group — **but the login session's supplementary groups do not include it** (gid 385
  absent; every process of a 20-hour session reads `nice 0/0`), because the group was added
  after the session started. `pam_limits` is loaded in `system-auth`, so a fresh login would
  apply it. The trap is how it fails: `nice -n -5 cmd` prints *"Permission denied"* and
  **exits 0**, running the command at the old priority. Designs that assume a boosted worker
  are therefore wrong in a way that looks like they worked. The reference line's own run
  reported `priorities REFUSED (RLIMIT_NICE 0)` from inside the game process. **Our layer
  acquires the privilege instead of inheriting it** — `setcap cap_sys_nice+ep` on our binary,
  which the move to Linux-only makes easy — and prints the effective limit in every log so a
  silent refusal cannot be mistaken for success. (Upstream measured thread-priority work at
  ~15 ms a frame on an RTX 5060 under Proton; we could not use any of it. That gain remains
  unproven on this machine.)
- **The driver changed under us on 2026-11-29** (now 620.73.04, an Open Kernel Module built
  that day). Any baseline from before it is a comparison across a driver change and should be
  labelled as one, the same way a translator bump invalidates the shader cache.
- **GE-Proton 11-15 does not export `GetLogicalProcessorSetInfo`**, so core-ownership code
  does nothing at all without saying so.
- **Wine's address space is not the machine's.** Allocations land ~2 MB apart, which made one
  upstream test (`clzero_loops_far_apart_are_each_replaced`) fail for an environmental
  reason that looked like a defect.
- **Tests must hide the Vulkan ICD** (`VK_DRIVER_FILES` and `VK_ICD_FILENAMES` to an empty
  file) or they touch the real card and pollute whatever the human is doing.
- **The shader cache is an asset: ~11 GB**, keyed to the translator plus `Cargo.lock`. Every
  translator change or dependency bump invalidates it and dominates the next run. Never mix
  a cache wipe with a measurement run. A ramdisk can hold it but must never be its only
  home — a reboot would take 11 GB of translations with it.

## What demonstrably helped (as ideas, not as code)

From the reference line, each measured on this machine or an upstream's with evidence:

- Splitting submission off the preparing thread; then moving the descriptor-slot writes to
  the *sending* thread — the line's thread was 37 of a 39 ms frame with the sender idle
  30 ms, and frames came out ~1.7 ms shorter.
- Slack in the remap queue: 4 compactions per 100,000 records where the cap alone would
  allow 12. Their own test printed the arithmetic.
- Eviction's table walk moved off the submitting thread: 28–79 ms a second on an 8 GB card
  otherwise.
- A pipeline library that survives under Wine; bounded wait caps so a draw stops paying for
  a pipeline that will not be ready.
- Card windows given back when idle: 49 windows / 316 MB held → 0 MB (upstream, 12 GB card),
  with submitting-thread time 29.05 → 28.35 ms and copies 3.30 → 1.80 ms.

## What did not, or is unproven

- **VKtory's D3D12-path speedup (14.3 vs 10.8 fps) was attributed by its own author to
  guards replacing write-watch, not to in-place reads** — one run each, screenshots never
  compared. Treat the number as unconfirmed.
- VKtory is **not at 30 fps yet** either, on an RX 9070 XT. We are behind them on the memory
  model, not on the frame-rate race.
- Telling the title it has more memory: no evidence of benefit in steady play (see above).
- Raising RAM ceilings: the reference line's pressure paths were already dormant because RAM
  was plentiful, so there was nothing there to win.

## Where the reference line's host time goes, as far as its ordinary log says

The frame line puts `preparing` at 62 ms per frame in the busy window, and the submitting
thread's own line accounts for **17.0 ms of it**: 12.8 ms in the lists' steps, of which **9.5 ms
is 8 flushes over 8,947 steps - and 8,606 of those steps are recorded as known to copy
nothing**; 3.7 ms in copies and fills; 2.8 ms asking the write watch, 0.7 ms of it finding
something to ask for; 0.5 ms for copies in the card's memory; 0.3 ms snapshots; about 0.6 ms in
heaps' records and the waits around them. **The remaining ~45 ms is not attributed by the
ordinary log at all** - reaching it needs instrumentation, which means a rebuild, which the
reference line is not for.

**Where that 132 ns a step comes from, read off the reference's own source.** `flush_all` in
`victory-gpu/src/host.rs` keeps a list of refreshes and, for each one on the path it took, calls
`Shadow::nothing_new`, which does a bounds check, two atomic loads, sometimes a mutex, and **one
write-watch asking of its own** through `watch::nothing_new_single`. A batched form exists —
`shadow::nothing_new_all`, behind `VICTORY_NEW_BATCH` — and **defaults off** (`is_some_and(|v| v == "1")`)
while the surrounding `VICTORY_LIGHT_REFRESH` defaults on, and the launcher sets neither. So the cost is
a per-copy kernel asking, and our own measurement of one such asking is 304 ns (`crates/submit`,
`--example asking`), which is the same order as the 132 ns the run implies. Our layer has no option
here: it asks once about the frame and reads the answers, because asking per thing is what this title's
volume makes expensive.

**Copying back moves 0.90 MB in 20.3 ms - 0.04 GB/s, a thirtieth of the outbound rate.** The busy
window of the 27-minute log gives it directly, and its own sub-fields say what it is not: **`comparing
0 MB` and `waiting for the card 0 ms` for every frame of that run.** So in the build we measured, the
time is neither comparing nor waiting - it is the copy itself, or the per-range work around it. An
older run (86, quoted in `victory-gpu/src/shadow.rs`) did spend 51 ms of snapshots and 35 ms of
comparing to return about 1 MB, and `VICTORY_WIDE_BACK` has since spread that over threads, which is
probably why comparing reads zero now. Either way the question our layer has to answer is the same and
it is not about discovery: **why does memory coming back move at 44 MB/s when memory going out moves at
1.39 GB/s**, and can a layer that owns the mapping do better. That single number decides whether the
frame lands at 23.4 or 42.8 fps (`docs/uma.md`).

**What the 9.5 ms actually was, separated on this machine.** Walking 8,947 items eight times and
checking one flag each time costs **0.020 ms** - **0.2% of it** (`crates/submit`, `--example shape`).
The remaining 9.47 ms is about **132 ns a step** of work done *per step*: locks, driver calls,
decisions. So the answer is not a cleverer enumeration - it is that the 8,606 steps which copy nothing
must never reach the code that does per-step work. Having writes name themselves does that: 0.002 ms
a frame when the writes fall in a run, 0.003 ms when they are scattered, 7x under even the bare walk
and 0.01% of a 30 fps frame. Guard asking splits the same way: foxhound's 156 guards a frame fell to
60 by batching calls, and our merged spans land at 8 a frame when writes cluster and 336 when they do
not - so locality decides how much batching buys, never whether asking once per thing is wrong.

Two constraints fall out for our own layer, and they are the reason the log was worth reading
before the code was written. A watch that costs 2.8 ms per frame on the reference's mechanism is
the same job the measured `userfaultfd` write-protect does in 0.2 ms for the title's actual
traffic, so the pool's watch is roughly fourteen times cheaper - but only if it is a watch on
pages rather than an enumeration of tracked resources. And a frame that walks 8,947 tracked things
to discover 96% of them need nothing spends 9.5 ms learning that; the design has to be driven by
what changed, not by what exists. Our layer logs this breakdown from the first commit that
renders, because the reference line could not answer the last 45 ms without a rebuild.
## What the field reports, and what each number prices

Pulled 2026-12-01 into `/Data/Scarlet/inspiration`: `SlaktarnVI`, `VI-BR-PORT`, `forge9`, `klbf-lab` and `El1xr`
joined the set already there, and the existing repos were fetched. **Every number below is someone's README number
— self-reported, one machine each, never reproduced here.** They are recorded because they price decisions, not
because they say anything about this layer's performance.

- **Wine's `wineserver` finds memory views by walking a list.** `SlaktarnVI` patches it to a lookup by address, and
  reports a map or unmap going **0.36 ms → 0.015 ms**, calling it "the important one for speed". A console title
  maps and unmaps views through `xmem` constantly, so under Wine that walk sits on our frame path however many
  times a frame the title does it: at the unpatched cost, a few hundred of them is a frame budget spent in the
  server. This is the sharpest input yet to the native-versus-Wine placement question, and it cuts both ways — the
  patch is real, and carrying a private Wine build pinned to a Valve tag is a cost of its own.
- **Wine races a section map over a placeholder.** Their view tests fail 5 of 60 on Proton's own `ntdll` and 0 of
  100 patched; the same patch adds a write watch for mapped views, which is *off* by default because it was slower
  in the title, and which makes `GetWriteWatch` answer ranges with holes — something Windows and unpatched Wine
  refuse. Two consequences: our watch is `userfaultfd` and not `GetWriteWatch`, so it is not exposed to that
  contract, and if the title ever calls `GetWriteWatch` itself it is asking for a Windows-shaped answer under Wine.
- **30 fps on the Series S profile is not a hardware ceiling.** `VI-BR-PORT` reports 27–30 fps on an 8 GB RTX
  4060 Ti on that profile. The bar in this project's objective has been met on a card weaker than the one this
  repository is developed on, which removes "the GPU is the limit" as an explanation for anything.
- **A layout answer can be checked against the GDK, not against a header.** The same fork reports 212 of 227
  texture layout cases matching the installed GDK's texture library. When `xg`'s swizzle answers go past what its
  own evidence supports, that is the oracle to measure against — a header says what the API permits, the GDK says
  what the console computes.
- **An independent Rust layer for this title exists, and it is at about 2 fps.** `TuxBox` runs the same build on
  Linux, GPU-bound, under 9 GB of card memory at the story intro, and reports the title **asserting on its own full
  `INSTANCE_LIST` pool**. Two lessons, both structural: a starvation failure stops this title rather than degrading
  it, which is an argument for loud refusals and against letting a pool run dry quietly; and the frame-time wall is
  not ours alone, so the measurements other layers publish are comparable even when their code is not.
- **Shader translation is the field's shared wall, and doing it offline is the answer they converged on.** One fork
  precompiles 28,121 shader programs in 34 s on an i9-14900K; `TuxBox`'s cold launch spends minutes translating and
  has seen a single pipeline take the driver about three minutes. This is the same cost our own ceiling analysis
  measures as `preparing`, and it says the fix is ahead of the frame rather than in it — which is what
  `crates/pipes` exists to be.
- **Running out of card memory is a product decision someone has already made.** `VI-BR-PORT`'s 8 GB behaviour is
  "no black for a frame, blurry instead of black when the card is full, small textures kept apart"; `cool_fox`
  defers texture work under pressure and allocates mip levels on demand, reporting about 3 GB saved. The policy this
  layer's VRAM-as-cache should fail to is the same one: quality down, never black, never a hole.

`forge9` is the one worth reading before the shader work starts: an LLVM-validated RDNA2 disassembler, a shader
parser and a documented RPF9 container, all in Rust, which is the offline route into the title's shader pack — the
kind of measurement that answers a question without launching anything.
