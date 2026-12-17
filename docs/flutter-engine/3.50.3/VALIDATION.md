# Flutter 3.50.3 engine validation

The Flutter 3.50.3 upgrade covers the release engines for x86_64 and aarch64.
The debug and profile engines and the Flutter tool snapshot are still the
retained 3.47.5 set, so `denial-ui-development` publication stays paused.

## Source identity

- Flutter upstream: `493b58a7f990b9f69491a0116208c713946ece77` (tag `3.50.3`)
- Flutter fork: `166b273c3001a6a4debfdb305c083b7a1e9a0732`
- Flutter branch: `denial/3.50.3` on `denialwm/flutter`
- Dart: 3.14.3 at `a1c36d80a694895d4174b7229251261d7d524d2d`
- Engine artifact revision: `95122026668d749d712dbdb069255e7385e5029f`
- Skia: upstream `0e5d8d1be81b22f5529a41cf4810dd89b63527ba`, pinned by the
  fork's `DEPS`; Denial keeps no Skia fork
- depot_tools: `580b4ff3f5cd0dcaa2eacda28cefe0f45320e8f7`

`denial/3.50.3` is one commit on the upstream tag. It carries the whole Denial
delta of `denial/3.47.5` (`9ce0c93a1acd6f7faae154837b3a5be8c63a73e1`, 211
commits), applied as one diff and then reconciled with upstream. The
per-change history stays on `denial/3.47.5`, which remains published.

## The port

28 files conflicted. The adaptations that change behavior or structure:

