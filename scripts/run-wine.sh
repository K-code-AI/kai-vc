#!/usr/bin/env bash
# VIctory (Windows build) on Linux under the system Wine with vkd3d-proton. See docs/linux-wine.md.
#
# Required:
#   VICTORY_GAME=/path/to/dump/game_scarlett_master.exe   your own dump (Linux path)
#   VICTORY_DATA=/path/to/victory-data                    folder for saves, caches and logs (Linux path)
# Optional:
#   WINEPREFIX (default $HOME/.local/share/victory-pfx), WINE (default wine), WINESERVER (default wineserver)
#   VICTORY_EXE      victory.exe (default: this repository's target/x86_64-pc-windows-msvc/release/victory.exe)
#   VICTORY_DXC      folder with dxcompiler.dll (Linux path); runtime shader compiles may fail under Wine without it
#   VICTORY_STREAMLINE_DIR  Streamline SDK bin/x64 folder (Linux path); needed only for DLSS / frame generation
#
#   run-wine.sh                           Series S, DLSS off, no frame generation, no frame cap
#   DLSS=off|dlaa|quality|balanced|performance|ultraperformance run-wine.sh
#   FRAMEGEN=1 run-wine.sh                DLSS frame generation (needs VICTORY_STREAMLINE_DIR)
#   CONSOLE=series-x [RES=1440|1080to1440|4k] run-wine.sh
#   FPS=30 run-wine.sh                    frame cap (as play-foxhound.ps1 -Fps 30)
#   PRELOAD=1 run-wine.sh                 `victory preload` first (as play-foxhound.ps1 -Preload)
#   SECS=600 run-wine.sh                  stop the game (wineserver -k) after 600 s
#
# Every VICTORY_* below can be overridden from the caller environment (VICTORY_X=... run-wine.sh);
# an empty value set by the caller stays empty.
set -uo pipefail

die() { echo "run-wine.sh: $*" >&2; exit 1; }
warn() { echo "run-wine.sh: warning: $*" >&2; }

REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
EXE=${VICTORY_EXE:-$REPO/target/x86_64-pc-windows-msvc/release/victory.exe}
WINE=${WINE:-wine}
WS=${WINESERVER:-wineserver}

command -v "$WINE" >/dev/null || die "no Wine ($WINE); set WINE=/path/to/wine"
command -v "$WS" >/dev/null || die "no wineserver ($WS); set WINESERVER=/path/to/wineserver"
command -v winepath >/dev/null || die "no winepath in PATH"
[ -f "$EXE" ] || die "no $EXE (cargo xwin build --release --locked -p victory --target x86_64-pc-windows-msvc), or set VICTORY_EXE"
[ -n "${VICTORY_GAME:-}" ] || die "set VICTORY_GAME to the Linux path of your dump's game_scarlett_master.exe"
[ -f "$VICTORY_GAME" ] || die "VICTORY_GAME: no file at $VICTORY_GAME"
[ -n "${VICTORY_DATA:-}" ] || die "set VICTORY_DATA to a Linux folder for saves, caches and logs"

# --- Wine (prefix with vkd3d-proton installed) ---
export WINEPREFIX=${WINEPREFIX:-$HOME/.local/share/victory-pfx}
export WINESERVER=$WS WINELOADER=$WINE
export WINEDEBUG=${WINEDEBUG-fixme-all}
# NVIDIA's VK_NV_raw_access_chains hidden from vkd3d-proton.
export VKD3D_DISABLE_EXTENSIONS=${VKD3D_DISABLE_EXTENSIONS-VK_NV_raw_access_chains}
# Futex waits (ignored by a Wine without fsync).
export WINEFSYNC=${WINEFSYNC-1}
# The title pins threads as if SMT siblings were numbered side by side (Windows);
# Linux numbers them n and n+cores. Wine is shown them side by side.
if [ -z "${WINE_CPU_TOPOLOGY+x}" ]; then
  topo=$(for c in /sys/devices/system/cpu/cpu[0-9]*/topology/thread_siblings_list; do cat "$c"; done | sort -t, -k1n -u | tr '\n' ',' | sed 's/,$//')
  case "$topo" in *-*) ;; ?*) export WINE_CPU_TOPOLOGY="$(nproc):$topo" ;; esac
fi

winpath() { winepath -w "$1" 2>/dev/null; }

