<div align="center">
  <img src="assets/wineglass.png" alt="iComputer" width="140" />
  <h1>iComputer</h1>
  <p><b>Wineglass</b> — Experimental iOS Compatibility &amp; Translation Layer for Linux, Windows &amp; Android</p>

  <p>
    <a href="https://github.com/mxxme-dev/iComputer/releases/latest"><img src="https://img.shields.io/github/v/release/mxxme-dev/iComputer?display_name=release&label=Latest%20Release&style=flat-square&color=blue" alt="Latest Release"></a>
    <img src="https://img.shields.io/badge/OS-Windows%20%7C%20Linux%20%7C%20Android-0078D6?style=flat-square" alt="OS">
    <img src="https://img.shields.io/badge/Arch-x86__64%20%7C%20ARM64-lightgrey?style=flat-square" alt="Arch">
    <img src="https://img.shields.io/badge/Renderer-Vulkan-AC162C?style=flat-square" alt="Vulkan">
    <a href="Cargo.toml"><img src="https://img.shields.io/badge/License-MIT%20%2F%20Apache--2.0-green?style=flat-square" alt="License"></a>
  </p>

  <p>
    <a href="https://github.com/mxxme-dev/iComputer/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/mxxme-dev/iComputer/ci.yml?label=CI%20(Linux%20%2B%20Windows)&logo=github&style=flat" alt="CI"></a>
    <a href="https://github.com/mxxme-dev/iComputer/actions/workflows/release.yml"><img src="https://img.shields.io/github/actions/workflow/status/mxxme-dev/iComputer/release.yml?branch=main&label=Wineglass%20release&logo=github&style=flat" alt="Wineglass release"></a>
  </p>

  <p>
    <a href="#downloads">Downloads</a> |
    <a href="#quickstart">Quickstart</a> |
    <a href="#current-state">Current State</a> |
    <a href="#tested-apps">Tested Apps</a> |
    <a href="#build-from-source">Building</a> |
    <a href="#documentation">Documentation</a>
  </p>
</div>

---

**iComputer** (codenamed **Wineglass**) is an experimental iOS app translation layer for **Linux, Windows, and Android**. It runs supported ARM64 iPhoneOS apps in native windows without booting iOS—loading the app, interpreting ARM64 instructions, implementing selected iOS APIs, and rendering through **Vulkan**.

Not an emulator. Not a VM. No iOS image, no Apple firmware, no decryption.

> [!IMPORTANT]
> iComputer does **not** supply apps, Apple system files, firmware, or decryption. Encrypted App Store binaries are unsupported. It is **not** a security sandbox—do not run untrusted apps.

## Downloads

