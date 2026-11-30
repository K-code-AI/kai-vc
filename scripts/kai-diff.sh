#!/usr/bin/env bash
# Compare two runs, so "is this build better?" is answered without reading logs.
#
#   scripts/kai-diff.sh                 the last two runs, older first
#   scripts/kai-diff.sh A.log B.log     any two, by name
#   KEEP=4 scripts/kai-diff.sh          the last four, oldest first
#
# What it compares is what the frame line says a frame is made of, because the
# hour run of 166bcabc on 2026-11-29 showed why: 51.3 ms a frame preparing, of
# which 27.3 copying out and 17.8 copying back, with the card itself doing 3.9.
# A build that changes the copies moves those; a build that changes resolution
# or DLSS moves the card's number and leaves the rest, which is why frame rate
# alone has been a poor judge of everything tried here.
#
# The same-place warning matters more than the numbers: two runs in different
# parts of the game differ by more than any build does. The line of the log that
# says what was being loaded is printed under each column for exactly that
# reason - read it before believing the delta.
set -uo pipefail

LOGS=${LOGS:-/Data/Scarlet/prefix/drive_c/users/kaida/AppData/Local/victory/logs}
keep=${KEEP:-2}
if [ $# -ge 2 ]; then files=("$@"); else
  mapfile -t files < <(ls -t "$LOGS"/*.log 2>/dev/null | head -"$keep" | tac)
fi
[ ${#files[@]} -ge 2 ] || { echo "need two runs to compare; found ${#files[@]} in $LOGS"; exit 1; }

# One number per file, in column order.
numbers=()
for f in "${files[@]}"; do
  t=$(mktemp); sed 's/\x1b\[[0-9;]*m//g' "$f" >"$t"
  build=$(head -1 "$t" | grep -aoE 'commit=[0-9a-f]+' | head -1 | cut -d= -f2)
  fps=$(grep -aoE '[0-9.]+ fps,' "$t" | cut -d' ' -f1 | sort -n | awk '{a[NR]=$1} END {if(NR) printf "%.1f", a[int(NR/2)+1]; else printf "-"}')
  med() { grep -aoE "$1" "$t" | awk -v k="$2" '{s+=$k; if($k>m)m=$k} END {if(NR) printf "%.1f", s/NR; else printf "-"}'; }
  # The number is taken with its parenthesis in the match ("(51.3 preparing"),
  # so it has to be cleaned before awk reads it as a number: awk turns "(51.3"
  # into 0 without complaint, and the preparing column said 0.0 for every run.
  pre=$(grep -aoE '\([0-9.]+ preparing' "$t" | awk '{gsub(/[()]/,"",$1); s+=$1} END {if(NR) printf "%.1f", s/NR; else printf "-"}')
  cop=$(med 'copies [0-9.]+ ms' 2)
  bak=$(med '[0-9.]+ copying back' 1)
  crd=$(med '[0-9.]+ on the GPU' 1)
  waitms=$(grep -aoE '[0-9.]+ of it waiting for the card' "$t" | awk '{s+=$1} END {if(NR) printf "%.1f", s/NR; else printf "-"}')
  ref=$(grep -ac "shader does not translate" "$t")
  size=$(grep -aoE 'from [0-9]+x[0-9]+ to [0-9]+x[0-9]+' "$t" | tail -1)
  # No line in the log names the part of the world the player is in, so the
  # honest proxy is how much work a frame is: a run in a denser area draws more,
  # and that is the difference that swamps most build-to-build deltas.
  draws=$(grep -aoE '[0-9]+ draws/frame' "$t" | awk '{s+=$1; n++} END {if(n) printf "%.0f", s/n; else printf "-"}')
  # Textures the title asked for and did not get: cool_fox's own measure of a
  # card too small, where their worst case was 1,163 frames and their fixed one
  # 8. Ours, before tonight's changes, was a mean of 1,133 - their worst case,
  # all run - so this column is the one to read after the frame's own time.
  starve=$(grep -aoE 'written [0-9]+ frames ago' "$t" | awk '{s+=$2; if($2>m)m=$2; n++} END {if(n) printf "%.0f/%d", s/n, m; else printf "-"}')
  # The command lists' own cost, which is where a frame mostly went on
  # 2026-11-29 (36.5 ms of 64.4 preparing, 23.2 ms of that refreshing 7,889
  # steps a frame, 6,694 of them known to copy nothing). A sift or a join
  # change moves this column and nothing else.
  refr=$(grep -aoE "refreshes [0-9.]+ in [0-9]+ flushes of [0-9]+, [0-9]+ of them known" "$t" | awk '{r+=$2; gsub(/,/,"",$7); n+=$7; z+=$8} END {if(NR) printf "%.1f/%.0f/%.0f", r/NR, n/NR, z/NR; else printf "-"}')
  # Draws the title asked for that were never drawn, because the host pipeline
  # was still being made: 1,177 a frame on 2026-11-29, worst 3,044, with 457
  # pipelines in flight at the time - a fifth of the picture. Reading a build's
  # frame rate without this row can praise a change that simply drew less.
  drops=$(grep -aoE 'dropped [0-9]+ draws or dispatches \([0-9]+ being made\)' "$t" | awk '{s+=$2; if($2>m)m=$2; gsub(/\(/,"",$6); made+=$6; n++} END {if(n) printf "%.0f/%d made %.0f", s/n, m, made/n; else printf "-"}')
  cmpms=$(grep -aoE '\([0-9.]+ comparing [0-9]+ MB' "$t" | awk '{gsub("\\(",""); s+=$2; b+=$4} END {if(NR) printf "%.1f/%.0f", s/NR, b/NR; else printf "-"}')
  numbers+=("$build|$fps|$pre|$cop|$bak|$crd|$waitms|$ref|$size|${draws:-not said}|${refr:-?}|${drops:-?}|${starve:-?}|${cmpms:-?}|$(basename "$f" | sed 's/victory-nvidia-play-//;s/\.log//')")
  rm -f "$t"
done

# Print as rows so a narrow terminal stays readable: one measure down, the runs
# across. The first build name is the older run.
printf '%-26s' "run (older first)"; for r in "${numbers[@]}"; do IFS='|' read -ra c <<<"$r"; printf '%20s' "${c[14]}"; done; echo
printf '%-26s' "build"; for r in "${numbers[@]}"; do printf '%20s' "${r%%|*}"; done; echo
labels=(fps preparing copies.out copying.back on.card waiting.of.back refusals draws/frame "refresh ms/steps/nocopy" "dropped/made" "tex wait avg/max" "comparing ms/MB")
# 0-based: build fps preparing copies back card waiting refusals size draws
# starve comparing name. Counting these by hand is how every row ended up being
# the row above it once already.
keys=(1 2 3 4 5 6 7 9 10 11 12 13)
for i in "${!keys[@]}"; do
  printf '%-26s' "${labels[$i]}"
  for r in "${numbers[@]}"; do IFS='|' read -ra c <<<"$r"; printf '%20s' "${c[${keys[$i]}]}"; done
  echo
done

for r in "${numbers[@]}"; do IFS='|' read -ra c <<<"$r"; echo "  upscaled in ${c[14]}: ${c[8]:-nothing said}"; done
echo
echo "Only the card's own number should move with resolution or DLSS; copies and"
echo "copying back move with the copy path. If the two runs are in different parts"
echo "of the game, read the 'where' line first and weigh the rest accordingly."
