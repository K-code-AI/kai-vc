#!/usr/bin/env bash
# Put the newest kai-vc build where the launcher looks for it, keeping the file
# it replaces. Nothing is launched and no card is touched; this only copies.
#
#   scripts/kai-install.sh            newest dist build -> /Data/Scarlet/game
#   scripts/kai-install.sh <dir>      ... -> <dir> instead
set -euo pipefail

GAME="${1:-/Data/Scarlet/game}"
DIST=/Data/Scarlet/kai/dist

newest=$(ls -1d "$DIST"/kai-vc-*/ 2>/dev/null | while read -r d; do
  [ -f "$d/victory.exe" ] && printf '%s %s\n' "$(stat -c %Y "$d/victory.exe")" "$d"
done | sort -rn | head -1 | cut -d' ' -f2-)

[ -n "$newest" ] || { echo "no build under $DIST/kai-vc-*"; exit 1; }

src="$newest/victory.exe"
dst="$GAME/victory.exe"

# The markers are strings only recent builds contain. A target without them is
# an old build, which is how a whole evening of testing came to prove nothing.
# Chosen again after the 2026-11-29 sync with upstream main: VICTORY_PRESENT_QUEUE
# and VICTORY_SWEEP_CARD_FIRST are gone from upstream's design (the present thread
# is being redone as their #2346), so asking for them would refuse a good build.
have() { grep -ac -- "$1" "$2" 2>/dev/null || true; }
missing=""
for s in 'timeout /t 3 /nobreak' VICTORY_ATOMIC_SUB_LOOP 'build=release commit=' VICTORY_ASYNC_QUEUE; do
  [ "$(have "$s" "$src")" -gt 0 ] || missing="$missing $s"
done
[ -z "$missing" ] || { echo "refusing: the new build itself lacks:$missing"; exit 1; }

before=""
if [ -f "$dst" ]; then
  before=$(md5sum "$dst" | cut -c1-32)
  old_missing=""
  for s in 'timeout /t 3 /nobreak' 'build=release commit='; do
    [ "$(have "$s" "$dst")" -gt 0 ] || old_missing="$old_missing $s"
  done
  bak="$GAME/victory.exe.pre-install-$(date +%m%d-%H%M)-${before:0:8}"
  cp -p "$dst" "$bak"
  echo "kept the file you had: $bak"
  [ -z "$old_missing" ] || echo "  it was an older build: no$old_missing"
fi

cp "$src" "$dst"
after=$(md5sum "$dst" | cut -c1-32)
echo "installed $(basename "$newest")  md5 ${after:0:8}  $(stat -c %s "$dst") bytes"
[ "$before" = "$after" ] && echo "  (that was already the file in place)"

# The pdb goes beside the dist folder, not into the game folder: the crash
# symboliser reads it from there and the game directory stays as the title sees it.
h=$(basename "$newest" | sed 's/^kai-vc-//')
[ -f "$DIST/pdb/victory-$h.pdb" ] && echo "debug database: $DIST/pdb/victory-$h.pdb"
echo "nothing was started. run the game yourself when you want it tested."
