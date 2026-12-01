# Kai-VC

**Kai-VC is our own compatibility layer** for the Xbox Series title in `/Data/Scarlet/game`, built for
one machine and nothing else. Started empty on 2026-11-30; no code inherited. The work is the
`Kai-VC` branch of `K-code-AI/kai-vc`, checked out at `/Data/Scarlet/kai-vc` - the repository's
default branch and its working tree carry the same name.

**The bar: a steady 30 fps as the game renders it — not frame-generated — with Series S visual
parity.** Performance, not maximum image quality.

Everything else is in three places: **`docs/uma.md`** for the architecture we are trying to
reach, **`docs/knowledge.md`** for measured facts, and **the git log** for what we did and why.
The reasoning belongs in commit messages, so the history is the documentation. This file is the
only thing a newcomer must read to start.

## The machine

i5-12600KF (6P + 4E, 16 threads, **no AVX-512**) · RTX 5070 **12 GB** (12,227 MiB) · 128 GB RAM ·
NVIDIA **620.73.04**, built 2026-11-29 · Linux, Wine via GE-Proton 11-15 · prefix
`/Data/Scarlet/prefix` · game `/Data/Scarlet/game` · 16 GB ramdisk at `/mnt/ramdisk`.

The driver moved on 2026-11-29, so any baseline from before that is against a different one.

## Sources — taken from freely, adapted our own way

| | |
|---|---|
| `main`, tag `reference/victory-layer-20261130` | the layer we built in **a week** (2026-11-23 to 2026-11-30): crash fixed, 12.3 fps median in a demanding area. Checked-out tree at `/Data/Scarlet/sources/kai-vc-old`, nothing more than readable reference; nothing here builds or installs it. Its launcher, its verdict script and its 455 files of policy checks are all readable reference |
| `upstream` trustno1-coder/VIctory-NVIDIA | the base: code, issues, other people's measurements. Active daily |
| **foxhound** (readmet3xt-lab) | clone at `/Data/Scarlet/sources/foxhound`. Not a replacement for the base — 46 commits of its own and 3,728 behind upstream, and its flagship dispatch-batching commit is a port of one already in the base. What is worth taking is its **host-side batching**, measured on Series S hardware: refresh guards 156 → 60 a frame, guarding 20 ms → 7 ms, publishing 5 ms → 1 ms. Its headline frame rates ride on DLSS frame generation, which our bar does not count |
| **VIctory-xmem** (lobomfz) | clone at `/Data/Scarlet/sources/VIctory-xmem`. **The closest existing proof of our target architecture, on the same title.** Linux + AMD: a 1,966-line patch to Mesa 26.3.1 (`src/amd/vulkan/radv_um.h`) puts the title's memory in **GTT-domain BOs**, so the GPU's page tables point at system RAM, exported by dma-buf, with `RADV_LAZY_L2_WRITEBACK` to stop per-boundary L2 flushes and `RADV_VUM_AUDIT` to verify no copy went stale. **About 44 fps at 1080p, Series X profile, RT off, as rendered** — no frame generation — on a Ryzen 9 5950X, 32 GB, RX 9070 XT. We cannot copy the route: our driver is closed, which is exactly why the host-pointer import exists. We can copy the discipline — an audit mode for staleness, and a switch per behaviour |
| **VIctory-xmem-nvidia** (CrumblePaste) | clone at `/Data/Scarlet/sources/VIctory-xmem-nvidia`. The same title and the same unified-memory idea **on NVIDIA's closed driver**, which is the driver problem we actually have: a Vulkan layer gives the title's memory to the card without patching Mesa. Measured on an RTX 4070, drivers 580 and 615 — not our card — and `nvidia/um-layer/test_layer.c` is a standalone conformance suite for the mechanism, worth adapting to ours. See the section in `docs/knowledge.md` | | **Valhalla-xmem** (Skrills68) | clone at `/Data/Scarlet/sources/Valhalla-xmem`. xmem plus launcher, mouse handling, FSR 4 and AMD frame generation, started the same day as this line. Its README lists the faults the approach leaves: flickering, black distant buildings, missing sign parts — the bill for lazy coherence when the audit is not consulted |
| `coolfox` (DoubleGhosty), `kelvaroq` (stellarr-studio) | forks with their own fixes and their own numbers |
| vktory6/VKtory | AMD-focused, with a Rust D3D12-on-Vulkan backend (vkback) and the best memory notes anywhere |

