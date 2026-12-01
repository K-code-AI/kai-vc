#!/usr/bin/env bash
#
# Build every DLL this layer provides, lay them out under the names the title binds to, and prove the
# whole import surface resolves — without touching the game directory and without launching the title.
#
#     scripts/stage.sh              build, stage, census
#     scripts/stage.sh --no-build   stage and census what is already built
#
# # Why a staging directory rather than installing into the game
#
# The owner is playing the reference layer out of `/Data/Scarlet/game` right now. Overwriting `xmem.dll`
# there would stop that working mid-session, and "keep the owner playing" outranks our convenience. So the
# built set lives in `stage/`, and the step that puts it in front of the title is a separate, deliberate
# one that a human takes.
#
# # What the census at the end is for
#
# A DLL resolving by name is half the question; the loader also has to find every function the title asks
# for inside it, and a missing one fails the load before `main`. The census runs from `stage/`, where our
# DLLs are the application directory, and the title's own DLLs are symlinked in so that nothing is reported
# missing for the wrong reason. It loads with `DONT_RESOLVE_DLL_REFERENCES`, so no `DllMain` of ours or of
# Wine's runs: this is a read of export tables, not a run of anything.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TITLE="/Data/Scarlet/game/game_scarlett_master.exe"
STAGE="$ROOT/stage"
TARGET="x86_64-pc-windows-msvc"
PREFIX="$ROOT/.wine-probe"

# The rustup toolchain is the one with the Windows target; the distro cargo has no such thing.
export PATH="$HOME/.cargo/bin:$PATH"

# package name              the name the title's import table uses
LIBS=(
  "xmem      xmem.dll"
  "xg        xg_xs.dll"
  "d3d12x    d3d12_xs.dll"
  "chad      chad.dll"
  "acphal    AcpHal.dll"
  "xapu      xapu.dll"
  "xcrd      XCRDAPI.dll"
)

if [[ "${1:-}" != "--no-build" ]]; then
  echo "building for $TARGET"
  (cd "$ROOT" && cargo xwin build --release --offline --target "$TARGET" \
    -p xmem -p xg -p d3d12x -p chad -p acphal -p xapu -p xcrd \
    --features xmem/dll,xg/dll,d3d12x/dll,chad/dll,acphal/dll,xapu/dll,xcrd/dll \
    --lib --examples)
fi

OUT="$ROOT/target/$TARGET/release"
mkdir -p "$STAGE"

echo
echo "staging"
missing=0
for entry in "${LIBS[@]}"; do
  set -- $entry
  src="$OUT/$1.dll"
  dst="$STAGE/$2"
  if [[ ! -f "$src" ]]; then
    echo "  MISSING BUILD  $1.dll was not produced"
    missing=$((missing + 1))
    continue
  fi
  cp -f "$src" "$dst"
  printf '  %-22s <- %-14s %8d bytes\n' "$2" "$1.dll" "$(stat -c%s "$dst")"
done

# The title's own DLLs, so a census from `stage/` does not report them as absent. Linked, not copied:
# they are 4 MB of someone else's files and nothing needs to modify them.
for dll in /Data/Scarlet/game/*.dll /Data/Scarlet/game/*.DLL; do
  base="$(basename "$dll")"
  # Ours win: the point of the exercise is that ours are the ones found.
  staged=0
  for entry in "${LIBS[@]}"; do
    [[ "${entry##* }" == "$base" ]] && staged=1
  done
  [[ $staged -eq 1 ]] && continue
  ln -sf "$dll" "$STAGE/$base"
done

# The census tool and the list of what the title binds.
cargo build --offline -q -p pe --example bindings 2>/dev/null || true
BIN="$ROOT/target/debug/examples/bindings"
# Not the executable alone. Every DLL the title ships is a binary that gets loaded, and its imports
# have to resolve as well: the executable binds 587 functions across 68 DLLs, while every image
# together binds 1,153 across 101. A gate over the exe alone leaves 566 bindings unchecked, and two
# of them turned out to be ours — a DLL the title ships asking for XMemVirtualQuery and another
# asking for D3D12CreateRootSignatureDeserializer.
GAME="${TITLE%/*}"
{
  "$BIN" "$TITLE"
  for image in "$GAME"/*.dll; do
    "$BIN" "$image"
  done
} | sort -u > "$STAGE/bindings.txt"
cp -f "$OUT/examples/bindings.exe" "$STAGE/bindings.exe" 2>/dev/null ||
  cp -f "$ROOT/target/$TARGET/release/examples/bindings.exe" "$STAGE/bindings.exe"

echo
echo "census — every function the title binds, resolved from stage/ as the application directory"
cd "$STAGE"
if WINEPREFIX="$PREFIX" WINEDEBUG=-all wine bindings.exe 'bindings.txt' 2>/dev/null; then
  echo
  echo "every binding in every image the title loads resolves against this stage"
else
  echo
  echo "something above has no provider; the first launch would fail at load time"
  exit 1
fi

echo
echo "staged in $STAGE — nothing was written to /Data/Scarlet/game"
