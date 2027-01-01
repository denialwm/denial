# Developing Denial plugins

Read [PLUGIN_SYSTEM.md](PLUGIN_SYSTEM.md) for the architecture and
[PLUGIN_MANAGER.md](PLUGIN_MANAGER.md) when changing the manager or distribution
workflow. Follow [AGENTS.md](../AGENTS.md) for execution and session-control rules.
This guide documents the manual workflow for developing a plugin, distributing
its source through Git, and installing it. The SDK is supplied by Denial; neither
the SDK nor your plugin needs publication to pub.dev. Ordinary third-party Dart
dependencies can still come from pub.dev.

## 1. Find Denial's development tools

Install the optional `denial-plugin-manager` package that exactly matches the
installed `denial` version. The normal `denial` package does not contain the
backend or compiler kit; Settings' Plugins page uses them once they are installed. On Arch Linux, CachyOS, and Omarchy:

```sh
sudo pacman -S denial-plugin-manager
```

The package includes Denial's matching Flutter tools, public SDK sources,
generated protocol package, release compiler inputs, and the Dart that Denial's
engine was built with: the engine does not load what another Dart version
compiles. On Alpine the package uses the `dart` in `PATH`; Plugins shows a warning
when it is missing or its version does not match Denial.

On native Linux packages the installed kit is at
`/usr/lib/denial/plugin-build-kit`; Nix and source builds locate it through
installation metadata. You do not need to clone Denial to author a plugin.
If `denial-plugins` or its installed kit is missing, update/repair that Denial
Plugin Manager package or use the source-checkout procedure below.

On NixOS, enable the separate package declaratively:

```nix
programs.denial.plugins.enable = true;
```

`denial-ui-development` is optional for live JIT development, hot reload, and
DevTools. This guide uses release compilation and Apply, so it does not require
that package or a debug/profile engine. See [UI development](UI_DEVELOPMENT.md)
for that separate workflow and the current engine-generation availability.

Prepare the build tools once:

```sh
denial-plugins prepare
```

This verifies the installed kit and prepares a writable copy for your user.
It does not activate a plugin or replace the running shell. Initial setup seeds
the built-in selection only if no selection has previously been initialized.
Do not run Flutter tools directly from the package-managed `/usr/lib` directory;
Flutter writes cache locks and metadata.

`prepare` prints where the tools are. The examples below use Bash and `jq` to
read them. Run this in the terminal you will use for development:

```sh
DENIAL_PLUGIN_TOOLS="$(denial-plugins prepare)"
DENIAL_PLUGIN_FLUTTER="$(jq -er '.flutter' <<<"$DENIAL_PLUGIN_TOOLS")"
DENIAL_PLUGIN_RUNTIME="$(jq -er '.runtime' <<<"$DENIAL_PLUGIN_TOOLS")"
DENIAL_PLUGIN_FLUTTER_ROOT="$(dirname "$(dirname "$DENIAL_PLUGIN_FLUTTER")")"
DENIAL_PLUGIN_DART_ROOT="$(jq -er '."dart-sdk"' <<<"$DENIAL_PLUGIN_TOOLS")"
DENIAL_PLUGIN_DART="$DENIAL_PLUGIN_DART_ROOT/bin/dart"
```

These are terminal variables used by the examples, not Plugin Manager settings
or required infrastructure overrides. Use the matching pair from the same
`prepare` output.

If you work from a Denial source checkout, build its plugin manager once, from
the checkout's root and outside the sandbox:

```sh
tools/denial-pc plugin-manager
```

Then use `tools/denial-plugins` from that checkout instead of the installed
`denial-plugins` throughout this guide, including for the path-reading commands
above. A checkout has no kit: its plugin manager compiles with the checkout's
own Flutter tool and engine output, and reads the SDK and the built-in plugins
from the checkout as they are. No plugin-project creation/setup command is
required.

## 2. Create the package

Create an ordinary Dart package manually:

```sh
mkdir -p "$HOME/Projects/example_plugin/lib"
cd "$HOME/Projects/example_plugin"
```

Create `pubspec.yaml`:

```yaml
name: example_plugin
description: An example Denial action plugin.
publish_to: none
version: 0.0.0
environment:
  sdk: ^3.13.0
  flutter: 3.50.3
dependencies:
  flutter:
    sdk: flutter
  denial_sdk: '0.0.0'
  denial_flutter_sdk: '0.0.0'
```

These are the current SDK source versions and Flutter/Dart requirements, not
invented publication versions. Check both SDK `pubspec.yaml` files under
`$DENIAL_PLUGIN_RUNTIME/packages` when targeting a different Denial build.
Version `0.0.0` is source metadata, not a stable SDK compatibility guarantee.
The manager also checks the installed source, engine, and native compatibility.
Use an explicitly defined supported SDK range when API versioning is established;
do not replace constraints with `any` to hide an incompatibility.

Give your package a unique name. Declare ordinary library and plugin dependencies
in `dependencies` too. A dependency hosted in another Git repository uses Pub's
normal `git` descriptor. Development dependencies do not contribute plugins to
the installed composition.

## 3. Point the project at the installed SDK

Print the SDK source directory:

```sh
printf '%s\n' "$DENIAL_PLUGIN_RUNTIME/packages"
```

Create `pubspec_overrides.yaml` beside `pubspec.yaml`. Replace `/ABSOLUTE/RUNTIME`
with the actual value of `DENIAL_PLUGIN_RUNTIME` from step 1:

```yaml
dependency_overrides:
  denial_sdk:
    path: /ABSOLUTE/RUNTIME/packages/denial_sdk
  denial_flutter_sdk:
    path: /ABSOLUTE/RUNTIME/packages/denial_flutter_sdk
```

Use absolute paths. YAML does not expand shell variables such as
`$DENIAL_PLUGIN_RUNTIME`. The Flutter SDK's relative dependency on the generated
protocol package is already satisfied within the prepared kit.

Add these entries to `.gitignore`:

```gitignore
.dart_tool/
build/
.flutter-plugins*
pubspec_overrides.yaml
.vscode/settings.json
```

The overrides are local authoring configuration. Commit the SDK constraints in
`pubspec.yaml`, and keep the machine-specific paths out of Git. When someone
installs the plugin, Plugin Manager supplies its own installed SDK pair before
Pub resolution and separately checks the declared constraints. It does not need
your override file or a hosted copy of either Denial SDK.

