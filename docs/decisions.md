# Decisions

Append-only. A decision is superseded, never edited — add a new entry that says which one it
replaces and why the context changed.

---

## 0001 — Start the new line empty

**Date** 2026-11-30 · **Status** active

**Context.** The reference line is a year of sessions on a base we did not choose, and its
shape — a Windows executable, a memory model inherited from the console's, a submission path
that grew around one thread — encodes decisions we no longer agree with. The owner released
us from it: Linux-only is fine, the single exe may go, and a branch from scratch carrying what
we learned is authorised. Then: the new branch should start empty, and be the project's main
line, with the others kept as reference.

**Decision.** `foundation` is an orphan branch with no inherited code. The knowledge transfers
as writing (`docs/`), not as commits. `main` and the upstreams are reference. `foundation` is
the default branch of the remote.

**Consequences.** We cannot `git cherry-pick` a fix from the reference line into here; a port
becomes a rewrite in our own shape, which is slower per fix and better per line of code. The
playable build does not live here, so this repo cannot be the thing the human launches until
there is something to launch — the reference line stays alive for that.

**Reopens if** the reference line stops being able to boot the title, making it unusable as a
comparison baseline.

---

## 0002 — Rust, with one named exception

**Date** 2026-11-30 · **Status** active

**Context.** The owner offered any language. The temptation is C++, because the layer we might
replace — vkd3d-proton — is C++, and because Vulkan, DMA-BUF, `mmap` and `userfaultfd` are C
APIs with C++ examples everywhere.

**Decision.** Rust for our layer. C++ is allowed only as the deliberate, contained exception in
0003, and C libraries (SPIRV-Tools, glslang, a container decoder) may be used over FFI from
either.

**Why.** Three reasons, in order of weight.

1. **Every source we draw from is Rust** — verified in this repo's remotes: upstream, cool_fox
   and kelvaroq are Rust workspaces, and VKtory's vkback, the closest existing D3D12-on-Vulkan
   implementation to what we would write, is Rust too. The owner granted us to take and adapt
   freely; a language mismatch is precisely what turns free code into a rewrite. This is the
   strongest argument and it is entirely about leverage, not taste.
2. **Our measured bottleneck is not language-bound.** `preparing` 57.7 ms against 20.5 ms on
   the card is 370 lock acquisitions a frame, refreshes that copy nothing, and work on the
   wrong thread. C++ makes none of those cheaper. A language change would spend months to
   improve the part that is not the problem.
3. **The two hardest surfaces are exactly where the type system pays**: a console API surface
   of thousands of entry points reached from untrusted title pointers, and a memory model whose
   whole purpose is to stop a CPU reader touching card memory. We already know, from the patch
   race in `knowledge.md`, what a data race in this code costs: several test sessions and a
   crash that looked like the title's fault.

**Consequences.** We write more of the C-adjacent plumbing ourselves than a C++ project would,
and we hold our own `unsafe` for the PE mapping and the Vulkan bindings. Edition 2021, `rustfmt`
configured in-repo so formatting never enters a diff, no async runtime.

**Reopens if** the spike in 0003 shows the work is mostly inside someone else's C++ rather than
around it.

---

## 0003 — Own the device, but spike before replacing vkd3d-proton

**Date** 2026-11-30 · **Status** active

**Context.** D3D12 forces a sampled texture into a VRAM heap, so 128 GB of RAM cannot buy
texture capacity through this API (`knowledge.md`). Anything that wants unified placement must
own a `VkDevice`. Writing a D3D12 front end is years; vkd3d-proton is that work already done,
and it is C++ — which is where the language exception lives.

**Decision.** Before choosing between *our own backend* and *a fork of vkd3d-proton whose
memory comes from our pool*, run one spike that answers a single question: **can memory we
allocate reach a texture the sampler reads?** Two routes to test — a second device sharing
through DMA-BUF or an opaque fd, and a patch to vkd3d-proton's allocator. Whichever answers
yes, answers cheaply.

**Consequences.** The rewrite is gated on measurement rather than enthusiasm, and the answer
picks the language for one component rather than the whole project. If both routes fail, the
rewrite is total and we would rather learn that in a week than in a quarter.

**Reopens when** the spike reports.

---

## 0004 — The reference line keeps the human playing

**Date** 2026-11-30 · **Status** active

**Context.** The game is played today with `reference/victory-layer-20261130` — 12.3 fps
median in a demanding area, crash fixed. Nothing here runs yet.

**Decision.** The reference line continues to receive the cheap wins and stays installed at
`/Data/Scarlet/game/victory.exe`, launched by
`/Data/Scarlet/kai-vc/scripts/kai-launch.sh`, until `foundation` can boot the title and be
played. Its worktree is never switched out from under the launcher.

**Consequences.** Two worktrees, and the temptation to fix something twice. The rule: a fix
belongs to whichever line can ship it to the human first, and the knowledge goes in
`knowledge.md` once for both.

**Reopens when** `foundation` reaches the vertical slice in `handoff.md`.

---

## 0005 — Build the instruments before the argument

**Date** 2026-11-30 · **Status** active

**Context.** Two big directions compete — attack `preparing` (57.7 ms, our own host code) or
attack memory placement (the card's 0.5 GB shortfall and the copies). Both are plausible and
both have been argued from first principles before, unproductively.

**Decision.** Two instruments, built before either direction is chosen: the **per-kind memory
table** (MB per frame of card reads, CPU writes, and read-back, by title memory kind) and a
**frame-attribution row in the ordinary log** that keeps reporting where the frame went after
each change. Both are diagnostics and change no policy.

**Consequences.** Some delay before the large changes, and a permanent habit: the log carries
the evidence for whatever we did, so a regression is attributed rather than debated.

**Reopens when** both instruments report, at which point the direction is recorded here as a
new decision.
