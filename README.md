<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/branding/denial-dark.svg">
    <img alt="Denial" src="assets/branding/denial.svg" width="768">
  </picture>
</h1>

<p align="center"><strong>A Wayland compositor. We got a little carried away.</strong></p>

<p align="center">
  <a href="https://github.com/denialwm/denial/tags"><img alt="Latest tagged version" src="https://img.shields.io/github/v/tag/denialwm/denial?sort=semver&amp;style=flat-square&amp;label=version&amp;color=8b5cf6"></a>
  <a href="https://github.com/denialwm/denial/actions/workflows/branch-validation.yml?query=branch%3Amain"><img alt="Main branch build status" src="https://img.shields.io/github/actions/workflow/status/denialwm/denial/branch-validation.yml?branch=main&amp;style=flat-square&amp;label=build"></a>
  <a href="LICENSE"><img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue?style=flat-square"></a>
  <a href="https://discord.gg/4Fjjg3Q55r"><img alt="Discord" src="https://img.shields.io/badge/Discord-Join-5865f2?style=flat-square&amp;logo=discord&amp;logoColor=white"></a>
  <a href="https://sponsor.denialwm.org/en"><img alt="Sponsor Denial" src="https://img.shields.io/badge/%E2%99%A5-Sponsor-ea4aaa?style=flat-square"></a>
</p>

<p align="center"><strong>English</strong> | <a href="README.zh-CN.md" lang="zh-CN">简体中文</a></p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/branding/poem-dark.svg">
    <img src="assets/branding/poem.svg" width="540" alt="Let windows glide and catch the light; make every little detail right. No config files to steal your night, no beauty you must lose to might. We built the windows. You decide the view. The finishing touch was always you.">
  </picture>
</p>

<p align="center">
  <a href="https://denialwm.org">Website</a> ·
  <a href="https://manual.denialwm.org/">Manual</a> ·
  <a href="#install">Install</a> ·
  <a href="#mobile-and-convergence">Mobile</a> ·
  <a href="#plugins-and-custom-shells">Plugins</a> ·
  <a href="docs/README.md">Docs</a>
</p>

https://github.com/user-attachments/assets/2c7335bb-7363-46b1-8e3a-0d98c36c64b1

## Features

### Desktop, batteries included

- **Three layouts, one desktop:** stacking, tiling, and scrolling tiling, plus workspaces and touchpad gestures. Plenty of room for projects you'll definitely finish someday.
- **Glass and themes:** smooth animations, customizable blur and glass (subtlety is available in Settings), and light/dark themes with accent colors picked or borrowed from your wallpaper.
- **No ten-package glue stack:** built-in lockscreen (`Super+L`), Polkit authentication prompt, notification center, app launcher, activity overview (`Super+A`), app switcher (`Super+Tab`), screenshots, screen sharing, and desktop portals.
- **Settings with a mouse:** a native Settings and Welcome app (written in GPUI) for layouts, displays, input, shortcuts, permissions, and appearance. It's a desktop. You should be able to configure it with a mouse.
- **Wayland and X11:** native Wayland apps, optional X11 support through Xwayland, and multiple monitors.

Hyprland and niri users are welcome. We won't tell.

| Glass dashboard | Another mood |
| --- | --- |
| [![Denial desktop with a translucent dashboard and terminal visualizers](assets/screenshots/glass-dashboard.png)](assets/screenshots/glass-dashboard.png) | [![Denial desktop with a purple wallpaper, btop, app launcher, and audio visualizer](assets/screenshots/desktop-purple.png)](assets/screenshots/desktop-purple.png) |
| **Launcher, up close** | **Wuthering Waves, with company** |
| [![Glass application launcher over the desktop wallpaper](assets/screenshots/glass-launcher.png)](assets/screenshots/glass-launcher.png) | [![Wuthering Waves running with floating lava lamp and audio visualizer terminals](assets/screenshots/wuthering-waves.png)](assets/screenshots/wuthering-waves.png) |

### Display, color, and gaming