# --- Paths (saves live in VICTORY_DATA_DIR) ---
D=$VICTORY_DATA
mkdir -p "$D/data" "$D/cache/vkd3d" "$D/saves-backup" || die "cannot create folders under $D"
LOG=${LOG:-$D/victory-wine.log}
GAME=$(winpath "$VICTORY_GAME") || die "winepath failed for $VICTORY_GAME"
[ -n "$GAME" ] || die "winepath gave nothing for $VICTORY_GAME"
export VICTORY_DATA_DIR=${VICTORY_DATA_DIR:-$(winpath "$D/data")}
export VICTORY_CACHE_DIR=${VICTORY_CACHE_DIR:-$(winpath "$D/cache")}
export VKD3D_SHADER_CACHE_PATH=${VKD3D_SHADER_CACHE_PATH:-$(winpath "$D/cache/vkd3d")}

d() { export "$1=${!1-$2}"; }

# --- play-foxhound.ps1: the F1 menu's saved settings (victory-settings.txt in the repository) ---
# Its switches go over this script's defaults (not over the caller's environment); an empty value unsets one.
# Its VICTORY_MENU_CONSOLE / _RES / _FPS stand in for CONSOLE / RES / FPS when the caller gave none.
# DLSS and frame generation: DLSS=/FRAMEGEN= from the caller, else the menu's VICTORY_MENU_DLSS / VICTORY_MENU_FRAMEGEN (2+: on).
MENU_FILE=$REPO/victory-settings.txt
UNSET=()
if [ -f "$MENU_FILE" ]; then
  while IFS= read -r line; do
    line=${line%$'\r'}
    [[ $line =~ ^[[:space:]]*(VICTORY_[A-Z0-9_]+)[[:space:]]*=(.*)$ ]] || continue
    k=${BASH_REMATCH[1]}; v=$(echo "${BASH_REMATCH[2]}" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
    case $k in
      VICTORY_MENU_CONSOLE) [ -z "${CONSOLE+x}" ] && [[ $v =~ ^series-[sx]$ ]] && CONSOLE=$v ;;
      VICTORY_MENU_RES) [ -z "${RES+x}" ] && [[ $v =~ ^(1440|1080to1440|4k)$ ]] && RES=$v ;;
      VICTORY_MENU_FPS) [ -z "${FPS+x}" ] && [[ $v =~ ^[0-9]+$ ]] && ((v >= 1 && v <= 1000)) && FPS=$v ;;
      VICTORY_MENU_DLSS) [ -z "${DLSS+x}" ] && [[ $v =~ ^(off|dlaa|quality|balanced|performance|ultraperformance)$ ]] && DLSS=$v ;;
      VICTORY_MENU_FRAMEGEN) [ -z "${FRAMEGEN+x}" ] && [[ $v =~ ^[0-9]+$ ]] && { ((v >= 2)) && FRAMEGEN=1 || FRAMEGEN=0; } ;;
      VICTORY_MENU_*|VICTORY_DLSS*|VICTORY_FRAMEGEN*|VICTORY_FSR_FRAMEGEN|VICTORY_STREAMLINE_DIR|VICTORY_FIDELITYFX_DIR) ;;
      *) if [ -z "${!k+x}" ]; then if [ -n "$v" ]; then export "$k=$v"; else UNSET+=("$k"); fi; fi ;;
    esac
  done < "$MENU_FILE"
fi
CONSOLE=${CONSOLE:-series-s}
RES=${RES:-1440}
FPS=${FPS:-1000}

