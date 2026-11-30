#!/usr/bin/env bash
# The test gate on this machine: what can be checked without the card.
#
#   scripts/kai-test.sh              victory-shader, CPU only
#   scripts/kai-test.sh gpu          victory-gpu's own tests, for the Windows target, under Wine
#
# The suite's own gate is `cargo test --workspace`, which CI runs on a bare
# Windows runner where there is no adapter at all and the hardware tests return
# early. Here there IS an adapter, so those tests do not return early: they want
# SM 6.6 - the shader translator's target - and this machine's GPU is Blackwell,
# SM 12.0. `valu_tests`, `intersect_tests`, `wave64_tests`, `waterfall_tests` and
# `hw_tests` then print "no SM 6.6 hardware device; skipped" and go on to panic
# anyway (crates/victory-shader/src/emit/valu_tests.rs:311): 50 of them, on the
# committed tree, unchanged by anything done here, verified by stashing and
# running the same command.
#
# So the number this machine can honestly quote is the one with those filtered
# out - 357 passing, none failing - and the filter is also what keeps this script
# from allocating video memory, which is the standing rule while someone is
# playing. Do not read the filtered 114 as untested code: they are tested on a
# rig, and by whoever runs the game.
set -uo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
target=x86_64-pc-windows-msvc
cd "$(dirname "${BASH_SOURCE[0]}")/.." || exit 1

skip=(--skip valu_tests --skip intersect_tests --skip wave64_tests --skip waterfall_tests --skip hw_tests)
# victory-gpu's own tests, which were written off as unrunnable here and are not.
#
# `cargo test -p victory-gpu` does not build for a Linux host - the crate is
# `cfg(windows)` and its test module reaches for the `windows` crate - and that
# was taken to mean the tests cannot run on this machine. They can: built for the
# Windows target the test binary compiles, and it runs under Wine. Found while
# merging four upstream pull requests into that crate in one evening with nothing
# to check them against, and it paid at once - three of their own tests failed
# against the merged code, two of them legitimately, because the assertions were
# written for the pre-slack queue - and two more defects turned up in test code no
# build of ours had ever compiled: a second `mod tests` in one file, from the
# kelvaroq quarter-octave port, and calls left behind by a signature change.
#
# Skipped, on purpose: the tests that use the adapter or WARP - this machine's
# card belongs to the game and to nothing else started here - and the one test
# that asserts a thread boost this machine refuses (its RLIMIT_NICE is 0; it
# fails on the unmodified tree too, and upstream says the same).
gpu_tests() {
  if ! command -v wine >/dev/null 2>&1; then
    echo "victory-gpu: no wine on PATH, so the Windows test binary cannot be run here"
    return 0
  fi
  export WINEPREFIX="${KAI_TEST_WINEPREFIX:-/tmp/victory-gpu-tests}"
  export WINEDEBUG=-all
  mkdir -p "$WINEPREFIX" || return 0
  local log rc
  log=$(mktemp)
  echo "victory-gpu: its own tests, for the Windows target, under Wine (prefix $WINEPREFIX)"
  cargo xwin test --release -p victory-gpu --lib --target "$target" --offline -- \
    descriptor::host::tests pool::tests pipeline::make::tests \
    --skip hardware --skip a_waiting_draw_raises_the_worker_making_its_pipeline \
    >"$log" 2>&1
  rc=$?
  grep -aE "^test result|^error" "$log" | head -4
  rm -f "$log"
  return $rc
}

case "${1:-shader}" in
  gpu)
    gpu_tests
    exit $?
    ;;
esac

cargo xwin test -p victory-shader --target "$target" --offline --release -- "${skip[@]}" 2>&1 |
  grep -aE "^test result|^error" | head -4

# Our own `memcmp`, which stands in for the C runtime's in the shipped exe, is
# checked here rather than by `cargo test`: apps/victory does not compile for
# the host in this tree at all, and the module depends on nothing but core's
# SSE2 intrinsics, so rustc can take the file as it stands and the check runs on
# whatever machine runs the gate. It is the whole correctness argument for a
# function whose only purpose is to be faster - every length to 200, three
# offsets, every position of a change - so it should not depend on a Windows
# test binary nobody here can run.
echo "memcmp: the module's own check, native to this machine"
mptest=$(mktemp -d)
if rustc --edition 2024 --test -O apps/victory/src/memcmp.rs -o "$mptest/mcmp" 2>"$mptest/err"; then
  "$mptest/mcmp" 2>&1 | grep -aE "^test result|^error" | head -2
  rm -rf "$mptest"
else
  echo "memcmp: would not compile for the host; the exe still ships it under cfg(windows)"
  sed -n '1,8p' "$mptest/err"
  rm -rf "$mptest"
  exit 1
fi

# And the crate the exe is mostly made of, so that a change there is not checked
# by the compiler alone.
gpu_tests || exit 1