Pub documents [dependency overrides and local override files](https://dart.dev/tools/pub/dependencies#dependency-overrides).
Plain Pub commands in a fresh clone need this local setup; the SDK dependencies
in the committed manifest are supplied by Denial, not downloaded from pub.dev.

## 4. Configure the editor manually

For VSCodium/VS Code with the Dart and Flutter extensions, print the tool paths:

```sh
printf '%s\n' "$DENIAL_PLUGIN_FLUTTER_ROOT" "$DENIAL_PLUGIN_DART_ROOT"
```

Create `.vscode/settings.json` in the plugin project. Replace
`/ABSOLUTE/FLUTTER` and `/ABSOLUTE/DART` with the printed paths:

```json
{
  "dart.flutterSdkPath": "/ABSOLUTE/FLUTTER",
  "dart.sdkPath": "/ABSOLUTE/DART"
}
```

For another editor, select those same Flutter and Dart SDK directories in its
language-server settings. The Dart SDK is the one Denial installs;
the Flutter path is Denial's prepared compiler kit with its generated `dart:ui`
declarations. An unrelated system Flutter installation can report missing Denial APIs.
Reload the editor's analysis server after changing SDK paths.

After upgrading Denial, run `prepare` again, read the new paths, and update your
local overrides and editor settings. Prepared kit directories are keyed by
identity; an old path does not automatically follow the installed release.

## 5. Write and check a contribution

Mark each contribution library with `@Plugin()`. Implement a public contract and
annotate the implementation with `@Provides(ContractType)`. For example, an action
contribution belongs in `lib/example_plugin.dart`:

```dart
@Plugin()
library;

import 'package:denial_sdk/composition.dart';
import 'package:denial_flutter_sdk/actions.dart';
import 'package:flutter/widgets.dart';

@Provides(ShellAction)
final class OpenPowerPreferences implements ShellAction {
  const OpenPowerPreferences();

  @override
  String get id => 'example_plugin.openPowerPreferences';
  @override
  String get provider => 'Example plugin';
  @override
  String label(BuildContext context) => 'Open power preferences';
  @override
  String description(BuildContext context) => 'Show power settings';
  @override
  void invoke(ShellActionContext context) {
    context.services.openPowerSettings();
  }
}
```

The manager analyzes annotations and resolved Dart types; it does not execute
plugin code to discover contributions. Use public, concrete, non-generic provider
classes with public unnamed constructors. Constructor parameters can request
other contracts, nullable optional providers, or ordered `List<Contract>`
collections. Missing providers, dependency cycles, and exclusive-provider
ambiguities are rejected before compilation.

For quick compatibility feedback in Plugins, add advisory metadata to the same
Pub manifest:

```yaml
denial_plugin:
  schema: 1
  name: Example plugin
  provides:
    - contract: package:denial_flutter_sdk/actions.dart#ShellAction
      count: 1
```

Use fully qualified library/type identities and keep claims consistent with the
actual contributions. This metadata does not replace Pub dependencies or typed
analysis. See [the manifest contract](PLUGIN_MANAGER.md#16-selection-preflight-and-error-presentation-2026-09-28)
for declaring required contracts and contribution counts.

From the plugin project directory, resolve dependencies, format, and analyze:

```sh
"$DENIAL_PLUGIN_FLUTTER" pub get
"$DENIAL_PLUGIN_DART" format lib
"$DENIAL_PLUGIN_DART" analyze lib
```

Use the Dart analyzer for the plugin directory. The curated release kit omits
Flutter's own `dev/` projects, which the `flutter analyze` command tries to scan.
`dart analyze lib` uses the resolved package configuration and the kit's matching
Flutter and `dart:ui` declarations.

If you add pure Dart tests, declare `test` in `dev_dependencies`, resolve again,
and run them with `"$DENIAL_PLUGIN_DART" test`. Tests that import Flutter widgets
or `dart:ui` need the separate Flutter development-engine workflow. Do not invoke
`flutter test` or prepare a debug engine for the routine release workflow.

A contribution is rendered or invoked by a compatible consumer in the selected
composition. The action example needs a shell that hosts `ShellAction` providers;
the reference desktop does so. Defining a provider does not launch a standalone
Flutter application. For a desktop surface use `ShellSurface` as described below.
Continue with [local installation and Apply](#install-a-local-plugin-and-apply-edits)
to compile the contribution into your desktop.

## Integrate functionality through contracts

Use public interfaces from `denial_sdk`, `denial_flutter_sdk`, or a plugin's API
package. Obtain native-backed operations through supplied services; do not import
private shell controllers or duplicate native resource ownership inside a plugin.
Use the shared theme/material/input APIs for shell UI, and dispose subscriptions,
controllers, and other resources through their ordinary widget or owner lifecycle.
Annotations do not arrange cleanup.

### Declare your own position and visibility

Contribute `ShellSurface` from `package:denial_flutter_sdk/surfaces.dart`. The
reference desktop accepts `List<ShellSurface>`; it has no panel slot or clock
special case. Each contribution has a unique stable `id`, a `layer`, a
`place(environment)` method, and a widget `build(context, surface: ...)` method.
For example (inside a `@Plugin()` library, with the usual SDK/Flutter imports):

```dart
@Provides(ShellSurface)
final class MyDesktopWidget implements ShellSurface {
  const MyDesktopWidget();
  String get id => 'my_plugin.desktop_widget';
  ShellSurfaceLayer get layer => ShellSurfaceLayer.desktop;

  ShellSurfacePlacement? place(ShellSurfaceEnvironment env) {
    if (!env.isMainOutput) return null;
    return ShellSurfacePlacement(
      bounds: Rect.fromLTWH(env.workArea.left + 24,
          env.workArea.top + 24, 240, 120),
      visible: !env.locked && !env.wallpaperSelectorVisible,
      occupiesDesktop: true,
    );
  }

  Widget build(BuildContext context, {required ShellSurfaceContext surface}) =>
      const Center(child: Text('My desktop widget'));
}
```

Add `package:denial_flutter_sdk/surfaces.dart#ShellSurface` to advisory `provides`.
Bounds are arbitrary logical rectangles in the Flutter scene, not output-local
coordinates. Use `env.output.logicalRect` for an edge-attached surface or
`env.workArea` to avoid native reserved space. `ShellSurfacePlacement.edgeBounds`
is an optional helper. The host clips each instance to its output; a plugin
can build multiple internal widgets or contribute multiple surfaces. Layer order
is `desktop` (behind windows/previews), `desktopControls` (above the overview
barrier, below application windows), then `aboveWindows`. Security and platform
session overlays always remain above these layers. Within a layer, contribution
order determines painting order; overlapping declarations are not auto-packed.

`place` receives current output geometry, work area, main/default-output selection,
active workspace, fullscreen, overview, show-desktop, wallpaper-selector, lock,
and settings facts. It must be pure. Choose your own output and hide/show policy:
fullscreen is a fact, not a command to hide. Return `null` to opt out of an output
(disposes that instance); return `visible: false` to retain it through a temporary
hide. `occupiesDesktop: true` keeps minimized desktop previews out of its visible
bounds; it does not change native maximized window geometry.

Widgets rebuild with `surface.environment`; `surface.events` broadcasts subsequent
environments asynchronously for timers and side effects. Subscribe once during
widget initialization, use the snapshot for initial state, and cancel on disposal.
The stream belongs to the surface/output instance and closes when it is removed.
Events are distinct environment snapshots: unrelated host rebuilds do not emit
updates. Output values are compared rather than native snapshot identities.
`surface.services` exposes the host's public operations.

The SDK retains temporarily hidden surface state, suppresses input, focus and
semantics immediately, then stops painting/ticking after the fade. Use
`ShellSurfacePresentation.visibleOf(context)` to dismiss owned overlays. Ordinary
surfaces receive the SDK fade. Glass surfaces declare
`fade: ShellSurfaceFade.custom` in their placement and pass
`ShellSurfacePresentation.opacityOf(context)` to `ShellBackdropBlur.opacity` with
`separateChild: true`. This fades glass and foreground separately, preserving the
backdrop. Do not add a second whole-surface fade.

### Authoring, hosting, and temporary popups

Keep plugin imports focused: `surfaces.dart` exposes the contribution contract,
placement/context models, fade presentation, and the types used in their signatures.
`ShellSurface` and `ShellWorkArea` keep their canonical contract identities in that
library, including for manifests. No host widgets are re-exported there.

Root shell authors additionally import `surface_hosting.dart`. Call
`resolveShellSurfaces` once with the selected contributions and output environments,
then feed its immutable entries to `ShellSurfacePlane` for each scene layer. The
host owns retained state, event delivery, clipping and input suppression. Plugins
do not instantiate that lifecycle themselves.

For short-lived menus/dialogs, use `popups.dart`: `ShellPopupHost`,
`shellPopupControllerProvider` and `ShellPopupHandle` manage dismissal, focus and
input lifetimes. They create temporary UI instances, not plugin contributions.
`rendering.dart` contains native-window rendering primitives; `ShellOverlayHost`
from `shell.dart` supplies Flutter's root Overlay. These APIs have separate roles.
Do not add a new host slot for each new desktop widget: contribute a `ShellSurface`.
The specialized `ShellLauncher` remains a launcher-content contract, not a generic
placement API for new UI.

### Reserve space for native windows

Widget placement and native work areas are separate. A plugin needing reserved
space also contributes `ShellWorkArea` and implements
`reserve(ShellLayoutSettings) -> ShellWorkAreaReservation?`. Declare its edge,
total reserved thickness (including any desired window gap), and output names;
return null for no reservation. Hidden edges, nonpositive/invalid thicknesses
are rejected, and output-name lists are copied into immutable storage. Empty
output names use native configured defaults.
Add `package:denial_flutter_sdk/surfaces.dart#ShellWorkArea` to advisory `provides`.

`ShellWorkArea` is a collection: any number of plugins may reserve, each one
edge on its outputs, so a top bar and a dock reserve side by side. Where
reservations meet on one edge of one output, the thickest counts, measured from
the output edge; each plugin paints its own surface and does not move for
another. Edges nobody reserves keep the maximize padding. The reference desktop
applies the reservations through the SDK; it does not decide a surface's painted
rectangle.

For window UI, subscribe to `services.windows(monitorId)` and use
`activateWindow(id)`, `buildApplicationIcon(context, appId)`, and
`buildWindowPreview(context, id)`. A preview fits live client textures into its
constraints without resizing the client or forwarding pointer input. Overlay a
title and your own activation control in the plugin. Missing textures and local
in-bundle Flutter applications use an icon fallback; do not instantiate another
copy of the application's widget tree. The reference desktop keeps current
workspace and minimized surfaces presentation-visible. Custom shells must also
publish visibility for any native surfaces they show.

A window minimizes into its button, and comes back out of it, when the plugin
wraps that button in `ShellMinimizeTarget(windowIds: ids, child: ...)`. The
button is measured when a window goes or comes back, so it may move, resize or
animate freely and costs nothing meanwhile. A plugin that paints its buttons
itself calls `services.addMinimizeTarget(id, () => rect)` instead, with a
rectangle in the scene's coordinates, and calls the returned release once the
button is gone. Users who keep minimized windows on the desktop see them go into
the button and then appear on the desktop; those come back from there.

`moveWindowToWorkspace(id, workspaceId: n)` sends a window to another workspace,
on its own monitor or on `monitorId`. The user stays where they are unless you
pass `follow: true`. Workspaces are numbered from 1 to the `count` of
`services.workspace(monitorId)`; while `services.workspacesEnabled` is false the
call does nothing. A minimized window is restored on the workspace it goes to.

For a temporary preview hover effect, call
`services.emphasizeWindow(windowId, monitorId: monitorId)`
and retain its returned release callback. The reference desktop fades other
application windows and their popups on that monitor's current workspace,
leaving the target and other monitors/workspaces at their normal opacity.
Windows pinned to all workspaces participate on their own monitor. Pass the
hosting panel's monitor, not a workspace inferred from a minimized preview.
Its window surface and shadow fade separately so glass keeps its backdrop.
Call the callback on hover exit, popup dismissal, activation and owner disposal;
it is idempotent and cannot cancel a newer owner's request. Keep any hover delay
in the plugin. Emphasis does not focus, raise or unminimize a window. The host
clears it on target closure, activation, workspace/overview changes, Show Desktop,
window switching and locking. Reduced motion and animation scaling are respected.

Window enumeration is not a creation-order guarantee. Retain session-local
ordering in the plugin when focus changes should not reorder controls. Use
`services.applications` for launchable catalog entries, and persist their opaque
`id` when pinning an application. `appId` selects its icon; `windowAppIds` contains
host-provided aliases for matching running windows. Prefer exact app IDs over
aliases and avoid guessing when multiple entries match. Launch a saved entry
with `launchApplication(id, monitorId: ...)`, checking the returned success flag.
An entry may disappear after uninstalling its app; retain enough display metadata
to let the user remove a stale pin. Keep plugin preferences and ordering in the
plugin, and never persist or execute desktop command lines yourself.

Use
`monitorBounds(monitorId)` to constrain overlays to their output rather than the
whole multi-monitor scene. Register interactive overlay bounds with
`ShellInputRegion`. The shared tray accepts an optional `foregroundColor` for
its attention indicator; application-supplied icon colors remain intact.
Subscribe to `trayItemIds` and pass an ordered `itemIds` subset to
`buildSystemTray` when splitting tray icons between inline and overflow areas.
Omitting the subset renders all items; removed IDs are ignored. Keep activation
and context menus in the shared renderer rather than duplicating native handling.

`toggleDesktop()` and `desktopVisible` expose the reference desktop's temporary
reveal mode. It suppresses application painting and input across outputs while
retaining window geometry, stacking, and minimized state. Selecting/launching an
app, switching workspace, or opening overview/window switching exits the mode.
This is presentation state, not a native minimize command; custom desktop scenes
must consume the corresponding presentation and SDK input state too.

If an existing contract cannot express the feature, define a public interface
with `@ExtensionPoint` in an appropriate API package. Choose its cardinality:
`exactlyOne`, `zeroOrOne`, or `zeroOrMore`. Consumers request the interface through
constructor injection, and implementations declare `@Provides` with that type.
The consumer still needs to render or invoke its injected contributions; defining
an interface alone does not integrate behavior into a shell.

Provider selection and constructor wiring happen at build time. The result is one
compiled Flutter shell. Do not introduce runtime plugin scanning, reflection,
dynamic Dart modules, or a registry that decides which plugins to enable.
Ordinary dispatch to already selected handlers is fine.

## Pick ink by what lies behind your surface

A bar, a panel or a small handle can sample what Denial composites behind
it, windows and wallpaper included, a few times a second, with or without
glass. Wrap the surface's content in `BackdropSampler` (from
`package:denial_flutter_sdk/rendering.dart`), inside its
`ShellBackdropBlur` when it has one:

```dart
ShellBackdropBlur(
  child: BackdropSampler(
    columns: 8, // the bar's parts each get their own cells
    builder: (context, sample, child) {
      final ink = sample?.inkFor(current: _ink) ?? theme.textPrimary;
      _ink = ink;
      return MyBarContent(ink: ink);
    },
  ),
)
```

What counts as behind is everything Denial draws below the topmost shell
content inside the sampler's rectangle, which it takes for your surface.
Keep the rectangle on your surface: shell content above it that covers the
whole rectangle is taken for the surface instead.

A `BackdropSample` is a grid of `BackdropCell`s (linear-light colour and
coverage). It answers for the whole area or a part of it, given as a
fraction of the sampler: `luminance()`, `luminanceRange()`, `busyness()`
(how far its darkest and brightest cells are apart, for a firmer backing over
a busy picture), `mean()` (its colour, for an accent that suits it), and
`inkFor()`, which picks the one of two inks with the better contrast against
the worst cell and, given the current ink, keeps it until the other is
clearly better, so text over a video does not flicker.

The sample is null until the first one arrives and has no covered cell where
nothing lies under the sampler, or where Denial renders with GLES: then build
from the theme. A sample costs two redraws of the sampler's rectangle and one
small GPU dispatch on a frame Denial draws anyway. Surfaces that do not ask
pay nothing. Keep the
interval at the default 250 ms unless the ink must follow faster; 100 ms is
the floor.

## Animate without per-frame GPU allocations

A partly transparent `Opacity`, `FadeTransition` or `AnimatedOpacity` usually
renders its subtree into an offscreen layer. Denial reuses that layer while it
slides or changes size slightly, but a layer that keeps growing allocates new
GPU memory at each larger size, about 36 bytes per pixel, or 18 MB for a
640×800 panel. See
[the known issue](KNOWN_ISSUES.md#growing-animated-layers-allocate-gpu-memory)
for the details.

- **Fading in place or sliding is fine.** `Transform.translate` keeps the size,
  and an opacity of exactly 0 or 1 creates no layer.
- **To fade and scale, use `ShellFadeScale`** from
  `package:denial_flutter_sdk/rendering.dart` instead of combining `Opacity` or
  `FadeTransition` with `Transform.scale`, `ScaleTransition` or `AnimatedScale`.
  It renders the content once at its own size and scales the finished image,
  so one layer serves the whole animation:

  ```dart
  AnimatedBuilder(
    animation: reveal,
    child: const MyPanelContent(),
    builder: (context, child) => ShellFadeScale(
      opacity: reveal.value,
      scale: 0.95 + 0.05 * reveal.value,
      child: child!,
    ),
  );
  ```

- **When layout changes the size, fade the paint.** For content in a resizing
  rectangle or a growing clip, multiply the alpha of its colors instead of
  wrapping it in `Opacity`:

  ```dart
  DecoratedBox(
    decoration: BoxDecoration(
      color: colors.surfaceContainer.withValues(alpha: 0.42 * t),
      border: Border.all(
        color: colors.hairline.withValues(alpha: colors.hairline.a * t),
      ),
    ),
  );
  ```

- **Keep glass out of fades and `ShellFadeScale`.** Inside such a layer,
  `ShellBackdropBlur`, other backdrop filters and window surfaces sample the
  layer instead of the scene behind it. A plain `Transform.scale` or
  translation keeps them live; fade those leaves individually.

## Start a program

Start anything that opens a window through the compositor, not with
`Process.start`:

```dart
import 'package:denial_flutter_sdk/state.dart';

ref.read(denialBridgeProvider).launchApplication(['gnome-network-displays']);
```

The program then gets the environment an application started from the launcher
gets: the Wayland and X11 displays, the cursor size and the variables the user
set for applications. It outlives the plugin. The call returns false when the
command could not be sent; a program that does not exist is reported in
Denial's log. For an application in the catalog use
`services.launchApplication(id)`, described above.

The shell runs inside the compositor, so `Process.start` hands a program the
compositor's own environment, which names no display. Keep it for helpers that
open no window and whose output the plugin reads.

## Access lower-level platform capabilities

The SDK is the only Denial platform API. Do not depend on `denial_dart_shell`,
import another package's `lib/src`, or copy its bridge/controllers into a plugin.
Planning rejects private SDK imports and old runtime dependencies for every
plugin, including first-party packages. Public `state.dart`, `platform.dart`,
`models.dart`, `rendering.dart`, `input.dart` and `system_services.dart` expose the
same capabilities used by the stock UI.

For example, inside an SDK-bootstrapped `ConsumerWidget`, read
`ref.watch(shellControllerProvider)` for the current window snapshot, use
`ref.read(shellControllerProvider.notifier).closeWindow(window)` for semantic
close, and obtain `ref.read(denialBridgeProvider)` for native operations such as
`configureWindow`, `moveWindowToWorkspace` and output configuration. Use the
shared bridge/provider; creating another embedded bridge would replace native
channel handlers. Import providers from `state.dart` and typed models from
`models.dart`. Configuration and system-service providers preserve their existing
subscription/disposal lifetimes.

Reading `denialBridgeProvider` connects native reply channels immediately.
Display/settings/shortcut providers do not require `shellControllerProvider`.
Window consumers can subscribe to `windowSnapshots`, `windowsChanged` and
`windowActivations`; retain and cancel subscriptions with their owner.
`bridge.start` remains available for callback compatibility.

`ShellState` carries native snapshots, focus and authoritative security state.
Root plugins own their gestures, overlays, keyboard and transition policies;
reference profile/geometry types are internal to `denial_desktop`. Window hosting
widgets accept `contentPadding` for shell-specific in-bundle application insets.
Audio/brightness/screenshot command sends return `void`; native reads and event
streams supply their responses.

Public namespaces use explicit export lists. Import `service_backends.dart` for
backend construction/injection contracts, `lifecycle.dart` for plugin-owned
notifier guards and deferred event dispatch, `workers.dart` for reusable
background isolates and `linux_telemetry.dart` for the GPU sysfs readers they
can run. Raw native codecs and channel definitions live in
`wire.dart`; ordinary operations remain on `platform.dart`'s shared typed bridge.
Implementation reducers, protocol parsers and test helpers are not plugin APIs.

A small component should use its supplied `ShellServices` when possible. A root
plugin implements `ShellApplication` and composes the SDK primitives directly.
It is responsible for its chosen layouts, window decorations, transient UI and
lock presentation. Native authentication/resource ownership remain enforced by
the compositor. See [custom shells](CUSTOM_SHELLS.md) for input, visibility,
lock-frame and lifetime responsibilities. Bootstrap mounts no hidden default UI.

`services.dart` also exposes focused window, application, desktop, workspace,
telemetry, audio, connectivity, media, presentation and tray interfaces. Accept
the smallest capability in your feature constructors/helpers, such as
`ShellWindowServices` for previews
or `ShellMediaServices` for playback controls. The supplied `ShellServices` bundle
implements all of them, so existing plugin calls remain valid.

`ShellAudioServices` supplies output volume, whether an audio service has
reported it (`volumeAvailable`; show the volume as unavailable until then),
begin/change/commit interactions, and muting;
`ShellConnectivityServices` supplies the connected Wi-Fi network and its current
signal strength. `controls.dart` exposes the shared themed `RangeBar`,
`VerticalRangeBar` and `WifiStatusIcon` for consistent desktop/mobile controls.

`rendering.dart` exposes live window surfaces and the native window-plane layer;
`input.dart` exposes input regions, coordinate transforms and visibility layout.
These are low-level APIs: keep published client geometry synchronized with the
painted surfaces. `wire.dart` supplies protocol codecs when working on platform
integration; ordinary UI should prefer typed bridge/controller operations. Use a
prefix for raw wire types because they differ from application models.

SDK assets use `packages/denial_flutter_sdk/...` keys. They are included through
Pub dependencies, so plugins and standalone clients need no runtime asset copies.
New plugin-owned assets belong in that plugin's manifest and package namespace.
For low-level analysis use `tools/denial-pc plugin-check`: upstream Flutter's cached
`dart:ui` declarations do not contain Denial's native window-plane API.

## Control sound and microphones

`state.dart` has one provider each for what plays, the outputs and the
microphones:

```dart
final apps = ref.watch(appAudioProvider).streams;
final controller = ref.read(appAudioProvider.notifier);
controller.setMuted(apps.first.id, true); // keeps its level
controller.sendTo(apps.first.id, ref.read(audioDevicesProvider).devices.last);

final microphones = ref.watch(microphonesProvider);
final recording = microphones?.recordings.map((app) => app.name);
ref.read(microphonesProvider.notifier).setMuted(true);
```

`AppAudioStream.appId` is the app id of the window the sound comes from, so it
matches `DenialWindow.appId` and `buildApplicationIcon` takes it. It is what the
app calls itself when it has no window. Call `appAudioProvider.notifier.refresh`
before the first use: the list is empty until something asks for it.

## Control media players

`ShellMediaServices.mediaPlayers` lists every player. Pass one's `serviceName` to
`choosePlayer` and the shell's media controls follow it for as long as it runs;
null goes back to the player that plays. `seek` moves within the current track
when the player allows it:

```dart
final media = ref.read(services.mediaCommands);
await media.choosePlayer(player.serviceName);
await media.seek(const Duration(minutes: 1));
```

## Show windows that want attention

`wantsAttention` is true after an app asked for the user while another window
had the focus, until its window is focused:

- `ApplicationWindow.wantsAttention`, for each window a taskbar or dock shows
  (`ShellServices.windows`).
- `WorkspaceStatus.wantsAttention`, the workspaces of a monitor with such a
  window (`ShellServices.workspace`). The window list has only the active
  workspace's.
- `DenialWindow.wantsAttention`, in the scene.

```dart
final windows = ref.watch(services.windows(monitorId));
final asking = windows.any((window) => window.wantsAttention && !window.active);
```

An app asks through `xdg-activation-v1` on Wayland, or through its window's
urgency hint or an activation request on X11. One that does neither never wants
attention, whatever it does in its own window.

## Add to the dashboard, quick settings, status bar, search and lock screen

Each of these takes any number of contributions, and the reference desktop shows
them all:

| Contract | Library | What it adds |
|---|---|---|
| `ShellDashboardCard` | `dashboard.dart` | A card in the desktop's dashboard |
| `ShellQuickTile` | `dashboard.dart` | A tile in the phone's quick settings |
| `ShellStatusMark` | `status_bar.dart` | A mark in the phone's status bar, for a state the user left on |
| `ShellLauncherSource` | `launcher.dart` | Results in the launcher's search |
| `ShellLockWidget` | `lock_screen.dart` | A widget on the lock screen |

Anyone can read the lock screen: show nothing private there. A status mark
shows there too unless its state says `private`.

### Open a panel from a quick settings tile

A tile whose class also implements `ShellQuickTilePanel` opens a panel of its
own on a long press. The shell draws the panel around the content, with the
title on top, moves and closes it as its own panels and scrolls it when it is
too tall. Declare only `ShellQuickTile` in `@Provides` and in `pubspec.yaml`.

```dart
@Provides(ShellQuickTile)
final class VpnTile implements ShellQuickTile, ShellQuickTilePanel {
  const VpnTile();

  @override
  String get id => 'example_plugin.vpn';
  @override
  QuickTileState? watch(BuildContext context, WidgetRef ref) => QuickTileState(
    icon: Icons.vpn_lock_rounded,
    title: 'VPN',
    active: ref.watch(vpnProvider).connected,
  );
  @override
  void activate(WidgetRef ref) => ref.read(vpnProvider.notifier).toggle();

  @override
  String panelTitle(BuildContext context) => 'VPN';
  @override
  Widget buildPanel(BuildContext context, {required VoidCallback close}) =>
      ExitNodeList(onChosen: close);
}
```

The content is as wide as the panel and as tall as it wants, so it brings no
vertical scroll view of its own. Without `ShellQuickTilePanel` a long press on
the tile does nothing. The shade, and the panel with it, also opens over the
lock screen.

## Offer options in Settings

Declare each option once, list it on a `ShellSettingsPage`, and watch it where it
is used. Settings draws the page under Plugins and saves the values in Denial's
settings document.

```dart
const showSeconds = SwitchOption('example_plugin.showSeconds');

@Provides(ShellSettingsPage)
final class ExampleSettings implements ShellSettingsPage {
  const ExampleSettings();

  @override
  String get id => 'example_plugin.settings';
  @override
  String title(BuildContext context) => 'Example';
  @override
  List<SettingsRow> rows(BuildContext context) => const [
    SettingsRow(showSeconds, label: 'Show seconds'),
  ];
}

// In a ConsumerWidget:
final seconds = showSeconds.watch(ref);
```

`SliderOption`, `ChoiceOption` and `TextOption` work the same way. All of them
are in `plugin_settings.dart`.

`ColorOption` is a color the user picks on a wheel, or black, or white. Until they
do its value is null and the plugin uses a color of its own, which the row names:

```dart
const tint = ColorOption('example_plugin.tint');

SettingsRow(tint, label: 'Color', noColor: 'Accent color')

// In a ConsumerWidget:
final color = tint.watch(ref) ?? context.shellTheme.accent;
```

`SettingsSubpage` is a row that opens a page of its own, for options that belong
together. Give it an `on` when they are about something that can be turned off:
that switch comes first on the page, and the others show while it is on.

```dart
SettingsSubpage(
  'example_plugin.seconds',
  label: 'Seconds',
  on: showSeconds,
  rows: [SettingsRow(smallSeconds, label: 'Small')],
)
```

## Choose where new windows open

`ShellWindowRules` in `window_rules.dart` gives the compositor rules it applies
as a window opens:

```dart
@Provides(ShellWindowRules)
final class ExampleRules implements ShellWindowRules {
  const ExampleRules();

  @override
  List<WindowRule> watch(WidgetRef ref) => const [
    WindowRule(appId: 'mpv', floating: true, size: Size(960, 540)),
    WindowRule(appId: 'discord', output: 'DP-2', workspace: 3, follow: false),
  ];
}
```

The first rule that matches counts. Phones ignore them.

## Take files dragged from an application

Put an `ApplicationDropTarget` from `drops.dart` in a surface that takes input:

```dart
ApplicationDropTarget(
  mimeTypes: const ['text/uri-list'],
  onDrop: (drop) => open(drop.uris),
  builder: (context, hovered) => Shelf(highlighted: hovered),
)
```

The application keeps what it dragged. Drags from X11 applications and drags by
touch do not reach the shell.

## Place and drag windows

A shell says where a window belongs and the compositor turns that into pixels.
It never computes a client's rectangle itself: the frame, the window's size
limits, the layout and the work area are applied in one place, and the same
call works for every window, whoever draws it.

```dart
final bridge = ref.read(denialBridgeProvider);

// The left half of the window's own work area.
final result = await bridge.placeWindow(
  window,
  const DenialWindowPlace.area(Rect.fromLTWH(0, 0, 0.5, 1)),
);
if (!result.refused) {
  // result.frame is the outer rectangle, result.contentRect the client's.
}
```

`DenialWindowPlace` is one of four rules:

| Place | Meaning |
|---|---|
| `free(frame)` | The outer frame at a rectangle in scene coordinates. |
| `area(share, monitorId:)` | A share of an output's work area, in fractions of it. `maximized()` is the whole of it. Shares that touch in fractions touch in pixels, and the share is resolved again when the work area changes. |
| `fullscreen(monitorId:)` | The whole output. |
| `restore()` | Back to the last free place. |

Every call is answered once, under its own request: `applied` when the window
is exactly where the place says, `adjusted` when its size limits or its layout
decided otherwise (the answer carries the rectangle it got), `refused` when
nothing changed. Use the answer instead of comparing later snapshots with what
you asked for.

`resolveWindowPlace` takes the same arguments, changes nothing and answers
with the rectangle the place would give. A snap preview is that rectangle,
drawn while the user still holds the window; letting go sends the same place
through `placeWindow`.

To let the user drag a window by something the shell draws (a title bar, a
resize handle), hand the press to the compositor:

```dart
Listener(
  onPointerDown: (event) {
    final mouse = event.kind == PointerDeviceKind.mouse;
    if (!mouse || event.buttons == kPrimaryButton) {
      bridge.beginWindowMove(window);
    }
  },
  child: titleBar,
)
```

`beginWindowMove` and `beginWindowResize(window, edge)` take over the press
the shell holds: the primary mouse button, or else its latest touch. The
compositor moves the window with the pointer or the finger, applies the
layout's own rules (a tile is dragged as a tile), reports each step through
`windowEvents` and ends the drag when the button is released or the finger
lifts. The shell receives the button's release; a touch it sees cancelled the
moment the drag begins, so no tap or long press follows. Do not also move the
window from Dart during the drag.

A shell that draws window frames declares them once, when it starts:

```dart
bridge.configureWindowFrame(
  const DenialWindowFrameMargins(left: 1, top: 34, right: 1, bottom: 1),
  maximized: const DenialWindowFrameMargins(top: 34),
);
```

The margins are what the shell draws around a decorated window's content, in
logical pixels per side. The compositor subtracts them wherever it turns a
frame into content, so maximize, tiling, pet holds and every place agree with
the frame on screen. Without `maximized`, a maximized window keeps its frame
only where the layout draws one. A declaration lasts as long as the shell that
made it.

## Draw window frames

A plugin that provides `ShellWindowFrame` draws the frame of every decorated
window on the reference desktop: title bar, borders and their controls. The
desktop declares the plugin's margins to the compositor, puts the window's
content in the hole they leave and gives the margins to the shell's input, so
the plugin only draws and reacts.

```dart
@Provides(ShellWindowFrame)
final class TitledFrame implements ShellWindowFrame {
  const TitledFrame();

  @override
  DenialWindowFrameMargins get margins =>
      const DenialWindowFrameMargins(left: 1, top: 32, right: 1, bottom: 1);

  @override
  DenialWindowFrameMargins? get maximizedMargins =>
      const DenialWindowFrameMargins(top: 32);

  @override
  Widget build(BuildContext context, {required ShellWindowFrameContext frame}) =>
      TitleBar(frame: frame);
}
```

Declare it in `pubspec.yaml` as
`package:denial_flutter_sdk/window_frames.dart#ShellWindowFrame`. One frame
plugin can be selected at a time; without one the desktop draws its own border.

- `build` returns one widget laid out over the content and its margins
  together. It is painted under the content, so paint only on the margins: a
  translucent window shows whatever lies under it.
- `frame.window` is the window, `frame.active` and `frame.maximized` its state,
  `frame.margins` the margins in effect and `frame.services` the host services,
  such as `buildApplicationIcon`.
- The frame acts with the bridge's own calls and keeps no window state:
  `beginWindowMove` and `beginWindowResize` from a primary mouse press or a
  touch,
  `placeWindow` with `DenialWindowPlace.maximized()` or `.restore()`,
  `minimizeWindow`, `closeWindow`. The desktop redraws from what the
  compositor did.
- Pointers reach the frame only on its margins. In the overview, the window
  switcher and while a window minimizes or closes, `frame.interactive` is false
  and it receives none.
- `reach` asks for presses on a band outside the frame, per side, for resize
  handles wider than a thin border. `buildReach` returns what takes them: a
  widget laid out over the frame and the band together, hit only on the band,
  that paints nothing. The band lies under its window and over whatever is
  beside it; a maximized window has none, and `frame.reach` says what is in
  effect. Return zero margins from `reach` to have no band.
- Margins are read once when the shell starts and must not change afterwards.
  Corners are square: the content is not clipped to a rounded frame.

`denial_window_frames` in the plugin collection is a complete example.

## Change how the shell looks

The shell asks a theme engine how some of its parts look and move, so a plugin
can restyle them without replacing the shell. `theme_engine.dart` has the three
things involved:

- A **part** is something named in the shell that Denial has its own version of.
  Some are pieces, which are drawn. `ShellPieces` lists them: `appIcon`,
  `mediaSeekBar`, `levelOverlay` (volume and brightness), `battery`,
  `lockClock` and `topOverlay`. Others are motions. `ShellMotions` lists them: `apps`, `unlock`
  and `homeArrival`.
- A **component** is another version of one part, under a name the user can
  pick.
- The **theme engine** decides which version each part gets. One can be selected
  at a time.

Mix (`denial_mix`) is the engine Denial comes with. It lists the components for
each part on its page in Settings. Most plugins only add components to it.

### Add a component

```dart
@Provides(ShellComponent)
final class DimSeekBar implements ShellComponent {
  const DimSeekBar();

  @override
  String get id => 'example_plugin.dim';

  @override
  String name(BuildContext context) => 'Dim';

  @override
  ShellChange get change => ShellPieces.mediaSeekBar.draw(_build);

  Widget _build(
    BuildContext context,
    ShellPieceContext<MediaSeekBarFacts> piece,
  ) => Opacity(
    opacity: piece.facts.playing ? 1 : 0.5,
    child: piece.original,
  );
}
```

Declare it in `pubspec.yaml` as
`package:denial_flutter_sdk/theme_engine.dart#ShellComponent`. One package may
provide as many as it likes.

- `piece.facts` is what to show. The builder runs again when it changes.
- `piece.original` is Denial's drawing. Put it inside something to add to it, or
  leave it out to replace it.
- The shell keeps the input, the timing and the data: a new seek bar still seeks,
  and a new volume overlay still comes and goes on its own.
- When a drawing throws while it builds, Denial's comes back until the shell
  starts again.
- Animate only while something moves, and not when `liquidMotionReducedOf`
  says so. When `liquidMotionSubtleOf` does, move without overshoot and keep
  shapes as they are. The lock clock is also the always-on picture: use light colors, few
  lit pixels and no animation.

- `appIcon` shows many times at once, and moves and fades: draw one image that
  is made once, never layers, clips or filters. `facts.app` says whose icon it
  is, so a component can give a single application a picture of its own, and
  `AppIconImage(iconPath: ...)` shows another file the way Denial does.

`topOverlay` is what comes up at the top of a phone's or tablet's screen. Denial's
is the banner of a notification. A drawing covers the whole screen, over the
status bar, and can show anything at any time:

- `facts.statusBar` and `facts.room` are where the bar's line is and how much of
  it is free between the clock and the marks. `facts.statusBarShown` is false
  while an application fills the screen.
- The icons of waiting notifications are in that room, after the clock. Say with
  `facts.takeRoom` which part of the screen the drawing takes there, and they stay
  clear of it; say null when it takes none, and when it is disposed.
- `facts.banner` is the notification that comes in, `facts.player` the media
  player in use. Each has a `card`, Denial's own without a background, with its
  buttons and swipes, to put into a shape of your own.
- Everything else comes from the public state, such as `batteryProvider`,
  `flashlightProvider` or `screenRecordingProvider`.
- `frontCameraProvider` says where the front camera is in the screen, on a phone
  that says it ([FRONT_CAMERA.md](hardware/FRONT_CAMERA.md)), its `holeIn` which
  part of an output that takes as the phone is turned, and
  `screenCornersProvider` how round the screen's corners are
  ([SCREEN_CORNERS.md](hardware/SCREEN_CORNERS.md)).
- Put a `ShellInputRegion` around what takes touches. Everything outside it goes
  to what is below. `HitTestBehavior.translucent` lets a pull down on the status
  bar still open the shade.
- Draw nothing while there is nothing to show, and use few frames for what stays
  for long.
- The shell takes it away for the shade and the lock screen, hides a banner when
  its time is up, and moves the drawing now and then so it does not burn in.

Mix's island (`island.dart`) is an example with all of it.

`plugins/denial_mix/lib/src` has a component for each part.

### Change a motion

A motion is a class with Denial's own movement in it. Extend it and override
what should differ:

```dart
class SpinMotion extends HomeArrivalMotion {
  const SpinMotion();

  @override
  Duration get duration => const Duration(milliseconds: 700);

  @override
  ShellPose tile(HomeTile tile, double time) {
    final left = 1 - Curves.easeOutCubic.transform(time);
    return ShellPose(scale: 1 - left, turn: 3 * left);
  }
}

@Provides(ShellComponent)
final class Spin implements ShellComponent {
  const Spin();

  @override
  String get id => 'example_plugin.spin';

  @override
  String name(BuildContext context) => 'Spin';

  @override
  ShellChange get change => ShellMotions.homeArrival.change(const SpinMotion());
}
```

| Part | Class | What it decides |
| --- | --- | --- |
| `ShellMotions.apps` | `AppMotion` | The springs an app opens and closes with, where it comes from and goes to, and the card it is on the way |
| `ShellMotions.unlock` | `UnlockMotion` | How the lock screen leaves, and where what is behind it is meanwhile |
| `ShellMotions.homeArrival` | `HomeArrivalMotion` | How each icon and widget comes to its place on home after an unlock |

The methods are asked on every frame, so they only calculate: they give a place,
a size, a turn and an opacity for a moment, and keep no state. The shell does the
rest:

- It moves on a spring, or on a clock that runs from 0 to 1, and follows the
  user's animation speed.
- An app can be caught, turned round or opened again at any moment. It goes on
  from where it is, whatever path the motion takes, and always gets to the screen
  or to its place on home.
- Home takes touches as soon as the lock screen is gone. A touch ends what is
  still on its way, and locking puts everything back.
- Nothing moves on its own when the user asked for less motion.
- When a motion throws, or answers with something that cannot be drawn, Denial's
  own takes over until the shell starts again.

These motions belong to phones and tablets. A desktop keeps Denial's.

### Write a theme engine

```dart
const calm = SwitchOption('example_engine.calm', initial: true);

@Provides(ShellThemeEngine)
final class ExampleEngine extends ShellThemeEngine {
  const ExampleEngine();

  @override
  ShellLook look(Ref ref) {
    if (!ref.watch(shellSettingsProvider.select(calm.read))) {
      return ShellLook.denial;
    }
    return ShellLook(changes: [ShellPieces.battery.draw(_battery)]);
  }

  static Widget _battery(
    BuildContext context,
    ShellPieceContext<BatteryFacts> piece,
  ) => Text('${piece.facts.status.capacity ?? '?'}');
}
```

`look` runs again when something it watches changes. Parts it leaves out stay
Denial's.

Everything else is the engine's to decide: what the user can choose, where those
settings are and which plugins it works with. It can take the standard components
through a `List<ShellComponent>` in its constructor, as Mix does, declare an
extension point of its own for components only it understands, or take none.

To use another engine, turn Mix off first: Plugins refuses two at once. Mix has
nothing an outside engine lacks; its source is a complete example.

## Make an action available to shortcuts

Implement `ShellAction` as in the example above. A package can contribute multiple
actions, whether or not it provides a visual surface. The reference desktop
receives the generated action list automatically; no per-plugin Rust enum, wire
message, or Settings picker entry is needed.

Use your package name as the action ID prefix and keep IDs stable across releases.
The saved mapping contains the ID, not the class name or localized label. Labels
and descriptions can use localization from `BuildContext`; the provider name
identifies the action's source in Settings. Handlers may return `Future<void>` and
can call plugin-owned controllers or public `context.services` operations. Keep
synchronous work short and handle a nullable `context.monitorId`.

IDs must match `[a-z0-9_]+\.[A-Za-z0-9_.-]+`, be at most 256 ASCII characters,
and be unique in the composition. `native.*` is reserved. Labels and provider
names must be nonempty and at most 256 UTF-8 bytes each; descriptions may be empty
and are limited to 2048 bytes. Text cannot contain control characters. Catalogs
are limited to 256 actions and 128 KiB of JSON.

After enabling and applying the plugin, choose its action under Settings →
Shortcuts → Denial actions and assign a key or supported gesture. Declaring an
action does **not** automatically assign a shortcut or overwrite a user's mapping.
A persisted target has this form:

```json
{"type":"pluginAction","id":"example_plugin.openPowerPreferences"}
```

Disabling the provider removes its action from the available catalog and stops
its saved bindings from dispatching. The bindings remain so enabling the same ID
restores them. Do not add a fallback that invokes disabled plugin functionality.

A custom shell must host its generated action list using the SDK's `shell.dart`
`ShellActionsBinding`, supplying `ShellServices` inside Denial's platform/provider
bootstrap. Mount one catalog owner; publication replaces the complete catalog.
Do not assume an alternative shell consumes a contract merely because a plugin
provides it.

The binding publishes descriptors and routes generation-tagged calls to handlers.
Shell replacement clears old registrations and queued calls. Locked sessions
cannot dispatch plugin actions, and handlers remain subject to native service
policy. Reuse this bridge when adding actions; it does not grant new native
capabilities that the underlying services do not implement.

## Let windows hold desktop pets

Desktop pets are layer surfaces that use the `denial-pet-v1` protocol: the
user can drop one on a window's edge or corner, and the window carries it.
[The protocol](protocol/pet-v1.md) keeps every window's geometry from the
pet's client, but for roughly where a pet lands, which the speed it is
dragged at tells it from version 3. The shell decides which window holds a dragged pet, and a
plugin supplies that rule through the optional, exclusive `ShellPetHolds`
contract (`package:denial_flutter_sdk/pets.dart`).

```dart
@Provides(ShellPetHolds)
final class BottomEdgesOnly implements ShellPetHolds {
  const BottomEdgesOnly();

  @override
  DenialPetHold? holdFor(PetDrag drag) {
    if (!(drag.pet.pet?.accepts(DenialWindowHold.bottom) ?? false)) {
      return null;
    }
    for (final (index, target) in drag.targets.indexed) {
      final frame = target.frame;
      if (!target.holdsPets || frame == null) continue;
      final near = (drag.anchor.dy - frame.bottom).abs() < 24 &&
          drag.anchor.dx >= frame.left &&
          drag.anchor.dx <= frame.right;
      final point = Offset(drag.anchor.dx, frame.bottom);
      if (near && !drag.coveredBefore(index, point) && drag.onScreen(point)) {
        return DenialPetHold(
          windowId: target.window!,
          hold: DenialWindowHold.bottom,
          share: (drag.anchor.dx - frame.left) / frame.width,
        );
      }
    }
    return null;
  }
}
```

- While the user drags a pet, the desktop calls `holdFor` whenever the pet or
  the scene changes.
- `PetDrag.targets` lists what the user sees, front to back.
- Return null to leave the pet free.
- Denial drops a hold the pet does not accept, or one on a window that is
  fullscreen or maximized. It applies the last hold when the user lets go.

What a held pet casts on its window, such as a shadow, comes from the
optional, exclusive `ShellPetShadows` contract. The reference desktop asks it
for each pet stacked above its window, and draws the answer over the pet's
rectangle, under every pet the window holds, clipped to the window's visible
frame. `PetShadow.surface` is the pet's surface as drawn, to shape the
shadow from its pixels; nothing reaches the pet's client.

```dart
@Provides(ShellPetShadows)
final class SoftShadows implements ShellPetShadows {
  const SoftShadows();

  @override
  Widget? shadowFor(PetShadow shadow) => Transform.translate(
    offset: const Offset(0, 3),
    child: ImageFiltered(
      imageFilter: ImageFilter.blur(sigmaX: 6, sigmaY: 6),
      child: ColorFiltered(
        colorFilter: const ColorFilter.mode(Color(0x40000000), BlendMode.srcIn),
        child: shadow.surface,
      ),
    ),
  );
}
```

The built-in `denial_pets` plugin provides the default rule and a contact
shadow. Deselect it before selecting another provider of either. The
reference desktop draws held pets with their windows and reports their
on-screen velocity to the pet. A custom shell that hosts pets does that
itself, through `DenialBridge.holdPet` and `DenialBridge.carryPet`.

## Install a local plugin and apply edits

Look at what runs first, then add your project by its folder:

```sh
denial-plugins status
denial-plugins add "$HOME/Projects/example_plugin"
denial-plugins apply
```

`status` says in plain lines what runs, why, and the one command to run next.
`add` selects the package and `apply` builds the selection and switches the
desktop to it; nothing changes on screen before `apply`. Preserve unrelated
choices; do not reset to defaults as a setup step. In the GUI, choose Plugins →
Add plugin, expand Local development, enable Use a local development checkout,
enter the directory, and click Find plugins. Choose the package, click Add
plugin, then Apply. A surface/action needs a compatible selected consumer;
leave the reference desktop enabled when using the example above.

| Command | Does |
| --- | --- |
| `denial-plugins status` | What runs now, why, and what to do next |
| `denial-plugins list` | Plugins you can use, and which are on |
| `denial-plugins add PLUGIN` | Turn a plugin on: a name from `list`, a folder, or a Git URL |
| `denial-plugins remove PLUGIN` | Turn a plugin off |
| `denial-plugins apply` | Build your selection and switch the desktop to it |
| `denial-plugins undo` | Go back to the plugins that ran before |
| `denial-plugins off` | Use the standard desktop; your selection is kept |

Every command prints JSON instead of text with `--json`.

Apply snapshots your local source and uses the installed SDK pair, resolves
dependencies through Pub, checks constraints and typed contributions, generates
the composition, compiles a release bundle and asks Denial to replace the
shell. The command returns when the new shell has shown its first frame, or
with the reason it did not; Denial then keeps the desktop it was running.

Edit your project and run `denial-plugins apply` again. Local source edits are
captured on each apply; ordinary applying preserves resolved Git and Pub pins.
This is an AOT rebuild of the selected shell composition, not plugin hot
reload. Build failures leave the active bundle running. Native startup checks
and standard-desktop recovery protect activation; they do not prove plugin
correctness.

Plugin-only changes use live shell refresh without rebuilding or restarting Rust.
A change needing a new native capability can require an initial native update;
an older compositor reports that logout/login is needed. Follow `AGENTS.md`
for that session transition. Never overwrite a library mapped by a live process.

Plugins also applies in the background, so the window can be closed meanwhile:
`denial-plugins submit apply` returns a job ID, `status` shows its stage and
`denial-plugins job-details JOB_ID` its log.

### Changes inside the Denial checkout

Run `tools/denial-pc` and `tools/denial-plugins` outside the sandbox. After
editing Denial's SDK, runtime, or bundled plugins:

```sh
tools/denial-plugins apply
```

The checkout is read as it is on disk, so there is nothing to prepare between
edits. `tools/denial-pc plugin-manager` is needed again only after changing the
plugin manager itself (denial-apps' `libraries/denial-plugins`, built with
Settings).

Plugins built from a checkout load in that checkout's development session
across commits, edits and engine rebuilds, engine tests included. When an
engine change is too large for them, the shell does not start: Denial keeps
the desktop it was running and `tools/denial-plugins status` shows its error.
Apply again to compile against the new engine.

Editing `dart_shell/lib/main.dart` alone cannot change the generated entry
point of an active Plugin Manager composition. `tools/denial-pc refresh`
reloads its existing bundle; it does not compile checkout edits into it. Edit
canonical source, never generated workspaces or sealed candidates.

### The build kit of a package

Packages install the plugin build tools as a kit:
`/usr/lib/denial/plugin-build-kit`. `tools/stage-denial-runtime` prepares it
while staging a package, also from a checkout that itself needs none. A kit
built from the canonical local Flutter/Skia trees records **development**
provenance: their actual HEADs and SHA-256 hashes of tracked/untracked dirty
inputs, Denial's source state, release GN arguments, engine ELF
architecture/build ID/checksum, generated `dart:ui` declarations, Dart frontend
and exact release compiler input hashes. Flutter's real framework revision is
preserved; the unchanged source lock is retained only as CI/release reference
metadata. No committed checksum or source metadata is rewritten.

For a separately requested kit-only operation with an already prepared native
release graph, run (x86-64 example):

```sh
tools/prepare-denial-plugin-kit --provenance development \
  --flutter-root /mnt/exty/denial-flutter-fork-3.44.7 \
  --engine-root "${XDG_CACHE_HOME:-$HOME/.cache}/denial/flutter-engine/build" \
  --engine-target denial_host_release --platform linux-x64 \
  --output /ABSOLUTE/NEW-KIT-DIRECTORY
```

This command never rebuilds prerequisites. It rejects a stale/noncanonical
graph, wrong architecture/mode, inconsistent local checksum or metadata, and
source/compiler movement while copying. Relocated Flutter and Skia roots must
both be declared with the existing source-root environment variables. A stale
graph requires a scoped prerequisite decision, not a full distribution build.

The kit's identity is what a package's plugins are built for: Denial loads a
composition whose identity equals the installed one and rebuilds any other.
These hashes identify inputs; they are not signatures or proof that plugins
are safe.

The default `--provenance locked-release` path keeps the existing source-lock
and committed release-engine checks, including the Nix packager's explicit
locked Flutter attestation. Development mode forbids those packager attestations
and CI use. Existing schema-1 release kits remain supported unchanged.

## Distribute a plugin through Git

1. Commit `pubspec.yaml`, your contribution libraries under `lib/`, assets, and
   documentation. Keep local SDK overrides and editor paths ignored.
2. Declare the SDK constraints in `pubspec.yaml`; do not replace them with your
   filesystem paths. Declare other plugin dependencies with their actual Pub
   source descriptors, including Git URLs/refs/paths where needed.
3. Push the source to a Git repository and share its URL. A root-level plugin
   needs only that URL; a plugin in a monorepo also needs its package path. You
   can provide a Git tag/commit for a specific revision. No pub.dev account or
   SDK/plugin publication step is required.

Each independently selectable plugin is a separate Dart package. Do not commit
an SDK copy inside your plugin. The user supplies their installation's SDK and
toolchain through Plugin Manager. A fresh clone used for authoring repeats steps
1–4 of this guide before resolving dependencies or opening the editor.

## Install a Git-distributed plugin

The default collection is
[`denialwm/denial-plugins`](https://github.com/denialwm/denial-plugins).
Plugins lists its catalog automatically. To work on one of its plugins, clone
the repository, enter `plugins/PACKAGE_NAME`, and follow this guide's manual SDK
and editor setup in that package directory. The collection root is not a Pub
project; each plugin keeps its own manifest and local overrides.

In Plugins, choose Add plugin, enter the Git URL, and click Find plugins. Choose
the package and click Add plugin, then review the composition and press Apply.
Use Advanced options in the add dialog if you want a particular branch, tag, or
commit. Users do not configure SDK overrides or editor paths to install a plugin.

The CLI equivalent for a package at the repository root is:

```sh
denial-plugins status
denial-plugins add https://example.org/example_plugin.git
denial-plugins apply
```

For a package under `packages/example_plugin`, optionally at a chosen Git ref:

```sh
denial-plugins --path packages/example_plugin --ref PLUGIN_REF add https://example.org/plugins.git
denial-plugins apply
```

The published taskbar is a concrete collection example:

```sh
denial-plugins --path plugins/denial_taskbar add https://github.com/denialwm/denial-plugins.git
```

The taskbar reserves the bottom edge beside the top bar's reservation; keep
both, or disable the top bar for a single panel. Preserve the reference desktop
and other unrelated selections.

Plugin Manager
supplies the installed SDK pair before Pub resolution, validates the package
constraints and providers, and compiles/activates the full selection. Required
plugin dependencies follow their Pub declarations. The catalog is optional for
direct Git installation.

Ordinary Apply retains exact Git commits and resolved dependencies. Deliberately
advance them with:

```sh
denial-plugins apply --update
```

To remove the example from the composition:

```sh
denial-plugins remove example_plugin
denial-plugins apply
```

Resolve any dependent-plugin requirements before applying removal. A user can
go back to the plugins that ran before with `denial-plugins undo`, or to the
standard desktop with `denial-plugins off`.

## Validate changes

Use the pinned Dart/Flutter toolchain. Format and analyze changed packages, run
relevant pure Dart tests, and compile the generated release composition. Test
provider absence, conflicting providers, dependency injection, and stable action
IDs when those behaviors change. Use `tools/denial-pc plugin-check` for the broader
SDK/plugin checks and `tools/denial-pc compositor-test` for native changes.

Do not invoke `flutter test` directly for `dart_shell` or build a debug engine for
routine plugin validation. Flutter development-engine tests require the explicit
request and wrapper described in `AGENTS.md`.

After an authorized activation, inspect `denialctl --json ui status`: the expected
bundle should be active with `plugin_healthy: true`. Check the candidate manifest
and `/proc/PID/maps` to confirm the process maps that candidate's `libapp.so`.
Run PID and mapping checks outside the sandbox. A shell-only refresh should keep
the compositor PID unchanged.

The user performs visual validation. Do not launch applications, press shortcuts,
invoke example actions, send notifications, or capture screenshots for testing
without the specific authorization required by `AGENTS.md`. Distinguish successful
build/process checks from user-confirmed interaction behavior.