**The rules in force are in [`AGENT.md`](AGENT.md)** — what may be run, what may be measured, and
what to do the moment the owner says they are testing. They moved there so an agent opening this
repository finds them in the file agents are told to read, rather than three screens down.

## Decisions in force

Full reasoning is in the commit that made each one; `git log` is the record.

- **Start empty, and let this be the main line** (`754fe2d`, `7ee13ae`). Knowledge transfers as
  writing; code does not. Reference stays buildable and stays playable.
- **Rust** (`7ee13ae`) — leverage, not taste: every source we draw from is Rust, including
  VKtory's backend, and the measured bottleneck is not language-bound. Contained exception: a
  vkd3d-proton fork would be C++, and the placement spike decides that.
- **Linux-only; the single exe is abandoned** — which is what makes `setcap`, DMA-BUF,
  `mmap(MAP_FIXED)`, `memfd`, `userfaultfd` and owning a `VkDevice` available to us.
- **Acquire privileges, do not inherit them**: `setcap cap_sys_nice+ep` on our binary rather
  than hoping the login session handed us `RLIMIT_NICE`. Priority loss is silent — `nice -n -5`
  prints an error and exits 0.
- **Our allocation is the pool, imported by host pointer** — `VK_EXT_external_memory_host`, which
  puts the pool under our own `mmap` at the address the title expects, with no privileges. DMA-BUF
  and placed-VRAM-mapping both work here and are not needed for this. Decided by `spike/uma-probe.c`
  and `crates/gpu`'s test, not by argument.

## What exists

Eighteen crates, each tested, each with its measurements in `docs/uma.md`:

