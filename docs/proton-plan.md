# Plan: Proton support

A best-guess plan, written before the game files were at hand. It builds on
[linux-proton.md](linux-proton.md) (one short run on Proton Experimental, RTX
5080) and on what the code already does for Wine. Each step says whether it
needs the game files.

## Where it stands

Already in the tree:

- Cross-building on Linux with `cargo-xwin` works (`linux-proton.md`).
- `on_wine()` (ntdll exports `wine_get_version`) exists twice:
  `apps/victory/src/main.rs:144` and `crates/victory-hle/src/modules/xmem.rs:38`.
- Fixes already made for Wine:
  - the D3D12 Agility SDK check and fetch are skipped (`play.rs:757`);
  - physical-page sections are committed whole (`xmem.rs:748`, `xmem.rs:2075`);
  - the TLS callback base relocation is cleared (`victory-loader/src/prepare.rs:146`);
  - texture staging goes through the host upload path, because Wine can report
    a mapped upload buffer as `MEM_FREE` (`list.rs:1187`);
  - WARP adapters are detected (`host.rs:1084`);
  - vkd3d-proton's blob and blend quirks are handled (`pipeline/library.rs:509`,
    `pipeline/host.rs:125`).
- On Proton Experimental (vkd3d-proton 3.2) the title ran for about 2 minutes
  and logged about 670 host pipelines. On `proton-cachyos` (vkd3d-proton 3.1),
  NVIDIA's shader compiler crashed.

Not known yet: why that run ended (`title suspended; ending the title` is the
generic exit; the cause is on the earlier `<why>: suspending the title` line),
whether anything renders correctly, and how fast it runs.

## Phase 0 results (2026-11-29)

Arch Linux, kernel 7.3.5, RTX 2060 SUPER, NVIDIA 620.73.04, GE-Proton11-12
(Wine 11.0 Staging, vkd3d-proton v3.1-1, dxvk-nvapi v0.9.3) through
umu-launcher 1.4.4, `vm.max_map_count` 1048576.

Done:

- `cargo xwin build` and `cargo xwin clippy -- -D warnings` pass. CI has a
  `linux-cross` job that runs both. (Three clippy fixes made here were
  already on upstream `main`, so they dropped out in the rebase onto
  `d4b5d51`. Upstream `main` has other clippy findings, covered by open
  PRs.)
