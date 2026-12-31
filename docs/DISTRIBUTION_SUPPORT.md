# Distribution support

Denial targets Linux rather than one distribution. Arch Linux, CachyOS,
Omarchy 4.0, Alpine Linux 3.24, Fedora 44, Debian 13, NixOS 26.05, Void Linux,
Ubuntu 24.04 LTS, and openSUSE Tumbleweed have completed runtime validation on
x86-64.

## Architecture support

| Architecture | Working | Binaries available |
| --- | :---: | :---: |
| x86-64 | ✅ | ✅ |
| ARM64 (AArch64) | ✅ | ✅ |

Both architectures are fully supported. The Pacman, APT, and DNF repositories
carry packages for both; Pacman serves the ARM64 ones to Arch Linux ARM. The
Alpine APKs and the NixOS binary cache are x86-64 only: on ARM64, NixOS compiles
Denial and its Flutter engine itself.

| Distro | Working | Binaries available |
| --- | :---: | :---: |
| Arch Linux | ✅ | ✅ |
| CachyOS | ✅ | ✅ |
| Omarchy 4.0 | ✅ | ✅ |
| Debian 13 (trixie) | ✅ | ✅ |
| Ubuntu 24.04 LTS (noble) | ✅ | ✅ |
| Ubuntu 26.04 LTS (resolute) | ✅ (user reports) | ✅ |
| Fedora 44 | ✅ | ✅ |
| Fedora 45 | Installs; session not yet validated | ✅ |
| openSUSE Tumbleweed | ✅ | ❌ |
| Alpine Linux 3.24 | ✅ | ✅ |
| NixOS 26.05 | ✅ | ✅ (cache filled on a best-effort basis) |
| Void Linux | ✅ | ❌ |

