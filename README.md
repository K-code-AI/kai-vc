# foundation

Our own compatibility layer for the Xbox Series title in `/Data/Scarlet/game`, built for
exactly one machine and nothing else.

**The bar: a steady 30 fps as the game renders it — not frame-generated — with Series S
visual parity.** Not maximum image quality. Performance, and a picture that matches the
console's lower tier.

This branch started empty on 2026-11-30 by the owner's instruction. No code is inherited.
Everything we learned is written down in `docs/` instead, and the earlier lines are
reference we draw from freely and adapt our own way:

| Source | What it is | How we treat it |
|---|---|---|
| `main` (tag `reference/victory-layer-20261130`) | the VIctory-based layer we built for a year of sessions: 12.3 fps median in a demanding area, crash fixed, still the thing the game is played with | reference; still ships; the launcher at `/Data/Scarlet/kai-vc/scripts/kai-launch.sh` is what starts the game today |
| `upstream` trustno1-coder/VIctory-NVIDIA | the base | ideas, patches, issues |
| `coolfox`, `kelvaroq`, foxhound | forks with their own fixes and measurements | ideas, patches |
| vktory6/VKtory | AMD-focused layer with a Rust D3D12-on-Vulkan backend (vkback) and the most honest memory notes anywhere | ideas; the closest existing thing to what our backend would be |

Nothing here is bound to any of them.

## Read these, in order

1. **`docs/knowledge.md`** — the facts that cost sessions. Read it before writing code;
   most ideas for this project have already been tried, measured, and sometimes disproved.
2. **`docs/workflow.md`** — how the project is worked, including the two rules that keep
   the human's time cheap: the agent never launches the game, and the log has to explain
   itself.
3. **`docs/decisions.md`** — append-only. Every choice with real consequences, with the
   reasoning that made it, so it can be revisited rather than re-litigated.
4. **`docs/handoff.md`** — where things are right now and what the next step is. Updated
   whenever work stops. If you have read this file, you can continue the project.
5. `docs/reference/` — the two long documents carried over from the reference line: the UMA
   assessment and the plan that preceded this branch.

## The machine

i5-12600KF (6P + 4E, 16 threads, **no AVX-512**) · RTX 5070 **12 GB** · 128 GB RAM ·
NVIDIA 615.78.08 · Linux, Wine via GE-Proton 11-15 · prefix `/Data/Scarlet/prefix` ·
game `/Data/Scarlet/game` · 16 GB ramdisk at `/mnt/ramdisk` · hard `RLIMIT_NICE` of 0.

## Status

Nothing runs yet — this is the empty start. The game is played today with the reference
build; see `docs/handoff.md`.
