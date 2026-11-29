# Linux with the system Wine (experimental)

Notes from runs on one Linux PC with the distribution's Wine and
vkd3d-proton, without Proton. Windows remains what the project is written
for. These runs do **not** show that the title is stable or fully playable
under Wine. For Proton, see [linux-proton.md](linux-proton.md).

## Tested on

| | |
|---|---|
| System | CachyOS, kernel 7.3.6 |
| Card and driver | GeForce RTX 4070 12 GB, NVIDIA 620.73.04 |
| CPU | Ryzen 7 9800X3D |
| Wine | 11.22 (system package) |
| vkd3d-proton | 3.2.0, installed in the prefix |
| dxvk-nvapi | 0.9.3, built from source |
| Streamline SDK | 2.14.16 |
| Settings | Series S profile |

## Building

As in [linux-proton.md](linux-proton.md), with `clang`, `lld` and
[cargo-xwin](https://github.com/rust-cross/cargo-xwin):

```sh
cargo install --locked cargo-xwin
cargo xwin build --release --locked -p victory --target x86_64-pc-windows-msvc
```

The program is then at `target/x86_64-pc-windows-msvc/release/victory.exe`.

## Setting up

1. **Prefix with vkd3d-proton.** Create a prefix (the launcher's default is
   `$HOME/.local/share/victory-pfx`) and install vkd3d-proton's `d3d12.dll`
   and `d3d12core.dll` into it with the script that comes with its release.
2. **DXC.** Put a folder with `dxcompiler.dll` (from a DirectX Shader
   Compiler release, `bin/x64`) somewhere and point `VICTORY_DXC` at it. Wine's
   own HLSL compiler refuses some of the layer's shaders (see below).

For DLSS and frame generation only:

3. **Streamline.** Unpack the Streamline SDK and point
   `VICTORY_STREAMLINE_DIR` at its `bin/x64` folder.
4. **dxvk-nvapi.** Build it from source and copy the DLLs into the prefix:

   ```sh
   meson setup --cross-file build-mingw-win64.txt --buildtype release build64
   ninja -C build64
   ```

   Copy `nvapi64.dll` and `nvofapi64.dll` from `build64` into the prefix's
   `drive_c/windows/system32`.
5. **NGX DLLs.** Copy the driver's `nvngx.dll`, `_nvngx.dll`,
   `nvngx_dlssg.dll` and `nvngx_dlssd.dll` into the same `system32`. On
   Arch-based systems they are in `/usr/lib/nvidia/wine`.
6. **Check.** With the same environment as the launcher (`WINEPREFIX`,
   `WINEDLLOVERRIDES=nvapi64,nvofapi64=n`, `DXVK_ENABLE_NVAPI=1`,
   `VICTORY_STREAMLINE_DIR`):

   ```sh
   wine victory.exe upscaler-check --device
   wine victory.exe upscaler-check --present
   ```

## Running

[`scripts/run-wine.sh`](../scripts/run-wine.sh) sets the switches below and
starts the game. Use your own dump.

| Variable | |
|---|---|
| `VICTORY_GAME` | required: Linux path to the dump's `game_scarlett_master.exe` |
| `VICTORY_DATA` | required: Linux folder for saves (`data/`), caches (`cache/`, `cache/vkd3d`), save backups and the log |
| `WINEPREFIX` | default `$HOME/.local/share/victory-pfx` |
| `WINE` | default `wine` |
| `VICTORY_EXE` | default this repository's release `victory.exe` |
| `VICTORY_DXC` | folder with `dxcompiler.dll` |
| `VICTORY_STREAMLINE_DIR` | Streamline `bin/x64`; without it DLSS and frame generation are turned off |
| `DLSS` | `off` (default), `dlaa`, `quality`, `balanced`, `performance`, `ultraperformance` |
| `FRAMEGEN` | `1` for DLSS frame generation |
| `CONSOLE`, `RES`, `FPS`, `PRELOAD`, `SECS` | profile, picture size, frame cap, preload first, stop after N seconds |

Paths are converted with `winepath -w`. Any `VICTORY_*` switch can be set by
the caller to override the script's default.

```sh
export VICTORY_GAME=/path/to/dump/game_scarlett_master.exe
export VICTORY_DATA=/path/to/victory-data
export VICTORY_DXC=/path/to/dxc/bin/x64
scripts/run-wine.sh

# DLSS quality with frame generation
VICTORY_STREAMLINE_DIR=/path/to/streamline/bin/x64 DLSS=quality FRAMEGEN=1 scripts/run-wine.sh

# 30 fps cap, stop after ten minutes
FPS=30 SECS=600 scripts/run-wine.sh
```

The log is `$VICTORY_DATA/victory-wine.log`.

## Problems found and how they were solved

### Wine's HLSL compiler refuses the layer's own shaders

**Symptom.** Runtime shader compiles fail. Wine's `D3DCompile`
(`d3dcompiler_47`) refuses some of the layer's own HLSL, for example `Load`
on a `RWByteAddressBuffer` and root signatures written in HLSL.

**Cause.** Wine's HLSL compiler does not cover everything Microsoft's FXC
accepts.

**Solution.** Runtime compiles fall back to DXC (`VICTORY_DXC`), and root
signatures are built in code instead of in HLSL (commits `3315533`,
`7cca2fb`, `7c36064`, `f4f5584`, `709b85e`). DXC's default HLSL 2021 refuses
the FXC-era vector `||` and `&&`, so the fallback compiles with `-HV 2018`
(`7e8dc99`).

### Stack overflows on deep recursion

**Symptom.** Stack overflows and crashes on deep recursion under Wine.

**Solution.** 64 MiB stacks for the main thread and the pipeline workers
(`61e8f89`, `3315533`).

### Freeze while loading a save, then the game ends itself

**Symptom.** Loading a save freezes, and after a while the game ends itself.

**Cause.** The title has a watchdog: if the main loop's heartbeat does not
tick for 30 s, it writes to address 0. With `VICTORY_PIPELINE_COMPUTE_WAIT`
on (the default), a dispatch waits indefinitely for its compute pipeline, and
under Wine one pipeline never completes.

**Solution.** `VICTORY_PIPELINE_COMPUTE_WAIT=0`: the dispatch is skipped until
its pipeline exists. Why that pipeline never completes has not been found
yet.

### 3–4 fps in the world

**Symptom.** 3–4 fps in the world, against 15–20 on Windows on the same PC.

**Cause.** Sampling with gdb showed a title thread at 100% CPU spinning
(`monitorx`/`mwaitx` and yield) on a counter, the GPU about 13% busy, and a
thread constantly inside NVIDIA's Linux shader compiler. Pipelines take 1–6 s
each to compile on the Linux driver, about 7 were always pending, and the
default per-frame wait budget, `VICTORY_PIPELINE_WAIT_MS=500`, was spent every
frame.

**Solution.** A smaller budget:

| `VICTORY_PIPELINE_WAIT_MS` | Result |
|---|---|
| 500 (default) | 3–4 fps |
| 0 | 10–22 fps, but after about 1.5 min a title thread looped forever walking a corrupted free list in the title's allocator (likely state left by skipped GPU work), and the watchdog ended the game |
| 100 | about 12–14 fps, no freeze seen in the runs so far |

The script uses 100. The trade-off: draws whose pipelines are not ready are
skipped (about 150–300 a frame) until the pipelines exist.

### DLSS frame generation refused

**Symptom.** Streamline refuses frame generation: it "requires GPU hardware
scheduling to be enabled in the OS".

**Cause.** Streamline's `sl.common` asks
`D3DKMTQueryAdapterInfo(KMTQAITYPE_WDDM_2_7_CAPS)` for `HwSchEnabled`, and
Wine reports it off. A `HwSchMode` registry value does not help.

**Solution.** `VICTORY_STREAMLINE_FAKE_HWS=1` (commit `b15178b`) patches
`sl.common.dll`'s `GetProcAddress` import so that this query reports hardware
scheduling on. The script sets it with `FRAMEGEN=1`.

**Result.** `upscaler-check --present`: 180 presents gave 360 frames. In game,
about 14 real fps became about 28 shown. Reflex calls
(`NvAPI_D3D_SetReflexSync`, `setDynamicMFGParams`) fail under dxvk-nvapi and
are logged as errors, but do not stop frame generation. Latency is higher
without Reflex.

### Tooling notes

- The diagnostics build's `VICTORY_PROFILE` sampler crashes the title under
  Wine (it suspends threads). Use gdb instead, with
  `kernel.yama.ptrace_scope=0` set temporarily; `info threads` and
  `/proc/PID/maps` map addresses to modules.
- Saves need `VICTORY_DATA_DIR` (or `victory.toml`), or they are not found.
  The script sets it from `VICTORY_DATA`.

## Known issues

- Some pipelines never finish under Wine; the root cause is open.
- Draws and dispatches are skipped while their pipelines compile.
- Reflex is unavailable, so frame generation runs with higher latency.