# --- play-foxhound.ps1: submission and copy machinery (also in Play-VIctory.cmd) ---
d VICTORY_THIN 1; d VICTORY_JOIN_PARTS 8; d VICTORY_RELAY 2; d VICTORY_RELAY_COPY 1; d VICTORY_WIDE_BACK 1
d VICTORY_CARD_REHASH_RUNS 1; d VICTORY_JOIN_COPIES 1; d VICTORY_CARD_STEPS 2; d VICTORY_CARD_AWAKE 1
d VICTORY_CARD_BUFFERS_MIN_KB 64; d VICTORY_INDIRECT_WINDOW 1; d VICTORY_INDIRECT_BATCH 2
d VICTORY_UPLOAD_AHEAD 1; d VICTORY_SHOW_AFTER 1; d VICTORY_MAP_THREADS 1
# play-foxhound.ps1: shader writes into big write-combined copies stay on the card
d VICTORY_WC_NO_BACK 1; d VICTORY_WC_NO_BACK_MIN_KB 1024
# play-foxhound.ps1: the title's page-mapping copies kept without Windows views (no cutscene freezes)
d VICTORY_SOFT_VIEWS copies
# play-foxhound.ps1: textures (pool, 32 ms a pass, no catch-up, levels not on demand)
d VICTORY_TEXTURE_POOL 1; d VICTORY_RIPE_BLOCKS 0; d VICTORY_TEXTURE_NO_WAIT 1; d VICTORY_TEXTURE_CATCHUP 0
d VICTORY_TEXTURE_STAGE_MS 32; d VICTORY_LEVELS_ON_DEMAND 0
d VICTORY_PRELUDE_UPLOADS 1; d VICTORY_SHOW_NEW_LATER 1; d VICTORY_POOL_SMALL 0; d VICTORY_TABLED_REREAD 1
d VICTORY_QUEUE_HOST_TEXTURES 0
# play-foxhound.ps1: descriptor heaps' records
d VICTORY_HEAP_SYNC_FIRST 1; d VICTORY_SYNC_IN_PLACE 1; d VICTORY_SPANS_QUICK 1; d VICTORY_SYNC_FINE 1
d VICTORY_HEAP_SYNC_AT_SUBMIT 1
# play-foxhound.ps1: light without the title's ray tracing (also in Play-VIctory.cmd)
d VICTORY_AMBIENT 0.8; d VICTORY_AMBIENT_AIR 1.5; d VICTORY_AMBIENT_SPECULAR 1
# play-foxhound.ps1: pixel programs keep the console's early depth test
d VICTORY_EARLY_DEPTH 1
# play-foxhound.ps1: left out: the face-relocation compute and the heat-haze pass
d VICTORY_LEAVE_OUT 02384a60fda6f2d0,731a39171b568298
# play-foxhound.ps1: pipelines written down for `victory warm`; 12 makers, normal priority, no slow limit
d VICTORY_PIPELINE_BOOK 1; d VICTORY_PIPELINE_LOWEST 0; d VICTORY_PIPELINE_WORKERS 12; d VICTORY_PIPELINE_SLOW 0
# play-foxhound.ps1: memory stack (unused texture slots back, allocators trimmed, small buffers packed)
d VICTORY_SLOT_EVICT 1; d VICTORY_ALLOCATOR_TRIM 1; d VICTORY_BUDGET_PACK 1
# play-foxhound.ps1: Series X picture size (-Res); Series S sets none
if [ "$CONSOLE" = series-x ]; then
  case $RES in 1440) d VICTORY_NATIVE_1440P 1 ;; 1080to1440) d VICTORY_RENDER_1080P 1 ;; esac
fi

# --- DLSS and frame generation: NVIDIA Streamline, dxvk-nvapi (nvapi64/nvofapi64) in the prefix and
# the driver's NGX DLLs in system32 (docs/linux-wine.md). Off unless asked for. ---
DLSS=${DLSS:-off}
FRAMEGEN=${FRAMEGEN:-0}
if [ "$DLSS" != off ] || [ "$FRAMEGEN" = 1 ]; then
  if [ -z "${VICTORY_STREAMLINE_DIR:-}" ] || [ ! -d "$VICTORY_STREAMLINE_DIR" ]; then
    warn "DLSS=$DLSS FRAMEGEN=$FRAMEGEN needs VICTORY_STREAMLINE_DIR (Streamline SDK bin/x64 folder); going on with DLSS=off FRAMEGEN=0"
    DLSS=off FRAMEGEN=0
  fi
fi
MENU_DLSS=off
if [ "$DLSS" != off ] || [ "$FRAMEGEN" = 1 ]; then
  # Use dxvk-nvapi's native nvapi64/nvofapi64 instead of Wine's builtin stubs.
  export WINEDLLOVERRIDES="${WINEDLLOVERRIDES:+$WINEDLLOVERRIDES;}nvapi64,nvofapi64=n"
  export DXVK_ENABLE_NVAPI=1
  VICTORY_STREAMLINE_DIR=$(winpath "$VICTORY_STREAMLINE_DIR") || die "winepath failed for VICTORY_STREAMLINE_DIR"
  export VICTORY_STREAMLINE_DIR
fi
if [ "$DLSS" != off ]; then d VICTORY_DLSS 1; d VICTORY_DLSS_MODE "$DLSS"; MENU_DLSS=$DLSS; fi
# Wine does not report GPU hardware scheduling; VICTORY_STREAMLINE_FAKE_HWS tells Streamline it is on.
if [ "$FRAMEGEN" = 1 ]; then d VICTORY_FRAMEGEN 1; d VICTORY_THIN 1; d VICTORY_STREAMLINE_FAKE_HWS 1; fi
# play-foxhound.ps1: frame rate (-Fps, default 1000 = no cap: no wait of ours, the title told 59)
if [ "$FPS" -ge 1000 ]; then
  d VICTORY_FRAME_INTERVAL_MS 0; d VICTORY_TITLE_FPS 59
