#!/usr/bin/env bash
# Starts the title on this machine without Lutris.
#
#   /Data/Scarlet/game/play              start it
#   play --check                         say whether it is worth starting (no card use)
#   play --verdict                       read the last run instead of starting one
#   play --warm                          make the shaders this build asks for (CPU only)
#   play --desktop                       add a menu entry, so a click starts it too
#   play -- --series-x --fps 60          other arguments; see below
#
# What it does is what Lutris was configured to do, read off its own game
# configuration (`~/.local/share/lutris/games/scarlet-*.yml`) rather than
# guessed at: the same runner, the same prefix, the same working directory, the
# same `play` arguments, the same six environment variables, and the same five
# DLL overrides - which Lutris keeps in the prefix's registry, and which are
# repeated here as WINEDLLOVERRIDES so this script needs nothing in the registry
# to be right. `d3d12`, `d3d12core`, `dxgi`, `nvapi64` and `nvofapi64` are native
# with the builtin behind them: victory.exe is a Windows program that talks to a
# Windows graphics runtime, and Wine's own versions of those would answer instead.
#
# Two things it adds that Lutris could not: it says beforehand whether the card
# is actually free (a run that starts with 1.9 GB free does not fail loudly - it
# streams, crawls and looks like a code problem), and it reads the run's log when
# the game ends, because the interesting part (what was refused, what was dropped,
# where the milliseconds went) is in there and not on screen.
set -uo pipefail

RUNNER=${RUNNER:-/home/kaida/.local/share/lutris/runners/wine/GE-Proton11-15}
PREFIX=${WINEPREFIX:-/Data/Scarlet/prefix}
GAME=${GAME:-/Data/Scarlet/game}
REPO=${KAI_REPO:-/Data/Scarlet/kai-vc}
EXE="$GAME/victory.exe"
LOGS="$PREFIX/drive_c/users/kaida/AppData/Local/victory/logs"

# The arguments Lutris was given, kept as the default so a plain `play` is the
# configuration this machine was measured with.
ARGS_DEFAULT=(play --series-s --fps 30 --dlss quality)

wine_bin() {
  # The runner's own wine, which is what a wine-runner game gets in Lutris. The
  # newest GE-Proton installed wins, so a runner upgrade does not need this file.
  if [ -x "$RUNNER/files/bin/wine" ]; then echo "$RUNNER/files/bin/wine"; return 0; fi
  local c
  c=$(ls -dt /home/*/.local/share/lutris/runners/wine/*Proton*/files/bin/wine 2>/dev/null | head -1)
  [ -n "$c" ] && { echo "$c"; return 0; }
  return 1
}

say() { printf '%s\n' "$*"; }

# --- the card ----------------------------------------------------------------
card_free() {
  command -v nvidia-smi >/dev/null 2>&1 || { say "  card     : no nvidia-smi; cannot say."; return 2; }
  local free
  free=$(nvidia-smi --query-gpu=memory.free --format=csv,noheader,nounits 2>/dev/null | head -1)
  [ -n "$free" ] || return 2
  local need=${NEED_MB:-8700}
  if [ "$free" -lt "$need" ]; then
    say "  card     : ${free} MB free - under the ${need} MB the title asks for."
    say "             Something else is holding the memory; a run from here streams"
    say "             and crawls, and the log will not look like the reason. (Use"
    say "             NEED_MB=0 play ... to start anyway, or stop what holds it.)"
    nvidia-smi --query-compute-apps=pid,process_name,used_memory --format=csv,noheader 2>/dev/null |
      head -4 | sed 's/^/               /'
    return 1
  fi
  say "  card     : ${free} MB free. Enough."
  return 0
}

build_id() {
  # Asks the installed program which commit it came from. Costs a few seconds of
  # Wine and no card at all, and it is the only answer that cannot be wrong: the
  # file name and the file are not the same promise.
  local out
  out=$(cd "$GAME" && WINEPREFIX="$PREFIX" WINEDEBUG=-all timeout 120 "$1" victory.exe config 2>/dev/null |
    sed 's/\x1b\[[0-9;]*m//g' | grep -aE '^build' | head -1)
  [ -n "$out" ] && say "  build    : ${out#build*: }  (from the program itself)" ||
    say "  build    : the program did not answer. It is not a build that carries its commit."
}

do_check() {
  local w; w=$(wine_bin) || { say "check    : no wine runner found under Lutris' runners/wine."; return 1; }
  say "check    : $EXE"
  [ -f "$EXE" ] || { say "             not there."; return 1; }
  say "             $(stat -c '%s bytes, changed %y' "$EXE" | cut -c1-58)"
  say "  runner   : $w"
  say "  prefix   : $PREFIX $([ -d "$PREFIX/drive_c" ] || echo '(MISSING)')"
  say "  S: drive : $(readlink "$PREFIX/dosdevices/s:" 2>/dev/null || echo 'not linked - the title wants S:\Scarlet\game')"
  card_free || true
  build_id "$w"
  local cache="$PREFIX/drive_c/users/kaida/AppData/Local/victory/cache/shaders"
  if [ -d "$cache" ]; then
    say "  shaders  : $(du -sh "$cache" 2>/dev/null | cut -f1) cached in the prefix"
  else
    say "  shaders  : no cache in the prefix; the first run makes them as it goes (slow)."
  fi
  local d; d=$(ls -t "$GAME"/victory.exe.pre-install-* 2>/dev/null | head -1)
  [ -n "$d" ] && say "  fallback : $(basename "$d")  (cp it over victory.exe to go back)"
}

