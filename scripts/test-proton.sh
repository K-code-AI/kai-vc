#!/usr/bin/env bash
# Builds the workspace's tests for Windows (cargo xwin) and runs each test
# program under Proton, through scripts/play-proton.sh (same Proton, prefix
# and options; see its --help). Wine's own versions of the Windows memory,
# section and exception calls the layer leans on are tested this way without
# the title.
#
#   scripts/test-proton.sh [play-proton options] [-p crate ...] [-- test arguments]
#
#   -p CRATE   only this crate's tests (as often as needed); default: all
#   --release  build the tests with the release profile
#
# Each program's output goes to target/proton-tests/<name>.log; a summary is
# printed at the end. Exits non-zero if any program failed.
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
launcher=()
crates=()
profile=()
test_args=()
while (($#)); do
    case "$1" in
        -p) crates+=(-p "$2"); shift 2 ;;
        --release) profile=(--release); shift ;;
        --proton|--prefix) launcher+=("$1" "$2"); shift 2 ;;
        --proton-log|--no-umu) launcher+=("$1"); shift ;;
        -h|--help) sed -n '2,/^set -uo/{/^set -uo/d;s/^# \{0,1\}//;p}' "$0"; exit 0 ;;
        --) shift; test_args=("$@"); break ;;
        *) echo "unknown option: $1 (see --help)" >&2; exit 2 ;;
    esac
done
((${#crates[@]})) || crates=(--workspace)

# Tests that cannot pass inside a Wine prefix for reasons outside the layer.
skips=(
    # Runs git, which the prefix does not have.
    repository_passes_policy
    # Builds its fixture with cargo, which the prefix does not have.
    loads_binds_and_calls_probe
    # Asserts that it runs on real Windows.
    windows_is_not_wine
    # Needs NTFS's limit of 1024 links to a file; Linux file systems allow
    # more (the runtime copies whenever a link fails, whatever the reason).
    a_kept_blob_past_the_link_limit_is_copied
    # Expects Direct3D 12 to refuse a shader without its digest; vkd3d-proton
    # does not check digests.
    stub_pipeline_is_created
)
for name in "${skips[@]}"; do test_args+=(--skip "$name"); done

cd "$here" || exit 1
mapfile -t programs < <(
    cargo xwin test --no-run --locked "${profile[@]}" "${crates[@]}" --target x86_64-pc-windows-msvc \
        --message-format=json-render-diagnostics |
        python3 -c '
import json, sys
for line in sys.stdin:
    try:
        m = json.loads(line)
    except ValueError:
        continue
    if m.get("reason") == "compiler-artifact" and m.get("profile", {}).get("test") and m.get("executable"):
        print(m["executable"])
'
)
((${#programs[@]})) || { echo "no test programs were built" >&2; exit 1; }

out="$here/target/proton-tests"
mkdir -p "$out"
passed=()
failed=()
for program in "${programs[@]}"; do
    name="$(basename "$program" .exe)"
    echo "== $name"
    # Proton starts the program from its own folder, as cargo test would not;
    # tests that look for files take full paths from the environment.
    if "$here/scripts/play-proton.sh" "${launcher[@]}" --raw --victory "$program" -- "${test_args[@]}" >"$out/$name.log" 2>&1; then
        passed+=("$name")
    else
        failed+=("$name")
    fi
    grep -E '^test result:|panicked at' "$out/$name.log" | head -5
done

echo
echo "passed: ${#passed[@]}   failed: ${#failed[@]}"
for name in "${failed[@]}"; do echo "  FAILED $name  (target/proton-tests/$name.log)"; done
((${#failed[@]} == 0))