else
  d VICTORY_FRAME_INTERVAL_MS "$(awk -v f="$FPS" 'BEGIN{printf "%.3f", 1000/f}' | sed 's/\.\?0*$//')"
fi
# play-foxhound.ps1: what the F1 menu shows as current choices, and where it saves. VICTORY_MENU_PLAY and
# VICTORY_MENU_ARGS are left out: the menu's restart runs powershell.exe; without them it saves and asks
# for a manual restart.
export VICTORY_MENU_CONSOLE=$CONSOLE VICTORY_MENU_RES=$RES VICTORY_MENU_DLSS=$MENU_DLSS VICTORY_MENU_FRAMEGEN=$FRAMEGEN
export VICTORY_MENU_FG_TYPE=auto VICTORY_MENU_FPS=$FPS
[ -n "${VICTORY_MENU_FILE+x}" ] || export VICTORY_MENU_FILE="$(winpath "$MENU_FILE")"

# --- Wine/Linux-specific ---
# NVIDIA driver view-heap cap (~1,041,451 descriptors).
d VICTORY_DYNAMIC_SLOTS 262144
# A compute pipeline that never completes under Wine froze save loading (title watchdog after 30 s):
# dispatches are skipped until their pipeline exists.
d VICTORY_PIPELINE_COMPUTE_WAIT 0
# The Linux driver takes 1-6 s per pipeline; the default 500 ms per-frame wait budget cost most of the frame rate.
d VICTORY_PIPELINE_WAIT_MS 100
# DXC fallback for the layer's own runtime shaders (Wine's HLSL compiler refuses some of them).
if [ -n "${VICTORY_DXC:-}" ]; then
  [ -d "$VICTORY_DXC" ] || die "VICTORY_DXC: no folder at $VICTORY_DXC"
  VICTORY_DXC=$(winpath "$VICTORY_DXC") || die "winepath failed for VICTORY_DXC"
  export VICTORY_DXC
else
  warn "VICTORY_DXC is not set (folder with dxcompiler.dll); runtime shader compiles may fail under Wine"
fi
# --- Log level (Play-VIctory.cmd's warn) ---
d VICTORY_LOG 'warn,victory_gpu::host=info'

for k in "${UNSET[@]}"; do unset "$k"; done
PRELOAD=${PRELOAD:-${VICTORY_PRELOAD:-0}}
unset VICTORY_PRELOAD

# --- Saves backup (last 5 kept) ---
SAVES=$D/data/7952987A/saves
if [ -n "$(ls -A "$SAVES" 2>/dev/null)" ]; then
  cp -a "$SAVES" "$D/saves-backup/wine-$(date +%Y%m%d-%H%M%S)"
  ls -1d "$D/saves-backup/"wine-*/ 2>/dev/null | head -n -5 | xargs -r rm -rf
fi

# --- wineserver first ---
pgrep -x wineserver >/dev/null || "$WS" -p 2>>"$D/wineserver.err"

# --- SECS: stop the game after that many seconds ---
WATCH=
if [ -n "${SECS:-}" ]; then
  ( sleep "$SECS"; echo "run-wine.sh: ${SECS}s reached, stopping" >&2; "$WS" -k ) &
  WATCH=$!
  trap '[ -n "$WATCH" ] && kill "$WATCH" 2>/dev/null' EXIT
fi

cd "$REPO" || exit 1   # started from the repository, as play-foxhound.ps1 does (victory.toml)
{ echo "# console=$CONSOLE build=release preload=$PRELOAD exe=$GAME switches: $(env | grep '^VICTORY_' | sort | tr '\n' ' ')"; } > "$LOG"
echo "log: $LOG"
if [ "$PRELOAD" = 1 ]; then
  echo "Preloading shaders before the game starts."
  "$WINE" "$EXE" preload "${GAME%\\*}" 2>&1 | sed -u 's/^/# preload: /' | tee -a "$LOG"
  echo "# preload ended with code ${PIPESTATUS[0]}" | tee -a "$LOG"
fi
"$WINE" "$EXE" run "$GAME" --console "$CONSOLE" --execute 2>&1 | tee -a "$LOG"
exit "${PIPESTATUS[0]}"