Pre-built binaries are available on [GitHub Releases](https://github.com/mxxme-dev/iComputer/releases).

| Platform | Asset | Verification |
| :--- | :--- | :--- |
| **Windows x86-64** | `Wineglass-<commit>-Windows-x86_64.exe` | Local one-file bundle passed `--verify-bundle`; 13 launcher tests passed |
| **Linux x86-64** | `Wineglass-<commit>-Linux-x86_64.AppImage` | Staging fixture passed; clean AppImage launch and live gameplay still need hosted/native testing |
| **Android ARM64** | CI-signed APK | Installs and runs on real ARM64 hardware; preserves imported IPAs, containers, and saves across updates |

The Windows executable includes both the launcher and the Wineglass translation runtime—you do not need to download Wineglass separately. A **Vulkan-capable graphics driver** and Windows system libraries are required. If `VCRUNTIME140.dll` is missing, install the [Microsoft Visual C++ v14 Redistributable (x64)](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist/).

## Quickstart

1. Download a build from Releases: open `Wineglass-<commit>-Windows-x86_64.exe`, install the Android APK, or make the Linux AppImage executable and run it (replace `abcdef0` with the actual seven-character commit identifier):
   ```sh
   chmod +x Wineglass-abcdef0-Linux-x86_64.AppImage
   ./Wineglass-abcdef0-Linux-x86_64.AppImage
   ```
2. In the launcher, import or select a trusted, unencrypted ARM64 iPhoneOS `.ipa` (or paste its file path on desktop if the picker is unavailable). Source-built runtimes also accept supported `.app` bundles.
3. Launch the app from the library. It opens in a native window; touch works natively on Android, and your pointer acts as touch input on desktop. Keep it offline for the first test.

## Current State

Early and moving fast. Compatibility is uneven—some apps run, while many fail on missing APIs or incomplete lifecycle support.

**Working now:**

- Desktop launcher and runtime on Linux and Windows.
- Android APK installs and runs on real ARM64 hardware.
- Android launcher imports IPAs, shows bundled icons, settings, app info, and in-app logs.
- Vulkan presentation on desktop and Android, including Android surface reattach after pause/resume.
- Touch input on Android, pointer-as-touch on desktop.
- 120 Hz display reporting on supported Android hardware.
- Audio output in tested runs, with underruns and pacing still being fixed.
- Missing-API logging and safe auto-stubs for unsupported calls.
- Fast Android development cycle through CI-signed APK installs that preserve imported IPAs, containers, and saves.
- Hot-swappable engine architecture in progress for faster native/framework iteration.

Framework coverage is expanding through a large wiring pass. Many Foundation, UIKit, graphics, audio, networking, runtime, and host modules exist; integration is ongoing, and support only counts once a module is wired in and proven in an app.

## Tested Apps

| App | Status | Notes |
| :--- | :---: | :--- |
| [StandardCalculator](https://github.com/everettjf/copyapp) | `Working` | Independently built unsigned ARM64 Release bundle opens, accepts keypad input, and performs calculator operations. *(Not Apple's Calculator binary.)* |
| Geometry Dash 2.208 | `Playable` | Menu and local gameplay run on desktop and Android. Touch and audio work in tested runs. Startup is slow, performance hitches, audio underruns, and online levels are not yet proven fixed on device. |
| Crossy Road | `Working` | Local gameplay, rendering and touch controls work; Startup is slow and FPS is currently low; performance needs optimization. |
| Jetpack Joyride 1.104.1 | `Fully working (offline)` | Boots into the title screen and playable local gameplay with the original world, player and touch controls. Startup can still be slow; online services are not verified. See [performance notes](docs/PERFORMANCE.md#jetpack-joyride-offline-compatibility). |
| Hill Climb Racing 1.69.0 | `Working (offline)` | Boots to the menu and supports local driving, terrain rendering, controls and coin collection. Tested on Windows; other stages, audio and online features are not fully verified. |
| Subway Surfers 3.72.0 | `Experimental / not playable yet` | Windows offline startup reaches Tap to Play and renders the gameplay HUD after input. The latest run still stops in the haptics worker; loading and frame rate are slow. Gameplay and online services are not verified. |
| Minecraft 1.26.52 | `Blocked` | Blocked by the current 512 MiB in-memory bundle limit. Needs streaming bundle loading. |
| Hotline Miami 0.6.0 | `Blocked` | Exits without creating a key `UIWindow`. Needs deeper UIKit lifecycle work. |
| Terraria 1.4.5.6 | `Blocked` | Blocked by unsupported embedded dynamic libraries, including `UnityFramework`. |

An app that opens is not necessarily fully compatible. See [Compatibility](docs/COMPATIBILITY.md) for missing features and test scope, and [Launcher Settings](docs/LAUNCHER-SETTINGS.md) for display, input, and log options.

## Main Blockers

- Streaming bundle loading for large IPAs.
- `UIWindow` creation and full UIKit lifecycle.
- Embedded framework and dylib loading.
- More Foundation, UIKit, graphics, audio, networking, Security, GameKit, and StoreKit coverage.
- Guest performance, startup time, frame pacing, and audio underruns.
- Real-app networking proof, including online content and TLS behaviour.

## Build from Source

Use **stable Rust** on a supported build host. A working **Vulkan** driver is required for native windows. See the [CI workflow](.github/workflows/ci.yml) for Linux build dependencies.

```sh
cargo build --locked --release -p wineglass-cli --bins
cargo test --locked --workspace
cargo run --locked -p wineglass-cli -- doctor
cargo run --locked -p wineglass-cli -- inspect fixtures/calc_guest.macho
cargo run --locked -p wineglass-cli -- run fixtures/calc_guest.macho
```

- Self-built fixtures do not require Apple SDK files.
- On Windows, build outputs are `wineglass.exe` (CLI) and `icomputer.exe` (desktop entry point).
- The CLI also accepts `wineglass run ./Sample.ipa` or `wineglass run ./Sample.app`.

**Android development cycle:**

```sh
scripts/dev-cycle.sh ci
scripts/dev-cycle.sh ci --no-push
scripts/dev-cycle.sh status
```

## Documentation

| Guide | Description |
| :--- | :--- |
| [Architecture](docs/ARCHITECTURE.md) | Loader, interpreter, frameworks, and rendering |
| [Performance](docs/PERFORMANCE.md) | How to measure frame, input, and loading delays |
| [Wineglass Diagnostics MCP](tools/wineglass-mcp/README.md) | Connect a local AI client for crash summaries, troubleshooting, and optional offline checks |
| [Roadmap](docs/ROADMAP.md) | Tested milestones and remaining work |
| [Reuse and Licensing Notes](docs/REUSE.md) | Clean-room workflow and third-party reference audits |
| [StandardCalculator Import Audit](docs/targets/standardcalculator-imports.md) | Historical Debug build findings and the Release regression |

## Contributing & Bug Reports

When reporting a problem, include the iComputer build, host OS, app version, short reproduction steps, and relevant log lines. Remove private paths and app data.

> [!WARNING]
> Do **not** attach the `.ipa`, saves, credentials, or an unreviewed full log.

Contributions should include a self-built reproduction or a focused test when possible.

## License

The Rust workspace declares `MIT OR Apache-2.0` in [Cargo.toml](Cargo.toml). See [Reuse and Licensing Notes](docs/REUSE.md) for scope.