- `scripts/play-proton.sh` (launcher) and `scripts/test-proton.sh` (tests
  under Proton) are in, with notes in `linux-proton.md`. The launcher passes
  `victory.exe` by its `Z:\` path: given a Unix path, Proton starts the
  program through a wrapper and its console output is lost.
- `apps/victory/src/wine.rs` logs a `running under Wine` line at every start,
  with a warning for vkd3d-proton 3.1. vkd3d-proton is reported by its
  declared version, then its git description: GE-Proton11-14 shows
  `3.2.0 (v3.1-83-gcae8353ed-...)`, and judging by the description alone
  would wrongly call it 3.1. dxvk-nvapi is reported by its git description
  (`v0.9.3`); its DLL also holds an unrelated `14.0.0`.
- vkd3d-proton reports shader model 6.9 on this card (the game needs 6.6).

Tests under Proton: every crate passes except `victory-gpu`, with five tests
skipped by `test-proton.sh`:
- three cannot run in a prefix (they need git, cargo, or real Windows);
- two expect NTFS link limits or Windows' digest check.

Fixed on the way:

- The asset-policy root named by a Linux build (a Unix path) is now read
  through `Z:` (`victory_core::policy::unix_build_path`).
- Wine's `ws2_32` lacks `WSAConnectByList` and `GetAddrInfoExA`. The HLE
  overrides would have ended the process (`host!` panics); they now fail the
  connect or the lookup instead.

Still failing in `victory-gpu` (458 pass, 19 fail), for Phase 2:

| Tests | Cause | Step |
|---|---|---|
| 12 (ambient, indirect, clamp, depth twin) | `D3DCompile` returns `E_FAIL` under Wine, or `CreateRootSignature` fails on its output: Proton's d3dcompiler_47 cannot build our SM 5.1 helper shaders. **Under Proton the light estimate, indirect batching, argument clamp and depth twins are missing or broken today.** | 11 |
| 3 in `watch` | Wine has no `NtQueryVirtualMemory` class 7 (`STATUS_INVALID_INFO_CLASS`), and class 3 always gives `RegionType` 0. Placeholders work, but cannot be told apart from plain reservations, so known holes are never remembered (slower, still correct). Fix: keep our own record of the placeholders we make. Confirmed with a standalone probe. | 15 |
| 2 in `watch` | One reports a page written through a second view when nothing wrote it, and one finds no written bits. Write-watch basics work under Wine (probe), so the cause is in guarding or opening section views. Needs a closer look: a false "written" costs copies, a missed one would cost correctness. | 15 |
| 2 in `descriptor::host` | vkd3d-proton reports buffer support for a format Windows' NVIDIA driver does not, and its descriptor bytes differ from a copy made beside the heap. Check whether runtime code relies on either. | 14 |

### Protons on this machine (updated 2026-11-29)

| Proton | vkd3d-proton | dxvk-nvapi | Console output | Use |
|---|---|---|---|---|
| GE-Proton11-14 | 3.2.0 (git `v3.1-83-gcae8353ed`) | v0.9.3 | reaches the terminal | `play-proton.sh` picks it by default (newest GE) |
| Proton - Experimental 11.0-20261123b | 3.2.0 | v0.9.3 | **lost** (the log file has everything) | the build the earlier 2-minute run used (`linux-proton.md`) |
| GE-Proton11-12 | 3.1 | v0.9.3 | reaches the terminal | do not use: 3.1 crashed NVIDIA's shader compiler on the game's shaders |
| Proton - Experimental 20261027b | 3.1.0 | | | replaced by the update |

- Both 3.2 Protons build a D3D12 device and report shader model 6.9.
- **3.2.0 is not enough for the game either** (open PR #1199, RTX 4090).
  dxil-spirv overflows its stack translating seven of the game's compute
  shaders, so those pipelines are never made and heads, textures and light
  go missing: `17829ac71aab4e8d`, `32ed072b9f845048`, `559d9f0184e15fe3`,
  `a1b20bc47e3c9597`, `afeea48bbb9913ad`, `e8c962358d862e3f`,
  `fdd56d97a806bcca`. A 64 MB thread stack did not help. **vkd3d-proton
  master** (`71cae091b`: the `d3d12.dll` and `d3d12core.dll` of its CI build)
  made all ~1930 pipelines. To use it:
  - take the two DLLs from vkd3d-proton's CI build of master (GitHub
    Actions artifacts of HansKristian-Work/vkd3d-proton);
  - put them in the prefix's `drive_c/windows/system32`, replacing Proton's.
    Proton may restore its own when it updates the prefix, so do this in a
    prefix of its own.

  The `running under Wine` line then reports the git description of the
  master build. Check that it says master (later than 3.2), not 3.2.0.
- Steam has Proton Experimental fully installed (`StateFlags 4`, build
  26920586). "Update on launch" is Steam's auto-update setting; nothing more
  is needed.
- Under Proton Experimental, `victory.exe` runs (its log is written), but its
  console output does not reach the terminal, even with the `Z:\` path that
  fixed this for GE-Proton. Read the log, or set `VICTORY_LOG_FILE` to a
  `Z:\` path. To look into if the console matters there.
- Both Protons currently share `~/Games/victory-prefix`. Proton upgrades or
  downgrades a prefix when another version opens it, so give each Proton its
  own prefix (`--prefix ~/Games/victory-prefix-ge`, `...-exp`) before
  comparing them.

### Launcher settings found by others (not in `play-proton.sh` yet)

Two settings from open upstream PRs belong in `scripts/play-proton.sh`. Add
them before the baseline run, or the run measures problems that are already
known:

1. **`VKD3D_DISABLE_EXTENSIONS=VK_NV_raw_access_chains`** (#1199). With that
   Vulkan extension on, NVIDIA's driver and vkd3d-proton wrap a 32-bit
   buffer offset and read 4 GiB past a buffer (cause from Marvisak/VIctory#542).
   Runs then ended after 2 to 14 minutes with `Xid 13` (MMU fault) or
   `Xid 109` (context switch timeout) in the kernel log, and the title's
   watchdog crashed it about 30 s later (#628). With the extension off: 9 to
   10 minute runs and hours of play without one Xid 13 or 109.
   - Also from #1199: with vkd3d-proton master, which uses
     `VK_EXT_descriptor_heap` by default since 2026-10-22, every run from one
     save hit `Xid 31` (`MMU Fault: ENGINE GRAPHICS`, also
     vkd3d-proton#3197). `VKD3D_CONFIG=no_descriptor_heap` stopped it (4 of 4
     runs). Keep it as a launcher option, not a default, until it shows up
     here.
2. **NVIDIA's shader disk cache under umu** (#926, RTX 3080 Ti). Steam sets
   it for its own games; nothing sets it under `umu-run`, and vkd3d-proton's
   cache keeps only SPIR-V, so every run compiles every pipeline again (46 %
   of CPU samples were NVIDIA's compiler three minutes in). The settings:

   ```sh
   export __GL_SHADER_DISK_CACHE=1
   export __GL_SHADER_DISK_CACHE_PATH="$HOME/.cache/victory/nvidia"
   export __GL_SHADER_DISK_CACHE_SIZE=4294967295   # under 4 GiB: 2^34 left it unwritten
   export __GL_SHADER_DISK_CACHE_SKIP_CLEANUP=1
   ```

   With the cache, the second run had 237 pipelines still being made at 90
   seconds, against 508 at two minutes in the first. `play-proton.sh`
   already keeps `VKD3D_SHADER_CACHE_PATH` in the prefix. Put NVIDIA's cache
   beside it (`$prefix/nvidia-cache`), keeping the defaults overridable from
   the environment as the script's other settings are.

### The game files

The user's own dump of the user's own copy (v1.0.2.1), kept on TorBox network
storage. `game/GTA VI` in this tree is a git-ignored symlink to it:
`/home/connor/Games/GTA VI/mnt/storage/torbox-cache/<hash>/GTA6.Xbox.v1.0.2.1-CYBERLEEK/`.
`play-proton.sh` resolves the link, so the layer sees the real path, outside
the tree, as the asset policy requires. Being network storage, first reads
may be slower than from an SSD; keep that in mind when timing loads and
stutter.

### This machine's card

RTX 2060 SUPER. That decides Phase 4 here:
- DLSS Super Resolution works on RTX 20.
- DLSS frame generation does not (RTX 40 and up). Frame generation can only
  be tried through FSR 3, or the third-party MFG Unlocker.
- DLSS frame generation under Proton needs an RTX 40 or 50 tester.

## Next session: start here

Phase 1 (launcher without PowerShell) and Phase 2 (first game runs) can go in
parallel. Suggested order:

0. **Launcher settings.** Add the two settings above to `play-proton.sh`
   (`VK_NV_raw_access_chains` off, NVIDIA's shader cache in the prefix), plus
   an option for `VKD3D_CONFIG=no_descriptor_heap`.
1. **Baseline run** (plan step 10). Use three prefixes:
   - GE-Proton11-14;
   - Proton Experimental;
   - a prefix with vkd3d-proton master's DLLs, which is the one expected to
     make every pipeline.

   ```sh
   scripts/play-proton.sh --prefix ~/Games/victory-prefix-ge \
       --exe "game/GTA VI/game_scarlett_master.exe" -- --dlss off
   ```

   On 3.2.0, expect the seven shaders listed above to fail (dxil-spirv stack
   overflow); on master, none. Then read the log:
   - check the `running under Wine` line;
   - find the `<why>: suspending the title` line if the run ends;
   - count `host pipeline` lines;
   - look for compile failures of the helper shaders (`D3DCompile`, the
     `ambient` and `indirect` passes);
   - use `--proton-log` for Proton's own log.
2. **Helper shaders** (step 11). Biggest known breakage, but **open upstream
   PRs already address it**:
   - #925 (DXC fallback for every helper shader, including the dropped
     `[RootSignature]`);
   - #605 and #627 (earlier versions).

   Don't write a new fix. Test #925 under Proton and report on it: check out
   its branch, run `scripts/test-proton.sh -p victory-gpu` (the 12
   helper-shader tests should pass), then a game run. Precompiled DXBC blobs
   stay an option only if #925 is not taken.
3. **Phase 1, steps 5 and 6.** Replace PowerShell in the downloads and in the
   F1 menu's restart. DLSS files are needed before step 22, and there is no
   PowerShell in the prefix. Open PR #873 already adds Linux shell scripts
   for the DLSS and MFG Unlocker downloads; use or review it, and limit this
   step to the built-in download in `victory.exe` and the restart.
4. **Step 22.** `scripts/play-proton.sh -- upscaler-check --device` once
   NVIDIA's files are there. The RTX 2060 SUPER covers DLSS Super Resolution.
5. **Write tracking** (step 15). Our own record of placeholders, then the
   section-view tests (three on upstream `d4b5d51`, with
   `a_block_guarded_before_we_were_told_of_its_view_can_be_written`).

Phase 0 is on `proton-phase0` in the fork (cva68/VIctory-NVIDIA), rebased on
upstream `d4b5d51`. On that base, the tests under Proton give `victory-gpu`
529 passed, 21 failed: the 12 helper-shader tests, 5 write tracking, 3
descriptor bytes, and 1 WARP adapter (Proton has none). Every other crate
passes.

### Overlapping upstream PRs (open on 2026-11-29)

| PR | What | Bearing on this plan |
|---|---|---|
| #925, #605, #627 | DXC fallback for helper shaders | step 11 |
| #873 | Linux DLSS and MFG Unlocker download scripts | step 5 |
| #926 | NVIDIA shader cache under umu, borderless window, Wine's HLSL compiler (docs) | launcher, step 13 |
| #1199 | vkd3d-proton master, `VK_NV_raw_access_chains`, Xid 13/109/31, gamescope (docs) | steps 10 and 12, launcher |
| #1226 | opt-in file-backed XMem under Wine (8 GB cards) | step 15, memory |
| #1355 | functional descriptor test in place of raw bytes | step 14 |
| #1294 | CI test-gate and workflow checks (also edits `ci.yml`) | the `linux-cross` job |
| #1517, #1527, #1566 | main's clippy (the `linux-cross` job is red until they merge) | CI |

## Windows-only dependencies found in the code

| Area | Where | Risk under Proton |
|---|---|---|
| PowerShell for downloads (DLSS, FSR, MFG Unlocker) | `apps/victory/src/play.rs` (`fetch`, ~l.462, 525, 602) | Proton has no PowerShell, so every download fails |
| PowerShell for "SAVE AND RESTART NOW" | `crates/victory-gpu/src/host/menu.rs:790` | the restart fails |
| `fullscreen.ps1`, `play-*.ps1` launchers | `scripts/` | not usable on Linux |
| Authenticode check of NVIDIA's and AMD's DLLs | `streamline.rs:788` (`WinVerifyTrust`) | Wine's wintrust or certificate chain may reject valid signatures, which would block DLSS, frame generation and FSR 3 |
| Runtime HLSL compiles with `D3DCompile` (FXC, SM 5.1) | `compose.rs`, `indirect.rs`, `inplace.rs`, `gpudetile.rs`, `host.rs`, `replay/play/merge.rs` | Wine's d3dcompiler_47 is vkd3d-shader's HLSL compiler, which is incomplete, so helper passes may fail to build |
| Write watch (`MEM_WRITE_WATCH`, `GetWriteWatch`) | `watch.rs`, `inplace.rs`, `xmem.rs` | Wine emulates it with `mprotect` and SIGSEGV. It should work, but is slower |
| Write guards in a vectored exception handler | `watch.rs:3166` | each fault goes through a signal and Wine's exception dispatch, which costs much more than on Windows. This is a likely CPU bottleneck |
| Placeholder views (`VirtualAlloc2`, `MapViewOfFile3`, `MEM_*_PLACEHOLDER`) | `port.rs`, `inplace.rs`, `watch.rs`, `xmem.rs` | Wine's support is newer and partial. It partly works (the run lasted 2 minutes) |
| Many small protection changes | write guards on 64 KiB blocks | each split adds a Linux memory mapping, so `vm.max_map_count` (often 65530) can be exceeded, which crashes the process |
| Media Foundation pass-through (mp4) | `victory-hle/src/modules/media.rs`, `host.rs` (`mfplat.dll`) | Proton plays it with winegstreamer. Codec support decides whether the intro and cutscenes play |
| `xaudio2_9.dll` pass-through | `victory-hle/src/host.rs:51` | Proton's FAudio. Probably fine |
| Streamline's OS, driver and HAGS checks, and NVAPI | `streamline.rs`, `streamline/abi.rs` | need dxvk-nvapi, `nvngx.dll` from the driver, and vkd3d-proton's low-latency path |
| Pipeline library | `pipeline/library.rs:502` | `no host pipeline library` under Proton, so pipelines are not kept between runs |

## Phase 0: tooling (no game files needed)

1. **CI cross-build.** Add a Linux job to `.github/workflows/ci.yml` that runs
   `cargo xwin clippy` and `cargo xwin build -p victory`, so changes that break
   the Linux build show up in review.
2. **Run the unit tests under Wine.** Build the test binaries with
   `cargo xwin test --no-run` and run each `.exe` with Proton's Wine
   (`umu-run`). The tests in `watch.rs`, `inplace.rs`, `port.rs` and `xmem`
   exercise placeholders, write watch, guard faults and section mapping
   without the title. This is the cheapest way to find Wine API gaps. List
   the failures and decide: fix the code, add a Wine path, or report the gap
   to Wine.
3. **A Linux launcher**, `scripts/play-proton.sh`. It wraps `umu-run` and
   takes the paths for the prefix, Proton and dump. It sets:
   - `PROTON_ENABLE_NVAPI=1`;
   - `VICTORY_HOST_WAVE=32` on NVIDIA;
   - `PROTON_LOG='-seh,-unwind'` when asked.

   It passes `play` options through and prints the Unix path of the log.
   It also documents Steam "non-Steam game" launch options.
4. **Startup environment report under Wine**, logged once:
   - Wine and Proton version;
   - the vkd3d-proton version (from `d3d12.dll`'s version resource);
   - whether dxvk-nvapi is present;
   - `vm.max_map_count`, read through `Z:\proc\sys\vm\max_map_count`.

   Warn when the value is below about 1,000,000, and when vkd3d-proton is a
   version known to be bad (3.1 with NVIDIA). This makes bug reports usable.

## Phase 1: the launcher without PowerShell (no game files needed)

5. **Downloads in Rust.** Port `get-nvidia-sdks.ps1`, `get-amd-fsr.ps1` and
   `get-mfg-unlocker.ps1` into `victory.exe`. They need HTTP range requests,
   zip central-directory reads (the scripts already take single files out of
   a zip without downloading all of it) and SHA-256 checks. Use WinHTTP
   (already in `HostPolicy`, works on Wine) or a pure-Rust client. The same
   code then serves Windows too, so the `.ps1` copies can be retired later.
6. **Restart without PowerShell.** In `menu.rs` `restart()`, start
   `victory.exe` directly with `CreateProcess` (`lifecycle::relaunch` already
   does this after a suspend), at least under Wine.
7. **Signatures under Wine.** Run `victory upscaler-check` under Proton. If
   `WinVerifyTrust` rejects NVIDIA's real DLLs, fall back under Wine to
   SHA-256 pins of the tested versions (the FSR fetch already pins hashes),
   rather than dropping the check.
8. **Full screen built in.** Replace `fullscreen.ps1` with a borderless
   toggle, from the F1 menu or Alt+Enter. It is useful on Windows too.
9. **Wine-aware text.** Under Wine, log and README paths should name
   `<prefix>/drive_c/users/steamuser/AppData/Local/victory`. "CHECK HAGS"
   should point at nvapi and vkd3d-proton instead.

## Phase 2: rendering on vkd3d-proton (game files needed)

10. **Reproduce the baseline** on Proton Experimental with the settings from
    `linux-proton.md`. Find the `<why>: suspending the title` line to learn
    why the run ended: window focus or a compositor event, the deadline in
    `SUSPEND_DEADLINE`, or a crash path. If focus loss on X11 or Wayland ends
    the title, fix that first.
11. **Helper shaders.** Check that every `D3DCompile` site succeeds under
    Wine. The robust fix is to drop the runtime HLSL compiler: compile the
    helper shaders to DXBC once on Windows, commit the blobs (our own code,
    so the asset policy allows it) and load those. Both platforms benefit,
    and runtime compile time goes away.
12. **The NVIDIA compiler crash** (`0xc000001d` in `libnvidia-gpucomp`):
    - Swap only vkd3d-proton (3.1 to 3.2) inside `proton-cachyos` to isolate
      the cause.
    - Dump the SPIR-V of `4e296b1885c37b29` and `8bb272e763f76148`
      (`VKD3D_SHADER_DUMP_PATH`) and report it to vkd3d-proton or NVIDIA.
    - If newer stacks still hit it, find which DXIL pattern triggers it and
      emit an equivalent form.
    - Until then, the minimum supported stack is Proton Experimental or
      vkd3d-proton 3.2 or later.
13. **Pipelines kept between runs.** Find out why the host pipeline library is
    not used under vkd3d-proton (`library.rs:502`). Either make it work or,
    under Wine, rely on vkd3d-proton's own cache plus the driver's cache.
    `--preload` should then compile in one process (or give each process its
    own `VKD3D_SHADER_CACHE_PATH`) to avoid the exclusive-write failure.
    Then check that `warm` gives a stutter-free second run.
14. **Correctness pass.** Compare scenes with Windows at the same settings:
    - the interface plane;
    - the water light passes (which need 32-lane waves);
    - the light estimate;
    - the descriptor heap limits (vkd3d-proton's NVIDIA limits differ from
      the Windows driver's, so check the descriptor-slot pool sizes);
    - the VRAM budget from `QueryVideoMemoryInfo` (VK_EXT_memory_budget),
      against the texture and render-target reserve logic.
15. **Performance.** Count guard faults and write-watch queries in the
    diagnostics build (`-Build diag`, F3 panel and timeline) on Windows and
    under Proton. If the fault path dominates, as expected, options are:
    - more write watch and fewer guards;
    - larger guard units;
    - a Wine-only setting such as `VICTORY_VIEW_GUARD` or the soft-views
      mode, picked by measurement.

    Also measure with ntsync (Linux 6.14 or later with a Proton that supports
    it) against esync and fsync.

## Phase 3: the rest of the game (game files needed)

16. **Video:** check that the intro and cutscenes play through Media
    Foundation (winegstreamer). If not, find the container and codec and
    check the Proton or GE-Proton codec support.
17. **Audio:** XMA decode, then XAudio2 over FAudio. Look for crackling and
    for drift against the video.
18. **Input:** mouse capture (`capture_mouse`, ClipCursor) on X11 and
    XWayland, keyboard bindings, Xbox pads through XInput, and DualSense
    through `gameinput/playstation.rs` (hidraw permissions).
19. **Saves and settings:** check that export and import work, and that the
    F1 settings persist in the prefix.
20. **Crash reports:** check that the crash reporter (`victory-loader/src/crash.rs`)
    unwinds and names `module+rva` under Wine.
21. **Long sessions:** play for an hour or more and watch RAM, VRAM and the
    process's mapping count (`/proc/<pid>/maps | wc -l`).

## Phase 4: DLSS, frame generation and FSR 3

The checks in step 22 can start without game files.

22. Under Proton, with `PROTON_ENABLE_NVAPI=1` (Proton copies the driver's
    `nvngx.dll` into the prefix), run in this order:
    - `victory upscaler-check`;
    - `victory upscaler-check --device`;
    - `victory upscaler-check --present`.

    Note Streamline's reported OS, driver and HAGS requirements. The
    hardware-scheduling flag is read through dxvk-nvapi; if it reports it
    wrongly, a dxvk-nvapi setting or an upstream fix may be needed.
23. DLSS Super Resolution in game, then frame generation at 2x, then more
    (RTX 50). Frame generation depends on vkd3d-proton's
    `VK_NV_low_latency2` path and on Streamline's swap chain proxy over
    vkd3d-proton's DXGI.
24. FSR 3 frame generation, which is AMD's DLLs on vkd3d-proton. It matters
    for non-RTX-40 cards and for AMD and Intel users on Linux.
25. MFG Unlocker: lowest priority. It is a third-party mod; document it as
    untested.

## Phase 5: release

26. Rewrite `docs/linux-proton.md` as a supported guide:
    - a table of the minimum Proton and driver versions;
    - `vm.max_map_count`;
    - the launcher script;
    - log paths.
27. In the README, add Linux log paths to "Reporting a problem", and add the
    distribution, kernel, driver and Proton versions to what reporters list.
28. Build `victory.exe` on Linux in CI and check it against the Windows
    build. Decide whether releases come from one or both.

## Can start now

Steps 1-9 and 22 need no game files. The most useful first steps are 2 (unit
tests under Wine), 22 (DLSS checks under Proton) and 5-6 (no PowerShell),
because their results decide how much of phases 2-4 is real work.

## Assumptions to check

- That the Proton Experimental build in `linux-proton.md` still runs the title
  past the menu. Only one 2-minute run was recorded.
- That Wine's placeholder and section APIs behave like Windows' wherever the
  code depends on them. Step 2 tests this.
- That Proton's `d3dcompiler_47` compiles the helper HLSL. It may have
  silently failed in the recorded run; step 11 tests this.
- That `PROTON_ENABLE_NVAPI` is still needed. Some Proton versions turn it on
  by default for NVIDIA.