do_verdict() {
  local v="$REPO/scripts/kai-verdict.sh"
  [ -x "$v" ] || v="bash $REPO/scripts/kai-verdict.sh"
  if [ -f "$v" ]; then bash "$v"; else say "no kai-verdict.sh at $REPO/scripts/"; fi
}

do_warm() {
  local w; w=$(wine_bin) || { say "no wine runner found."; return 1; }
  say "Making the shaders this build asks for. Minutes of CPU, no card."
  say "(If the build changed since the last warm, everything is made again.)"
  (cd "$GAME" && WINEPREFIX="$PREFIX" WINEDEBUG=-all "$w" victory.exe shaders 'S:\Scarlet\game' --jobs 5)
}

do_desktop() {
  local dir="$HOME/.local/share/applications" f
  mkdir -p "$dir"
  f="$dir/scarlet.desktop"
  cat >"$f" <<EOF
[Desktop Entry]
Type=Application
Name=Scarlet (victory)
Comment=Runs the title through victory.exe on this machine
Exec=$GAME/play
Path=$GAME
Terminal=true
Categories=Game;
EOF
  say "menu entry: $f"
  say "            Terminal=true, so the window with the log stays; change it to"
  say "            false once you would rather not see it."
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$dir" 2>/dev/null
}

# --- arguments ---------------------------------------------------------------
args=()
mode=run
while [ $# -gt 0 ]; do
  case "$1" in
    --check) mode=check; shift ;;
    --verdict) mode=verdict; shift ;;
    --warm) mode=warm; shift ;;
    --desktop) mode=desktop; shift ;;
    --no-verdict) NOVERDICT=1; shift ;;
    --) shift; args=("$@"); break ;;
    -h|--help) sed -n '2,26p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) args+=("$1"); shift ;;
  esac
done

# A given `--series-x`, `--fps` or `--dlss` replaces the default instead of
# joining it: two of one flag is a question clap answers by refusing to start.
# `--fps` carries a value, so its default pair goes together.
if [ ${#args[@]} -gt 0 ]; then
  merged=()
  i=0
  while [ $i -lt ${#ARGS_DEFAULT[@]} ]; do
    a=${ARGS_DEFAULT[$i]}
    drop=0
    for g in "${args[@]}"; do
      case "$g" in
        --series*) case "$a" in --series*) drop=1 ;; esac ;;
        --dlss) case "$a" in --dlss) drop=1 ;; esac ;;
        --fps) case "$a" in --fps) drop=1 ;; esac ;;
      esac
    done
    if [ $drop -eq 0 ]; then
      merged+=("$a")
    elif [ "$a" = "--fps" ] || [ "$a" = "--dlss" ]; then
      i=$((i + 1)) # both carry a value: the pair goes together
    fi
    i=$((i + 1))
  done
  args=("${merged[@]}" "${args[@]}")
else
  args=("${ARGS_DEFAULT[@]}")
fi

case "$mode" in
  check) do_check; exit 0 ;;
  verdict) do_verdict; exit 0 ;;
  warm) do_warm; exit 0 ;;
  desktop) do_desktop; exit 0 ;;
esac

w=$(wine_bin) || { say "no wine runner found under Lutris' runners/wine; set RUNNER=..."; exit 1; }

# The card first: starting a run that cannot have its memory teaches nothing.
if ! card_free; then
  say ""
  say "Not starting. Stop what holds the card, or run with NEED_MB=0 to try anyway."
  exit 1
fi

started=$(date +%s)
say "starting : $w $EXE ${args[*]}"
say "           log: $(ls -t "$LOGS"/*.log 2>/dev/null | head -1) (the run makes a newer one)"

# The environment Lutris was configured with, and the DLL overrides that were in
# its registry. Nothing here is invented; each line came from scarlet-*.yml.
cd "$GAME" || exit 1
export WINEPREFIX="$PREFIX"
export WINEDEBUG=${WINEDEBUG:--all}
export WINEDLLOVERRIDES="d3d12=n,b;d3d12core=n,b;dxgi=n,b;nvapi64=n,b;nvofapi64=n,b"
export DXVK_ENABLE_NVAPI=1
export VICTORY_BUFFER_POOL=${VICTORY_BUFFER_POOL:-1}
export VICTORY_MOUSE_CAPTURE=${VICTORY_MOUSE_CAPTURE:-1}
export VKD3D_DISABLE_EXTENSIONS=${VKD3D_DISABLE_EXTENSIONS:-VK_NV_raw_access_chains}
export __GL_SHADER_DISK_CACHE_SIZE=${__GL_SHADER_DISK_CACHE_SIZE:-12000000000}
export __GL_SHADER_DISK_CACHE_SKIP_CLEANUP=${__GL_SHADER_DISK_CACHE_SKIP_CLEANUP:-1}

"$w" "$EXE" "${args[@]}"
code=$?
say ""
say "ended with code $code."

# The log this run wrote - the newest one started after this script did.
new=$(find "$LOGS" -name '*.log' -newermt "@$started" -printf '%T@ %p\n' 2>/dev/null |
  sort -rn | head -1 | cut -d' ' -f2-)
if [ -n "$new" ]; then
  say "log      : $new"
  [ -z "${NOVERDICT:-}" ] && { say ""; bash "$REPO/scripts/kai-verdict.sh" "$new"; }
fi
exit $code
