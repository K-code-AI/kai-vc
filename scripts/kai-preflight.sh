#!/usr/bin/env bash
# Is the card free enough to test the game? Says so, or says what is in the way.
#
# The title's own budget maths ask for roughly 8.4 GB on this machine after its
# headroom, and a run that starts with less than that available does not fail
# loudly: it streams, evicts and crawls, or dies in a cutscene, and the log then
# looks like a code problem. A local model server holding 9 GB does exactly this.
#
#   scripts/kai-preflight.sh          check and report (exit 0 ok, 1 not ok)
#   NEED_MB=4096 scripts/kai-preflight.sh
set -uo pipefail

need=${NEED_MB:-8700}
say() { printf '%s\n' "$*"; }

if ! command -v nvidia-smi >/dev/null 2>&1; then
    say "kai-preflight: no nvidia-smi; cannot check the card."
    exit 2
fi

free=$(nvidia-smi --query-gpu=memory.free --format=csv,noheader,nounits 2>/dev/null | head -1)
if ! [ "${free:-0}" -eq "${free:-0}" ] 2>/dev/null; then
    say "kai-preflight: nvidia-smi did not answer; cannot check the card."
    exit 2
fi
total=$(nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits 2>/dev/null | head -1)

say "card: ${free} MB free of ${total} MB  (the game wants about ${need} MB)"

if [ "$free" -ge "$need" ]; then
    say "  fine - go ahead."
    exit 0
fi

say "  NOT ENOUGH. Something is holding the memory:"
nvidia-smi --query-compute-apps=pid,process_name,used_memory --format=csv,noheader 2>/dev/null \
    | while IFS=, read -r pid name mem; do
        mb=$(printf '%s' "$mem" | tr -dc '0-9')
        [ -n "$mb" ] || continue
        cmd=$(ps -o args= -p "${pid// /}" 2>/dev/null | cut -c1-72)
        say "     pid ${pid// /}  ${mb} MB  ${cmd:-$name}"
      done
say "  Stop that, or the run measures the wrong thing."
exit 1
