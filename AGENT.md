## Rules in force

1. **Don't launch the title, Limited GPU Availability.** Our own process holds VRAM and tens of
   GB of RAM; the agent is off while playing, so anything measured with the agent awake is
   void. CPU-only work: logs, code, host tests, builds, CPU-only subcommands. Or light GPU work.
2. **Never ask the owner to run an experiment unless necessary.** They have no time to test everything. Make the ordinary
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
8. ** Keep source updated** Periodically pull on the source mentioned in the readme,
   some of their ideas could be ported over and help us
