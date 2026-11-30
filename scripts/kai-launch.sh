#!/usr/bin/env bash
# Starts the title on this machine without Lutris.
#
#   /Data/Scarlet/game/play              start it
#   play --check                         say whether it is worth starting (no card use)
#   play --verdict                       read the last run instead of starting one
#   play --warm                          make the shaders this build asks for (CPU only)
#   play --desktop                       add a menu entry, so a click starts it too
#   play --warmup 90                     play 90 s, then restart into what was made
#   play --keep-settings                 leave the F1 menu's file alone
#   play --fast                          540p inside and DLSS performance instead
#   play --lean                          grow memory windows instead of remaking them
#   play --diag                          the diagnostics build: a 5-minute measurement
#                                        of where the copying time goes, not a play
#   play --fox                           cool_fox's whole NVIDIA/Proton set, the
#                                        picture-changing ones included
#   play -- --series-x --fps 60          other arguments; see below
#
# It writes the F1 menu's file (victory-settings.txt) before starting, because
# that file's values win over the arguments of every start: 720p inside Series S,
# DLSS quality, 30 fps, frame generation off. What was there is kept as a backup
# beside it, and `--keep-settings` leaves it as the menu left it.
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
# Where the F1 menu saves. Its values are applied over the play arguments at
# every start - the file says so on its own first line - so a launcher that does
# not write it is a launcher whose arguments lose. On 2026-11-29 a start asked
# for `--dlss quality --fps 30` and ran in ultraperformance, uncapped, with frame
# generation on, because the file held MENU_S_RES=360, MENU_FPS=1000 and
# MENU_FRAMEGEN=2 from a menu session nobody meant to still be in force.
SETTINGS=${VICTORY_SETTINGS:-${LOGS%/*}/victory-settings.txt}

# The arguments Lutris was given, kept as the default so a plain `play` is the
# configuration this machine was measured with.
ARGS_DEFAULT=(play --series-s --fps 30 --dlss quality)

# cool_fox's NVIDIA-under-Proton profile, as `--set` arguments
# (DoubleGhosty/cool_fox scripts/play-proton.sh; they run `victory run`, which
# respects the environment, so they export - on our base `play` clears VICTORY_*
# from the environment and `--set` is the channel that reaches it, and beats the
# settings file too). Their measurements are on an RTX 5060 and a 5070 Ti under
# Proton, which is close enough to this card to be worth the change of default.
#
#   CARD_ROOM_FOR_TARGETS_MB=768   the default 3,072 leaves room on the card for
#       render targets not made yet; the Series S prologue peaks at ~1.36 GB of
#       them, so ~1.7 GB stood unused while textures waited - the oldest due
#       texture waited 1,163 frames, and 55 with 1536. Faces came out black in
#       the opening cutscene at 1536; at 768 they did not. This card has 2 GB
#       free with a desktop full, so the 3 GB reservation is the wrong size here.
#   JOIN_COPIES=1, MAP_THREADS=1   fewer, wider copies out, mapped side by side.
#   TEXTURE_NO_WAIT=1, UPLOAD_AHEAD=1, LEVELS_ON_DEMAND=1
#       the texture path not standing still for the card.
#   GUARD_REST=50000               a protection change costs far more under Wine
#       (Wine's lock, every core's TLB): blocks made read-only 861 -> 461 and
#       faults 478 -> 364 with the rest at 50 ms instead of 3.
#   WC_NO_BACK=1 with MIN_KB=1024  what shaders write into big write-combined
#       memory the title's CPU never reads stays on the card: copying back
#       27 -> 11 ms a frame, preparing 79 -> 67. The switch is off unless it is
#       literally `1` (shadow.rs wc_no_back), so setting only the minimum - as
#       the first version of this file did - changes nothing at all. The minimum
#       is what keeps it safe: with every copy left on the card, a 4070 SUPER's
#       cutscenes went near black because small results the title reads back,
#       such as exposure, came back stale (upstream's run xd-wcnoback, and the
#       comment on wc_no_back_min), while most of the saving is in a few ranges
#       of hundreds of MB.
#   TEXTURE_BLOCK_MB=16          textures are placed in blocks of this size, and
#       64 MiB - the layer's own default - leaves a third of a full pool in
#       pieces no texture fits: cool_fox measured 0.95-1.32 GB of 3.1-3.4 GB
#       stranded that way, and frames of 93 and 101 ms against 111 and 280 once
#       the blocks were 16 MiB. Our own run carried 10,801 textures due at once
#       and a mean of 288 waiting for want of memory, and it was a 64 MiB run.
#       It used to be asked for only while the card was tight, which left every
#       free-card run - the runs we have - on the size that strands the memory.
#   QUEUE_HOST_TEXTURES=0        the texture queue's own documented crowding:
#       a view the host renders into is queued every frame, the pass takes it
#       and finds nothing to bring up to date - it neither makes nor uploads
#       anything - and the title writes such views into its tables again the
#       next frame. Upstream measured 58,978 of the 90,699 slots a pass took in
#       five seconds of a cutscene doing nothing (descriptor/host.rs, run
#       coolfox-20261126-233017), and our own 2026-11-29 run carried a mean of
#       4,570 uploaded slots re-examined against 1,206 due, the oldest due one
#       waiting 14,983 frames. Off, those slots leave the queue as a buffer
#       view's does, so a pass reaches the ones with work sooner.
#   FRONT_SIFT, FLUSH_SIFT       the biggest single number in our own frame
#       line, and off: the 19:32 run of 2026-11-29 spent 64.4 ms a frame
#       preparing, 44.3 of it in the lists' steps, and 33.0 ms of that in
#       refreshes - 39 flushes over 7,206 steps, **5,876 of which are counted as
#       known to copy nothing**. Both sifts take exactly those out on all the
#       threads before the write watch is asked ahead, and ask it for what is
#       left only; without them the asking ahead takes all 7,206 and each is
#       sifted beside the others' copies instead (host.rs, `front_sift`,
#       `flush_sift` - both read through `switch::on`, which is off unless named,
#       and the run's log contains no sifting of any kind).
SET_DEFAULTS=(
  VICTORY_CARD_ROOM_FOR_TARGETS_MB=768
  # Fourteen of this machine's sixteen logical processors make pipelines, where
  # the default picked ten (two thirds of sixteen, `worker_count`). From the last
  # run: `pipeline workers workers=10`; the worst frames were 0.3 fps with 457
  # pipelines being made at the time, and the ten-second windows around them held
  # 337 to 433 pixel-shader translations apiece. Nothing else was holding them
  # back - the compile memory gate reported 107,946 MB free and 123,539 MB left
  # to commit, so it lets every compile start - so the only limit on how many
  # compiles run at once is the processor count, and in those windows the title
  # is not drawing anything: it is waiting for exactly these. The workers run
  # below the title's threads, so raising their number takes priority from
  # nothing; two processors are left for the title and the presentation. The
  # `hitches` row of the verdict is the judge. `--set VICTORY_PIPELINE_WORKERS=10`
  # is the default back.
  VICTORY_PIPELINE_WORKERS=14
  # A bounded wait instead of no wait. This file's own earlier change made a draw
  # give up on an unmade pipeline at once, because with priorities refused a
  # waiting draw mostly waited for a worker Wine would not boost - 500 ms spent
  # for nothing. `wait_budget` in make.rs does exactly that: nothing where
  # priorities cannot be raised. Upstream pull request 3819 changes the
  # arithmetic without changing that reasoning: the tree's numbers say a wait
  # under 5 s usually does get its pipeline, so the waste is not the waiting, it
  # is the same pipeline charging the frame's shared budget again next frame.
  # So: 50 ms a frame, and no more than 100 ms per pipeline over the whole run,
  # after which its draws drop at once while the workers build it. Their tested
  # pair, on Linux + Proton with the Series S profile at 720p - this machine's
  # configuration - where before it, frame lines ran to 32.4 s at world entry with
  # `dropped 466 (573 being made)`; our last run's worst frames read 0.3 fps with
  # 457 pipelines being made. Two things to read in the log afterwards: `not
  # drawn` should fall, and `hitches` must not grow. `--set
  # VICTORY_PIPELINE_WAIT_MS=0` is the give-up-at-once way back.
  VICTORY_PIPELINE_WAIT_MS=50 VICTORY_PIPELINE_WAIT_ONCE_MS=100
  # The card steps' descriptor slots are written by the sending thread instead of
  # by the thread preparing the submission. Ours is the shape that measured: there,
  # the line's thread was 37 of a 39 ms frame and 1.9 ms of that was these slots
  # (11,000 a frame, 7 ms summed over all threads) while the sender sat idle 30 ms;
  # frames came out about 1.7 ms shorter (i9-12900K + RTX 4090). It needs the split,
  # which this launcher has had on since pull request 3809, and the run of
  # 2026-11-30 12:33 here is the shape it is aimed at: preparing 57.7 ms against 20.5
  # ms on the card. `--set VICTORY_OFF_LINE=0` is the way back and it wins.
  VICTORY_OFF_LINE=1
  # VICTORY_ASK_FIRST is left for a run of its own. It begins the submission's one
  # asking on a thread beside the planning, which the 370 lock waits a frame in that
  # same log says is worth trying - but it is a second change to the same path, and
  # this build has enough in it that a single-name step is worth more than a win no
  # one can attribute.
  VICTORY_JOIN_COPIES=1 VICTORY_MAP_THREADS=1
  VICTORY_TEXTURE_NO_WAIT=1 VICTORY_UPLOAD_AHEAD=1 VICTORY_LEVELS_ON_DEMAND=1
  VICTORY_GUARD_REST=50000
  VICTORY_WC_NO_BACK=1 VICTORY_WC_NO_BACK_MIN_KB=1024
  VICTORY_QUEUE_HOST_TEXTURES=0
  # 16 MiB rather than their 64: finer blocks waste less of the card on the tail
  # of a texture. One gap is known and left open on purpose: cool_fox later added
  # a guard for the moment a pool piece goes away between the decision and the
  # host texture being made (their d488c048, `pool::only_free_pieces`), without
  # which neither a block nor a committed texture is made in its place. Their fix
  # lands seven conflicts deep in the same path in a tree this far past the fork,
  # and a half-merged texture path is not something to find out about from a
  # screenshot. Our own run at 16 MiB went twenty minutes with nothing of the
  # kind, and the byte-scaled spare blocks their review also asked for we already
  # have (`spare_scale`). So: if textures turn up missing or blank, set
  # VICTORY_TEXTURE_BLOCK_MB=64 before trying anything else - it leaves that
  # path's regime, and it is what they ran before the smaller blocks.
  VICTORY_TEXTURE_BLOCK_MB=16
  VICTORY_FRONT_SIFT=1 VICTORY_FLUSH_SIFT=1
)
# Their whole set, for `--fox`: the rest of what they run, including the ones
# that change the picture (AMBIENT, HAIR) and the renderer-port work, which is
# off here because nothing on this machine has measured it yet.
SET_FOX=(
  VICTORY_PORT_CBV=1 VICTORY_WIDE_BACK=1 VICTORY_RELAY_COPY=1
  VICTORY_CARD_STEPS=2 VICTORY_INDIRECT_WINDOW=1 VICTORY_INDIRECT_BATCH=2
  VICTORY_CARD_AWAKE=1 VICTORY_CARD_REHASH_RUNS=1 VICTORY_COMMITTED_QUERY=1
  VICTORY_SHOW_AFTER=1 VICTORY_THIN=0 VICTORY_JOIN_PARTS=0 VICTORY_TEXTURE_GUARD=0
  VICTORY_HAIR=1 VICTORY_AMBIENT=1 VICTORY_AMBIENT_AIR=1.5
)

# Thread priorities: the largest single number available on this machine, and it
# needs no build. Wine gives the title's threads the priorities it asks for - the
# title ahead of our pipeline workers and streaming - only if it may lower
# niceness at all, which needs a hard RLIMIT_NICE above 0. Here it is 0, so all
# ~140 threads of the title and the layer sit at the same niceness on six cores.
# cool_fox measured the same under Proton on an RTX 5060: 120 -> 105 ms a frame,
# p90 140 -> 114, once the limit allowed it. This machine has the group that
# grants it (@gamemode - nice -10, /etc/security/limits.d/10-gamemode.conf) and
# kaida is not in it; adding it is one command and a new session.
# The card's memory, as this machine actually has it, not as DXGI says.
#
# The 22:09 run of 2026-11-29 was given a budget of 11,466 MB - the whole card -
# and grew to 8,954 MB of it, while a local process (strata-host) was holding
# 9,530 MB: DXGI's budget for one process does not subtract what another holds,
# and on Linux nothing spills the overflow into the PC's memory the way Windows
# does, so the run pays in stalls and the log calls it a slow copy. The layer
# sizes the texture queue, the buffer copies and the render-target room from the
# budget, so a budget that does not exist makes all three too big at once.
#
# So: ask the driver what is free, plan with that, and say so plainly when the
# two disagree by more than a game's worth. `VICTORY_VRAM_BUDGET_MB` is clamped
# to 2048 at least by the layer itself (host.rs vram_budget_cap), so below that
# there is nothing to do but free the card.
card_note() {
  local total used free
  read -r total used free < <(nvidia-smi --query-gpu=memory.total,memory.used,memory.free \
    --format=csv,noheader,nounits 2>/dev/null | head -1 | tr ',' ' ')
  [ -n "${free:-}" ] || { say "card       : nvidia-smi did not answer; the layer plans with the system's budget"; return 0; }
  CARD_FREE=$free
  CARD_TOTAL=$total
  if [ "$free" -ge 6000 ]; then
    say "card       : ${free} MB free of ${total} - the layer's own budget is fine"
    return 0
  fi
  local want=$((free - 512)); [ "$want" -lt 2048 ] && want=2048
  CARD_BUDGET=$want
  # The block size asked for above (16 MiB rather than the layer's 64) is a
  # standing default now, not something only a full card gets: the reasoning -
  # a block returns only when nothing of it is in use, so leftover pieces hold
  # whole blocks hostage - holds on a card that is merely busy, and every run of
  # ours so far, tight or not, measured the starvation it leads to.
  say "card       : only ${free} MB free of ${total} (something else holds ${used} MB)."
  say "             planning with ${want} MB (VICTORY_VRAM_BUDGET_MB) instead of the whole card."
  say "             The last run wanted 8,954 MB: if a program is holding the card, close it,"
  say "             or the run spends its time on the overflow rather than on frames."
}

nice_note() {
  local hard; hard=$(ulimit -He 2>/dev/null || echo 0)
  NICE_LIMIT=$hard
  [ "${hard:-0}" -gt 0 ] && { say "priorities: Wine may raise them (RLIMIT_NICE $hard)"; return 0; }
  say "priorities: Wine CANNOT raise thread priorities here (RLIMIT_NICE $hard)."
  say "             worth ~15 ms a frame:  sudo usermod -aG gamemode $USER   then log in again"
}

# What the machine looked like at the moment of starting, into the log itself.
launch_note() {
  # `play` deletes every VICTORY_* that is not on its kept list before spawning
  # the title, and one of the kept ones is this: the header it writes carries
  # what the launcher saw, because none of it is knowable afterwards. A run
  # measured while another program holds most of the card is not the same
  # measurement as one without, and the frame's own numbers alone do not say
  # which it was: the 14.6 fps run was assumed to have been starved, and its
  # own budget line (11,466 of 12,227 MB) later said the card was nearly free.
  # Read the header's line, then the first memory line, before blaming anything
  # outside this program.
  # cool_fox's play-proton.sh measures about half a gigabyte of the card back
  # from this single option - 4,654 to 4,142 MB in use at the end of a run,
  # frames no slower - by keeping the upload heaps in the PC's memory instead of
  # the card's. Set only where unset, as they set it: the variable is a
  # comma-separated list, and a value already in the environment may carry
  # options this file cannot see or must not repeat. `play` scrubs only names
  # beginning VICTORY_, so this reaches vkd3d-proton untouched.
  if [ -z "${VKD3D_CONFIG:-}" ]; then
    VKD3D_CONFIG=no_upload_hvv
    export VKD3D_CONFIG
  fi
  local note="card ${CARD_FREE:-?} MB free of ${CARD_TOTAL:-?}, planning with ${CARD_BUDGET:-what the driver reports}"
  note="$note; priorities $([ "${NICE_LIMIT:-0}" -gt 0 ] && echo "may be raised (RLIMIT_NICE $NICE_LIMIT)" || echo "REFUSED (RLIMIT_NICE ${NICE_LIMIT:-0}): no thread boost, and pipeline waits are given up")"
  [ -n "${FOX:-}" ] && note="$note; started with --fox (cool_fox's set, the picture-changing ones included)"
  # Whether this run evicts idle texture slots to make room, and why: a run with
  # eviction on and one without are different measurements, and the frame's own
  # numbers do not say which.
  [ -n "${EVICT_TIGHT:-}" ] && note="$note; idle texture slots evicted for room (card tight at ${CARD_FREE} MB free; --set VICTORY_SLOT_EVICT=0 to stop)"
  note="$note; vkd3d ${VKD3D_CONFIG}; launcher $(git -C "$REPO" rev-parse --short HEAD 2>/dev/null || echo unknown)"
  export VICTORY_LAUNCH_NOTE="$note"
}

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

# --- the settings the F1 menu owns --------------------------------------------
# What a run of this machine should say it is, in the one place that beats the
# command line. 720p inside Series S is the console's own internal size, DLSS
# quality takes it up from there, and nothing is generated: the aim is 30 frames
# the machine rendered, not 30 frames of which half were invented.
WANT_SETTINGS=(
  VICTORY_MENU_CONSOLE=series-s
  VICTORY_MENU_S_RES=720
  VICTORY_MENU_DLSS=quality
  VICTORY_MENU_FRAMEGEN=0
  VICTORY_MENU_FPS=30
)

# The switches, in the same file, because the environment is not a channel:
# `victory play` rebuilds the environment before it starts the title - it drops
# every VICTORY_* variable that is not a kept path (KEPT, play.rs:147: home,
# adapter, config, the cache dirs, the log, the pad settings) and sets the ones
# it composed from the defaults, the arguments, `--set` and this file. So a
# switch exported by a launcher, or by Lutris, is deleted on the way in: the
# `VICTORY_BUFFER_POOL=1` and `VICTORY_MOUSE_CAPTURE=1` in the Lutris entry have
# never reached the game, and neither did the first version of this script.
WANT_SWITCHES=(VICTORY_WARMUP_PRELOAD=1)

own_switches() {
  local pair k now changed=()
  [ -n "${LEAN:-}" ] && WANT_SWITCHES+=(VICTORY_WINDOW_GROW=1)
  for pair in "${WANT_SWITCHES[@]}"; do
    k=${pair%%=*}
    now=$(grep -a "^$k=" "$SETTINGS" 2>/dev/null | tail -1 | cut -d= -f2-)
    [ "$now" = "${pair#*=}" ] || changed+=("${k#VICTORY_}: ${now:-unset} -> ${pair#*=}")
  done
  if [ ${#changed[@]} -eq 0 ]; then return 0; fi
  {
    grep -avE "^(VICTORY_WARMUP_PRELOAD|VICTORY_WINDOW_GROW)=" "$SETTINGS" 2>/dev/null
    printf '%s\n' "${WANT_SWITCHES[@]}"
  } > "$SETTINGS.tmp" && mv "$SETTINGS.tmp" "$SETTINGS"
  say "switches : written to the settings file, since play() drops them from the environment:"
  for pair in "${changed[@]}"; do say "             $pair"; done
}

own_settings() {
  # 720p inside Series S is what the console renders, so that is the default:
  # the aim is 30 frames the machine drew at its own internal size. `--fast`
  # trades that for 540p inside with DLSS performance - four times fewer pixels -
  # for the scenes that cannot hold 30 any other way.
  local want=("${WANT_SETTINGS[@]}")
  if [ -n "${FAST:-}" ]; then
    want=(
      VICTORY_MENU_CONSOLE=series-s
      VICTORY_MENU_S_RES=540
      VICTORY_MENU_DLSS=performance
      VICTORY_MENU_FRAMEGEN=0
      VICTORY_MENU_FPS=30
    )
  fi
  local pair k now changed=()
  for pair in "${want[@]}"; do
    k=${pair%%=*}
    now=$(grep -a "^$k=" "$SETTINGS" 2>/dev/null | tail -1 | cut -d= -f2-)
    [ "$now" = "${pair#*=}" ] || changed+=("${k#VICTORY_MENU_}: ${now:-unset} -> ${pair#*=}")
  done
  local said="${want[1]#*=}p inside, DLSS ${want[2]#*=}, ${want[4]#*=} fps, nothing generated"
  if [ ${#changed[@]} -eq 0 ]; then
    say "settings : $said (as measured)"
    return 0
  fi
  local backup="$SETTINGS.before-kai-$(date +%m%d-%H%M)"
  [ -f "$SETTINGS" ] && cp "$SETTINGS" "$backup"
  {
    echo "# Written by kai-launch.sh. The F1 menu writes this file too and its values"
    echo "# win over the play arguments, so the settings a run is measured with live here."
    echo "# What was here before: $backup"
    grep -avE '^#|^(VICTORY_MENU_(CONSOLE|S_RES|DLSS|FRAMEGEN|FPS))=' "$SETTINGS" 2>/dev/null
    printf '%s\n' "${want[@]}"
  } > "$SETTINGS.tmp" && mv "$SETTINGS.tmp" "$SETTINGS"
  say "settings : written ($said), because the file said otherwise than this run means to:"
  for pair in "${changed[@]}"; do say "             $pair"; done
}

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
  # What a start would actually run as, since this file beats the arguments.
  local k v out="" gen=""
  for pair in "${WANT_SETTINGS[@]}"; do
    k=${pair%%=*}; v=$(grep -a "^$k=" "$SETTINGS" 2>/dev/null | tail -1 | cut -d= -f2-)
    out="$out ${k#VICTORY_MENU_}=${v:-default}"
    [ "$k" != VICTORY_MENU_FRAMEGEN ] || case "$v" in ""|0) ;; *) gen="on ($v)" ;; esac
  done
  say "  menu file:$out"
  [ -z "$gen" ] || say "             frame generation is $gen: the frames shown are not all rendered."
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
  if [ ! -f "$v" ]; then say "no kai-verdict.sh at $REPO/scripts/"; return; fi
  bash "$v"
  # And the same run against the one before it. Reading a single run answers
  # "what happened"; only the row beside the previous one answers "did last
  # night's changes help", and asking someone with no time to run a second
  # command to find that out is asking too much. Two runs in different parts of
  # the game differ by more than a build does, which the table says for itself.
  # And whether the switches this launcher means actually reached that run:
  # under `play` an exported variable is not a channel, and a default that does
  # not arrive has been mistaken for a default that did not work.
  local g="$REPO/scripts/kai-settings.sh"
  # `${1:-}`, not `$1`: do_verdict is called with no arguments and the script
  # runs with `set -u`, so the plain form failed the expansion, silently, and
  # the section was simply never there.
  [ -f "$g" ] && bash "$g" "${1:-}" 2>/dev/null | sed 's/^/             /' && echo
  local d="$REPO/scripts/kai-diff.sh"
  if [ -f "$d" ]; then
    echo
    bash "$d" || say "the comparison could not read those runs"
  fi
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
    --keep-settings) KEEP_SETTINGS=1; shift ;;
    --fast) FAST=1; shift ;;
    --lean) LEAN=1; shift ;;
    --fox) FOX=1; shift ;;
    --diag) DIAG=1; shift ;;
    --warmup) WARMUP=${2:-90}; shift 2 ;;
    --) shift; args=("$@"); break ;;
    -h|--help) sed -n '2,38p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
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

# The switches, added last so they are the last word - and a name the caller set
# with their own `--set` is left to the caller, whoever that is.
CARD_FREE=""; CARD_BUDGET=""
card_note
fox=("${SET_DEFAULTS[@]}")
[ -n "$CARD_BUDGET" ] && fox+=("VICTORY_VRAM_BUDGET_MB=$CARD_BUDGET")
# With the card tight, the room for the textures being asked for comes from the
# idle ones, and `VICTORY_SLOT_EVICT` is off by default because of what the look
# cost: 28 to 79 ms a second on an 8 GB card (upstream #1644), 57 to 104 ms a
# sweep on their RTX 4080 at 4K with about 58,000 title textures - every title
# texture under the table's lock, then every slot of every heap, on the
# submitting thread, before a submission. That is a hitch a second, guaranteed,
# which is why it has been off. This build carries the look off to a thread of
# its own (upstream pull request 3750) and re-checks each victim before evicting
# it, so the cost argument is gone and the tight card gets its room. Below
# 2,600 MB free is where our own runs start asking for texture room.
# `--set VICTORY_SLOT_EVICT=0` is the way back, and it wins: a name the caller
# set by hand is left to them, as with every switch here.
if [ -n "$CARD_FREE" ] && [ "${CARD_FREE:-0}" -lt 2600 ]; then
  fox+=("VICTORY_SLOT_EVICT=1"); EVICT_TIGHT=1
fi
[ -n "${FOX:-}" ] && fox+=("${SET_FOX[@]}")
for pair in "${fox[@]}"; do
  name=${pair%%=*}; taken=0
  for g in "${args[@]}"; do case "$g" in "$name="*) taken=1 ;; esac; done
  [ $taken -eq 0 ] && args+=(--set "$pair")
done

case "$mode" in
  # card_note already ran above, for every mode: asking the driver twice
  # printed the same warning twice, which reads like two different problems.
  check) nice_note; exit 0 ;;
  verdict) do_verdict; exit 0 ;;
  warm) do_warm; exit 0 ;;
  desktop) do_desktop; exit 0 ;;
esac

w=$(wine_bin) || { say "no wine runner found under Lutris' runners/wine; set RUNNER=..."; exit 1; }

if [ -n "${DIAG:-}" ]; then
  # The diagnostics build, staged beside the release one. It is the only build
  # that says where the copying back goes - the scan of what shaders wrote, the
  # query of what is in physical memory, or the wait for the card itself -
  # because the counters for those are behind `feature = "diagnostics"` and the
  # frame's stage timers are empty functions without it. It costs some frame
  # rate on its own account, so it is a five-minute measurement and not a way
  # to play; the shader cache is keyed to the translator, not the build, so
  # switching to it does not make the shaders again.
  d=$(ls -1dt "$(dirname "$REPO")"/kai/dist/kai-vc-*/ 2>/dev/null | head -1)
  [ -f "${d}victory-diag.exe" ] || { say "--diag: no victory-diag.exe staged in ${d:-the dist folder}."; exit 1; }
  EXE="${d}victory-diag.exe"
  say "build    : the diagnostics one, $EXE"
  say "           a measurement, not a play session: expect it to be slower."
fi

# The card first: starting a run that cannot have its memory teaches nothing.
if ! card_free; then
  say ""
  say "Not starting. Stop what holds the card, or run with NEED_MB=0 to try anyway."
  exit 1
fi

if [ -z "${KEEP_SETTINGS:-}" ]; then own_settings; own_switches; fi

started=$(date +%s)
say "starting : $w $EXE ${args[*]}"
nice_note
launch_note
say "           log: $(ls -t "$LOGS"/*.log 2>/dev/null | head -1) (the run makes a newer one)"

# The environment Lutris was configured with, and the DLL overrides that were in
# its registry. Nothing here is invented; each line came from scarlet-*.yml.
cd "$GAME" || exit 1
export WINEPREFIX="$PREFIX"
export WINEDEBUG=${WINEDEBUG:--all}
export WINEDLLOVERRIDES="d3d12=n,b;d3d12core=n,b;dxgi=n,b;nvapi64=n,b;nvofapi64=n,b"
export DXVK_ENABLE_NVAPI=1
# Not exported, because play() would delete them: the two VICTORY_* variables
# the Lutris entry carried live in the environment for months without effect.
# They are left alone rather than moved into the settings file, since every run
# so far has gone without them and nothing says the game prefers them on.
# vkd3d-proton keeps its upload heaps in the card's CPU-visible memory unless
# told otherwise. cool_fox: `no_upload_hvv` moves them to the PC's memory, about
# 0.5 GB of the card back, frames no slower (their #140, ~1 GB there). With a
# desktop holding 10 of this card's 12 GB, half a gigabyte is not a rounding
# error; it is also what the ~2 GB left has to cover the texture queue with.
# vkd3d-proton's own cache of translated shaders goes, by default, wherever the
# process was started from - here the game folder, where a 4 MB
# `vkd3d-proton.cache` had settled beside the title's files. cool_fox gives it a
# folder of its own next to ours; so does this, which also means it survives a
# changed working directory and can be looked at. The path is a Windows one
# because vkd3d runs inside Wine: the prefix maps Z: to the root.
VKD3D_CACHE_DIR=${VKD3D_CACHE_DIR:-${LOGS%/*}/vkd3d}
GAME_DIR=${GAME_DIR:-$(dirname "${EXE:-/Data/Scarlet/game/victory.exe}")}
mkdir -p "$VKD3D_CACHE_DIR" 2>/dev/null
[ -f "$VKD3D_CACHE_DIR/vkd3d-proton.cache" ] || [ ! -f "$GAME_DIR/vkd3d-proton.cache" ] ||
  cp -p "$GAME_DIR/vkd3d-proton.cache" "$VKD3D_CACHE_DIR/" 2>/dev/null
export VKD3D_SHADER_CACHE_PATH=${VKD3D_SHADER_CACHE_PATH:-"Z:${VKD3D_CACHE_DIR//\//\\}"}
export VKD3D_CONFIG=${VKD3D_CONFIG:-no_upload_hvv}
export VKD3D_DISABLE_EXTENSIONS=${VKD3D_DISABLE_EXTENSIONS:-VK_NV_raw_access_chains}
export __GL_SHADER_DISK_CACHE_SIZE=${__GL_SHADER_DISK_CACHE_SIZE:-12000000000}
export __GL_SHADER_DISK_CACHE_SKIP_CLEANUP=${__GL_SHADER_DISK_CACHE_SKIP_CLEANUP:-1}
# The warm-up. Without one the first start of a build makes its shaders while
# the world loads, which is what the 2026-11-29 run measured: a median of 10.9
# fps and one frame of 23.8 s with 2,121 draws waiting on pipelines. Once per
# build, into the cache the run then reads. `--warmup N` asks the layer instead
# to play N seconds and restart itself, which is what also fills the pipeline
# library - the other cache, the one nothing offline can fill.
if [ -n "${WARMUP:-}" ]; then
  export VICTORY_WARMUP_RESTART="$WARMUP"
  say "warm-up  : the layer plays $WARMUP s, then restarts into what it made."
fi
# Upstream's #2910: a window over title memory covers only the 4 MiB block it
# was made for and grows when more is asked for (`VICTORY_WINDOW_GROW`, off by
# default here as upstream ships it). With their fix it took the memory the PC
# shares with the card from 7.6 GB to 5.8 GB in the same scene at the same frame
# rate, on an RTX 4070 Ti with 32 GB. On this card the shared memory is the
# scarce thing, so it is worth measuring here - hence a switch rather than a
# default: nothing says their number is ours, and a run with it on is comparable
# against the last one with `play --verdict`.
if [ -n "${LEAN:-}" ]; then
  export VICTORY_WINDOW_GROW=1
  say "lean     : windows over title memory grow instead of being remade (#2910)."
fi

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