- Upstream removed `LineContents` (UberSDF lines, flutter/flutter#189619), so
  Denial's opacity change to it and the `antialiased_lines` flag are gone.
  Denial's `ReleaseResourceContext()` hook on `EmbedderSurface` is now
  upstream's own.
- `render_pass_gles.cc` adopts upstream's `RenderPassStateCache`
  (flutter/flutter#193427) in place of Denial's own state tracking. Denial's
  GPU audit timing, cached-FBO attachment checks and bottom-up textures stay;
  `flip_y` is `!IsStoredBottomUp() && (!is_wrapped_fbo ||
  top_left_default_framebuffer_origin)`, which equals the 3.47.5 behavior
  because Denial never sets a top-left default framebuffer origin.
- `GPUSurfaceVulkanImpeller::AcquireFrame` checks `DenialCarriesFrames()`
  before upstream's new no-op frame for `!render_to_surface_`
  (flutter/flutter#193000). Without that order Denial's Vulkan root carrier
  would never call `DenialBeginFrame` or `DenialPresent`.
- `FlipBackdrop` takes upstream's feedback-loop guard (flutter/flutter#193306):
  the backdrop is redrawn whenever the resumed pass targets another texture,
  not only for MSAA.
- Upstream removed secondary vsync callbacks and the pointer data dispatcher
  (flutter/flutter#191444). Denial keeps `SetVsyncCompletionCallback`, so an
  unmatched vsync still releases a pending render transaction; the timeline
  guard around trace flow cleanup is no longer needed.
- `FlutterVulkanRendererConfig` gains upstream's
  `external_texture_frame_callback`; Denial's three root-carrier fields follow
  it. `EmbedderExternalTextureVulkan`'s Skia path is guarded by
  `!SLIMPELLER`.
- Flutter 3.50.3 removed `const_finder`; icons are tree-shaken through Dart
  `record_use`. The engine tools, the Nix raw engine and the UI development
  package no longer build or ship it.

The `package:flutter/material.dart` deprecation in favor of
`package:material_ui` is ignored in the analysis options for now; moving to
`material_ui` is separate work.

## Generated ABI and release artifacts

The capability is `3.50.3.denial1`.

- Official embedder header SHA-256:
  `e0a9fa7b06957842c18e874ff9da293d6a6f181bf8c8b9c8a7608b12ca4e4596`
- Denial fork embedder header SHA-256:
  `d0e3ba3aa5ec4028eb8a82ca34ed07449ad20031a088fa03363daa12506adf6d`
- Generated Rust bindings SHA-256:
  `8449e81a53e91ac337f11ba5932a15be0bda4006acd57f4984582b252d75a379`

| Architecture | Engine SHA-256 | GNU build ID |
| --- | --- | --- |
| x86_64 | `e708c7d0ff61ef2e8463bc9bfcebe30697fe2342bc50583fe47551b5930cea14` | `b046512801c8abf6071a2b2ea2803b9644bec1d7` |
| aarch64 | `6a0bb2cc6e83f5472a35ac84f27ee334d21ea323b4587719ec96dc3f2e330cd2` | `7553de950aebc43300ac64bbf61ec1e54c0b2dc5` |

## Build and test results

- The x86_64 release engine and the aarch64 cross build compiled and linked.
- Engine unit tests that build with `slimpeller`: 74 of 74 passed
  (`gles_render_pass_unittests` 21, `gles_reactor_unittests` 10,
  `denial_render_recovery_unittests` 2, `window_backdrop_unittests` 41).
- `tools/denial-pc compositor-test`: 646 deniald tests, 7
  `denial-flutter-engine` tests including `raw_layout_matches_the_c_header`,
  and 12 portal tests passed.
- `tools/denial-pc sdk-test` (14 tests) and `plugin-check` passed with no
  analyzer or format findings.
- The isolated bundle loader test loaded the release engine with the
  regenerated ABI.

## Hardware

The aarch64 packages from dev `9ae8c30e` (`denial 0.2.1.r945.g9ae8c30e`) ran
on the Moto Edge 70 (`roadstr`, Adreno 722). Denial started on Impeller
Vulkan with Stagecraft and logged no errors. The user tested it on
2026-12-15 and saw no glitches.

The shader specialization A/B from Denial 0.7.3 was repeated unchanged: a
virtual touchscreen pulls the glass shade down and swipes up from the bottom
edge every 2.2 seconds for 60 seconds per run, runs alternate between
specialized and unspecialized shaders, and Stagecraft logs GPU time per
submission every 1000 submissions. The hottest thermal zone stayed at 37 °C,
as in the 0.7.3 runs. GPU time per submission in µs:

| Part | Unspecialized, 3.47.5 → 3.50.3 | Specialized, 3.47.5 → 3.50.3 |
| --- | --- | --- |
| Total | 2118 → 2098 | 2085 → 2065 |
| Compose draws | 1887 → 1869 | 1865 → 1847 |
| Glass | 161 → 160 | 150 → 149 |
| Frosts | 63 → 63 | 63 → 63 |

3.50.3 is about 20 µs (0.9 %) lower in both modes, within the spread between
averages (about 40 µs). Specialization still saves 1.6 %, 6.5 % on glass.

Not covered by this validation:

- Impeller GLES on hardware, including upstream's move of GLES program setup
  to the IO thread (flutter/flutter#185723);
- x86_64 hardware;
- debug and profile engines.

## Nix

`nix/flutter-engine-lock.json` names the fork commit and Dart 3.14.3, and
`tools/denial-nix verify-locks` passes. Nixpkgs' `disable-auto-update.patch`
no longer applies to Flutter 3.50.3, so `nix/flutter-engine.nix` makes the
same two edits to the Flutter source itself. Since 3.50 `flutter_tools` is a
Pub workspace with three member packages; `refresh-pub-locks` resolves it with
their pubspecs, and the lock lists only hosted packages. The SwiftShader pin
stays at `794b0cfce1d828d187637e6d932bae484fbe0976`: Flutter 3.50.3 moved
SwiftShader to `flutter.googlesource.com`, and the Nix engine is built without
Vulkan.

The Nix engine and the Flutter tool snapshot, which needs the Dart SDK built
from the engine source, were not built locally. Every push evaluates the
flake and builds the lock checks; the engine and the tool snapshot build in
the `nix-cache` workflow on main.
