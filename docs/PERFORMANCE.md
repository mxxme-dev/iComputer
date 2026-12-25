# Performance and diagnostics

Measure the guest, the native renderer, and input separately. A slow guest update can hold an old frame on screen while the native window is otherwise healthy. A first-use texture conversion can also stall one host frame without affecting sustained gameplay.

## Current execution model

Wineglass interprets ARM64 instructions and caches raw instruction words. It does not generate or cache native JIT code. A release build reduces host-side overhead, but does not remove work done by the app itself.

Guest display links pace callbacks. The renderer wakes for new frames and presents through Vulkan; it can coalesce publications when the host is busy. Turning off VSync where supported does not speed up guest logic or bypass the app's own pacing. Guest drawable density changes pixel work independently of native window size.

Hardware examples from early development are not minimum requirements or performance guarantees. Use `wineglass doctor` to check the host's reported Vulkan adapter and CPU features, then measure the app path that matters. See [Launcher settings](LAUNCHER-SETTINGS.md) for display controls.

## Opt-in performance preview

With a launcher built from this source, copy [performance-preview.json](performance-preview.json) to a writable file and start the launcher with `--profile PATH_TO_COPY`. Select a supported, authorized app in the launcher. This example starts offline, uses a 500 million instruction startup limit, and opts in to a 30-second watchdog for interpreted live display callbacks. The watchdog is checked while Wineglass can run its guest loop; it cannot preempt a synchronous host call. With no override, live display callbacks have neither a fixed instruction limit nor a wall-clock watchdog. Closing the window still uses an independent, bounded shutdown handoff. Diagnostic headless runs remain bounded.

The profile enables faster guest instruction dispatch and memory operations, plus guarded Vulkan framebuffer and effect paths. Unsupported state still uses the existing fallback. The optimizations and extra diagnostics are not on by default. Windows level-load replays showed gains on some paths, not all; this is not a compatibility guarantee or a general FPS improvement. Reopen without the preview profile to return to the ordinary launcher settings.

## Launcher acceleration settings

**Settings > Performance > Enable acceleration** opts into the checked CPU instruction/worker, pair and scalar-FP memory paths, strings, verified GC and audio DSP loops, native ASTC with a verified local cache, supported Metal GPU batches, and up to four software raster workers. Each switch is individually configurable. **Reset acceleration** restores those compatibility defaults. Neither button changes guest resolution, networking, audio output, logging or the separate OpenGL ES previews. These are tested preview paths, not a guaranteed frame-rate or loading-time improvement for every app.

Detailed guest callback profiling disables the ASTC decoder hooks while active. The ASTC acceleration is applicable only to the compatible runtime-verified Crossy Road decoder, rather than a blanket native replacement for all apps.

## Direct CLI: parallel software Metal rendering

For the source-built CLI, set `WINEGLASS_METAL_RASTER_THREADS` to `2`, `3`, or `4` **before** starting the worker. For example, in PowerShell:

```powershell
$env:WINEGLASS_METAL_RASTER_THREADS = '4'
wineglass run "App.ipa"
```

Unset the variable (or use `1`) for the default scalar renderer. In the GUI launcher, **Performance > Software raster workers** sets this value (1–4) on the next launch; it does not inherit the shell override. No host-specific compiler flag is required, and this option does not change rendering resolution, shading, or filtering.

Only sufficiently large single-sample software Metal draws use the private, bounded worker pool. Each worker renders disjoint rows with the original primitive order; if a staged draw fails, its output is discarded and the scalar renderer reproduces the error. Small or sparse draws remain scalar. The thresholds are at least 32,768 bounding-box pixel tests and 32 active rows, with a 32 MiB cap on staged color/depth/stencil bytes per draw. With `WINEGLASS_UI_TRACE=1`, bounded `[metal:raster-bands]` entries identify actual dispatches and scalar replays.

On one Ryzen 7 5700X, a native-release synthetic 195×422 lit-graph draw took 42.7 ms with one worker and 12.7 ms with four; 384 separate 8×8 draws took 9.5 ms either way. These are isolated renderer timings with byte-identical fixture outputs, not game FPS or a guarantee on other hardware. Guest execution, presentation, and unsupported draws are separate.

## Experimental decoded ARM64 blocks

`WINEGLASS_FAST_DECODED_BLOCKS=1` opts into a bounded predecoded-block interpreter. Use it with `WINEGLASS_FAST_INSTRUCTION_SLICE=1` for the main thread and `WINEGLASS_FAST_WORKER_SLICE=1` for worker slices. The default is off. This is not a JIT; it supports selected integer and checked-memory instruction sequences, verifies cached instruction bytes and falls back for unsupported code. Turn it off to compare identical gameplay.

With `WINEGLASS_CALLBACK_PC_BINS=1`, periodic and slow callback reports add `decoded_steps`, the percentage of callback guest instructions retired by completed decoded blocks, validated cache hits and compiled-block counts. These measure coverage, not wall-clock speedup.

