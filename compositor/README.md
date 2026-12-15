# Denial compositor

The Rust workspace contains four deliberately separate layers:

- a pure topology/atlas model with atomic hotplug transactions;
- a nested visual harness for development inside another compositor;
- a real Smithay DRM/KMS compositor using libseat, GBM/EGL, libinput, udev and
  a Wayland frontend; and
- a shell-independent native control client for the compositor's versioned
  per-user IPC.

With Flutter, the KMS backend allocates a separate pool of GBM scanout buffers
for each output at its physical mode size: three buffers, or four when the
output renders ahead. Pools prefer XRGB2101010 and fall back to XRGB8888.
Builds without the `flutter` feature allocate one desktop-wide atlas instead,
and every CRTC scans a different source rectangle of it. Pathological layouts
are rejected before GBM allocation if a scanout axis exceeds 16384 pixels or
the pools exceed 1 GiB in total. The pre-Denial atomic state and framebuffer objects are pinned
before the first modeset and restored on normal exit.

## Crates

`deniald` and its tools live in the `denial` package (`src/bin/`). The parts
that stand on their own are crates beside it:

| Crate | Folder | Holds |
|---|---|---|
| `denial-core` | `core/` | Shared types: topology, environment, portal protocol, touch grabs, volition, which composer draws |
| `denial-platform` | `platform/` | D-Bus connections, CPU scheduling, event-loop wakes |
| `denial-window-layout` | `window-layout/` | Layout algorithms and keyboard resizing, independent of Wayland |
| `denial-clipboard` | `clipboard/` | Clipboard history, retention, its control API |
| `denial-system-controls` | `system-controls/` | Audio, brightness, session power, idle policy |
| `denial-color` | `color/` | Colour spaces, HDR, lookup tables, gamma, plane colour |
| `denial-kms` | `kms/` | KMS state and scanout, EGL contexts, DRM Vulkan, GPU transfers, client buffer release |
| `denial-stagecraft` | `stagecraft/` | The Vulkan scene composer, and the client buffers it and the GLES path sample |
| `denial-authentication` | `authentication/` | Session lock, PIN, PAM password, fprintd fingerprint |
| `denial-portal` | `denial-portal/` | The XDG desktop portal backend |
| `denial-flutter-engine` | `flutter-engine/` | Bindings to the Flutter embedder ABI |

The Wayland frontend and the Flutter embedder callbacks stay in deniald: Smithay's
handlers and the engine's renderer callbacks work on deniald's runtime state.

Crates that differ with Flutter take a `flutter` feature; the `denial`
package's `flutter` feature turns it on in each of them.

## Fast checks

```sh
cargo test --manifest-path compositor/Cargo.toml --workspace \
  --exclude denial-portal --exclude denial-flutter-engine \
  --exclude polling --exclude drm --exclude denial-text-prediction \
  --lib --bins --tests --features denial/flutter
cargo clippy --manifest-path compositor/Cargo.toml --workspace --all-targets \
  --features denial/flutter -- -D warnings
```

The optional Rust Flutter host compiles the committed, revision-stamped
Flutter Embedder API bindings and verifies them against the locally staged
engine and AOT library. Normal builds do not need Clang or libclang:

```sh
cargo test --manifest-path compositor/Cargo.toml -p denial-flutter-engine
```

Only a controlled Flutter engine upgrade regenerates the bindings:

```sh
tools/generate-flutter-embedder-bindings
tools/generate-flutter-embedder-bindings --check
```

## Nested harness

```sh
cargo run --release --features nested --manifest-path compositor/Cargo.toml \
  --bin denial-nested -- \
  --cycle-ms 2500 --exit-after-ms 10000
```

Presets are `horizontal`, `vertical`, `l-shape`, and `mixed`.  The harness does
not open DRM, libinput or system services.

## Real DRM/KMS backend

Run these only from the active text VT with no other compositor owning the
target DRM device.  Every finite command below restores the captured state:

