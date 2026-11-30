# The unified-memory question, and what it would actually take

Written 2026-11-30 after the first long run on this machine (27 minutes, `2cee9d05`,
median 12.3 fps in a demanding area) because that run said where the time is, and it
is not on the card:

    preparing 57.7 ms | copies out 33.2 (max 233.4) | copying back 18.4 | on the card 20.5

About 110 ms of host work per frame against 20.5 ms of GPU work. The card is idle
most of the frame. Every one of those three host numbers exists because this is not
the console: the title was written for a machine where its GPU memory and its CPU
memory are the same physical pool, and here they are not, so bytes the title wrote
once in "its" memory have to be moved into a resource the GPU owns, and bytes the
shaders wrote have to be moved back for the CPU to read.

So: is fixing that the next big thing, and can we take it from someone who has done
it? Short answer: **the analysis is worth taking now; the mechanism cannot be taken
at all, and the numbers say it would not fit on this card as built.**

## What VKtory did

[vktory6/VKtory](https://github.com/vktory6/VKtory) runs the same title on Linux +
AMD by writing its own Vulkan backend, **vkback**, instead of going through
vkd3d-proton. On a `greenfield/memory` branch they have `greenfield/umem`, and
[their own write-up](https://github.com/vktory6/VKtory/blob/main/docs/learnings/memory-placement.md)
states the goal exactly as we would want it:

> title GPU memory lives at the title's own CPU addresses, but is real GPU memory
> (VRAM or GTT), so the GPU reads it in place with no per-frame copies.

Mechanism: `VK_EXT_map_memory_placed`, dma-buf export, and `mmap(MAP_FIXED |
MAP_SHARED)` - any number of coherent CPU views of one allocation, at 4 KiB offsets,
in VRAM through large-BAR, in GTT cached, or in GTT write-combined. They found exact
GPU-VA-equals-title-VA is impossible on RADV (it hands out only the high VA range)
and that it does not matter, because the title's shaders reach memory through its own
t254 directory rather than by address identity.

## The reason we cannot take it, which is architectural and not a missing switch

`grep` for `map_memory_placed` or `external_memory_host` in this tree returns
nothing, and not because nobody looked: **this layer never touches Vulkan.** It
presents D3D12 and hands everything to vkd3d-proton, which owns the `VkDevice`,
chooses the Vulkan memory types, and does the importing. Placing a mapping at a
chosen virtual address, exporting a dma-buf, mmapping over the title's address space
- all of that happens below the level this project exists at.

The [extension's own proposal](https://docs.vulkan.org/features/latest/features/proposals/VK_EXT_map_memory_placed.html)
notes it can be emulated with `VK_EXT_external_memory_host` (a memfd plus a
conventional `mmap`, imported). That route is also a driver-and-backend matter: it
still needs the allocation to be made by something we control.

So "adopt their umem" is not a port. It is the choice to stop using vkd3d-proton and
own the backend - which is what vkback is, and is measured in months, not weeks.
Worth deciding deliberately; not worth stumbling into.

## What is worth taking today, at no risk

**Their per-kind memory table.** `VICTORY_MEMORY_TABLE=1`, one 12-minute world run,
MB per frame by the title's own memory kinds:

| Kind | GPU reads | CPU writes | Read-back | Where they put it |
| --- | --- | --- | --- | --- |
| 0x801 (GPU-only) | ~680 | 0 | 0 | VRAM |
| 0x2404 (write-combined) | 291 (+406 via pool views) | ~3 | 0.06 | VRAM or GTT-WC |
| 0x22004, 0x2004 (cached) | ~2 | | | GTT |
| 0x1 | protection changes after commit, so VirtualProtect must be tracked | | | |

That table is the question we need answered about ourselves, and we cannot ask it
today: **of the 33.2 ms of copies out, how many megabytes are of memory the CPU
writes once and never reads back?** Those are the only candidates for anything
in-place. Everything the CPU reads again must stay in normal host memory, and no
placement trick changes that.

**Their bandwidth cliff, which is the rule the whole design hangs on** (their
machine, CPU reads):

| Memory | CPU read |
| --- | --- |
| VRAM over large-BAR | 0.02 GB/s |
| GTT write-combined | 0.16 GB/s |
| GTT cached | 25-28 GB/s |

> **Anything the CPU reads must not be in VRAM or GTT-WC.** This also explains why
> the old D3D12 path can only use umem with everything forced to GTT: that path still
> CPU-reads title memory to copy it.

That sentence is about us. Our DirectStorage decode and our texture fill *are* the CPU
reading title memory; they are the reason the copies exist. Removing the copies means
moving that work onto the card, not finding a cleverer mapping.

## The number that says it would not fit here as built

They measure the title's need at about **11.7 GB** (4.6 GB of heaps + 7.1 GB of page
pool) and say VRAM need is **10-11.3 GB of 14.5 GB usable** - on a 16 GB card, "it
fits, but not with much room".

This machine has 12 GB, and a local process holds most of it: our own run peaked at
**9,416 MB held against a 9,629 MB budget**, with 2-1,698 MB free in texture blocks.
In-place-everything needs more card than we can get, so it would need the demotion
path they have not settled (`VKB_DEMOTE=1`, "saved 0.6-0.85 GB of GTT net,
*inconclusive*").

And their pool warning is exactly the failure we would hit: the title maps nearly all
its physical pages into views within 20 seconds of start - 72,567 views, 7.1 GB of
4 MiB chunks backed - so a buffer object is resident from its allocation and the pool
costs its full size in system RAM: one of their runs "dropped MemAvailable from 19 to
9.5 GB and was stopped".

## What their own result says, honestly

On the D3D12 path they measured 14.3 fps against 10.8 on the same base, and their
note refuses the obvious reading:

> The speedup on the D3D12 path most likely comes from guards replacing write-watch on
> umem ranges, not from in-place reads. The D3D12 path still copies. *Inconclusive*
> (one run each).

One run each, attributed to a different mechanism, with the stale-frame check still
open ("Nobody has compared screenshots yet"). That is not a foundation to build on; it
is a promising instrument panel.

## What to do, in order

1. **Build the table here first.** A diagnostics-only count, per title memory kind, of
   MB per frame copied out, of which how much was read by the CPU afterwards and how
   much was read back from the card. It is our own work, it changes no policy, and it
   is the only measurement that says whether in-place placement is worth anything on
   this machine. If most of the 33.2 ms is memory the CPU writes and never reads
   again, the argument for owning the backend gets strong. If it is not, the time is
   in preparing and it is a different fight - which the same run hints at: preparing
   is 57.7 ms, bigger than the copies.
2. **Take the cheap submission parallelism that is already in this tree** while that
   is measured: `VICTORY_OFF_LINE` moves the card steps' slot writes off the
   submitting thread onto the sender, which was idle 30 ms in the measurement quoted
   in `host.rs`, for frames about 1.7 ms shorter; it needs `VICTORY_SUBMIT_SPLIT`,
   which is on. `VICTORY_ASK_FIRST` begins the submission's one asking on its own
   thread beside the planning. Both are `asked_for!`, so both are off until named,
   and NVIDIA-tuned forks run them by default.
3. **Only then** decide about owning the backend, with our own table in hand and the
   9.6 GB ceiling stated plainly in the same document.

Sources: [VKtory memory-placement learnings](https://github.com/vktory6/VKtory/blob/main/docs/learnings/memory-placement.md),
[`VK_EXT_map_memory_placed` proposal](https://docs.vulkan.org/features/latest/features/proposals/VK_EXT_map_memory_placed.html),
our run `victory-nvidia-play-20261130-123338-352.log`.
