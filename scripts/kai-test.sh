#!/usr/bin/env bash
# The test gate on this machine: what can be checked without the card.
#
#   scripts/kai-test.sh              victory-shader, CPU only
#   scripts/kai-test.sh gpu          the same for victory-gpu (it does not build; see below)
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
case "${1:-shader}" in
  gpu)
    # `cargo test -p victory-gpu` does not build in this tree, before or after
    # any change here; the crate is type-checked by the victory-gpu build instead.
    echo "victory-gpu: not built by cargo test here (pre-existing); its code is compiled by the app build."
    exit 0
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