Debian-family, Fedora, and openSUSE package adapters consume one byte-identical
runtime staging tree. Signed APT repositories serve Debian 13 and Ubuntu
24.04 and 26.04, and signed DNF repositories serve Fedora 44 and 45; the same
packages are retained as direct GitHub Release downloads. The openSUSE adapter currently
produces local RPMs but is not yet part of a published Zypper repository or
GitHub Release. Arch Linux, CachyOS, and Omarchy use the signed Pacman
repository. Alpine packages are retained as signed direct GitHub Release
downloads; a native RSA-signed APK repository is not published yet.
NixOS has a first-party source flake and NixOS module, and builds Denial from
source. The public [`denial.cachix.org`](https://denial.cachix.org) binary
cache saves that build when it holds the release. We fill it by hand, on a
best-effort basis: a release can come late or be missing, and Nix then compiles
everything itself, the Flutter engine included. Void does not yet have a
first-party binary repository. The packaging boundary remains reusable for
other distributions.

Ubuntu 26.04 LTS works according to user reports, including
[daily use on an ARM64 tablet](https://github.com/denialwm/denial/issues/297)
with the user's own build of Denial 0.6.8, and an installation of the published
packages through the official setup script. The script configures the Ubuntu
24.04 suite (`noble`) on 26.04. We have not run our own validation on 26.04 yet.

Omarchy 4.0 was validated with Denial owning DRM/KMS and the Wayland session,
including the optimized Flutter shell, a native Wayland client, Xwayland, and
SDDM session persistence. This validates Omarchy as a host distribution for
Denial; it does not claim that Omarchy's Hyprland-specific Quickshell runs on
Denial.

The first real GDM port and the compatibility requirements it exposed are
recorded in the [Fedora 44 validation](../packaging/fedora/VALIDATION.md).
The older userspace and NVIDIA driver behavior exercised by the next port are
recorded in the [Debian 13 validation](../packaging/debian/VALIDATION.md).
The immutable paths, symlinked desktop entries, and system font discovery
exercised by the third port are recorded in the
[NixOS 26.05 validation](../packaging/nixos/VALIDATION.md).
The runit, elogind, and user-D-Bus lifecycle exercised by the fourth port is
recorded in the [Void Linux validation](../packaging/void/VALIDATION.md).
The Ubuntu desktop stack and hybrid-graphics topology exercised by the fifth
port are recorded in the
[Ubuntu 24.04 LTS validation](../packaging/ubuntu/VALIDATION.md).
The musl/gcompat boundary, OpenRC session model, thin-provisioned boot path,
and automatic font dependency policy exercised by the sixth port are recorded
in the [Alpine Linux 3.24 validation](../packaging/alpine/VALIDATION.md).
The RPM capability mapping and locale-independent payload verification exposed
by the seventh port are recorded in the
[openSUSE Tumbleweed validation](../packaging/opensuse/VALIDATION.md).

## Current limitations

- The Alpine APKs are x86-64 only. The Nix flake covers ARM64, but we only
  evaluate it there: we have not built or run it, and we fill no binary cache
  for it. The ARM64 packages are cross-built, and the automated tests run on
  x86-64 only.
- The Rust compositor is built against the builder's host libraries. The current
  first-party x86-64 binary requires glibc 2.39, so it cannot run on Debian 12;
  Debian 13 can load it, but a future rolling-distribution build could raise
  that requirement again. The Flutter engine itself currently requires glibc
  2.18 and Fontconfig for distribution-native system-font discovery.
- Alpine uses musl rather than glibc. Its package adapter runs the same
  x86-64 payload through Alpine's `gcompat`, with two Denial-process-only
  bridges for Flutter's resolver symbol and Dart's required thread-stack
  headroom. The first-party APK is currently a direct download authenticated
  by its adjacent OpenPGP signature rather than by a native APKINDEX.
- Denial pins Rust 1.98, newer than Debian 13's packaged Rust compiler. A
  Debian builder must provision the pinned toolchain, while the resulting
  runtime package must not depend on a Rust installation.
- The graphical session requires a logind-compatible seat and session API and
  a user D-Bus. Denial always publishes its discovered Wayland, X11, and
  control endpoints to D-Bus activation. When a systemd user manager owns its
  standard bus name, Denial additionally publishes there and manages the
  packaged graphical-session target. That target opts into systemd's XDG
  desktop-autostart target after Denial is ready. Otherwise Denial's launcher
  process owns the compositor lifecycle directly and XDG desktop autostart is
  unavailable; this keeps elogind-based sessions supported without making UWSM
  or systemd a compositor runtime requirement.
- Native DDC brightness loads libddcutil ABI 5 and resolves both display
  metadata and VCP setter APIs by symbol capability. Newer releases publish a
  DRM connector directly. With the stable metadata API in libddcutil 2.2.0,
  Denial correlates the reported I2C bus with DRM sysfs and accepts an EDID
  fallback only when it is unambiguous. The setter similarly supports the
  verification-free entry point added in libddcutil 2.2.6 and the
  ABI-compatible legacy entry point. Debian 13 provides ABI 5; Debian 12
  provides ABI 4, so brightness control would be unavailable there even after
  a native compositor rebuild. Fedora packages the ABI library as
  `libddcutil`, separately from the `ddcutil` command, so its packaging adapter
  recommends its `libddcutil.so.5` capability directly rather than relying on
  the diagnostic command to provide it.
- Hardware must expose atomic KMS, GBM/EGL, hardware GLES 3.0 or newer, and a
  renderable format/modifier shared with every active primary plane. This may
  exclude older GPUs and simple virtual-machine display devices independently
  of distribution.

## Native package delivery

One version-neutral build per architecture supplies the locked Flutter engine
and Denial payload. The shared staging pass enforces the oldest supported ABI
baseline, currently glibc 2.39 from Ubuntu 24.04, before thin adapters add
Debian or distribution-specific RPM metadata. Package assembly does not require
booting the target distribution. The adapters preserve compiled bytes and
independently compare every extracted file and mode with the staging manifest.

The packages install a complete usable compositor: binaries and Flutter
bundle, session launcher and Wayland session entry, default configuration,
portal routing and the `denial-portal` Settings backend, licenses, and declared
runtime dependencies. The portal payload includes its binary, backend
descriptor, D-Bus activation file, and systemd user unit; non-systemd adapters
retain D-Bus `Exec` activation and may omit the unit. Essential session
components belong in `Depends`/`Requires`; integrations whose absence only
removes a shell feature belong in `Recommends` or `Suggests`.

Validation must start from a clean Debian installation and cover package
installation, display-manager login, logind/libseat handoff, Wayland and X11
applications, lock and unlock, logout, audio, networking, power controls, and
portal screenshot and screencast, all three
`org.freedesktop.appearance/color-scheme` values, and live
`org.freedesktop.appearance/accent-color` updates without changing a GNOME
schema key. Package validation must also inspect ELF dependencies, verify the
Denial-with-GTK-fallback Settings route, and reject a glibc requirement newer
than the declared Debian baseline.

## Extensible packaging boundary

The compositor must not branch on distribution names. Follow these rules:

- discover native dependencies through `pkg-config`, stable SONAMEs, D-Bus
  interfaces, and explicit minimum versions;
- use build-time switches only for genuinely optional compiled integrations,
  not to identify a distribution;
- derive installed binary, library, data, session, and manual paths from a
  configurable prefix and `DESTDIR`; a compiled data-root constant may be used
  when it also has standard runtime fallbacks;
- prefer runtime capability detection for optional services and degrade the
  affected feature without preventing compositor startup;
- keep one distribution-neutral payload inventory, with small adapters below
  `packaging/<distribution>/` mapping capabilities to package names and policy;
- build each binary on its oldest supported ABI baseline, then test that exact
  payload on every newer supported release.

This keeps Debian work focused now without turning Debian assumptions into the
next port's limitations.
