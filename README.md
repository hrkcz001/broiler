# broiler

Native Windows DDC/CI monitor profiles. A tray application and a scriptable CLI share one resident coordinator, one serialized hardware writer and one storage context.

Created by Hermes Agent for Andrej Morozov. Apache-2.0; see [LICENSE](LICENSE) and [NOTICE](NOTICE).

## Features and boundaries

- Discovers external displays with stable identity evidence. Built-in laptop panels are excluded.
- Reads/writes brightness and contrast, with bounded execution and readback verification.
- Supports color-temperature writes through advertised native VCP `0x14` presets, not guessed Kelvin conversions.
- Validates editable TOML profiles, plans every target before writing, and leaves omitted fields untouched.
- Provides per-display tray icons, profile flyout, native Settings and a monitor-selection dialog.
- Supports live left-click behavior, profile reload, read-only profile matching, and portable/AppData storage.

Windows x64 only. Enable DDC/CI in the external monitor's on-screen menu. Drivers, adapters, docks, HDR modes and monitor firmware may restrict access. No service, kernel driver, administrator installation or cloud account is needed.

Volume, mute, RGB gains, sharpness, input switching, monitor power and arbitrary/vendor VCP writes are not executable controls. Parsing a schema field does not imply hardware support. A timed-out write has an unknown outcome and must not be replayed automatically.

## Installation

