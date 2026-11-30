#!/usr/bin/env bash
# Did the switches the launcher means to set actually reach the run?
#
#   scripts/kai-settings.sh              the newest run
#   scripts/kai-settings.sh A.log        a run by name
#
# Why this exists: under `play` an environment variable is not a channel for a
# switch. `play` deletes every VICTORY_* that is not on its short kept list
# before spawning the title (apps/victory/src/play.rs, KEPT), so what Lutris or
# a shell exports never arrives, and the one channel that does - the settings
# file, or the `--set` pairs the launcher appends - can be missed in more than
# one way. WC_NO_BACK sat for days set to its own threshold of 1024 rather than
# to itself, because it is read as on only when it is literally `1`: the log
# showed the switch, the switch did nothing, and a measured gain of copying back
# 27 ms to 11 ms was simply not there (shadow.rs, `wc_no_back`).
#
# The log's own header line says what the process really started with, so the
# two can be compared without playing anything again.
set -euo pipefail

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
LAUNCH="$HERE/kai-launch.sh"
LOGS=${LOGS:-/Data/Scarlet/prefix/drive_c/users/kaida/AppData/Local/victory/logs}

log=${1:-}
if [ -z "$log" ]; then
  log=$(ls -t "$LOGS"/victory-nvidia-play-*.log 2>/dev/null | head -1 || true)
fi
[ -n "$log" ] && [ -f "$log" ] || { echo "no run log in $LOGS"; exit 1; }

# The switches the launcher means, taken from the launcher rather than repeated
# here: a list kept in two places is a list that quietly disagrees.
want=$(sed -n '/^SET_DEFAULTS=(/,/^)/p' "$LAUNCH" | tr ' \t' '\n\n' | grep -E '^VICTORY_[A-Z0-9_]+=' | sort -u)
fox=$(sed -n '/^SET_FOX=(/,/^)/p' "$LAUNCH" | tr ' \t' '\n\n' | grep -E '^VICTORY_[A-Z0-9_]+=' | sort -u)

# What the process actually started with: play writes this header from the map
# it hands the title, after clearing the environment and after `--set` won. Note
# that the map also carries the F1 menu's whole table of settings at their
# current values, so a name appearing here is not evidence anything asked for it;
# the value is what means something.
have=$(sed 's/\x1b\[[0-9;]*m//g' "$log" | grep -aoE 'switches: .*' | head -1 || true)
if [ -z "$have" ]; then
  echo "the log has no switches line: $(basename "$log")"
  echo "  an older build, or the run died before the header was written."
  exit 1
fi

got_value() { # name -> value as the run had it, empty if absent
  printf '%s\n' "$have" | grep -oE "(^|[[:space:]])$1=[^[:space:]]*" | head -1 | sed -E 's/^[[:space:]]*//; s/^[^=]+=//'
}

n_want=$(printf '%s\n' "$want" | grep -c . || true)
ok=0
wrong=""
absent=""
while IFS= read -r pair; do
  [ -n "$pair" ] || continue
  name=${pair%%=*}; value=${pair#*=}
  got=$(got_value "$name" || true)
  if [ -z "$got" ]; then
    absent="$absent    $name (the run never had it)\n"
  elif [ "$got" != "$value" ]; then
    wrong="$wrong    $name=$got, the launcher asks $value\n"
  else
    ok=$((ok + 1))
  fi
done <<<"$want"

printf 'settings in force (%s)\n' "$(basename "$log" | sed 's/^victory-nvidia-play-//; s/\.log$//')"
printf '  %d of %d of the launcher defaults reached the run as set.\n' "$ok" "$n_want"
if [ -n "$absent" ]; then
  printf '  not there at all:\n%b' "$absent"
fi
if [ -n "$wrong" ]; then
  # The menu's table is in the map at its own values, and `--set` wins over it,
  # so a difference here means nothing was sent for that name - not that the
  # menu overrode something that was.
  printf '  there at another value, which means nothing reached the run for it:\n%b' "$wrong"
fi

# The cool_fox set cannot be judged from here, and pretending otherwise would
# be worse than saying nothing: the header carries the F1 menu's table at its
# current values, and seven of those happen to equal what `--fox` would ask, so
# presence and value alike are ambiguous. What `--fox` was asked for is in the
# launcher's own `starting` line, and whether a switch did anything is a
# question for the run's behaviour - kai-verdict reads the lines the switches
# print about themselves: the count of host writes left out of the texture
# queue, and the milliseconds of sifting in the refreshes.
#
# What is checked above is the one thing that is not ambiguous: `--set` beats
# the menu file and the environment, so a launcher default whose value is not
# what the run carried was never sent - which is how a whole evening of testing
# once measured a build nobody had changed.
