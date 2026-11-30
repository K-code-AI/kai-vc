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
| `VK_EXT_external_memory_host` | the name **is** in `libnvidia-glcore.so.620.73.04` (one hit). Not proof of support — [the extension imports host allocations into `VkDeviceMemory`](https://registry.khronos.org/VulkanSC/specs/1.0-extensions/man/html/VK_EXT_external_memory_host.html) and [NVIDIA developers have been asked for it](https://forums.developer.nvidia.com/t/add-support-for-vk-ext-external-memory_host-in-the-future-release/123334). **Only enumerating device extensions settles it**, which touches the GPU, so it is a spike task and not a claim. |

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
