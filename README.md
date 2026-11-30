<div align="center">

# mandy-RDNA4-RT

**AMD RDNA 4 Hardware Ray-Tracing & Direct3D 12 Compatibility Runtime for Windows x64**

[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
[![Platform: Windows x64](https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078D6.svg)](#quick-start)
[![GPU: AMD RDNA 4](https://img.shields.io/badge/Tuned%20For-AMD%20RDNA%204%20(RX%209070%20XT)-ED1C24.svg)](#rdna-4--hardware-rt-highlights)
[![1440p HW-RT: 21.7 FPS Med | 23.9 Peak](https://img.shields.io/badge/1440p%20HW--RT-21.7%20FPS%20Med%20%7C%2023.9%20Peak-2EA44F.svg)](#benchmarks--estimated-performance)

*Built on [ProjectLeonida/mandy](https://github.com/ProjectLeonida/mandy) (`d3d12/`) and the broader open-source Xbox Series compatibility ecosystem — engineered specifically for **AMD RDNA 4** (`gfx1201`) with native hardware BVH4 ray intersection, native 16-bit shader execution, and discrete-GPU submission optimizations.*

[Highlights](#rdna-4--hardware-rt-highlights) · [Benchmarks & Estimated FPS](#benchmarks--estimated-performance) · [Quick Start](#quick-start) · [Launcher CLI](#launcher-cli) · [Switches](#key-rdna-4-environment-switches) · [Status & Limitations](#honest-status--known-limitations) · [Credits](#credits)

</div>

---

> [!IMPORTANT]
> **Bring Your Own Lawful Copy.** This repository contains **no game files, no proprietary executables, no decrypted assets, no keys, and no download links**. Everything runs locally against Xbox Series title binaries that you supply yourself from your own lawful copy. Nothing here decrypts protected content or connects online. All translated shaders, pipeline caches, and save data stay strictly local on your machine.

---

## RDNA 4 & Hardware RT Highlights

Stock D3D12 translation settings include several 32-lane workarounds and software ray-traversal fallbacks that leave substantial performance on the table on AMD RDNA 4 GPUs. `mandy-RDNA4-RT` focuses the [`d3d12/`](d3d12/README.md) Rust runtime on native RDNA 4 execution:

- **Native RDNA 4 Hardware BVH4 Ray Intersection (`LEONIDA_HW_BVH=1`)**
  Translates console `image_bvh_intersect_ray` instructions onto AMD's hardware BVH4 ray-intersection path (`opcode 0x22`), with strict RDNA 4 `bad_id` / out-of-range barycentric rejection, hit-gated ID loads, natural triangle facing preservation, and pre-mapped leaf geometry buffers — eliminating RT black-speckle and foliage corruption while cutting GPU frame time by **23.6%**.
- **Bounded Dynamic BVH Compaction & Arena Reclamation (`LEONIDA_BVH_RECLAIM`)**
  Queries exact prebuild bounds per BVH batch entry, bounds dynamic compacted sizes immediately (`LEONIDA_BVH_SIZES_BOUND`), queues BVH builder pipelines early on workers (`LEONIDA_BVH_BUILDER_EARLY`), and reclaims uncommitted / stale leaf-unpacking BVH arena pages to prevent multi-gigabyte VRAM leaks during extended RT play.
- **Native `f16` 2× ALU & DXIL Shader Optimizations (`LEONIDA_NATIVE_F16=1`)**
  Enables native 16-bit floating-point shader ops on RDNA 4 (`D3D12_FEATURE_D3D12_OPTIONS4`), adds SSA uniformity analysis (`uniformity.rs`) to eliminate redundant `WaveReadLaneFirst` waterfalls, hoists invariant descriptors out of shader loops, fixes `getDimensions` handle reuse on RDNA 4, and packs 16-bit gradients (`image_sample_*_g16`).
- **Lock-Free Descriptor Slab & Persistent Translation Caches**
  Replaces per-draw descriptor allocations with a lock-free view slab (`descriptor/slab.rs`), persistent list/table caches, AVX2 in-place heap sync (`LEONIDA_SYNC_IN_PLACE`), and a lockless spans bitset (`LEONIDA_SPANS_QUICK`).
- **Smooth Streaming & Discrete-GPU `-Ports` Profile**
  Caps world texture staging at 3 ms/frame to eliminate streaming stutter, batches prelude barriers, and enables zero-PCIe CPU submission wins (`LEONIDA_PORT_GUARD=1`, `LEONIDA_PORT_JOURNAL=1`, `LEONIDA_SEND_BAR=1`, `LEONIDA_SUBMIT_CCD1=1`, `LEONIDA_TEARING=1`) while intentionally keeping hot constant/skinning heaps in local 16 GB GDDR6 VRAM instead of pulling them over PCIe.
- **Clean AMD RDNA 4 Release Launcher (`d3d12/scripts/play-rdna4.ps1`)**
  Defaults to the optimized `--release` binary, omits NVIDIA-only 32-lane workarounds (Wave32 cascade-shadow pairing, Wave32 water skips, 524k descriptor cap), precompiles shaders + used pipelines ahead of time, and syncs 1440p UI scaling automatically.

---

## Benchmarks & Estimated Performance

### Measured Results (Windows 11 · RX 9070 XT 16 GB · Ryzen 9 7950X · 32 GB DDR5)

Captured on a single test system (**AMD Radeon RX 9070 XT 16 GB VRAM with ReBAR/SAM**, **AMD Ryzen 9 7950X 16C/32T**, **32 GB DDR5**, **Windows 11 Pro**, `--release` build) running **native `2560 × 1440` Series X output** with **full Hardware Ray Tracing (`-RayTracing -HwBvh -Ports`)** — strictly **native rendered FPS** (no upscaling, no frame generation):

| Metric (1440p Native · Full HW-RT) | Earlier HW-RT Baseline | Latest `mandy-RDNA4-RT` | Delta |
| --- | ---: | ---: | ---: |
| **GPU Frame Time (`on the GPU`)** | `55.4 ms` | **`44.8 ms`** | **`-10.6 ms` (-19.1% / +23.6% throughput)** |
| **Overall Median Gameplay FPS** | ~17–18 FPS | **`21.7 FPS`** *(46.2 ms)* | **+20–25% higher median** |
| **Mid-Run Peak Gameplay FPS** | ~20 FPS | **`23.9 FPS`** *(41.8 ms)* | **Clean, artifact-free RT** |
| **Heavy Driving Median (`~11.6k` draws)** | ~14–15 FPS | **`18.7 FPS`** *(`14.9` p10)* | **Higher driving floor** |
| **Dropped Draws (Missing Pipelines)** | Variable | **`0`** *(warm cache)* | **Zero draw drops** |
| **Picture Quality (HW-RT)** | Specular/foliage glitches | **Clean lighting, shadows & foliage** | **Verified in-world** |

### Estimated Performance Across Modes (RX 9070 XT + 16-Core Zen 4/5 CPU)

> [!NOTE]
> The **1440p Native HW-RT** row below is directly measured on the test system above. Other rows are estimates based on observed GPU vs. CPU submission-thread scaling (`ASYNC_SUBMIT` currently caps peak frame rate in dense 10k+ draw scenes). Actual results vary by CPU single-thread/CCD latency, RAM speed, scene density, and driver version.

| Mode / Launch Flags | Render / Output | Ray Tracing | Native Rendered FPS | With AMD AFMF 2 (Perceived) | Bottleneck |
| --- | --- | --- | ---: | ---: | --- |
| **1440p Native HW-RT** *(Measured)* | `2560 × 1440` | Full HW BVH4 | **18.7 – 23.9 FPS** *(21.7 med)* | ~37 – 48 FPS | Balanced GPU / CPU submit |
| **1080p Native HW-RT** *(Estimated)* | `1920 × 1080` | Full HW BVH4 | **~22 – 27 FPS** | ~44 – 54 FPS | Primarily CPU submit |
| **1440p Raster / RT Off** *(Estimated)* | `2560 × 1440` | Off (ambient stand-in) | **~24 – 30+ FPS** | ~48 – 60 FPS | Primarily CPU submit |
| **Series S Profile** *(Estimated)* | `1080p` profile | Off | **~26 – 30+ FPS** | ~52 – 60 FPS | CPU submit |

> [!TIP]
> **Optional AMD AFMF 2:** Because `-Ports` enables DXGI tearing (`LEONIDA_TEARING=1`) and produces steady frame pacing at ~20–24 FPS native with full HW-RT, enabling **AMD Fluid Motion Frames 2 (AFMF 2)** in AMD Software: Adrenalin Edition doubles perceived fluidity without altering native rendering fidelity.

---

## Quick Start

### Requirements
- **OS:** Windows 11 x64 recommended (Windows 10 x64 requires the DirectX 12 Agility SDK via `d3d12\Get-D3D12.cmd` for Shader Model 6.6).
- **CPU:** x86-64 with **AVX2** support (8+ fast cores strongly recommended for command-list translation and async submission).
- **GPU:** **AMD Radeon RX 9000 series (RDNA 4)** with ReBAR / Smart Access Memory enabled for `LEONIDA_HW_BVH=1` and `LEONIDA_NATIVE_F16=1`. *(Also runs on other SM 6.6 + Mesh Shader D3D12 GPUs with `-HwBvh` omitted.)*
- **RAM:** **32 GB minimum** (ensure a healthy Windows page file / commit limit).
- **Build Tools:** [Rust (`rustup`)](https://rustup.rs/) (automatically installs the pinned toolchain from [`d3d12/rust-toolchain.toml`](d3d12/rust-toolchain.toml)) and **Visual Studio 2022 Build Tools** with *Desktop development with C++*.
- **Title Files:** Your own lawful Xbox Series package files readable on disk outside this repository.

### 1. Clone & Build

```powershell
git clone https://github.com/ProjectUnknownVI/mandy-RDNA4-RT.git
cd mandy-RDNA4-RT\d3d12
cargo build --release -p leonida
```

*(For profiling or diagnostics overlays, you can alternatively build `--profile diag --features diagnostics -p leonida` and pass `-Build diag` to the launcher.)*

### 2. Launch (1440p Hardware RT Recommended on RX 9070 XT)

```powershell
# Recommended: Native 1440p + RDNA 4 Hardware BVH4 Ray Tracing + Discrete GPU Ports
powershell -ExecutionPolicy Bypass -File .\scripts\play-rdna4.ps1 `
    -Game "D:\path\to\your\title-folder" `
    -Resolution 1440 -RayTracing -HwBvh -Ports
```

Or pass an explicit executable path with `-Exe "D:\path\to\your\title.exe"`:

```powershell
# Faster raster-only mode (RT off, ambient stand-in lighting)
powershell -ExecutionPolicy Bypass -File .\scripts\play-rdna4.ps1 `
    -Exe "D:\path\to\your\title.exe" `
    -Resolution 1440 -Ports
```

The first launch precompiles shaders and warms known pipelines into `%LOCALAPPDATA%\mandy-rdna4-rt\cache-rdna4` (typically 1–2 minutes the first time, a few seconds on subsequent launches). Timestamped logs are written to `%LOCALAPPDATA%\mandy-rdna4-rt\logs\`.

> [!NOTE]
> Run from a **normal (non-Administrator)** PowerShell window so the AMD driver keeps its `DxcCache` in your normal user profile.

---

## Launcher CLI

All options for [`d3d12/scripts/play-rdna4.ps1`](d3d12/scripts/play-rdna4.ps1):

| Parameter | Default | Purpose |
| --- | --- | --- |
| `-Exe <path>` | Auto-detected from `-Game` | Direct path to your title executable. |
| `-Game <dir>` | `$env:LEONIDA_GAME_DIR` | Folder containing your title package. |
| `-Data <dir>` | `%LOCALAPPDATA%\mandy-rdna4-rt` | Directory for shader caches, saves, `leonida.toml`, and logs. |
| `-Console <mode>` | `series-x` | Console profile: `series-x` or `series-s`. |
| `-Resolution <h>` | `1440` | Target render height: `2160`, `1440`, `1080`, or `720`. |
| `-RayTracing` | Off | Enables the title's real BVH builder and ray-traced lighting (`LEONIDA_BVH_BUILDER=1`). |
| `-HwBvh` | Off | Enables RDNA 4 hardware BVH4 ray intersection (`LEONIDA_HW_BVH=1`; implies `-RayTracing`). |
| `-HwBvhCheck` | Off | Enables HW-vs-SW triangle divergence validation counters (debug/verification only). |
| `-Ports` | Off | Enables proven zero-PCIe CPU submission ports (`PORT_GUARD`, `PORT_JOURNAL`, `SEND_BAR`, `TEARING`, `SUBMIT_CCD1`). |
| `-Build <profile>` | `release` | Uses `target\release\leonida.exe` or `target\diag\leonida.exe`. |
| `-Panel` | Off | Enables the live in-game telemetry HUD (`F3`). |
| `-MotionBlur` | Off | Re-enables the title's motion blur passes (off by default for cleaner motion under 30 FPS). |
| `-SkipWaterVolumetrics` | Off | Optional skip for water volumetric transmission pipelines. |
| `-NoPrecompile` | Off | Skips upfront shader translation and pipeline warm-up. |
| `-WarmAll` | Off | Warms every known pipeline instead of only previously used ones. |
| `-FpsCap <N>` | `0` | Optional frame-rate cap (`0` = uncapped / title default). |
| `-WindowsBarMB <MB>` | `1024` | Budget for CPU-mapped BAR title memory windows. |
| `-More @{...}` | `{}` | Arbitrary `LEONIDA_*` environment variable overrides. |

**In-game hotkeys:** **F1** settings menu · **F3** performance overlay · **Esc** pause / release cursor.

---

## Key RDNA 4 Environment Switches

| Switch | Default in `play-rdna4.ps1` | Purpose |
| --- | --- | --- |
| `LEONIDA_HW_BVH` | `1` *(with `-HwBvh`)* | RDNA 4 native hardware BVH4 ray-node intersection (`opcode 0x22`). |
| `LEONIDA_BVH_BUILDER` | `1` *(with `-RayTracing`)* | Runs the title's BVH builder for real RT indirect lighting, shadows, and reflections. |
| `LEONIDA_NATIVE_F16` | `1` | Emits native 16-bit float DXIL operations on RDNA 4 (2× ALU throughput). |
| `LEONIDA_OUTPUT` | `2560x1440` *(when `Resolution ≤ 1440`)* | Sets Series X output mode to 1440p and matches scanout pool + settings viewport. |
| `LEONIDA_OWN_UPSCALER` | `1` | Uses the title's native temporal renderer / upscaler path. |
| `LEONIDA_PORT_GUARD` / `LEONIDA_PORT_JOURNAL` | `1` *(with `-Ports`)* | Block-level write guards and sharded write-watch submission journals. |
| `LEONIDA_SEND_BAR` | `1` *(with `-Ports`)* | Routes dirty buffer uploads via ReBAR `GPU_UPLOAD` memory. |
| `LEONIDA_SUBMIT_CCD1` | `1` *(with `-Ports`)* | Places the submission thread on the upper CCD on dual-CCD Ryzen CPUs (e.g. 7950X / 9950X). |
| `LEONIDA_THIN` / `LEONIDA_THIN_THREADS` | `1` / `14` *(with `-Ports`)* | Parallel command-list translation across worker threads. |
| `LEONIDA_TEARING` | `1` *(with `-Ports`)* | Enables `DXGI_PRESENT_ALLOW_TEARING` for lower latency and AFMF 2 compatibility. |
| `LEONIDA_NAN_SCRUB` | `1` | Prevents NaN propagation in post-processing and lighting passes. |

---

## Honest Status & Known Limitations

- **No External PC FSR Upscaler Yet:** This release runs on the title's native temporal upscaler (`LEONIDA_OWN_UPSCALER=1`) at native 1440p (or lower render scales via `-Resolution 1080` / `720`). Native PC AMD FidelityFX FSR 4.1.2 integration on the Series X renderer-7 path is still under investigation and is **not** included in this release.
- **CPU Submission Ceiling in Heavy Scenes:** While RDNA 4 HW-BVH and native `f16` brought GPU time down to `~44.8 ms` at 1440p HW-RT, very dense open-world driving scenes (`10,000–12,000+` draws/frame) remain partially bounded by the CPU submission thread (`ASYNC_SUBMIT`).
- **Dual-CCD Affinity (`LEONIDA_SUBMIT_CCD1`):** `-Ports` enables `LEONIDA_SUBMIT_CCD1=1`, which is tuned for dual-CCD Ryzen CPUs (7900X/7950X/9950X). On single-CCD CPUs (e.g., 7800X3D / 9800X3D), pass `-More @{ LEONIDA_SUBMIT_CCD1 = '0' }` if desired.
- **Streaming & Minor Artifacts:** Brief LOD / texture mip pop-in can occur during fast traversal while assets stream in, and occasional long-session driver resets remain possible across all forks of this runtime.
- **Shader Cache Updates:** When upgrading commits that change shader translation (`leonida-shader`), allow the upfront precompile pass to refresh the cache (`-NoPrecompile` is only intended for repeat launches on the same build).

---

## Credits

This fork stands on the shoulders of the open-source Xbox Series compatibility community:

- **[ProjectLeonida / mandy](https://github.com/ProjectLeonida/mandy)** — Upstream `d3d12/` runtime base, loader, shader recompiler, and community fixes.
- **[Marvisak / VIctory](https://github.com/Marvisak/VIctory)** — Original loader, HLE runtime, Direct3D 12 backend, and shader translator architecture.
- **[XaviFortes / VIctory-RDNA](https://github.com/XaviFortes/VIctory-RDNA)**, **[avatarmanz / VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX)**, **[Belobug / VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**, and **[monte-alt / vesper](https://github.com/monte-alt/vesper)** — AMD RDNA performance engineering, renderer ports, and benchmarking methodology.

---

## License

Licensed under the **GNU General Public License v3.0 or later** ([`LICENSE`](LICENSE)).
