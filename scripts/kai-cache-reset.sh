#!/usr/bin/env bash
# Throw away the translated-shader cache and fill it again for the build that is
# installed. About five minutes, and no card is touched.
#
#   scripts/kai-cache-reset.sh            shared cache (what victory.toml names)
#   scripts/kai-cache-reset.sh <dir>      a cache directory instead
#
# Entries are keyed by what produced them, so a build whose translator changed
# cannot reuse the old bytes and writes its own set alongside. That is correct -
# a changed key must never be served the old translation - but it means the cache
# grows by roughly a gigabyte each time translator work lands. Old sets are dead
# weight: nothing will ever ask for them again.
set -euo pipefail

GAME_EXE=${GAME_EXE:-/Data/Scarlet/game/victory.exe}
GAME=${GAME_DIR:-/Data/Scarlet/game}
TOML=${TOML:-/Data/Scarlet/kai/dist/victory.toml}
PROTON=${PROTON:-/home/kaida/.local/share/Steam/steamapps/common/Proton - Experimental/proton}
PREFIX=${PREFIX:-/Data/Scarlet/kai/prefix}

dir=${1:-$(python3 - "$TOML" <<'PY'
import re, sys
try:
    text = open(sys.argv[1], encoding="utf-8").read()
except OSError:
    sys.exit(0)
m = re.search(r'^\s*cache_dir\s*=\s*"((?:[^"\\]|\\.)*)"', text, re.M)
if not m:
    sys.exit(0)
p = m.group(1).replace("\\\\", "\\").replace('\\"', '"')   # TOML escapes
p = re.sub(r"^Z:", "", p, flags=re.I)                       # Z:\Data\x -> \Data\x
print(p.replace("\\", "/"))
PY
)}
[ -n "$dir" ] || { echo "no cache_dir in $TOML; pass the directory as an argument"; exit 1; }
case "$dir" in /*) ;; *) dir="/$dir" ;; esac
[ -d "$dir" ] || { echo "no such directory: $dir"; exit 1; }

# Only ever remove something that looks like a shader cache, and only its
# `shaders` part: a run's logs, saves and prepared images live elsewhere.
case "$dir" in
  */*cache*) ;;
  *) echo "refusing to clear $dir - the path does not look like a cache"; exit 1 ;;
esac
target="$dir/shaders"
if [ -d "$target" ]; then
  echo "clearing $target  ($(find "$target" -type f | wc -l) files, $(du -sh "$target" | cut -f1))"
  mv "$target" "$dir/shaders.old-$(date +%m%d-%H%M)"   # kept until the fill proves good
else
  echo "no $target yet; filling it"
fi

# CPU-only: `shaders` translates, it does not create host pipelines.
export STEAM_COMPAT_DATA_PATH="$PREFIX" WINEDEBUG=-all VICTORY_HOST_WAVE=32 VICTORY_VIEW_LIMIT=1000000
"$PROTON" runinprefix "$GAME_EXE" shaders "Z:${GAME//\//\\}" --jobs 5 | sed 's/\x1b\[[0-9;]*m//g' | tail -4

if [ -d "$target" ] && [ "$(find "$target" -type f | wc -l)" -gt 10000 ]; then
  for old in "$dir"/shaders.old-*; do [ -d "$old" ] && rm -rf "$old" && echo "dropped $(basename "$old")"; done
  echo "cache is $target: $(find "$target" -type f | wc -l) files, $(du -sh "$target" | cut -f1)"
else
  echo "the fill did not produce a cache; the previous one is still beside it as shaders.old-*"
  exit 1
fi
