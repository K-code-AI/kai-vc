#!/usr/bin/env bash
# Stage a milestone: build both profiles, put them under dist named for the
# commit, prove they are that commit, install, and prune the oldest folder.
#
#   scripts/kai-stage.sh            build, stage, verify, install, prune
#   scripts/kai-stage.sh --no-build stage what is already built
#
# Why this file exists. Every milestone for a day and a half ended with the same
# four commands, run by hand, and one of them was wrong: the release profile was
# built, and the diagnostics exe was copied out of `target/.../diag/` whether or
# not anything had rebuilt it. So the folder named for a commit held a
# diagnostics binary from some older, dirtier one. It was found by asking the
# staged file what it was: `victory-diag.exe config`, staged next to a
# `victory.exe` built as `7173852a`, answered `aaaa7589-dirty`. Nothing else in
# the flow could have shown it - the release half was right, the folder name was
# right, and the diagnostics exe is the half you only reach for after a run goes
# wrong, which is exactly when a wrong one costs an evening.
#
# The proof is a string search, not a launch. The build stamps the commit into
# the binary, so `grep -c <sha>` on the file says whether this build carries it,
# and `grep -c <sha>-dirty` says it was built from a tree with uncommitted work.
# Nothing is started and no card is touched.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.." || exit 1
export PATH="$HOME/.cargo/bin:$PATH"

target=x86_64-pc-windows-msvc
DIST=/Data/Scarlet/kai/dist
KEEP=8
build=1
[ "${1:-}" = "--no-build" ] && build=0

branch=$(git rev-parse --abbrev-ref HEAD)
head=$(git rev-parse --short HEAD)
dirty=$(git status --porcelain | wc -l)
if [ "$dirty" -ne 0 ]; then
  echo "refusing to stage: the tree has $dirty changed file(s); commit first,"
  echo "or a folder named $head will hold a build that is not $head."
  exit 1
fi

if [ "$build" -eq 1 ]; then
  # The stamp comes from git and cargo will not rebuild a binary whose sources
  # are unchanged, so the refs are touched to make both profiles pick up this
  # commit. Forgetting this ships the previous build under a new name.
  touch .git/HEAD ".git/refs/heads/$branch"
  echo "building release at $head"
  cargo xwin build --release -p victory --target "$target" --offline
  echo "building the diagnostics profile at $head"
  cargo xwin build --profile diag --features diagnostics -p victory --target "$target" --offline
fi

rel="target/$target/release/victory.exe"
diag="target/$target/diag/victory.exe"
pdb="target/$target/release/victory.pdb"
for f in "$rel" "$diag"; do
  [ -e "$f" ] || { echo "missing $f; run this without --no-build"; exit 1; }
done

# The proof, before anything is copied anywhere.
for f in "$rel" "$diag"; do
  if ! grep -aqc -- "$head" "$f" >/dev/null 2>&1; then
    echo "$f does not carry the stamp $head; it is some other build and will not"
    echo "be staged under that name."
    exit 1
  fi
  if grep -aqc -- "$head-dirty" "$f" >/dev/null 2>&1; then
    echo "$f was built from a dirty tree ($head-dirty); rebuild after committing."
    exit 1
  fi
done

here="$DIST/kai-vc-$head"
mkdir -p "$here" "$DIST/pdb"
cp "$rel" "$here/victory.exe"
cp "$diag" "$here/victory-diag.exe"
cp "$pdb" "$DIST/pdb/victory-$head.pdb"
echo "staged $here"
ls -1 "$here" | sed 's/^/  /'

scripts/kai-install.sh

# Keep the newest $KEEP folders and never the one just made, whatever its date.
ls -1dt "$DIST"/kai-vc-*/ 2>/dev/null | tail -n +$((KEEP + 1)) | while read -r old; do
  echo "pruning $old"
  rm -rf "$old"
done

echo "staged, installed and verified at $head"