```sh
cargo build --release --features kms --manifest-path compositor/Cargo.toml \
  --bin deniald

compositor/target/release/deniald --frames 60
compositor/target/release/deniald \
  --frames 2400 --wayland
```

With the Flutter shell, omitting the finite harness limits starts the normal
session loop. It keeps running until the shell requests logout; the existing
normal-exit path then restores the captured atomic KMS state:

```sh
cargo build --release --features flutter --manifest-path compositor/Cargo.toml \
  --bin deniald --bin denialctl

compositor/target/release/deniald \
  --wayland --flutter-bundle /path/to/denial/bundle
```

The `flutter` feature includes `kms`; `xwayland` is enabled by default and adds
the Smithay XWM integration plus the optional `x11rb` tray and XIM support. A
binary built with only `kms` cannot load the Flutter bundle. While that session is running,
`compositor/target/release/denialctl status` inspects its output and Flutter UI
state without depending on the shell.

When built with the `xwayland` feature, the KMS compositor starts a rootless
Xwayland server and exports its dynamic `DISPLAY` alongside `WAYLAND_DISPLAY`.
Pass `--no-xwayland` to suppress that server for one session. A build with
`--no-default-features --features flutter` contains neither Smithay's Xwayland
feature nor the `x11rb` dependency and never publishes `DISPLAY`.

Denial remembers the last normal rectangle and maximized/fullscreen state of
each application and restores them before that application's first frame is
configured. Native Wayland windows use `xdg_toplevel.app_id`; managed X11
windows use `WM_CLASS`. Records are kept output-relative by connector, so
rearranging monitors preserves the intended screen while disconnected or
smaller outputs fall back safely and clamp the window on-screen. Transient
windows retain normal compositor placement; every non-transient toplevel is
eligible for restoration, including new windows opened by single-instance
applications.

The Desktop Layout settings page can switch window placement between
`stacking`, `dwindle`, and `scrolling` at runtime. Stacking preserves Denial's
freely overlapping placement. Dwindle follows Hyprland's binary-tree model: a
new window splits the focused tile, each parent chooses its split direction
from its current aspect ratio, and removing a window collapses the empty
branch. Scrolling arranges tiles along a focus-following strip. Hold SUPER and
turn the mouse wheel to move along that strip; the Layout page controls the
wheel speed and whether wheel-up moves left or right. The Displays page chooses
an automatic, horizontal, or vertical scrolling axis for each output.
Automatic preserves the transform-following behavior: horizontal for
unrotated or half-turned outputs, and vertical for quarter-turned outputs. Each
scrolling column uses the same directional split behavior as normal tiling, so
dropping a tile on another tile's right edge creates a horizontal split inside
that column.
The existing maximize padding is also used as the gap between sibling tiles.
Transient dialogs, fixed-size toplevels, auxiliary X11 window types, and
override-redirect X11 surfaces remain floating. In the scrolling layout,
maximizing expands a standalone column to the padded work-area edges while
retaining it in the strip; fullscreen remains an overlay. Fixed layouts retain
their existing maximize overlay behavior. Hold SUPER and left-drag a tile onto
another tile to swap their leaves without rebuilding the tree. Switching back
to stacking restores the windows' pre-tiling rectangles.

Layout algorithms are protocol-independent implementations of `WindowLayout`
in the `denial-window-layout` crate (`window-layout/src/lib.rs`). To add one, implement that trait and add
it to `WindowLayoutKind` and `create_window_layout`; the Smithay adapter owns
window eligibility, output work areas, saved stacking geometry, and protocol
configures, so a layout implementation only manages IDs and returns logical
rectangles.

The bounded state file is written atomically at
`${XDG_STATE_HOME:-$HOME/.local/state}/denial/window-placements.json`. Removing
that file resets remembered placements.

For the first full-session attempt on the current development workstation,
keep teardown bounded while exercising the real Flutter/Wayland path:

