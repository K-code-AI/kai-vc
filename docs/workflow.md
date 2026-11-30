# How this project is worked

Written so that anyone — including whoever picks this up in three weeks — can continue
without asking. The shape of the work matters as much as the code, because the scarce
resource is not compute: it is the human's time and the small number of real game runs.

## The two rules everything else follows from

**1. The agent never launches the game and never allocates the GPU.** The agent's own
process holds VRAM and tens of gigabytes of RAM; the human is off while they play, and any
measurement taken with the agent awake is worthless. Allowed work: reading logs, editing
code, host-side tests, cross-builds, and CPU-only subcommands of the layer itself.

**2. The human does not run experiments on request.** They said plainly they have no time to
test. So: never ask them to try a switch, rebuild, or measure something. Instead make the
ordinary log answer the question by itself — every change prints its own row in a normal
run, and the verdict reports its own baseline — so one ordinary play session answers several
questions at once.

## The loop

1. **Read the log** of the last real run. Find the biggest number, not the most interesting.
2. **Form one hypothesis** about that number, and say what evidence would refute it.
3. **Change one thing.** One variable per run, because a win nobody can attribute is worth
   less than a slower answer that says which change it was.
4. **Build, and gate on the CPU.** The gate must be fast enough to run every time and must
   never touch the card.
5. **Ship it to the place the game is started from**, and update the handoff and the running
   notes in the same commit.
6. **The human plays when they can.** The log comes back; the verdict compares it against the
   recorded baseline automatically.
7. **Commit the measurement**, not just the code — including when the change did not help.

When the human says they are about to test: stop, revert anything uncommitted, check that the
installed build matches the staged one, confirm nothing of ours is running, and wait.

## Making the log do the work

- The release build's ordinary log has to be readable by someone who was not in the room.
  Rows for: frame time, where the frame went (preparing / copies out / copying back / on the
  card), what was refused, what was deferred, what was not drawn, and what memory was where.
- A change that cannot be seen in the log is a change that cannot be evaluated. Instrument it
  first, then decide whether to make it.
- **Never mix a cache invalidation with a measurement run.** Wiping an 11 GB translated-shader
  cache in the same session as a change makes both unreadable.
- Distinguish a build stamp from a source stamp in every log line that claims a comparison, or
  the verdict silently compares the wrong pair.

## Deciding by measurement

- A rewrite is justified by an instrument built *before* it, that says what it would buy. Two
  exist as tasks: the per-kind memory table, and the "can our memory reach a texture the
  sampler reads" spike.
- Prefer the cheap measurement that bounds the answer over the expensive change that answers
  it exactly.
- Record negative results in `knowledge.md`. They are the expensive kind and the first to be
  forgotten.

## Drawing from the other lines

Freely, and adapted our own way — that is the owner's standing instruction. Mechanically:

- Poll the sources' open PRs regularly; read `head.label` and `head.sha` from the API, fetch
  that branch, and diff `sha^ sha`. For a multi-commit PR diff base to `FETCH_HEAD`, and check
  the file count against the API's `changed_files` before trusting it.
- Never pipe a patch into `git apply`; check it applies to *our* tree first.
- **Beware the wholesale take.** Adopting a whole file from a fork can compile while silently
  deleting our own fixes in that file, because their version is self-consistent. Port the
  behaviour, not the file, when they overlap.
- Take in small batches with a build and a gate between each. Name the source and sha in the
  commit message so the debt is traceable.
- Numbers from other people's hardware are hypotheses, not results. Their card, their CPU and
  their driver are not ours.

## Code conventions

- Rust, edition 2021, `rustfmt.toml` in the repo so formatting is settled once and never
  appears in a diff. (The reference line forbade `cargo fmt` because its tree had drifted; we
  start clean instead.)
- No async runtime: the frame path needs to be inspectable, and a task switch in the wrong
  place is exactly the bug class we chase.
- Comments say *why*, and carry the measurement that justified the line. A comment that only
  restates the code is removed.
- British spelling, consistent across code and docs.
- Every module doc states what problem the module exists for, in one or two sentences.

## Documentation discipline

This is the part that makes the project resumable, and it is not optional:

- **`docs/handoff.md`** — current state and the next step, updated whenever work stops. Read
  this first after a break.
- **`docs/decisions.md`** — append-only; a decision gets an entry with context, choice,
  consequences, and what would reopen it. Never edit an old entry; supersede it.
- **`docs/knowledge.md`** — facts with evidence. Negative results included.
- **`docs/findings/<topic>.md`** — anything that took more than a session to establish.
- Commit messages: what changed, and the measurement or observation that made it worth doing.
  The reference line's history is a working example of the style.