| | |
|---|---|
| `crates/pool` | the pool: `MAP_FIXED_NOREPLACE` reservations at the title's addresses, 2 MB-aligned, anonymous transparent huge pages with no privileges, huge-page promotion reported by the kernel rather than assumed |
| `crates/gpu` | binds a pool range to the card: import, linear sampled image, and the test that proves it — *RTX 5070: 4096 words, 0 wrong, memory type #3*, the card reading bytes the CPU wrote with no upload between |
| `crates/watch` | who says a page was written: `scan::Scan` (asynchronous, answered by pagemap, ~300 ns a page) and `Watch` (blocking, event queue, ~20 µs a write); both refuse to start on a machine where they would report wrongly |
| `crates/resident` | where a resource lives this frame, from measured cost — sampling rate by locality, boundary copy amortised over the measured write period, payback inside a horizon; nothing is walked at end of frame |
| `crates/submit` | submission bookkeeping that costs what changed: writes name themselves, flushes read the list, guard spans merge — measured 0.002–0.003 ms a frame against 0.020 ms for the bare walk the reference shape paid |
| `crates/win64` | the Microsoft x64 calling convention proven against this compiler in both directions, with hand-written machine code as the other side — and the rule it found: **a panic across a foreign ABI cannot unwind, so no export may ever panic** |
| `crates/pe` | the title's image read without running it: headers, sections, imports, TLS — **68 DLLs and 587 functions, of which 7 modules and 37 functions are ours to write**, `xmem.dll`'s twelve being the whole unified-memory surface |
| `crates/com` | the object every graphics call goes through — table, reference count, interface answer — proven from a foreign Windows process driving a vtable we placed in memory | | `crates/acphal` | `AcpHal.dll`: the audio heap and the 32-bit device addresses that name what is in it, with the declared size actually enforced, plus the coprocessor object's message queue and the notification word a title spins on | | `crates/xapu` | `xapu.dll`: the audio decoder's command queue — **Opus packets decoded for real** with `opus-pure` (BSD-3-Clause, the one dependency we did not write), results that count only the bytes they wrote | | `crates/xcrd` | `XCRDAPI.dll`: the console's compression runtime, answered with the console's own not-available, and the interface identifier it was asked for written down — that line is where a real implementation starts | | `crates/chad` | `chad.dll`: the audio coprocessor's completion protocol, honoured — commands complete, status blocks are written in the order a polling thread needs, and the transform returns silence because the hardware's impulse-response layout is unknown | | `crates/device` | the console `ID3D12Device`: all 160 slots, what each is called as far as anyone knows, and a refusal that names the slot — so the first log lists the device methods the title really calls | | `crates/d3d12x` | `d3d12_xs.dll`: answers what the title's graphics addresses are — they are its own CPU addresses, which is the UMA design stated in one call — and refuses the device and root-signature calls it cannot honour yet | | `crates/xg` | `xg_xs.dll`: the one answer — which layout a texture gets — that decides how much of the title's data has to be copied at all. Streamed assets are answered **linear**, because linear is the only layout this driver accepts over host memory; render targets keep the card's modes | | `crates/xmem` | the twelve `xmem.dll` entry points, exported `extern "win64"` and checked name-for-name against the title's import table, over a ledger that reports the **title's** memory and never our process's — a title told it is over budget stops streaming detail in. Allocation goes through a `Backing` the loader installs, so nothing is invented before the pool exists |
| `crates/pe --example exports` | the check that a DLL we built is the DLL the title wants: it reads our export table and the title's import table and diffs them. `xmem.dll`, cross-compiled here with `cargo xwin`, is an **exact match** — twelve names, nothing extra |
| `crates/xmem --example xmem_probe` | the same DLL run under Wine, in a private prefix, sixteen checks including a 2 MB-aligned allocation that both ends of it hold what was written — the one check a stub cannot pass. **All sixteen pass** (wine 11.0, 2026-11-30) |
| `crates/pe --example vkext` | asks Wine's Vulkan, the way an application does, whether the design is expressible through the translation layer at all — **host-memory import is**; `strings` on winevulkan said otherwise and was wrong | | `scripts/stage.sh` | build all seven Windows DLLs, lay them out in `stage/` under the names the title binds to, and run the census: **587 of 587 imports resolve**, with nothing written to the game directory and nothing launched | 
| `crates/host` | the frame: pool, watch and residency together, with the host's own cost printed every frame — **median 127 µs, 0.38% of a 30 fps frame**, against the reference layer's 62 ms of `preparing`. Also where `xmem`'s `Backing` is implemented over the pool, so the title's allocations land in real huge-backed memory |

The architecture question is answered: **we can own the memory, the card samples our RAM correctly,
linear tiling is free with no padding, and watching the pool is affordable at 2 MB granularity.**
What is not answered is the title itself — see `docs/uma.md` for the open list.

## Next

1. **`xmem.dll`, twelve functions.** It is the first thing with a caller: the title imports XMemAlloc,
   XMemFree, XMemVirtualAlloc, XMemAllocatePhysicalPages, XMemMapPhysicalPages and its scatter
   variant, XMemTransferMemory, XMemFreeDefault and friends, XMemGetWorkingSetStatistics,
   XMemIsToolsMemAvailable. That is our pool, our physical backing, our copy into card memory and
   the budget the title polls, each already modelled in a crate and none of them reachable until the
   DLL exists. It is also testable before any of the rest works, against the pool, with no title
   running. `docs/knowledge.md` carries the list and what each call maps to.
2. **Frame attribution in the ordinary log** from the first commit that renders: prepare, boundary
   traffic, moves decided, time on the card. A frame that cannot explain itself gets guessed at later.
3. **Measure huge-page backing with the agent off.** The re-arm curve says 25 ns a page while a range
   is 2 MB-backed and 9,943 ns a page where it is not, so huge pages are the precondition for watching
   anything, not a tuning knob. But the supply of contiguous memory is global: a fresh 512 MB pool got
   100% early in a run and 0% once this process had eaten the machine, so the coverage figures on
   record are void as predictions and need one clean run with the agent shut down.
3. **Locality and texel counts per resource kind**, measured from real traffic, which is what
   `resident` is waiting on to stop being a model with assumed inputs.
4. **VRAM as a cache under pressure** — 12 GB of card against an 11.7 GB working set, with eviction
   that does not thrash the copies the model argued for.
5. **One scene at steady 30 fps**, screenshots compared against the reference build.