```sh
compositor/target/release/deniald \
  --output-config dev/denial-outputs.conf \
  --wayland --flutter-bundle dart_shell/build/linux/x64/release/bundle \
  --commit-seconds 120
```

The process restores the captured KMS state when the limit expires. It also
reserves `Ctrl+Alt+Backspace` as a compositor-level graceful escape before
input is routed to Flutter or Wayland clients.

`Super+Escape` is the compositor-owned pointer escape. It releases a client
pointer lock or grab without forwarding Escape, keeps replacement constraints
disabled, and lets that client capture the pointer again only after a plain
click on its window.

Direct touch uses a small compositor-owned gesture vocabulary over normal
windows. Dragging from a 64-logical-pixel corner moves the window, pinching
resizes it, and a two-finger downward swipe begun in the bottom 48 logical pixels
minimizes it. Three- and four-finger swipes use the shared shortcut bindings;
a four-finger inward crush closes the target window. Recognition
is resolved before ordinary touch routing; when a later finger promotes a
client touch to a window gesture, Denial cancels that client sequence and emits
the same placement, minimize, and close actions used by non-touch controls.

A window pinch requires both contacts to move at least 8 logical pixels, with
opposing motion and a separation change of at least 16 pixels. Repeated motion
samples from a resting finger do not establish pinch intent. Once a normal
one-finger app drag has crossed the drag threshold, adding another finger keeps
that sequence in the app until release; explicit corner movement and bottom-strip
window gestures still use their dedicated routes.

`--frames` and `--commit-seconds` remain available for bounded diagnostics.

Physical placement is configuration, not connector-order policy. An output
file contains one `NAME=X,Y[,REFRESH_HZ]` assignment per line. When refresh is
configured, Denial selects the matching mode at the connector's native
resolution; otherwise it selects the fastest native mode. Set `primary=NAME`
to choose the display that owns primary shell surfaces and the render ticker;
when omitted or temporarily disconnected, Denial uses the enabled output with
the highest refresh rate. Use
`transform=NAME,normal|90|180|270|flipped|flipped-90|flipped-180|flipped-270`
for rotation and reflection; angles follow Wayland's counterclockwise
convention. Add `vrr=NAME` for each output that should use variable refresh
rate. Use `scrolling_axis=NAME,auto|horizontal|vertical` to choose the scrolling
layout axis per output; an omitted or `auto` value follows the output transform.
Use `disabled=NAME` to leave a connected output outside the KMS and
Wayland topology. Flutter projects transformed outputs directly
into their native, unrotated scanout buffers; the KMS mode and primary-plane
rotation remain unchanged, including for 90/270-degree transforms. Denial
validates mode and VRR changes with an atomic `TEST_ONLY` commit before
changing live KMS state. Unlisted outputs use the deterministic left-to-right
fallback.

When steinerd (Phonewave `services/sensors/steinerd`) offers orientation,
or iio-sensor-proxy where steinerd is absent, Denial automatically rotates
built-in `DSI-*`, `eDP-*`, and `LVDS-*` panels.
The configured `transform=` is the panel's fixed mounting transform; sensor
rotation is transient and is not written back to the output file. Sensor and
manual transform-only changes keep the Flutter engine, native output buffers,
and compressed/tiled modifiers resident. Automatic cardinal changes animate the
retained composited scene for 300 ms on the physical output clock. The old-size
scene starts rotating first; Flutter receives the new logical canvas during the
final quarter. Projection-only frames do not drive Dart or advance client
textures.

`disabled=` is a preference rather than a hard rule. When the preferences
disable every connected output, Denial lights one anyway: a built-in panel
whose lid is open first, then any external output. While the lid is closed and
another enabled output stays lit, built-in panels turn off. Neither decision is
written to the file. The saved preferences apply again once a preferred output
returns or the lid opens, and applying Settings in the meantime keeps them
unless the user turns an output on or off. logind supplies the lid position at
startup, after a VT switch, and after system sleep; libinput reports it
otherwise. With no output it can light, Denial keeps the session alive and
begins presenting when one appears, including at login.

