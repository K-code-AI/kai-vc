#!/usr/bin/env bash
# What a run did, from its log, in one screen: the frame lines, the shaders it
# refused, the errors worth reading, and how it ended.
#
#   scripts/kai-log.sh                 newest log it can find
#   scripts/kai-log.sh <file|folder>   a run's log, or a folder holding them
#
# Where to look: $VICTORY_LOG_DIR, then $WINEPREFIX's and $HOME's victory logs.
set -uo pipefail

strip() { sed 's/\x1b\[[0-9;]*m//g'; }

pick() {
    local -a dirs=()
    [ -n "${VICTORY_LOG_DIR:-}" ] && dirs+=("$VICTORY_LOG_DIR")
    [ -n "${WINEPREFIX:-}" ] && dirs+=("$WINEPREFIX/drive_c/users/$USER/AppData/Local/victory/logs")
    dirs+=("$HOME/.local/share/victory/logs" "$HOME/AppData/Local/victory/logs")
    for d in "${dirs[@]}"; do
        [ -d "$d" ] && ls -1t "$d"/*.log 2>/dev/null && return
    done
    return 1
}

target=${1:-}
if [ -z "$target" ]; then
    log=$(pick | head -1) || { echo "kai-log: no play log found; set VICTORY_LOG_DIR" >&2; exit 1; }
elif [ -d "$target" ]; then
    log=$(ls -1t "$target"/*.log 2>/dev/null | head -1)
else
    log=$target
fi
[ -f "$log" ] || { echo "kai-log: nothing at $log" >&2; exit 1; }

echo "== ${log##*/}  ($(stat -c %y "$log" 2>/dev/null | cut -c1-16), $(du -h "$log" | cut -f1))"

echo "-- frame lines (last 8)"
strip < "$log" | grep -aoE "[0-9.]+ fps, [0-9.]+ ms/frame \([0-9.]+ preparing[^)]*\)" | tail -8 | sed 's/^/   /'
strip < "$log" | grep -aoE "[0-9.]+ fps, [0-9.]+ ms/frame" | head -1 | sed 's/^/   first: /'

echo "-- shaders refused (draws dropped)"
refused=$(strip < "$log" | grep -aoE "hash=[0-9a-f]{16} error=.*" | sort -u || true)
if [ -n "$refused" ]; then printf '%s\n' "$refused" | head -8 | sed 's/^/   /'; else echo "   none"; fi

echo "-- errors, most frequent first"
strip < "$log" | grep -a " ERROR " \
    | sed -E 's/^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]+Z? +//; s/^ +ERROR +//; s/\[[0-9]{2}[-:][0-9]{2}[-:][0-9]{2}\]//g; s/\[[0-9]+s:[0-9]+ms:[0-9]+us\]//g; s/tid:[0-9]+/tid/; s/[0-9]{3,}/N/g' \
    | sort | uniq -c | sort -rn | head -5 | sed 's/^/   /' | cut -c1-130 || true

echo "-- how it ended"
strip < "$log" | tail -3 | sed 's/^/   /' | cut -c1-140

if [ -n "${WINEPREFIX:-}" ]; then
    d=$(find "$WINEPREFIX" -name '*.dmp' -newer "$log" 2>/dev/null | head -1)
    [ -n "$d" ] && echo "-- a crash dump newer than this log: ${d##*/}"
fi
