# Kai-VC

**Kai-VC is our own compatibility layer** for the Xbox Series title in `/Data/Scarlet/game`, built for
one machine and nothing else. Started empty on 2026-11-30; no code inherited. The work is the
`Kai-VC` branch of `K-code-AI/kai-vc`, checked out at `/Data/Scarlet/foundation` - the directory kept
its earlier name so the running launcher and the owner's habits were not disturbed.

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
| `main`, tag `reference/victory-layer-20261130` | the layer we built in **a week** (2026-11-23 to 2026-11-30): crash fixed, 12.3 fps median in a demanding area. Worktree `/Data/Scarlet/kai-vc`, still installed and still what the game is played with. Its launcher `scripts/kai-launch.sh`, its `scripts/kai-verdict.sh` and its 455 files of policy checks are all readable reference |
| `upstream` trustno1-coder/VIctory-NVIDIA | the base: code, issues, other people's measurements. Active daily |
| **foxhound** (readmet3xt-lab) | clone at `/Data/Scarlet/sources/foxhound`. Not a replacement for the base — 46 commits of its own and 3,728 behind upstream, and its flagship dispatch-batching commit is a port of one already in the base. What is worth taking is its **host-side batching**, measured on Series S hardware: refresh guards 156 → 60 a frame, guarding 20 ms → 7 ms, publishing 5 ms → 1 ms. Its headline frame rates ride on DLSS frame generation, which our bar does not count |
| **VIctory-xmem** (lobomfz) | clone at `/Data/Scarlet/sources/VIctory-xmem`. **The closest existing proof of our target architecture, on the same title.** Linux + AMD: a 1,966-line patch to Mesa 26.3.1 (`src/amd/vulkan/radv_um.h`) puts the title's memory in **GTT-domain BOs**, so the GPU's page tables point at system RAM, exported by dma-buf, with `RADV_LAZY_L2_WRITEBACK` to stop per-boundary L2 flushes and `RADV_VUM_AUDIT` to verify no copy went stale. **About 44 fps at 1080p, Series X profile, RT off, as rendered** — no frame generation — on a Ryzen 9 5950X, 32 GB, RX 9070 XT. We cannot copy the route: our driver is closed, which is exactly why the host-pointer import exists. We can copy the discipline — an audit mode for staleness, and a switch per behaviour |
| **Valhalla-xmem** (Skrills68) | clone at `/Data/Scarlet/sources/Valhalla-xmem`. xmem plus launcher, mouse handling, FSR 4 and AMD frame generation, started the same day as this line. Its README lists the faults the approach leaves: flickering, black distant buildings, missing sign parts — the bill for lazy coherence when the audit is not consulted |
| `coolfox` (DoubleGhosty), `kelvaroq` (stellarr-studio) | forks with their own fixes and their own numbers |
| vktory6/VKtory | AMD-focused, with a Rust D3D12-on-Vulkan backend (vkback) and the best memory notes anywhere |

## Rules in force

1. **Never launch the title, never allocate the GPU.** Our own process holds VRAM and tens of
   GB of RAM; the owner is off while playing, so anything measured with the agent awake is
   void. CPU-only work: logs, code, host tests, builds, CPU-only subcommands.
2. **Never ask the owner to run an experiment.** They have no time to test. Make the ordinary
   log answer by itself — every change prints its own row in a normal run — so one ordinary
   play session answers several questions.
3. **One variable per run**, and never mix a cache invalidation with a measurement run.
4. **Instruments before arguments.** A large change is justified by a measurement built first,
   not by a plausible story.
5. **Commits are Conventional Commits** - `feat(resident): ...`, imperative, subject within 72
   characters, body a paragraph on *why* rather than what. `feat`, `fix`, `perf`, `refactor`,
   `docs`, `test`, `ci`, `build`, `chore`, `revert`, and further types where a project-specific
   one says it better.
6. **Docs hold current state.** Superseded beliefs, the story of how a finding replaced an earlier
   one, and the account of any given round belong in the git log; `README.md` and `docs/` are the
   shortest accurate path to where the project stands, and stale text in them is a defect.
7. **When the owner says they are testing:** stop, revert anything uncommitted, confirm the
   installed build equals the staged one, confirm nothing of ours is running, and wait.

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
- **The reference line keeps the owner playing** until this one can boot the title. Never move
  its launcher or switch its worktree out.

## What exists

Six crates, each tested, each with its measurements in `docs/uma.md`:

| | |
|---|---|
| `crates/pool` | the pool: `MAP_FIXED_NOREPLACE` reservations at the title's addresses, 2 MB-aligned, anonymous transparent huge pages with no privileges, huge-page promotion reported by the kernel rather than assumed |
| `crates/gpu` | binds a pool range to the card: import, linear sampled image, and the test that proves it — *RTX 5070: 4096 words, 0 wrong, memory type #3*, the card reading bytes the CPU wrote with no upload between |
| `crates/watch` | who says a page was written: `scan::Scan` (asynchronous, answered by pagemap, ~300 ns a page) and `Watch` (blocking, event queue, ~20 µs a write); both refuse to start on a machine where they would report wrongly |
| `crates/resident` | where a resource lives this frame, from measured cost — sampling rate by locality, boundary copy amortised over the measured write period, payback inside a horizon; nothing is walked at end of frame |
| `crates/submit` | submission bookkeeping that costs what changed: writes name themselves, flushes read the list, guard spans merge — measured 0.002–0.003 ms a frame against 0.020 ms for the bare walk the reference shape paid |
| `crates/host` | the frame: pool, watch and residency together, with the host's own cost printed every frame — **median 127 µs, 0.38% of a 30 fps frame**, against the reference layer's 62 ms of `preparing` |

The architecture question is answered: **we can own the memory, the card samples our RAM correctly,
linear tiling is free with no padding, and watching the pool is affordable at 2 MB granularity.**
What is not answered is the title itself — see `docs/uma.md` for the open list.

## Next

1. **Answering the title's calls.** `crates/host` is the frame and its accounting; what is missing
   is the surface the title actually calls. The rule it must obey is now measured rather than
   assumed: `preparing`'s 62 ms is per-step work at ~132 ns a step, so a step that changes nothing
   must not reach any code at all — which is what `crates/submit` is for.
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