Command-line position assignments override the file:

```text
# ~/.config/denial/outputs.conf
primary=DP-5
DP-5=0,0,200
transform=DP-5,90
scrolling_axis=DP-5,horizontal
DP-4=2560,0,180
vrr=DP-4
disabled=HDMI-A-1
```

```sh
compositor/target/release/deniald \
  --output-config ~/.config/denial/outputs.conf --frames 60
```

Dynamic-layout and hotplug regression harnesses:

```sh
compositor/target/release/deniald \
  --frames 120 --reconfigure-at-frame 60 \
  --next-output-position DP-4=0,0 \
  --next-output-position DP-5=0,1440

compositor/target/release/deniald \
  --frames 150 --wayland --simulate-hotplug-at-frame 60
```

With `--wayland`, the process advertises physical `wl_output` globals, XDG
shell, `xdg-foreign-v2` cross-client parent relationships, SHM,
`wp_viewporter` crop-and-scale support, `wp-single-pixel-buffer-v1`
solid-color buffers, `linux-dmabuf` v4 feedback
for the EGL render node, and `zwlr-output-power-management-v1`. It advertises
`wlr-gamma-control-unstable-v1` for wl-gammarelay-rs, gammastep, wlsunset, and
other gamma-ramp clients. Denial's per-output software dimmer is composed with
that client ramp at the CRTC, leaving captured buffers at their original
brightness. It also advertises
`ext-output-image-capture-source-v1`,
`ext-foreign-toplevel-image-capture-source-v1`, and
`ext-foreign-toplevel-list-v1` with `ext-image-copy-capture-v1` for modern
output and isolated native-window capture. It retains
`zwlr-screencopy-unstable-v1` version 3 for legacy clients and region capture.
The capture paths support SHM and XRGB8888 DMA-BUF targets; DMA-BUF keeps frame
transfer on the GPU for compatible screen recorders and PipeWire portal
backends. The Settings app also configures a
compositor-owned inactivity timeout. Mouse, keyboard, touch, tablet and Linux
joystick activity reset it; visible clients can keep displays awake with
`zwp_idle_inhibit_manager_v1`, as media players do during playback. Apps that
ask over D-Bus, through `org.freedesktop.ScreenSaver` (SDL games, also under
Xwayland, browsers, Steam) or the Inhibit portal (sandboxed apps), keep them
awake too, from wherever their window is; a portal request for suspend only
holds sleep off and lets the screen go dark. The same
activity feeds `ext-idle-notify-v1`, so clients such as desktop pets learn
when the user goes idle and comes back; its idle notifications honour those
inhibitors, and its input-idle ones (version 2) ignore them. DPMS-off
outputs remain in the logical desktop while their KMS pipeline is disabled;
waking them restores their scanout buffers without rebuilding the Wayland
topology. A Vulkan Wayland client has been validated through DP-5
removal/reconnection while its four dma-bufs remained imported and the client
kept presenting.

Denial also owns the desktop application colour-scheme and accent preferences.
Committed settings select the Flutter shell's semantic dark/light theme;
Flutter resolves custom or wallpaper-derived accent color, and deniald copies
the complete state as a bounded snapshot to the separate `denial-portal`
process. That helper implements `org.freedesktop.impl.portal.Settings`,
`org.freedesktop.impl.portal.Access`, `org.freedesktop.impl.portal.Inhibit`
and, for input only, `org.freedesktop.impl.portal.RemoteDesktop`, and owns
`org.freedesktop.ScreenSaver` when no other program does; it neither parses the settings document
nor runs D-Bus work on the compositor event loop.

Measured on the current DP-4/DP-5 setup, the steady dual-output loop runs at
about 180 Hz (the slower output), with roughly 0.32 ms average render time while
the temporary software cursor uses a second GL pass.  A 2400-frame Vulkan
client run completed at 179.96 Hz before hotplug accounting; all finite runs
restored DP-5's original 60 Hz console mode and both original scanout buffers.