- **Stagecraft direct Vulkan renderer:** on Vulkan, Stagecraft skips Impeller completely: Flutter runs the Dart UI and layout, while `deniald` draws shapes, text glyphs, images, blur, real glass, and zero-copy client windows directly in a single Vulkan pass with occlusion culling (falling back to Impeller GLES where Vulkan is unavailable).
- **Direct scanout:** opaque fullscreen games and video go straight to the display's primary plane, with shell overlays placed on a hardware overlay plane.
- **Refresh rate and frame pacing:** modeset-free refresh rate switching for fullscreen content (where the driver allows it) and automatic per-frame CPU utilization floors for focused fullscreen games.
- **Color management and HDR:** 10-bit outputs, EDID gamut correction, PQ HDR, 3D `.cube` LUTs for the whole desktop or individual apps, and a live color grading panel (`Super+Alt+P`) with built-in looks.

## Mobile and convergence

Denial does not stop at the desktop. The same codebase runs as a touch-first shell on Linux phones and tablets, with its own home screen, recents, single-sheet glass shade for notifications and quick settings, lock screen, and built-in multi-layout on-screen keyboard.

- **Real phone hardware:** under-display fingerprint unlock, always-on display, mobile data and SIM unlock, auto-rotation, haptics, and bypass charging. Each feature appears automatically when the device provides its service.
- **Phone + monitor:** plug a Denial phone or tablet into a monitor and both screens stay useful. The phone keeps the touch shell; the monitor runs the full desktop shell with stacking, tiling, and scrolling layouts. Move apps between them whenever you want.
- **Input deck:** turn a touch display into a full-screen keyboard and touchpad for another monitor ([guide](docs/INPUT_DECK.md)).
- **Android apps alongside Linux:** pair Denial with [Droidloom](https://github.com/denialwm/droidloom) to run Android apps and games as real Wayland windows, sharing Denial's insets, keyboard, and notifications.

| Home | Recents | Quick settings | Lock screen |
| :---: | :---: | :---: | :---: |
| [![Denial Mobile home screen with app icons, the clock and the dock](assets/screenshots/mobile-home.webp)](assets/screenshots/mobile-home.webp) | [![Recents view with open apps as cards](assets/screenshots/mobile-recents.webp)](assets/screenshots/mobile-recents.webp) | [![Quick settings with Wi-Fi, Bluetooth, mobile data, brightness and volume tiles](assets/screenshots/mobile-quick-settings.webp)](assets/screenshots/mobile-quick-settings.webp) | [![Lock screen showing the time, date and battery](assets/screenshots/mobile-lock.webp)](assets/screenshots/mobile-lock.webp) |

[Denial Mobile](https://denialwm.org/mobile.html) ·
[Install on a phone](https://manual.denialwm.org/docs/install-on-a-phone/) ·
[Phone and monitor guide](docs/PHONE_AND_MONITOR.md)

## Install

Denial is in **public beta**. It runs on Linux (**x86-64 and ARM64**). Someone got it running on StarryOS's [starry-kernel](https://github.com/rcore-os/tgoskits/tree/dev/os/StarryOS/kernel) too. Apparently one kernel wasn't enough. Configuration and developer interfaces may change before 1.0.

For the distributions below, first-party signed repositories carry both x86-64 and ARM64 packages. Review the [repository setup script](install.sh), then add the signed repository:

```sh
curl -fsSL https://install.denialwm.org | sh
```

Setup verifies the release-key fingerprint, shows its plan, and asks for confirmation before using `sudo`. Once it finishes, install Denial with the command for your distribution:

| Distribution | Install |
| --- | --- |
| Arch Linux / CachyOS / Omarchy 4.0 | `sudo pacman -Syu denial` |
| Debian 13 / Ubuntu 24.04 and 26.04 LTS | `sudo apt update && sudo apt install denial` |
| Fedora 44 / 45 | `sudo dnf install denial` |

Other platforms:

- **Alpine Linux 3.24:** [signed x86-64 APK downloads](docs/INSTALL.md#alpine-linux-324).
- **NixOS 26.05:** [first-party source flake and `programs.denial` module](packaging/nixos/README.md).
- **openSUSE Tumbleweed:** [native local RPM adapter](packaging/opensuse/README.md) (published repository pending).
- **Void Linux and other distros:** tested [from source](docs/BUILDING.md).
- **Phones and tablets:** see the [phone installation guide](https://manual.denialwm.org/docs/install-on-a-phone/) and [supported devices](https://denialwm.org/mobile.html#devices).

After installing, choose **Denial** from your display manager's session menu.

[Installation, updates, and removal](docs/INSTALL.md) ·
[Session setup and renderer options](docs/SESSION_STARTUP.md)

## Plugins and custom shells

The shell UI is Flutter, and you do not have to fork Denial to make it yours.

Install the optional `denial-plugin-manager` package (or set `programs.denial.plugins.enable = true` on NixOS) to discover, install, or author Git-distributed shell plugins right from Settings or `denial-plugins`. Swap the top bar for a [Windows-style taskbar](https://github.com/denialwm/denial-plugins/tree/main/plugins/denial_taskbar), reserve space on any screen edge for custom panels, and apply changes while your Wayland apps keep running.

If an edit ever goes wrong, `denialctl ui restore` gets you back to the packaged shell, even when Settings cannot open.

> **Note on live JIT hot reload:** the Flutter 3.50.3 generation currently ships only the release engine, so the optional `denial-ui-development` package (`denialctl ui setup`) is paused for this generation. Its source tooling stays in-tree for a future development engine refresh.

[Plugin development guide](docs/PLUGIN_DEVELOPMENT.md) ·
[Official plugins](https://github.com/denialwm/denial-plugins) ·
[Live UI development](docs/UI_DEVELOPMENT.md) ·
[Custom shell framework](docs/CUSTOM_SHELLS.md)

## Under the hood

- **Rust and Smithay** handle Wayland, DRM/KMS, input, direct scanout, and color management.
- **Flutter** drives the desktop and mobile shell UI and layout. Yes, that Flutter. It got promoted.
- **Stagecraft** skips Impeller on Vulkan and renders Flutter's display list, real glass, and zero-copy client windows directly in a single Vulkan pass (with Impeller GLES fallback).
- **GPUI** powers the native Settings and Welcome app across desktop and mobile.

[Architecture](docs/architecture.md) ·
[Stagecraft renderer](docs/STAGECRAFT.md) ·
[Build from source](docs/BUILDING.md)

## Ecosystem and community

- **Website and manual:** [denialwm.org](https://denialwm.org) · [manual.denialwm.org](https://manual.denialwm.org/)
- **Community:** [Discord](https://discord.gg/4Fjjg3Q55r) · [r/denialwm](https://www.reddit.com/r/denialwm/)
- **Related projects:**
  - [Droidloom](https://github.com/denialwm/droidloom): Android apps and games as native Linux Wayland windows
  - [denial-plugins](https://github.com/denialwm/denial-plugins): first-party shell plugins (including `denial_taskbar`)
  - [Linux Perpetua](https://github.com/denialwm/linux-perpetua): shared mainline Linux kernel for Denial phones and tablets

## Support Denial

There are easier hobbies than writing a compositor. Unfortunately, we like this one.

Denial is free, open-source, and built by one developer. If it has become your desktop (or your phone), help fund its development.

**[Sponsor Denial](https://sponsor.denialwm.org/en)**

## Why Denial

**Denial** is an English word. The name contains **Denia**, followed by one
last letter.

It is a quiet reference to Denia from *Wuthering Waves*. Her story never gives
a simple answer to what she originally was, and that uncertainty is important.
What is clear is that others treated her as an asset: something selected,
shaped, and assigned a purpose that was not her own. She was meant to remain a
vessel. Instead, by observing people and learning to live among them, she grew
a heart and gained the ability to choose what she would become.

Her story reflects Denial's central idea: what something was made to be does
not have to determine what it can become.

## Made through dialogue

Denial was conceived, architected, directed, and tested by Doctor Logix, and
developed in continuous collaboration with AI models, mostly Gemini 4 Neon and
Opus 5.5. Its initial implementation was generated through that dialogue.

Doctor Logix made the design and technical decisions, tested the results on
real hardware, and sent the work back when it wasn't right. The models
investigated problems, proposed solutions, and wrote the code.

Authorship is more than typing source code.

## Documentation

[Manual](https://manual.denialwm.org/) ·
[All repo guides](docs/README.md) ·
[Control and recovery](docs/DENIALCTL.md) ·
[Screenshots and screen sharing](docs/SCREEN_CAPTURE.md)

[Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md) ·
[How Denial is run](https://manual.denialwm.org/docs/how-denial-is-run/) ·
[Security](SECURITY.md) · [Trademarks](TRADEMARKS.md)

## License

Denial's original source code is licensed under
[GPL-3.0-or-later](LICENSE). Bundled third-party components and media retain
their own licenses and attribution notices.

## Trademarks

Denial™ and the Denial logo are trademarks of Doctor Logix. The GPL covers
the source code, not the name or the logo. [TRADEMARKS.md](TRADEMARKS.md)
explains how to use them; most uses need no permission.
