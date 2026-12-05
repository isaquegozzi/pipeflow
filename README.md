# PipeFlow

**Modern, lightweight native PipeWire audio mixer, profile manager, and simplified router for Linux & Wayland.**

Built in Rust with direct `libpipewire` bindings and a fast, theme-aware Wayland GUI (`egui`/`eframe`) + scriptable CLI and optional event-driven daemon — designed for Arch, Hyprland, Omarchy, musicians, and creators who want instant audio profile switching and clean per-app routing without legacy GTK mixers or tangled patchbays.

[![CI](https://github.com/isaquegozzi/pipeflow/actions/workflows/ci.yml/badge.svg)](https://github.com/isaquegozzi/pipeflow/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-7aa2f7.svg)](LICENSE)

![PipeFlow Mixer](docs/screenshot.png)

## Features

- **Real-Time PipeWire Mixer**: Reactive graph discovery (zero polling) for outputs (sinks), inputs (sources), virtual buses, and per-application playback streams with cubic perceptual volume sliders (`0–150%`, dB readout, unity tick), mute toggles, 1-click default switching, and live passive stereo VU meters with peak-hold.
- **1-Click & Keybind Audio Profiles** (`~/.config/pipeflow/profiles.toml`): Switch instantaneously between setups like *Estúdio / REAPER* (USB interface + `clock.force-quantum = 128`), *Reunião / Call*, *Fone*, and *Monitor* — with ordered device fallback chains so unplugging a Bluetooth headset falls back gracefully.
- **Simplified Virtual Buses & Persistent Routing**: Separate *Music*, *Voice*, or *DAW* audio cleanly via lingering PipeWire virtual sinks (`pipeflow.bus.*`) whose outputs follow `@default` automatically, paired with persistent app routing rules (`Spotify → bus:music`, `Discord|WebRTC* → bus:voice`).
- **Event-Driven Background Daemon**: Optional `pipeflow daemon` (`systemd --user` service included) listens to PipeWire registry events and automatically routes newly opened apps and re-targets `@default` virtual buses when your active output changes.
- **First-Class CLI & Wayland Desktop Integration**: Single native binary serving GUI, CLI (`--json` ready for Waybar/Quickshell), and daemon. Live-syncs colors from Omarchy's `colors.toml` and Hyprland's `decoration:rounding`, with a Tokyo Night dark palette fallback on any Linux/Wayland desktop.

<details>
<summary>Routing &amp; Virtual Buses View</summary>

![PipeFlow Routing](docs/routing.png)

</details>

## Installation

### Arch Linux / Omarchy (`PKGBUILD`)

```bash
git clone https://github.com/isaquegozzi/pipeflow.git
cd pipeflow/packaging/arch
makepkg -si
```

### Build from Source

Requires Rust (stable), `clang`, `pkg-config`, `libpipewire`, `wayland`, `libxkbcommon`, and OpenGL/EGL headers.

```bash
git clone https://github.com/isaquegozzi/pipeflow.git
cd pipeflow
cargo build --release -p pipeflow
install -Dm755 target/release/pipeflow ~/.local/bin/pipeflow
install -Dm644 packaging/pipeflow.desktop ~/.local/share/applications/pipeflow.desktop
install -Dm644 packaging/pipeflow.svg ~/.local/share/icons/hicolor/scalable/apps/pipeflow.svg
```

### Optional: Auto-Routing Background Daemon

```bash
install -Dm644 packaging/pipeflow.service ~/.config/systemd/user/pipeflow.service
systemctl --user enable --now pipeflow.service
```

## Quick Start

```bash
# Launch the native Wayland GUI
pipeflow

# Preview the GUI without touching live audio hardware (simulated graph + animated VU meters)
pipeflow --demo

# Generate a starter ~/.config/pipeflow/profiles.toml from your detected devices
pipeflow profile init

# Switch profiles from terminal or keybinds
pipeflow profile apply studio
pipeflow profile apply call --dry-run

# Control apps, sinks, sources, and virtual buses
pipeflow status
pipeflow app mute discord
pipeflow app volume spotify +5%
pipeflow app route spotify bus:music
pipeflow sink volume @default -5%
pipeflow bus create music --description "PipeFlow: Music" --persist
pipeflow rule add "Discord|WebRTC*" bus:voice --apply-now
```

## Configuration (`~/.config/pipeflow/profiles.toml`)

```toml
version = 1
active_profile = "headphones"

[profiles.studio]
label = "Estúdio / REAPER"
default_sink = ["alsa_output.usb-*", "alsa_output.pci-*.analog-stereo"]
default_source = ["alsa_input.usb-*"]
sink_volume = 0.85
source_volume = 0.95
clock_quantum = 128
clock_rate = 48000
mute_apps = ["Discord"]

[profiles.call]
label = "Reunião / Call"
default_sink = ["bluez_output.*"]
default_source = ["alsa_input.usb-*"]
sink_volume = 0.80
clock_quantum = 0
mute_apps = ["Spotify"]
unmute_apps = ["Discord|WebRTC*"]

[[virtual_buses]]
name = "music"
description = "PipeFlow: Music"
target_sink = "@default"
volume = 0.85

[[virtual_buses]]
name = "voice"
description = "PipeFlow: Voice"
target_sink = "@default"
volume = 1.0

[[routing_rules]]
app = "Spotify"
target = "bus:music"
enabled = true

[[routing_rules]]
app = "Discord|WebRTC*"
target = "bus:voice"
enabled = true
```

## Hyprland & Waybar Integration

**Hyprland (`~/.config/hypr/bindings.conf`)**:

```ini
bind = SUPER ALT, M, exec, pipeflow
bind = SUPER ALT, 1, exec, pipeflow profile apply studio
bind = SUPER ALT, 2, exec, pipeflow profile apply call
bind = SUPER ALT, 3, exec, pipeflow profile apply headphones
bind = SUPER ALT, D, exec, pipeflow app mute discord
```

**Waybar (`~/.config/waybar/config.jsonc`)**:

```jsonc
"custom/pipeflow": {
  "exec": "pipeflow profile current --json",
  "return-type": "json",
  "interval": 3,
  "on-click": "pipeflow",
  "format": "◈ {}"
}
```

## Keyboard Shortcuts (GUI)

| Key | Action |
| :--- | :--- |
| `1` – `9` | Apply profile in slot 1–9 |
| `Tab` / `F1` – `F3` | Switch between **Mixer**, **Routing**, and **Profiles** |
| `/` | Focus application stream filter |
| Double-click slider | Reset volume to `100%` (`0.0 dB`) |
| `?` | Toggle keyboard shortcuts overlay |
| `q` / `Ctrl+Q` | Quit |

## Architecture

PipeFlow separates pure domain logic from PipeWire FFI so profile planning, fallback matching, and routing rules run deterministically in CI without audio hardware:

- **`crates/pipeflow-core`**: Pure audio graph model, perceptual cubic ↔ linear volume math, atomic TOML persistence, wildcard/fallback device matcher, deterministic `ProfilePlanner`, and `MockAudioBackend`.
- **`crates/pipeflow-pw`**: Native `libpipewire-0.3` engine running a dedicated `pw_main_loop` thread with double-sync startup, WirePlumber `default`/`settings` metadata integration, lingering virtual sinks (`support.null-audio-sink`), and wait-free passive `pw_stream` VU meters.
- **`crates/pipeflow`**: Single binary combining the `clap` CLI, event-driven `daemon`, live Omarchy/Hyprland theme watcher, and Wayland `egui`/`eframe` GUI.

## Development & Testing

```bash
# Run core profile/routing test suite (zero audio hardware needed)
cargo test -p pipeflow-core

# Run full workspace tests and lints
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## License

MIT © [Isaque Gozzi](https://github.com/isaquegozzi)