Distribution uses [GitHub Releases](https://github.com/hrkcz001/broiler/releases) and the existing [personal Scoop bucket](https://github.com/hrkcz001/scoop_bucket). The following commands require a published release and manifest; publication is tracked separately from source implementation.

```powershell
scoop bucket add hrkcz001 https://github.com/hrkcz001/scoop_bucket
scoop install hrkcz001/broiler
broiler --version
broiler paths --json
```

Do not add the bucket twice if already installed. Launch `broiler` from the Start Menu, or run `broiler start`. Installation does not launch Broiler, apply a profile, import AppData or enable launch at login.

```powershell
scoop update
scoop update broiler
scoop uninstall broiler
```

Ordinary uninstall preserves Scoop's `persist/broiler/data`. `scoop uninstall broiler -p` explicitly deletes that persisted data. Stop Broiler before manually replacing executables.

For manual portable use, extract both executables together into a writable folder and create an empty `broiler.portable` file beside them. This selects `data`. Without the marker, the binaries use AppData.

## First run

1. Enable DDC/CI and run `broiler monitors list --json`.
2. Run `broiler paths` and `broiler profiles open` to find configuration.
3. Create at least two profiles for resident operation. Review [day.toml](examples/day.toml) and [night.toml](examples/night.toml) before copying their hardware-changing values. Examples are not activated automatically.
4. Run `broiler profiles validate`, then `broiler start`.
5. Choose monitors if prompted. Change the selection later from the tray menu or `broiler monitors select --dialog`.

No controllable display means a successful startup exit without a tray. Zero profiles opens setup. Exactly one valid profile applies once and exits. Two or more profiles remain resident and preserve existing monitor values.

One TOML file defines one profile:

```toml
schema_version = 1
id = "reading"
name = "Reading"
icon = "night"
order = 20

[monitor]
brightness = 30
contrast = 60
```

A bare brightness/contrast integer means percent; `{ raw = 42 }` means an exact native value. Omitted fields stay untouched. IDs are unique across the directory. Profiles sort by `order`, then `id`. Invalid reloads retain the last valid registry.

Temperature requires a native advertised preset:

```toml
[monitor]
color_temperature = { vcp = 0x14, raw = 8 }
```

This example is valid only if that monitor advertises `8`. Inspect `broiler monitors capabilities --monitor <id> --json` first. A discrete list such as `5, 6, 8, 11` is not a continuous range. Named Kelvin intents and VCP `0x0C` are schema-level future paths, not executable mechanisms in this build.

See [parameter semantics](docs/parameters.md), [storage and migration](docs/storage.md), [architecture](docs/architecture.md), and the accepted [UX contract](docs/ux-contract-2026-10-25.md). Dated handoffs are historical records, not the current feature list.

## Daily use

```powershell
broiler status --json
broiler status --refresh --json
broiler settings window
broiler flyout --monitor <id>
broiler profile apply reading --monitor <id> --wait
broiler profile next --monitor <id>
broiler get brightness --monitor <id>
broiler set brightness 30 --monitor <id> --wait
broiler reload
broiler stop
```

`status` is cached by default. `--refresh` performs bounded read-only reconciliation. A match is an observation, not a write. Apply/set/cycle and single-profile startup change hardware.

The flyout identifies the monitor and exposes current, pending and failed state. Arrow keys select, Enter applies, Escape closes. Left-click opens the flyout or cycles profiles according to Settings. Right-click exposes the full menu. `broiler --help` is the exact command reference.

Profile states distinguish `matched`, `applied`, `applied_unverified`, `custom` and `unknown`. An accepted but unconfirmed write is not presented as verified. Missing/failed evidence does not become Custom. Some monitors accept a temperature preset while returning stale VCP data; this remains unverified instead of being mislabeled success.

```powershell
broiler settings get --json
broiler settings set tray.left_click cycle
broiler settings set tray.always_show_monitor_name true
broiler settings set logging.level debug
broiler startup status
```

[examples/settings.toml](examples/settings.toml) lists defaults. TOML comments survive settings edits. Multi-profile startup preservation and launch-at-login registration are separate concerns: preserving avoids automatic writes during resident startup, regardless of how the process was launched.

## Data and migration

Storage precedence: explicit `--config-dir <absolute-path>`, then executable-adjacent `broiler.portable` selecting `data`, then AppData. Every subprocess shares the resolved context. A conflicting root is rejected instead of creating another hardware owner.

Ordinary installations use `%APPDATA%\broiler` for profiles/settings and `%LOCALAPPDATA%\broiler` for state, capabilities and bounded logs. Scoop uses its persisted `data` directory.

```powershell
broiler paths --json
broiler data migrate --from-appdata --dry-run --json
broiler data migrate --from-appdata --json
```

Migration is explicit and copy-only. Originals remain intact; differing destination files abort publication. Interrupted copies have a recovery journal. Nothing imports configuration silently during installation or login.

## Build and test

Install Rust for MSVC, Visual Studio Build Tools with C++ and a Windows SDK. The supplied `build.bat` initializes the development host's MSVC installation and invokes Cargo. For another installation, initialize its `vcvars64.bat` and run `cargo test --locked` / `cargo build --release --locked`; the GitHub Windows workflow discovers Visual Studio using `vswhere`.

```bat
build.bat test
build.bat --release
```

Artifacts: `target\release\broiler.exe` and `target\release\broiler-tray.exe`. The console executable uses CUI; the tray executable uses GUI. Both embed Per-Monitor V2 awareness and version resources when built through the wrapper.

Unit/fixture tests cover parsing, planning, storage, transport/lifecycle, reconciliation, CLI and native UI models. They do not certify physical displays, Narrator, High Contrast or every DPI setting. [Test evidence](docs/tested-devices.md) is dated; earlier runs must not be treated as current hardware acceptance.

## Troubleshooting

- No displays: enable DDC/CI and check cable/dock behavior. Internal panels are deliberately excluded.
- No tray: no displays, zero profiles and one profile have different startup paths. Inspect `broiler startup status` and `broiler status --json`.
- Invalid profile: run `broiler profiles validate`; diagnostics identify the source file.
- Unknown/unverified state: inspect capabilities and `status --refresh`. Never repeatedly replay a timed-out write.
- Unexpected data directory: inspect `paths --json`, the portable marker and the running instance's `--config-dir`.
- Logs: select `logging.level debug`, reproduce once, return to `warn`. Review private paths/configuration before sharing.
