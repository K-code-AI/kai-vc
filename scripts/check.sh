#!/usr/bin/env bash
# check.sh — the three things that must be true before a commit, with the numbers read from the tool
# rather than remembered.
#
#   ./scripts/check.sh              # Linux tests, clippy, and the Windows build of the DLL crates
#   ./scripts/check.sh --quick      # skip the cross-build (the slow one)
#
# Why this exists: a commit message here claimed "37 suites, 166 tests" when the truth was 36 and 160.
# The count came from a one-liner whose awk field was wrong — `ok. 12 passed` puts the number in $2, not
# $3 — so it summed the word "passed" and printed 0, and the number in the message came from memory
# instead. A wrong count in a report is a small thing; the habit that produced it is not, and the fix is
# to make the number come from a command that is run and read in the same breath.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1

TARGET="x86_64-pc-windows-msvc"
# The crates that ship as Windows DLLs. `cargo xwin build --workspace` is NOT clean and is not meant to
# be: `pool` and `win64` are Linux-side crates that mmap and name PROT_READ.
DLL_CRATES=(acphal chad com d3d12x xapu xcrd xg xmem)
PKGS=()
for c in "${DLL_CRATES[@]}"; do PKGS+=(-p "$c"); done

fail=0
# What the cross-build actually did, so the closing line cannot claim more than the run.
cross="not run"

echo "== tests (Linux; the Windows-only crates compile as plain libraries here and their tests run)"
test_out="$(cargo test --offline --workspace 2>&1)"
if [[ $? -ne 0 ]]; then
  echo "   FAIL  a test failed"
  echo "$test_out" | grep -E "^(error|---- |test .* FAILED)" | head -20
  fail=1
fi
suites="$(echo "$test_out" | grep -c '^test result: ok')"
tests="$(echo "$test_out" | grep -o '^test result: ok\. [0-9]*' | awk '{s+=$4} END {print s+0}')"
echo "   $suites suites, $tests tests, all passing"

echo "== clippy (workspace, all targets: tests and examples included)"
clippy_out="$(cargo clippy --offline --workspace --all-targets 2>&1)"
findings="$(echo "$clippy_out" | grep -cE '^(warning|error)(\[|:)' || true)"
if [[ "$findings" -ne 0 ]]; then
  echo "   FAIL  $findings findings"
  echo "$clippy_out" | grep -E '^(warning|error)' -A 6 | head -30
  fail=1
else
  echo "   clean"
fi

if [[ "${1:-}" == "--quick" ]]; then
  echo "== cross-build skipped (--quick)"
else
  # The distro cargo cannot target Windows; the toolchain that can lives in ~/.cargo/bin.
  export PATH="$HOME/.cargo/bin:$PATH"
  echo "== cross-build ($TARGET, the eight DLL crates, release, offline)"
  build_out="$(cargo xwin build --release --offline --target "$TARGET" \
    "${PKGS[@]}" --features dll --lib --examples 2>&1)"
  if [[ $? -ne 0 ]]; then
    echo "   FAIL  the Windows build broke"
    echo "$build_out" | grep -E '^error' -A 8 | head -30
    fail=1
  else
    warns="$(echo "$build_out" | grep -cE '^(warning|error)' || true)"
    if [[ "$warns" -ne 0 ]]; then
      echo "   FAIL  it built with $warns warnings; this project keeps the cross-build silent"
      echo "$build_out" | grep -E '^warning' -A 6 | head -30
      fail=1
    else
      echo "   clean, ${#DLL_CRATES[@]} crates with no warnings"
      cross="clean"
    fi
  fi
fi

echo
if [[ $fail -eq 0 ]]; then
  if [[ "$cross" != "clean" ]]; then
    # A summary that says "all three hold" after skipping one of the three is the same class of error as a
    # commit message quoting a test count nobody ran: the line is read later, on its own, and believed.
    echo "the two that ran hold: $suites suites / $tests tests, clippy clean; cross-build $cross"
  else
    echo "all three hold: $suites suites / $tests tests, clippy clean, cross-build clean"
  fi
else
  echo "something above is not true — fix it before committing"
fi
exit $fail
