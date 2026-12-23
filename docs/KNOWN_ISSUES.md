# Known issues

## A GPU reset currently ends the compositor session

An AMDGPU ring timeout on 2026-09-02, attributed by the kernel to
`Endfield.exe`'s `UnityGfxDeviceW` thread, forced a full GPU reset and VRAM
loss. Mesa then aborted Denial's otherwise innocent, non-reset-aware EGL
context; Chromium and Moonlight also aborted. This implicates the game graphics
stack or driver rather than Denial, but does not isolate Proton as the cause.

Denial should use compatible reset-aware root and shared EGL contexts, detect
context loss, and preserve Wayland state while recreating its renderer, KMS
pools, and Flutter runtime. Invalid client buffers should be isolated to their
owner. This can preserve surviving applications, but cannot recover unsaved
state from applications that abort their own GPU process.

## X11 windows require Denial decorations

With Impeller blur enabled, minimizing a managed X11/Xwayland window that
bypasses Denial's server-side decorations can corrupt blur and render displaced
duplicate shadows on other windows. Normal managed X11 toplevels must therefore
keep Denial's frame, including its rounded corners and shadows.

Denial currently mitigates the issue by keeping that frame when an X11 client
opts out of decorations. A client that draws its own title bar, as Steam does,
only loses Denial's title bar. Popup-like and override-redirect surfaces stay
undecorated, and so does a bar or widget that asks for no frame at all and draws
its own shape with alpha. The underlying Impeller rendering defect remains
unresolved.

## Cross-GPU presentation has no CPU copy fallback

Denial can render on a GPU different from the one driving the displays when the
two can share a buffer: directly, through a buffer the display GPU imports, or
through a linear Vulkan bridge between them. When none of these routes works on
a pair of GPUs, setup reports which stage failed. Denial does not copy the
pixels through the CPU instead, so the desktop then has to be rendered on the
GPU that drives the displays, which is the default. Applications can still use
PRIME render offload independently. The routes are described in
[Scene rendering and cross-GPU presentation](GPU_TRANSFER.md).

## Complex text requires a text-input-aware native client

The built-in keyboard can commit arbitrary Unicode to native Wayland clients
which enable `zwp_text_input_v3`. Xwayland applications and native clients
without an active text-input session still receive the compatibility
`wl_keyboard` path, whose text fallback is limited to Denial's visual US
keymap. Complex Unicode entry is therefore unavailable through that fallback.

An externally launched Fcitx5 process can use Denial's
`zwp_input_method_v2` path and its same-client virtual-keyboard companion for
native Wayland and Flutter editors, including preedit and candidate popups.
Xwayland applications may use an external input method's separate XIM path.
For applications launched by Denial, the compositor discovers an unambiguous
live server from Xwayland's standard `XIM_SERVERS` registrations when the user
has not explicitly selected `XMODIFIERS`. GTK input-method selection is
backend-scoped: native Wayland GTK applications automatically retain GTK's
Wayland text-input path, while Denial's Xwayland XSettings manager advertises
`Gtk/IMModule=xim` to GTK applications using X11. An explicit
`GTK_IM_MODULE` environment value still takes precedence. This covers
GTK-backed Xwayland Chromium and Electron applications without requiring a
per-application override or diverting native Wayland GTK applications from
text-input-v3. Denial does not launch, bundle, or select a Chinese or other
language engine, and its built-in keyboard fallback remains intentionally
layout-bound.

## Fcitx cannot change Denial's physical keyboard layout

Fcitx may show a **Wayland Diagnose** warning when its groups use different
default layouts. Fcitx supports compositor layout changes only on KDE and
GNOME; this warning does not indicate a failure of Denial's input-method
support.

If Denial should manage physical layouts, create
`~/.config/fcitx5/conf/wayland.conf` with:

```ini
Allow Overriding System XKB Settings=False
```

This does not disable Fcitx input methods. Denial does not write the setting
because the same Fcitx configuration is shared with other desktop sessions.

## Growing animated layers allocate GPU memory

`Opacity`, `FadeTransition` and `AnimatedOpacity` usually render a partly
transparent subtree into an offscreen layer. With Impeller on Mesa, that layer
is a 4× multisampled target with a depth/stencil attachment and a resolve
texture: about 36 bytes per pixel, or roughly 75 MB at 1920×1080 and 300 MB at
3840×2160. The engine keeps unused targets for four frames, and Mesa keeps
released buffers for about a second.

Denial's engine reuses these targets while layers move and change size. It
rounds layer sizes up to 64 pixels and may lend an unused target with up to
twice the requested area. A layer that slides past a clip or the display edge
is allocated at the full size its content and clips can show, so the slide
reuses one target. The damage clip of a partial repaint does not size layers.

A layer that keeps growing, because a fade is combined with a scale, a zoom, a
growing clip or an animated layout rectangle, still allocates a new target at
each larger size. Layers with a color filter, a backdrop alpha threshold, or an
image filter other than a clamped blur keep their exact size and allocate
whenever it changes.

On 2026-10-03, before the engine reused resized targets, the workspace overview
raised deniald's GPU memory on `.188` (1920×1080, Intel UHD) from about 240 MiB
to 920 MiB while opening and 730 MiB while closing. Its workspace cards faded
with `Opacity` while the zoom resized them; fading their colors instead removed
the spike.

An opacity of exactly 0 or 1 creates no layer. Shell content that fades and
scales should use `ShellFadeScale`; see
[Animate without per-frame GPU allocations](PLUGIN_DEVELOPMENT.md#animate-without-per-frame-gpu-allocations).
Content that samples the scene behind it, such as glass, `ShellBackdropBlur`
or a window surface, must fade each leaf instead, as the desktop's
`DesktopPresentationOpacity` does for windows.

To measure, read `drm-total-system0` from the DRM entry in
`/proc/$(pgrep -n -x deniald)/fdinfo/`. The `i915:i915_gem_object_create`
tracepoint attributes Intel allocations to the `io.flutter.rast` thread.
