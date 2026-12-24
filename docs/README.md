# Denial documentation

This directory contains Denial's project-level design, development, protocol,
performance, packaging, and release documentation. Component-specific build
metadata and attribution remain beside the files they describe.

Project-level release documents live at the repository root:

- [Changelog](../CHANGELOG.md)
- [Security policy](../SECURITY.md)
- [Contribution policy](../CONTRIBUTING.md)

## Development and architecture

- [Install Denial](INSTALL.md)
- [Build Denial](BUILDING.md)
- [Distribution support](DISTRIBUTION_SUPPORT.md)
- [Known issues](KNOWN_ISSUES.md)
- [Architecture](architecture.md)
- [Stagecraft: how Denial renders](STAGECRAFT.md)
- [Direct scanout and hardware planes](direct_scanout.md)
- [Rendering on one GPU, presenting on another](GPU_TRANSFER.md)
- [Cross-building for ARM64 by hand](../CROSS_BUILDING.md)
- [Session startup and locking](SESSION_STARTUP.md)
- [The camera over the lock screen](LOCK_SCREEN_CAMERA.md)
- [denialctl](DENIALCTL.md)
- [Keyboard window resizing](keyboard-shortcuts.md)
- [Touch display keyboard and touchpad](INPUT_DECK.md)
- [Phone and monitor](PHONE_AND_MONITOR.md)
- [Automatic orientation lock](ROTATION_LOCK.md)
- [Application theming](APPLICATION_THEMING.md)
- [Welcome](WELCOME_APP.md)
- [Live Flutter UI development](UI_DEVELOPMENT.md)
- [Liquid motion: the mobile control animation recipe](LIQUID_MOTION.md)
- [Custom Flutter shells](CUSTOM_SHELLS.md)
- [Developing plugins](PLUGIN_DEVELOPMENT.md)
- [Plugin system: accepted agent implementation contract](PLUGIN_SYSTEM.md)
- [Plugin Manager: Git distribution and backend contract](PLUGIN_MANAGER.md)
- [Plugin SDK package and validation](../packages/denial_sdk/README.md)
- [Flutter plugin contracts](../packages/denial_flutter_sdk/README.md)
- [Original top-bar plugin](../plugins/denial_top_bar/README.md)
- [Windows-style taskbar](https://github.com/denialwm/denial-plugins/tree/main/plugins/denial_taskbar)
- [Screenshots and screen sharing](SCREEN_CAPTURE.md)
- [Window rendering diagnostics](RENDER_AUDIT.md)

## Protocols

- [Platform-channel inventory](protocol/CHANNEL_INVENTORY.md)
- [Denial wire format](protocol/WIRE_FORMAT.md)
- [Control protocol v1](protocol/control-v1.md)
- [Pet protocol v1](protocol/pet-v1.md)
- [Widget protocol v1](protocol/widget-v1.md)
- [Always-on protocol v1](protocol/ambient-v1.md)
- [Weather D-Bus contract](protocol/weather-v1.md)
- [Notification hints](protocol/NOTIFICATION_HINTS.md)
- [Optical fingerprint presentation](protocol/FINGERPRINT.md)
- [Fingerprint verification for clients](protocol/fingerprint-verify-v1.md)
- [PIN and password sheet for clients](protocol/user-verify-v1.md)
- [Wayland text input v3](protocol/text-input-v3.md)

The versioned FlatBuffers schema and generated bindings remain under
[`protocol/`](../protocol/).

## Packaging and releases

- [Packaging overview](packaging/arch/README.md)
- [Arch repository details](packaging/arch/INSTALL.md)
- [Build trust and release evidence](BUILD_TRUST.md)
- [Publishing design](packaging/arch/PUBLISHING.md)
- [Builder runbook](packaging/arch/BUILDER.md)
- [Release-signing operations](packaging/arch/SIGNING.md)
- [Package validation evidence](packaging/arch/VALIDATION.md)
- [Debian 13 runtime validation](../packaging/debian/VALIDATION.md)
- [Ubuntu 24.04 LTS runtime validation](../packaging/ubuntu/VALIDATION.md)
- [Fedora 44 runtime validation](../packaging/fedora/VALIDATION.md)
- [NixOS 26.05 runtime validation](../packaging/nixos/VALIDATION.md)
- [Void Linux runtime validation](../packaging/void/VALIDATION.md)
- [Alpine Linux 3.24 runtime validation](../packaging/alpine/VALIDATION.md)
- [openSUSE Tumbleweed runtime validation](../packaging/opensuse/VALIDATION.md)
- [Trusted-branch candidate validation](packaging/arch/BRANCH_VALIDATION.md)

## Colocated references

The following documentation stays with its implementation or artifact:

- [`compositor/README.md`](../compositor/README.md)
- [`protocol/golden/README.md`](../protocol/golden/README.md)
- [Flutter Engine validation](flutter-engine/3.50.3/VALIDATION.md)
- [`prebuilt/flutter-engine/.../BUILD_INFO.md`](../prebuilt/flutter-engine/linux-x64-release/BUILD_INFO.md)
- [`tools/flutter-embedder-bindings/README.md`](../tools/flutter-embedder-bindings/README.md)
