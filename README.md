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

**Done, and the architecture question is answered.** The UMA spike ran on this machine and on
the title's memory rather than in theory (`docs/uma.md` holds all of it, with the numbers):

- **We can own the memory.** An image bound to our own `mmap` allocation imports on this driver
  (`VK_EXT_external_memory_host`, system type #3), the card copies through it both ways, and the
  **texture unit samples it correctly** - 1,048,576 of 1,048,576 texels - at 2.4x the cost of
  VRAM. Optimal tiling cannot be host-backed, which forces the tiering rather than leaving it
  optional: hot resources optimal in VRAM, the cold tail linear in the pool.
- **Watching the pool is affordable.** A write-protect fault on a 2 MB page costs 4 microseconds,
  1.2% of a frame; the 115 MB/frame the title actually moves is 58 faults, 0.2 ms. At 4 KB pages
  it would be 70 ms and fatal, so huge pages are a requirement, obtained through a
  `memfd_create(MFD_HUGETLB)` - the shared route, which is also the one that gives a descriptor
  for a second view or a device import. `userfaultfd` needs `CAP_SYS_PTRACE` here
  (`vm.unprivileged_userfaultfd = 0`), which is a reason to take the capability, not to relax the
  machine.
- **The copies are not bandwidth-bound.** 115 MB per frame crosses the boundary at an effective
  1.39 GB/s on a link that does roughly twenty times that, and 890 KB of readback costs 20 ms
  with none of it attributed to waiting - 45 MB/s. So the win is deleting host work per
  operation, and a layer that batches wins most of it.

**Next:**

1. **Layout - answered.** Linear tiling costs nothing on this driver and the driver's linear pitch
   has zero padding, so **no swizzle is ever needed**: the CPU writes rows as the title has them.
   But residency costs 2.4x read in order and **16x read scattered (1.4 GB/s)**, while VRAM does not
   care which. The tier is therefore drawn by **access pattern first, hotness second** - see the
   matrix in `docs/uma.md`.
2. **A host design that does not reproduce `preparing`.** It is 62 ms of our own code against 22.6
   ms on the card, and it is the other half of the 30 fps problem; the batch lesson above applies
   to it most of all.
3. **The layer's skeleton.** `crates/pool` is the pool and the residency rule, tested; `crates/gpu`
   binds it to the card and the test proves it - *"RTX 5070: 4096 words, 0 wrong, memory type #3"* -
   the card reading bytes the CPU wrote, with no upload between. Next is what sits above them: the
   host that answers the title's calls, with frame attribution (preparing / copies / copying back /
   on card) in the ordinary log from the first commit that renders.
4. **One scene at steady 30 fps, screenshots compared** against the reference build.
