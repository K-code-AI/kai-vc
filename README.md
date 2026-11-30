# foundation

Our own compatibility layer for the Xbox Series title in `/Data/Scarlet/game`, built for one
machine and nothing else. Started empty on 2026-11-30; no code inherited.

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
| `upstream` trustno1-coder/VIctory-NVIDIA | the base: code, issues, other people's measurements |
| `coolfox`, `kelvaroq`, foxhound | forks with their own fixes and their own numbers |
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
5. **When the owner says they are testing:** stop, revert anything uncommitted, confirm the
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
- **Spike before replacing vkd3d-proton** — one question: can memory we allocate be sampled as
  a texture? Second `VkDevice` over DMA-BUF, or a patch to vkd3d-proton's allocator.
- **The reference line keeps the owner playing** until this one can boot the title. Never move
  its launcher or switch its worktree out.

## Status and next

Nothing runs yet. **UMA is the priority** — not because it is the biggest number, but because
it is the decision that constrains everything built under it, and finding out late is how the
reference line would have got stuck. Read `docs/uma.md`: the console's memory verified, what
this kernel and driver actually offer (measured today), the three ways to bridge RAM and the
card, what UMA buys and what it does not, and the spike that decides the architecture.

1. **The UMA spike** — enumerate this driver's extensions and memory types, then alias 1 GB
   three ways and sample it from a shader by each route. It answers whether we own memory,
   through which bridge, and therefore what the layer looks like.
2. **Per-kind memory table** — MB/frame copied to the card, read by the CPU afterwards, read by
   the card in place, by title memory kind. The number that says how much of the 51.6 ms of
   copies UMA can actually delete.
3. **Frame attribution** in every ordinary log: preparing / copies out / copying back / on card.
4. **One scene at steady 30 fps, screenshots compared** against the reference build.
