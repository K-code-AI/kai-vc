#!/usr/bin/env bash
# Put the newest kai-vc build where the launcher looks for it, keeping the file
# it replaces. Nothing is launched and no card is touched; this only copies.
#
#   scripts/kai-install.sh            newest dist build -> /Data/Scarlet/game
#   scripts/kai-install.sh <dir>      ... -> <dir> instead
set -euo pipefail

GAME="${1:-/Data/Scarlet/game}"
DIST=/Data/Scarlet/kai/dist

# The newest build, whether it is staged under dist or still in the build tree.
# Reading only dist was a trap that ran for an evening: a build made and not
# copied lands nowhere, the installer installs the newest STAGED file, says
# "already the file in place", and the game folder keeps an older program than
# the one that was just compiled - which is exactly how a test can prove nothing.
newest=$( {
  for d in "$DIST"/kai-vc-*/; do
    [ -f "$d/victory.exe" ] && printf '%s %s\n' "$(stat -c %Y "$d/victory.exe")" "${d%/}"
  done
  # Only the release build of the build tree. The diagnostics build lands in
  # target/.../diag/ and is built last most evenings, so as a candidate it won
  # on mtime once and put an instrumented program where the game looks for the
  # ordinary one - which costs frame rate on its own account and quietly
  # invalidates whatever the next run was meant to measure.
  t=target/x86_64-pc-windows-msvc/release/victory.exe
  [ -f "$t" ] && printf '%s %s\n' "$(stat -c %Y "$t")" "$(dirname "$t")"
} 2>/dev/null | sort -rn | head -1 | cut -d' ' -f2-)

[ -n "$newest" ] || { echo "no build under $DIST/kai-vc-* or in target/"; exit 1; }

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

# Which commit the program carries, asked of the program's own bytes: a build
# from before the last commit and a build from after it differ by nothing a user
# can see, and the log's `commit=` is the only thing that tells a run apart.
head_sha=$(git -C "$(dirname "${BASH_SOURCE[0]}")/.." rev-parse --short HEAD 2>/dev/null || echo "")
if [ -n "$head_sha" ] && [ "$(have "$head_sha" "$src")" -eq 0 ]; then
  echo "note: this build does not carry HEAD ($head_sha): it was made from an earlier tree."
  echo "      touch apps/victory/build.rs and rebuild if that is not what you meant."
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
