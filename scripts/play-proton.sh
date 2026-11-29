#!/usr/bin/env bash
# Starts victory.exe under Proton on Linux (docs/linux-proton.md).
#
#   scripts/play-proton.sh [options] [-- victory arguments]
#
# Without `--`, runs `victory.exe play <exe>`. After `--`, options (`-- --dlss
# off`) are added to that `play`; a command (`-- upscaler-check --device`) goes
# to victory.exe as it is.
#
# Options (each also from the environment, named in brackets):
#   --exe PATH        the title's game_scarlett_master.exe            [VICTORY_EXE]
#   --proton DIR      a Proton folder; default: the newest GE-Proton,
#                     else Proton - Experimental                      [PROTONPATH]
#   --prefix DIR      the Wine prefix; default ~/Games/victory-prefix [WINEPREFIX]
#   --victory PATH    victory.exe; default: this tree's release build [VICTORY_BIN]
#   --build           build victory.exe first (cargo xwin)
#   --proton-log      write Proton's log (PROTON_LOG, without the SEH and unwind
#                     channels, which made it about 290 MB in one short run)
#   --no-umu          run Proton's own script even where umu-run is installed
#                     (the program's console output then does not reach this
#                     terminal; the log file has it)
#   --raw             run the program with exactly the arguments after `--`
#                     (none: none), never adding `play`; for other programs
#   -h, --help        this text
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
exe="${VICTORY_EXE:-}"
proton="${PROTONPATH:-}"
prefix="${WINEPREFIX:-$HOME/Games/victory-prefix}"
victory="${VICTORY_BIN:-$here/target/x86_64-pc-windows-msvc/release/victory.exe}"
build=0
proton_log=0
use_umu=1
raw=0
args=()

usage() { sed -n '2,/^set -euo/{/^set -euo/d;s/^# \{0,1\}//;p}' "$0"; }

while (($#)); do
    case "$1" in
        --exe) exe="$2"; shift 2 ;;
        --proton) proton="$2"; shift 2 ;;
        --prefix) prefix="$2"; shift 2 ;;
        --victory) victory="$2"; shift 2 ;;
        --build) build=1; shift ;;
        --proton-log) proton_log=1; shift ;;
        --no-umu) use_umu=0; shift ;;
        --raw) raw=1; shift ;;
        -h|--help) usage; exit 0 ;;
        --) shift; args=("$@"); break ;;
        *) echo "unknown option: $1 (see --help)" >&2; exit 2 ;;
    esac
done

# A Unix path as Wine sees it on its Z: drive (the whole Unix file system).
# Symbolic links are resolved first: a dump linked into this tree is then
# named where it really is, outside it, as the layer insists.
winpath() {
    local p
    p="$(realpath -- "$1")"
    printf 'Z:%s' "${p//\//\\}"
}

steam_roots=("$HOME/.local/share/Steam" "$HOME/.steam/root" "$HOME/.steam/steam")

if [[ -z "$proton" ]]; then
    for root in "${steam_roots[@]}"; do
        newest="$(ls -d "$root"/compatibilitytools.d/GE-Proton* 2>/dev/null | sort -V | tail -n1 || true)"
        if [[ -n "$newest" ]]; then proton="$newest"; break; fi
    done
fi
if [[ -z "$proton" ]]; then
    for root in "${steam_roots[@]}"; do
        if [[ -d "$root/steamapps/common/Proton - Experimental" ]]; then
            proton="$root/steamapps/common/Proton - Experimental"; break
        fi
    done
fi
[[ -n "$proton" && -x "$proton/proton" ]] || { echo "no Proton found: name one with --proton" >&2; exit 1; }

if ((build)); then
    (cd "$here" && cargo xwin build --release --locked -p victory --target x86_64-pc-windows-msvc)
fi
[[ -f "$victory" ]] || { echo "no victory.exe at $victory (build it, or --build)" >&2; exit 1; }

if ((!raw)) && { ((${#args[@]} == 0)) || [[ -n "$exe" && "${args[0]}" == -* ]]; }; then
    [[ -n "$exe" ]] || { echo "name the title's executable with --exe" >&2; exit 2; }
    [[ -f "$exe" ]] || { echo "no file at $exe" >&2; exit 1; }
    args=(play "$(winpath "$exe")" "${args[@]}")
fi

# Wine maps many small ranges with their own protection (the layer's write
# guards). Past vm.max_map_count the process dies without a word; many
# distributions now ship 1048576, the old default is 65530.
maps="$(cat /proc/sys/vm/max_map_count 2>/dev/null || echo 0)"
if ((maps < 1000000)); then
    echo "warning: vm.max_map_count is $maps; 1048576 is recommended:" >&2
    echo "  sudo sysctl -w vm.max_map_count=1048576" >&2
fi

mkdir -p "$prefix"
export WINEPREFIX="$prefix"
# NVIDIA's NVAPI (dxvk-nvapi) and the driver's nvngx.dll, which DLSS and
# Streamline need; harmless on other cards.
export PROTON_ENABLE_NVAPI=1
# vkd3d-proton's pipeline cache: in the prefix, never the current folder
# (it holds what was made from the game's shaders: not in this tree).
export VKD3D_SHADER_CACHE_PATH="${VKD3D_SHADER_CACHE_PATH:-$prefix/vkd3d-cache}"
mkdir -p "$VKD3D_SHADER_CACHE_PATH"
# Named in the layer's log (`running under Wine`).
export PROTONPATH="$proton"
if ((proton_log)); then
    export PROTON_LOG='-seh,-unwind'
    export PROTON_LOG_DIR="${PROTON_LOG_DIR:-$prefix}"
fi

echo "Proton:  $proton"
echo "Prefix:  $prefix"
logs=drive_c/users/steamuser/AppData/Local/victory/logs
# The program by its Windows path: given a Unix path, Proton starts it through
# a wrapper of its own, and its console output never reaches this terminal.
# (umu-run then warns that it cannot find the file; it starts it all the same.)
program="$(winpath "$victory")"

if ((use_umu)) && command -v umu-run >/dev/null; then
    export GAMEID="${GAMEID:-umu-default}"
    echo "Logs:    $prefix/$logs"
    exec umu-run "$program" "${args[@]}"
fi

# Proton's own script wants Steam's two folders; the prefix goes in pfx/.
export STEAM_COMPAT_DATA_PATH="$prefix"
export STEAM_COMPAT_CLIENT_INSTALL_PATH="${STEAM_COMPAT_CLIENT_INSTALL_PATH:-${steam_roots[0]}}"
# GE-Proton's protonfixes stops without a game id (umu-run gives it one).
export SteamAppId="${SteamAppId:-0}" SteamGameId="${SteamGameId:-0}"
echo "Logs:    $prefix/pfx/$logs"
exec "$proton/proton" waitforexitandrun "$program" "${args[@]}"
