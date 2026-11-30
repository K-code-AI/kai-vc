#!/usr/bin/env bash
# After a run: what each of the four blockers says, on one screen.
#
#   scripts/kai-verdict.sh              newest run log
#   scripts/kai-verdict.sh <log>        a particular one
#
# Nothing is started and no card is touched; this reads the log the run left and
# the dump folder beside it.
set -euo pipefail

LOGS=${LOGS:-/Data/Scarlet/prefix/drive_c/users/kaida/AppData/Local/victory/logs}
DATA=${DATA:-/Data/Scarlet/prefix/drive_c/users/kaida/AppData/Local/victory/data}
HERE=$(cd "$(dirname "$0")" && pwd)

log=${1:-$(ls -t "$LOGS"/*.log 2>/dev/null | head -1)}
[ -n "$log" ] && [ -f "$log" ] || { echo "no run log in $LOGS"; exit 1; }

# Read once, colour out. Greps then work on a file, so none of them can die of a
# broken pipe when a `head` takes its line and leaves - with pipefail on, that
# would end the script halfway through its own report.
tmp=$(mktemp); trap 'rm -f "$tmp" "$tmp.fps" "$tmp.prev" "$tmp.prevfps"' EXIT
sed 's/\x1b\[[0-9;]*m//g' "$log" > "$tmp"

ts=$(grep -m1 -aoE '^20[0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9]' "$tmp" || true)
echo "run: $(basename "$log")"
# Which build made this log. Builds from 2026-11-29 07:10 on say so in their header;
# before that the only clues were the switch names in the same line.
ran=$(grep -m1 -aoE 'commit=[0-9a-f]+(-dirty)?' "$tmp" || true)
if [ -n "$ran" ]; then
  echo "     ${ran#commit=}  (from the log header)"
else
  echo "     no commit in the header: a build older than the commit stamp"
fi
echo "     started ${ts:-?} UTC   last line $(tail -1 "$tmp" | cut -c1-19)   $(wc -l < "$tmp") lines"

# A log with no frame lines has nothing for any row below to measure. The run of
# 2026-11-30 00:32 is one line long - the title died before its first present - and
# the report for it came out as twenty rows of "not said", which reads like a broken
# game rather than an empty file. Say what there is, and stop: a report whose every
# number is missing is not a report, and a short answer that quotes the log is.
if ! grep -qaE '[0-9]+\.[0-9]+ fps' "$tmp"; then
  echo "     NO MEASURED FRAMES - $(wc -l < "$tmp" | tr -d ' ') line(s) in the log: the run"
  echo "     never reached a present, so every number the rows below would print is"
  echo "     absent rather than bad. What the log does say:"
  # `|| true` on each: with pipefail on, a grep that finds nothing is an error, and
  # the guard that explains an empty log must not itself die on one.
  grep -aE 'ERROR|WARN|panic|abort|fatal' "$tmp" | tail -5 | sed 's/^/       /' | cut -c1-152 || true
  if ! grep -qaE 'ERROR|WARN|panic|abort|fatal' "$tmp"; then
    tail -3 "$tmp" | sed 's/^/       /' | cut -c1-152 || true
  fi
  exit 0
fi
# --- what was running -------------------------------------------------------
if grep -qa 'restarting command="cmd.exe' "$tmp"; then
  echo "  restart  : cmd.exe - the Wine path. The PowerShell stub is not in play."
elif grep -qa 'restarting command="Start-Sleep' "$tmp"; then
  echo "  restart  : PowerShell. That build predates the fix; it cannot relaunch"
  echo "             under Wine, so a warm-up run simply ends."
else
  echo "  restart  : no restart asked for (no warm-up restart happened this run)"
fi

# --- shader refusals --------------------------------------------------------
n=$(grep -ac "does not translate" "$tmp" || true)
if [ "${n:-0}" -eq 0 ]; then
  echo "  shaders  : no refusals. Every program this run asked for translated."
else
  echo "  shaders  : $n refusal(s):"
  grep -a "does not translate" "$tmp" |
    sed -E 's/.*(hash=[0-9a-f]{16}).*(error=.*)/\1  \2/' | cut -c1-116 | sort -u |
    sed 's/^/             /'
fi

# --- Streamline's dynamic MFG ----------------------------------------------
m=$(grep -ac "setDynamicMFGParams" "$tmp" || true)
if [ "${m:-0}" -eq 0 ]; then
  echo "  frame gen: no setDynamicMFGParams lines at all."
elif grep -qa "repeats are counted" "$tmp"; then
  echo "  frame gen: $m lines, counted by this build (one told, every 500th with"
  echo "             its count). Still refused underneath; noisy no longer."
else
  echo "  frame gen: $m identical refusals - an older build. A current one tells the"
  echo "             first and counts the rest (VICTORY_MFG_QUIET=0 for every one)."
fi

# --- crash ------------------------------------------------------------------
start=$(date -d "${ts} UTC" +%s 2>/dev/null || echo 0)
newest=$(ls -t "$DATA"/*/temp/*.dmp 2>/dev/null | head -1 || true)
if [ -n "$newest" ] && [ "$(stat -c %Y "$newest")" -ge "$((start - 5))" ]; then
  echo "  crash    : a dump from this run - $(basename "$newest") $(date -r "$newest" +%H:%M)"
  bash "$HERE/kai-crash.sh" "$newest" 2>/dev/null | sed -n '3,12p' | sed 's/^/             /'
else
  echo "  crash    : no dump from this run."
  # How it stopped, which a dump cannot say. A title that ends itself by
  # writing to address 0 is the GPU watchdog, 30 s after the frame loop stops:
  # not our failure, and cool_fox's VICTORY_POKE (title+0x71b6330 bit 0, held
  # set so the count restarts) is the bypass - not ported here, because our runs
  # have gone 20 minutes without it. Anything else with no ending line at all
  # was killed from outside: the OOM killer takes a process that grew past the
  # PC's memory, which a card-sized budget under Wine makes possible.
  if grep -aq "ending the title" "$tmp" 2>/dev/null; then
    echo "  ended    : the title suspended and ended - a stop, not a failure."
  elif grep -aq "pipeline failures" "$tmp" 2>/dev/null; then
    echo "  ended    : the last line is the shutdown summary; the log was closed as it ended."
  else
    echo "  ended    : NO ending line - the process was stopped from outside or killed."
    echo "             (a write to address 0 is the title's own watchdog, 30 s after the frame"
    echo "             loop stops; nothing in the log means look at dmesg for the OOM killer)"
  fi
fi

# --- the frame story --------------------------------------------------------
grep -aoE '[0-9]+\.[0-9]+ fps' "$tmp" | awk '{print $1}' | sort -n > "$tmp.fps" || true
if [ -s "$tmp.fps" ]; then
  n=$(wc -l < "$tmp.fps"); lo=$(head -1 "$tmp.fps"); hi=$(tail -1 "$tmp.fps")
  med=$(sed -n "$(( (n + 1) / 2 ))p" "$tmp.fps")
  under=$(awk '$1 < 25' "$tmp.fps" | wc -l)
  echo "  frames   : $n samples - min $lo, median $med, max $hi fps; $under under 25"
  # The same numbers for the run before this one, from the log directory. What a
  # change did is a comparison, and a comparison remembered across a week of runs is
  # not a measurement - so the report carries its own baseline. Only the median is
  # compared: the two runs differ in everything else (where you drove, what was
  # loaded, whether the card was holding something), and the median is the one number
  # that survives that. It says which log it is comparing against, because a
  # comparison whose baseline you cannot check is decoration.
  prev=""
  for _c in $(ls -t "$LOGS"/*.log 2>/dev/null); do
    [ "$_c" = "$log" ] && continue
    # A log with fewer than twenty fps samples cannot have a median worth the
    # word: the run of 2026-11-30 00:32 is 25 seconds of a title that never got to
    # the world, and comparing 14.6 fps against its handful would be worse than
    # saying nothing. So the search goes back to the newest run that measured
    # something, and the row names it either way.
    [ "$(grep -acE '[0-9]+\.[0-9]+ fps' "$_c" 2>/dev/null)" -ge 20 ] || continue
    prev="$_c"
    break
  done
  if [ -n "${prev:-}" ]; then
    sed 's/\x1b\[[0-9;]*m//g' "$prev" > "$tmp.prev"
    grep -aoE '[0-9]+\.[0-9]+ fps' "$tmp.prev" | awk '{print $1}' | sort -n > "$tmp.prevfps" || true
    if [ -s "$tmp.prevfps" ]; then
      pn=$(wc -l < "$tmp.prevfps")
      pmed=$(sed -n "$(( (pn + 1) / 2 ))p" "$tmp.prevfps")
      d=$(awk -v a="$med" -v b="$pmed" 'BEGIN { if (b > 0) printf "%+.0f%%", (a - b) * 100 / b; else print "?" }')
      echo "  versus   : the run before ($(basename "$prev")) median $pmed fps over $pn samples - this one is $d"
      # Name the build the comparison is against, because a delta between two runs
      # of two different builds is the sum of everything between them and not the
      # effect of one change - which is exactly the claim someone will make of this
      # number unless the row says otherwise. Same stamp means the same code and a
      # delta worth believing; different stamps mean a trend, not a measurement.
    pran=$(grep -m1 -aoE 'commit=[0-9a-f]+(-dirty)?' "$tmp.prev" | sed 's/commit=//' || true)
    if [ -n "$ran" ]; then
      echo "             against $(basename "$prev" | sed 's/victory-nvidia-play-//; s/\.log//') build ${pran:-?} this one is ${ran#commit=}"
    fi

    else
      echo "  versus   : no earlier run with enough samples to take a median from"
    fi
  fi
  grep -aoE 'textures [0-9.]+ ms [0-9.]+ MB' "$tmp" | sort -t' ' -k5 -rn | head -1 |
    sed 's/^/             biggest texture upload in one frame line: /'
else
  echo "  frames   : no frame-rate line - the run did not reach presenting"
fi

# Where a frame's milliseconds are, because "it is slow" is not a diagnosis and
# the four numbers say which thing to work on. The card's own time is the one to
# read first: with it near idle and preparing large, the time is ours - the
# copies out to the card and the copies back of what shaders wrote - and no
# resolution or DLSS change reaches it. Over the hour run of 166bcabc on
# 2026-11-29: preparing 51.3, copies out 27.3, copying back 17.8, on the card
# 3.9 ms a frame. The build after it (#2971, #2509, #2530) is about the first two.
_pre=$(grep -aoE '\([0-9.]+ preparing' "$tmp" | awk '{gsub("[(:]","",$1); s+=$1; if($1>m)m=$1} END {if(NR) printf "%.1f", s/NR; else printf "-"}' || true)
_cop=$(grep -aoE 'copies [0-9.]+ ms' "$tmp" | awk '{s+=$2; if($2>m)m=$2} END {if(NR) printf "%.1f (max %.1f)", s/NR, m; else printf "-"}' || true)
_bak=$(grep -aoE '[0-9.]+ copying back' "$tmp" | awk '{s+=$1; if($1>m)m=$1} END {if(NR) printf "%.1f (max %.1f)", s/NR, m; else printf "-"}' || true)
_crd=$(grep -aoE '[0-9.]+ on the GPU' "$tmp" | awk '{s+=$1; if($1>m)m=$1} END {if(NR) printf "%.1f (max %.1f)", s/NR, m; else printf "-"}' || true)
_wait=$(grep -aoE '[0-9.]+ waiting for the card' "$tmp" | awk '{s+=$1} END {if(NR) printf "%.1f", s/NR; else printf "not told"}' || true)
# The same line says why they wait, and the two reasons want opposite fixes:
# `N waiting for their memory` is the card being full (tonight's budget, blocks
# and target-room changes), while `N uploaded whole and waiting to be looked at
# again` and a large `found uploaded already` since the start is the queue
# walking slots it has already done - a policy problem, not a memory one. In the
# 19:32 run 405 of 4,487 due waited for memory and 9,002 were re-examinations,
# with 1,080,288 slots found uploaded already since the start.
# The preparing line says where its milliseconds go, and on 2026-11-29 it said
# this of 64.4 ms: 44.3 in the command lists' steps, 33.0 ms of that in
# refreshes over 7,206 steps a frame, 5,876 of them counted as known to copy
# nothing - which is why FRONT_SIFT and FLUSH_SIFT are on now. Read this row
# after any change to the copy or step path: it moves with them, and not with
# resolution or DLSS.
# Draws the title asked for that never happened because the host pipeline was
# still being made. This is the other side of the choice made on 2026-11-29 to
# stop waiting half a second for a pipeline that could not be given a higher
# priority: without the wait the frame is not held up, and whatever still has no
# pipeline is dropped instead of drawn late. Fewer milliseconds and a less
# complete picture are both true at once, so both are printed - the frame's own
# time above, and what was not in it here.
_drops=$(grep -aoE 'dropped [0-9]+ draws or dispatches \([0-9]+ being made\)' "$tmp" \
  | awk '{s+=$2; if($2>m)m=$2; gsub(/\(/,"",$6); made+=$6; n++} END {if(n) printf "%.0f a frame on average, worst %.0f, with %.0f pipelines being made at the time", s/n, m, made/n; else printf "not said"}' || true)
# The worst frames, and what else the log was saying at that moment. This turns
# "median 14.6 fps, min 0.3" from a mystery into an answer: on 2026-11-29 the
# three worst frames of the run - 0.3 and 0.4 fps, three seconds a frame - all
# fell inside a Bink movie, with the log full of the depth-texture UAV warnings
# that path makes, and nothing of the kind near the frames that mattered. A
# hitch during a cutscene is a different problem from a hitch in the world, and
# only the log around the frame says which it was.
{
  worst=$(grep -aoE "[0-9.]+ fps, [0-9.]+ ms/frame" "$tmp" | sed -E 's/^([0-9.]+) fps.*/\1/' | sort -g | head -3 | tr '\n' ' ')
  if [ -n "${worst// /}" ]; then
    echo "  hitches  : the slowest frames were ${worst}fps; what the log said around them:"
    grep -aE "[0-9.]+ fps, [0-9.]+ ms/frame" "$tmp" | sed -E 's/^([^ ]+).*: ([0-9.]+) fps.*/\2 \1/' | sort -g | head -3 | while read -r fps when; do
      from=$(date -u -d "${when} -10 seconds" +%Y-%m-%dT%H:%M:%S 2>/dev/null || echo "$when")
      to=$(date -u -d "${when} +10 seconds" +%Y-%m-%dT%H:%M:%S 2>/dev/null || echo "$when")
      said=$(sed 's/\x1b\[[0-9;]*m//g' "$tmp" | awk -v a="$from" -v b="$to" '$1>=a && $1<=b' \
        | grep -avE 'ms/frame' | sed -E 's/^[^ ]+ +[A-Z]+ victory_[a-z]+:://; s/[0-9]+(\.[0-9]+)?/N/g' \
        | cut -c1-46 | sort | uniq -c | sort -rn | head -3 | sed -E 's/^ *([0-9]+) /\1x /' | tr '\n' ';')
      printf '             %s fps at %s: %s\n' "$fps" "${when:11:8}" "${said:-nothing else was logged}"
    done
  fi
} 2>/dev/null || true

# Whether the two sifts are actually running, read from the lines they print
# when they do: they were asked for on 2026-11-29 after the step path turned out
# to be the frame's biggest cost, and a run whose log has no `sifting` line at
# all is a run where the refreshes stayed under the 256-a-flush threshold, or
# where the switch did not reach it.
# The guards' one lock, counted in the ordinary build for the first time on
# 2026-11-29: cool_fox reworked it (their renderer port #6, 780 lines) because
# their runs waited on it some 450 times a frame, 58-62 ms of all threads' time.
# Whether that is this machine's problem was previously only askable of a
# diagnostics build, which is not a build anyone plays with.
_locks=$(grep -aoE '[0-9]+ for the guards' "$tmp" | awk '{s+=$1; if($1>m)m=$1} END {if(NR) printf "%.0f a-frame on average, worst %.0f - cool_fox reworked this lock at 450", s/NR, m; else printf "not counted (a build before the waits were counted)"}' || true)
_sift=$( { grep -a "refreshes in front of submissions" "$tmp"; grep -a "refreshes among the steps per frame" "$tmp"; } \
  | grep -aoE "[0-9.]+ ms sifting" | awk '{s+=$1; n++} END {if(n) printf "%.2f ms a-frame sifting, in %d of the per-frame lines", s/n, n; else printf "no sifting line - the refreshes stayed under 256 a flush, or the switch did not reach the run"}' || true)
_steps=$(grep -aoE "[0-9.]+ in the lists' steps" "$tmp" | awk '{s+=$1} END {if(NR) printf "%.1f ms in the command lists'\'' steps", s/NR; else printf "not said"}' || true)
_refr=$(grep -aoE "refreshes [0-9.]+ in [0-9]+ flushes of [0-9]+, [0-9]+ of them known" "$tmp" | awk '{r+=$2; f+=$4; gsub(/,/,"",$7); n+=$7; z+=$8} END {if(NR) printf "refreshes %.1f ms in %.0f flushes over %.0f steps, %.0f known to copy nothing", r/NR, f/NR, n/NR, z/NR; else printf "refreshes not told"}' || true)
_mem=$(grep -aoE '[0-9]+ waiting for their memory' "$tmp" | awk '{s+=$1; if($1>m)m=$1} END {if(NR) printf "worst %d of them for want of memory (mean %.0f)", m, s/NR; else printf "-"}' || true)
_re=$(grep -aoE '[0-9]+ uploaded whole and waiting to be looked at again' "$tmp" | awk '{s+=$1; if($1>m)m=$1} END {if(NR) printf "worst %d already uploaded, re-examined (mean %.0f)", m, s/NR; else printf "-"}' || true)
_done=$(grep -aoE 'since the start: [0-9]+ slots found uploaded al[a-z]*' "$tmp" | tail -1 | grep -oE '[0-9]+' || true)
_starve=$(grep -aoE 'written [0-9]+ frames ago' "$tmp" | awk '{s+=$2; if($2>m)m=$2; n++} END {if(n) printf "mean %.0f, worst %d frames", s/n, m; else printf "not said"}' || true)
_due=$(grep -aoE '[0-9]+ of them due' "$tmp" | awk '{s+=$1; if($1>m)m=$1} END {if(NR) printf "worst %d waiting at once (mean %.0f)", m, s/NR; else printf "-"}' || true)
_cmp=$(grep -aoE '[0-9.]+ comparing [0-9]+ MB' "$tmp" | awk '{s+=$1; b+=$3} END {if(NR) printf "%.1f ms comparing %.0f MB", s/NR, b/NR; else printf "not told (a build before the comparing was timed)"}' || true)
  echo "  not drawn: ${_drops}"
  # Most of these are usually deliberate - the ray-tracing resolve without the
  # structure builder is about a thousand programs a frame on its own - and from
  # this build the log says which, so the row reads as a split rather than as
  # a fifth of the picture gone, which is how it was first and wrongly read.
  _why=$(grep -aoE "the drops left out on purpose, by reason: .*" "$tmp" | tail -1 | sed -E 's/^[^:]+: //' || true)
  [ -n "$_why" ] && echo "             on purpose, by reason: ${_why:0:150}"
  _sig=$(grep -aoE "the drops' own pipelines, since the start: .*" "$tmp" | tail -1 | sed -E 's/^[^:]+: //; s/, [0-9]+ others/ (+\1 others)/' || true)
  [ -n "$_sig" ] && echo "             the pipelines behind them: ${_sig:0:150}"
  # What the card had for the run, from its own first memory line, and the most
  # it ever held. Whether another program had taken the card is the first thing
  # to know about a slow run and the least reliable thing to remember: it was
  # assumed of the 2026-11-29 run, and the run's own budget of 11,466 of 12,227
  # MB said otherwise.
  _mem=$(grep -aoE "the card's own [0-9]+ MB in use of a budget of [0-9]+ MB" "$tmp" \
    | awk '{u=$4+0; b=$12+0; if(u>peak)peak=u; if(!nb||b<nb)nb=b; n++} END {if(n) printf "%.0f MB budget (lowest seen), peaked at %.0f MB held, %d readings", nb, peak, n; else printf "not said"}' || true)
  # Pipelines that used up their whole-run wait cap. After it a pipeline's draws
  # drop at once while the workers build it, so this number and `not drawn` belong
  # read together: the cap is what stops one slow pipeline charging the frame's
  # shared budget again every frame (upstream pull request 3819).
  _wo=$(grep -a "once-wait is spent" "$tmp" | tail -1 | grep -oE "n=[0-9]+" | head -1 || true)
  [ -n "${_wo:-}" ] && echo "  waits    : ${_wo} pipelines had their whole-run wait cap spent (after it their draws drop at once; read with 'not drawn')"
  # How many threads were making pipelines. The code's default is two thirds of
  # the logical processors; this machine's launcher asks for fourteen of sixteen,
  # because the 0.3 fps frames are translation waits with hundreds of pipelines
  # in flight and the compile memory gate was not holding anything back.
  _pw=$(grep -aoE "pipeline workers workers=[0-9]+" "$tmp" | head -1 | grep -oE "[0-9]+$" || true)
  [ -n "${_pw:-}" ] && echo "  workers  : ${_pw} threads making pipelines (the run's own line; this launcher asks for 14)"
  # What the texture queue said about room, and how often a copy went ahead
  # although there was none. `free in texture blocks` is every free byte of the
  # pool however scattered, and a block only goes back to the system when it is
  # wholly empty, so that number can be largely bytes no eviction will ever get
  # (upstream pull request 3754, `VICTORY_ROOM_BY_BLOCKS=1`, off here). The two
  # figures together are what to compare between a run with it and one without.
  _room=$(grep -ac "the texture queue's room" "$tmp" || true)
  if [ "${_room:-0}" -gt 0 ]; then
    grep -a "the texture queue's room" "$tmp" \
      | sed -E 's/.*room: ([0-9]+) MB in use - ([0-9]+) MB free.*line of ([0-9]+) MB/\1 \2 \3/' \
      | awk '{ if (NR == 1) { min = $2; max = $2 } else { if ($2 < min) min = $2; if ($2 > max) max = $2 } last = $1; line = $3 }
              END { if (NR) printf "  room     : %d readings, %d-%d MB free in texture blocks (however scattered), last %d MB in use against a line of %d MB\n", NR, min, max, last, line }'
    echo "             $(grep -ac 'although the card has' "$tmp" || true) copies went up to date although the card had no room"
  fi
  # A pipeline-library save that could not take the old one's place. Under Wine a
  # rename over a file the previous run still has mapped is refused, so the run
  # before saved a newer library beside the old one and nobody read it: the
  # start mapped the older file and that run's newly made pipelines had to be
  # translated again (upstream measured one case of 3,031 shaders lost). Builds
  # with the fix read it from where it lies instead, so this same line means
  # nothing was lost - the launcher's stamp in the header says which build it was.
  _lib=$(grep -ac "could not take the old one" "$tmp" || true)
  if [ "${_lib:-0}" -gt 0 ]; then
    echo "  library  : $_lib time(s) the newer pipeline library could not take the old one's place"
    echo "             $(grep -ao "bytes = [0-9]*" "$tmp" | head -1 || true) - a build with the Wine fix read it from beside the old one and lost nothing; an older one mapped the older library and re-translated those pipelines"
  else
    echo "  library  : no refused save in this run"
  fi
  # Compiles the memory guard put off, against pipelines failed for the run. On
  # this machine the guard is a routine presence - the run of 2026-11-29 has 26 of
  # them, most with the reason "under the first floor" - and until pull request
  # 2743 a deferral that came out of pipeline creation was recorded as a refusal
  # for the rest of the run, which told the F2 explainer the title's shaders could
  # not be converted. Read them together: deferrals alone are the guard doing its
  # job; refusals climbing with them is the failure that pull request was about.
  _def=$(grep -ac "is put off\|put off after waiting" "$tmp" || true)
  _ref=$(grep -aoP "\K[0-9]+(?= host pipelines failed)" "$tmp" | tail -1 || true)
  echo "  defers   : ${_def:-0} compile(s) put off by the memory guard, ${_ref:-0} pipeline(s) failed for the run"
  # Which of the two ways of asking "has anything changed here" was in effect.
  # They are alternatives, not additions - the batched read takes precedence - so
  # two runs compared across them are not comparable, and neither name is in the
  # header unless someone set it: builds from b00d42d2 answer from one snapshot
  # with nothing named, and `VICTORY_LOCKFREE_NEW=0` is the per-range way back.
  _ln=$(grep -aoE "VICTORY_LOCKFREE_NEW=[^ ]*" "$tmp" | head -1 || true)
  _nb=$(grep -aoE "VICTORY_NEW_BATCH=[^ ]*" "$tmp" | head -1 || true)
  echo "  asked    : nothing-new ${_ln:-not named (builds from b00d42d2 answer from one snapshot; =0 asks the journal per range)}"
  echo "             ${_nb:-VICTORY_NEW_BATCH not set: the journal is not read once for a whole flush}"
  echo "  card     : ${_mem}"
  echo "  steps    : ${_steps}; ${_refr}"
  echo "             ${_sift}"
  # How much of the work in the command lists is the refreshes rather than the
  # copies, and which switches move that path. On 2026-11-29 the worst frame
  # spent 80 of its 131 ms in the lists' steps refreshing 9,114 of them, 7,857
  # known to copy nothing, even with 4,056 refreshed on several threads - so the
  # walk, not the copying, is what a bad frame pays for, and a build that only
  # copies less will not move it.
  _stepms=$(grep -aoE "[0-9.]+ in the lists' steps" "$tmp" | awk '{s+=$1; n++} END {if(n) printf "%.1f", s/n; else print 0}' || true)
  _refrms=$(grep -aoE "refreshes [0-9.]+ in [0-9]+ flushes" "$tmp" | awk '{s+=$2; n++} END {if(n) printf "%.1f", s/n; else print 0}' || true)
  _share=$(awk -v r="$_refrms" -v t="$_stepms" 'BEGIN {if (t+0 > 0) printf "%.0f", 100 * r / t; else print 0}' || true)
  case "$_share" in ''|0) ;; *) echo "             refreshes are ${_share}% of the time in the steps (${_refrms} of ${_stepms} ms); the walk, not the copying - THIN, JOIN_PARTS, RELAY_COPY (play --fox) is this path";; esac
  echo "  locks    : ${_locks}"
  echo "  a frame  : preparing ${_pre} ms | copies out ${_cop} ms | copying back ${_bak} ms | on the card ${_crd} ms"
  echo "             of the copying back: ${_cmp}; ${_wait} ms standing in WaitForSingleObject"
  echo "  textures : ${_starve}; ${_due}. cool_fox's 8 GB runs: 1,163 frames, then 55, then 8"
  echo "             ${_mem}; ${_re}${_done:+; ${_done} slots found uploaded already since the start}"
  # Receipt that the queue is not being fed slots with no work in it: with
  # VICTORY_QUEUE_HOST_TEXTURES=0 the count grows, and a zero says the switch
  # never reached the run (an environment variable is not a channel for a
  # switch - it has to come from the launcher or the settings file).
  _left=$(grep -aoE '[0-9]+ the host writes left out of the queue' "$tmp" | tail -1 | grep -oE '^[0-9]+' || true)
  echo "             ${_left:-nothing} host writes left out of the queue${_left:+ (the switch is in force)}${_left:- - it is not, or nothing was queued}"
  echo "             (with the card near idle, the time is ours: no resolution or"
  echo "             DLSS change reaches it. Baseline 166bcabc: 51.3 / 27.3 / 17.8 / 3.9)"

echo "  the file : $log"