## Opt-in traces

Set only the flags needed for the next run. These are diagnostics, not performance switches.

| Flag | Measures |
|---|---|
| `WINEGLASS_FRAME_STUTTER_TRACE=1` | Guest publication and host submission cadence, frame gaps, skipped work, and publication age |
| `WINEGLASS_HOST_FRAME_TRACE=1` | Slow native redraw phases, including UI content, texture updates, and surface acquire/submit |
| `WINEGLASS_GUEST_CALLBACK_PROFILE=1` | Slow display callbacks, guest instruction counts, sampled address pages, and bounded stub timings |
| `WINEGLASS_RESOURCE_PHASE_TRACE=1` | Startup/warmup and slow live batches: image decode, plist parsing/bridge, and GLES texture uploads with null versus pixel data |
| `WINEGLASS_INPUT_STAGE_TRACE=1` | Native event receipt to queue, queue to guest, and guest input-service duration |
| `WINEGLASS_GLES_PRESENT_SUMMARY=1` | A frame and draw-batch summary at most every two seconds |

The resource trace records counts, bytes, and elapsed time, not asset names or contents in its new summary lines. Timing caps mean that only the stated number of calls were measured. A hot guest address is a sampling result, not a full call trace. Debug logs can still contain private data outside these summaries.

For a reproducible report, note the build, host/GPU, app version, guest display scale, and whether the slowdown is at startup, first level entry, first death/restart, or during sustained play. Compare equivalent actions and settings. Do not present synthetic benchmark speedups as whole-game improvements.

## Jetpack Joyride offline compatibility

The 1.104.1 ARM64 app was tested with a locally supplied, unencrypted IPA on Windows. The original world and player rendered; scripted touch input reached 27 m. The 390-tick headless workload took 110.3 seconds after optimization versus 158.7 seconds before it. This is a startup-plus-gameplay workload, not an FPS benchmark. The largest startup callback is still about 33 seconds.

For a source-built runtime, use your own trusted IPA and the following PowerShell launch configuration (no game files are supplied):

```powershell
$env:WINEGLASS_OFFLINE = "1"
$env:WINEGLASS_LOCAL_KEYCHAIN = "1"
$env:WINEGLASS_FAST_INSTRUCTION_SLICE = "1"
$env:WINEGLASS_FAST_PAIR_PROBE = "1"
$env:WINEGLASS_FAST_SCALAR_FP_MEMORY = "1"
$env:WINEGLASS_FAST_STRING_PATHS = "1"
$env:WINEGLASS_FAST_WORKER_SLICE = "1"
$env:WINEGLASS_FAST_BIT_REVERSE = "1"
$env:WINEGLASS_LIVE_DISPLAY_TIMEOUT_MS = "60000"
& .\target\release\wineglass.exe run "path\to\your.ipa"
```

The local keychain is volatile and guest-only; offline networking reports failures rather than inventing successful requests. No account login, cloud save, purchasing, or online content is verified. The live watchdog is bounded; a long callback may appear frozen during startup. The experimental generation-stamped decoded-block cache remains opt-in (`WINEGLASS_FAST_DECODED_BLOCKS=1` and `WINEGLASS_FAST_DECODED_GENERATIONS=1`); game-level performance of that mode is not verified.

## Subway Surfers startup and CPU tracing

The locally supplied unencrypted 3.72.0 IPA reaches Tap to Play offline on Windows, but the latest test cannot yet complete gameplay because the haptics worker faults. Startup can take several minutes; observed splash rates are around 1–3 FPS, not a gameplay benchmark. The global dispatch queue, Swift metadata and allocator changes have regression coverage but do not establish full app compatibility.

The opt-in CPU paths `WINEGLASS_FAST_BIT_REVERSE=1`, `WINEGLASS_FAST_INLINE_BITSET_COMPARE=1`, and `WINEGLASS_FAST_AUDIO_DSP=1` use guarded instruction matches and retain scalar fallback. The ASTC cache (`WINEGLASS_ASTC_CACHE=1`, `WINEGLASS_SUBWAY_ASTC_CACHE=1`) only replays validated guest-decoded pixels for verified code profiles; it is not a general native ASTC decoder. `WINEGLASS_NATIVE_SWIFT_ARC=1` is an experimental compatibility option, not a performance switch. Nothing here guarantees phone-like performance.

For developer diagnostics, `WINEGLASS_TRACE_SCRATCH_PRESSURE=1` reports first scratch overflow or exhaustion and source allocation attribution. `WINEGLASS_TRACE_SUBWAY_BOOTSTRAP=1` records recognized startup stages for the verified target. Use diagnostics only when needed and review logs before sharing. The current bounded scratch fallback mitigates address-space exhaustion but does not fix retained Metal buffer lifetimes.
