<img src="assets/broiler-icon.png" alt="Broiler icon" width="64" height="64">

# Broiler

[![Scoop version](https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fraw.githubusercontent.com%2Fhrkcz001%2Fscoop_bucket%2Fmaster%2Fbucket%2Fbroiler.json&query=%24.version&label=Scoop&color=b6a16b&style=flat-square)](https://github.com/hrkcz001/scoop_bucket/blob/master/bucket/broiler.json) [![Release](https://img.shields.io/github/v/release/hrkcz001/broiler?style=flat-square&label=release)](https://github.com/hrkcz001/broiler/releases) [![Tests](https://img.shields.io/github/actions/workflow/status/hrkcz001/broiler/ci.yml?branch=main&label=Tests&style=flat-square)](https://github.com/hrkcz001/broiler/actions/workflows/ci.yml) [![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-555555?style=flat-square)](LICENSE)

DDC/CI profiles for external monitors on Windows x64. Switch brightness, contrast and supported native color-temperature presets from the tray or CLI. No service, kernel driver, administrator installation or cloud account.

<p>
  <img src="docs/images/profiles.png" alt="Broiler profile flyout with Day and Night profiles" width="340">
  <img src="docs/images/settings.png" alt="Broiler Settings window" width="457">
</p>

## Installation

Enable DDC/CI in your monitor's on-screen menu, then install from PowerShell:

```powershell
scoop bucket add hrkcz001 https://github.com/hrkcz001/scoop_bucket
scoop install hrkcz001/broiler
```

For manual installation, extract both executables from [Releases](https://github.com/hrkcz001/broiler/releases) into a writable folder. Create an empty `broiler.portable` beside them to use local `data`; without it, Broiler uses AppData.

Installation does not launch Broiler, apply example profiles, import AppData or enable login startup.

## Usage

```powershell
broiler monitors list --json
$profiles = (broiler paths --json | ConvertFrom-Json).profiles
New-Item -ItemType Directory -Force -Path $profiles | Out-Null
broiler profiles open
```

Create at least two TOML profiles in that directory. Review [Day](examples/day.toml) and [Night](examples/night.toml) before copying their hardware-changing values. Each file needs a unique `id`:

```toml
schema_version = 1
id = "reading"
name = "Reading"
icon = "night"

[monitor]
brightness = 30
contrast = 60
```

```powershell
broiler profiles validate
broiler start
broiler settings window
broiler status --refresh --json
```

Click a tray icon to open profiles. Arrow keys select, Enter applies and Escape closes. Right-click opens the full menu. Settings can change left-click to cycle profiles.

With no controllable display, startup exits without a tray. Zero profiles opens setup; exactly one applies once and exits. Two or more keep Broiler resident without changing the monitor's current values. Use `broiler monitors select --dialog` to change the selected displays.

Enable login startup explicitly in Settings or with:

```powershell
broiler settings set startup.launch_at_login true
```

## Notes

- Internal laptop panels are excluded. Docks, adapters, HDR, drivers and monitor firmware can restrict DDC/CI.
- Omitted profile controls stay untouched. Bare brightness/contrast values are percentages; `{ raw = 42 }` uses a native value. Temperature presets must be advertised by that monitor. See [parameters](docs/parameters.md).
- `status` is cached; `--refresh` reads state without writing it. A timed-out write has an unknown outcome. Do not replay it automatically. Unconfirmed writes remain unverified.
- Scoop persists `data`. Inspect paths with `broiler paths --json`. AppData migration is explicit and copy-only: preview with `broiler data migrate --from-appdata --dry-run --json`, then omit `--dry-run` to copy. [Storage details](docs/storage.md).
- Run `scoop update` then `scoop update broiler` to upgrade. Ordinary uninstall preserves data; `scoop uninstall broiler -p` deletes it. Stop Broiler before replacing files manually.

## Development

Use Rust MSVC, Visual Studio C++ Build Tools and the Windows SDK. From an initialized MSVC developer shell:

```powershell
cargo test --locked
cargo build --release --locked
```

The host-specific `build.bat` also initializes MSVC. CI discovers Visual Studio through `vswhere`. Tests cover fixtures and UI models, not every physical display or accessibility setup.

[Architecture](docs/architecture.md) · [Settings defaults](examples/settings.toml) · [Device evidence](docs/tested-devices.md) · `broiler --help`

## License

[Apache License 2.0](LICENSE). See [NOTICE](NOTICE).

Documentation edited with help from [Hermes Agent](https://github.com/NousResearch/hermes-agent).
