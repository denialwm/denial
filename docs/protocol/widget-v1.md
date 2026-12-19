# Denial widget protocol v1

`denial-widget-v1` (`compositor/protocol/denial-widget-v1.xml`) lets a
provider supply live interactive grid widgets embedded in Denial's shell,
such as Android app widgets from Droidloom or native Linux widgets.

Nothing in it is specific to Android or Droidloom. Global theme preferences
(`color-scheme` and `accent-color`) stay on `org.freedesktop.portal.Settings`;
this protocol carries only live widget surfaces, per-tile backdrop luminance,
visibility state, gesture regions, and lazy catalog/preview coordination.

## Two halves: on-disk catalog and live protocol

1. **On-disk provider catalog**: static metadata and icons live on disk so
   Denial's picker and cold-boot placeholders work even when a provider is
   stopped and cost zero runtime memory.
2. **Wayland protocol (`denial-widget-v1`)**: covers live placed instances,
   visibility transitions (`live` / `frozen`), per-instance touch
   cancellation, reconfiguration, permanent removal, and lazy preview
   generation.

The Wayland global (`denial_widget_manager_v1`) is advertised only to
unsandboxed clients (`wp_security_context_v1` filter). Because one client (such
as `droidloom-wayland`) may also host ordinary application windows on the same
Wayland connection, race conditions such as duplicate `register_source` or
stale preview kinds are handled non-fatally rather than disconnecting the
client.

## On-disk catalog format

Denial reads provider directories from:

1. `$XDG_DATA_HOME/denial/widget-providers/<provider_id>/manifest.json`
   (default `~/.local/share/...`, highest priority for dynamic widget lists
   such as `droidloom`).
2. Each directory in `$XDG_DATA_DIRS/denial/widget-providers/<provider_id>/`:
   - `provider.json`: optional system-owned provider identity and activation
     policy (honored only from `$XDG_DATA_DIRS`, never from `$XDG_DATA_HOME`).
   - `manifest.json`: widget catalog for packaged native Linux providers.

`<provider_id>` must be 1 to 128 ASCII bytes from `[a-z0-9._-]` (never `.` or
`..`). Denial re-scans the provider directories (checking `mtime`) whenever
the widget picker opens, so packaged providers installed while Denial runs
appear without idle watchers. Dynamic providers update `manifest.json` by
writing a temporary file in the same directory and renaming it atomically,
then sending `denial_widget_source_v1.catalog_changed(generation)` if
connected.

### Forward compatibility

- Unknown JSON fields in `provider.json` and `manifest.json` are ignored.
- An unsupported major `version` skips that provider with a warning rather
  than failing other providers.

### `provider.json` (system directories only)

Prevents `provider_id` squatting and defines structured on-demand activation:

```json
{
  "version": 1,
  "provider": "droidloom",
  "exec": ["/usr/bin/droidloom-wayland"],
  "launch": {
    "systemd_user_unit": "droidloom.service"
  }
}
```

- `exec`: optional array of canonical executable paths allowed to claim this
  `provider_id`. When present, `deniald` checks `/proc/<pid>/exe` of the
  connecting Wayland client at `register_source` and emits non-fatal
  `source.rejected(unauthorized)` on mismatch. Packaging that installs under a
  content-addressed prefix (such as Nix) writes its own store path here.
- `launch`: `null` or one structured on-demand activation target:
  - `{"dbus_name": "org.example.WidgetProvider"}`
  - `{"systemd_user_unit": "example-widgets.service"}`
  `launch` is never invoked automatically on login or home restore: Denial
  activates it only after an explicit user tap on a stopped widget placeholder
  or snapshot, or on a stopped provider card in the widget picker. Raw command
  lines are never accepted, and `launch` is ignored if found in
  `$XDG_DATA_HOME`.

### `manifest.json` (`version: 1`)

```json
{
  "version": 1,
  "provider": "droidloom",
  "generation": 12,
  "widgets": [
    {
      "kind": "0:com.example.app/.WeatherWidgetProvider",
      "app_id": "com.example.app",
      "app_name": "Weather",
      "label": "Current Weather",
      "description": "Hourly forecast and current temperature",
      "icon_path": "icons/com.example.app.png",
      "icon_name": null,
      "in_picker": true,
      "default_width": 240,
      "default_height": 120,
      "min_width": 120,
      "min_height": 120,
      "max_width": 480,
      "max_height": 360,
      "target_cols": 2,
      "target_rows": 1,
      "resize_axes": 3,
      "needs_setup": false,
      "reconfigurable": true,
      "preview_key": "a1b2c3d4"
    }
  ]
}
```

Field rules:

- `provider`: must match the containing `<provider_id>` directory name.
- `kind`: opaque UTF-8 identifier unique within this provider (1 to 256 bytes,
  no NUL; may carry a profile prefix such as `0:pkg/.Provider`).
- `app_id`: must equal the `xdg_toplevel` `app_id` or desktop-entry ID used by
  that provider's windows so Denial can group, launch and match icons.
- `icon_path`: optional relative PNG path inside `<provider_id>/`. Must not
  contain `..`, start with `/`, or escape `<provider_id>/` through symlinks
  (opened with `O_NOFOLLOW` and verified under the canonical provider
  directory). PNG only (no SVG); decoded off the platform thread with a 4 MiB
  file cap and 2048 px max dimension.
- `icon_name`: optional freedesktop icon theme name used when `icon_path` is
  absent.
- `in_picker`: boolean (default `true`). Providers still include hidden or
  keyguard-only kinds with `"in_picker": false` so restored instances retain
  their label and icon.
- `default_width`, `default_height`, `min_width`, `min_height`, `max_width`,
  `max_height`: logical pixels (`0` means unconstrained for `max_*`).
  Providers convert their native units (for example Android `dp` via
  `dpiPerScale / 160`) before writing the manifest.
- `target_cols`, `target_rows`: optional advisory grid span hints (`0` if
  omitted).
- `resize_axes`: bitmask (`0` fixed, `1` horizontal, `2` vertical, `3` both).
- `preview_key`: 1 to 64 ASCII bytes from `[a-z0-9_-]`. Fold app version,
  locale and theme into `preview_key` so stale previews invalidate cleanly.
  Cached PNG files live at
  `$XDG_CACHE_HOME/denial/widget-previews/<provider_id>/<preview_key>-<width>x<height>.png`
  (directory mode `0700`, files mode `0600`, written atomically). Same PNG
  limits apply (4 MiB, 2048 px max dimension, off-platform-thread decode).

## Lifecycle, scale and persistence

1. **Registration and sync**: the provider calls `register_source(provider_id)`.
   If accepted, once the shell's saved home layout is loaded, the compositor
   emits `instance(id, instance_id, kind, sizes, flags, activation_token)` for
   every placed widget owned by that provider, followed by
   `instances_done(authoritative)`.
   - Providers delete orphaned local bindings only when `authoritative == 1`.
   - `instance_flag.added` distinguishes interactive placement from restore
     (independent of whether `activation_token` is non-empty).
   - Portrait and landscape layouts share one `instance_id` (UUID); `sizes`
     carries all known `(width, height)` native-endian `uint32` pairs so
     responsive widgets can be configured once and rotate locally without
     waking the provider app.
   - If the shell temporarily untracks a placed widget during a layout reload
     without explicit user removal, the compositor sends `state(frozen)` and
     marks the old `denial_widget_v1` object inert without emitting `removed`.
     A subsequent `instance` event carrying an `instance_id` the client
     already holds supersedes the old `denial_widget_v1` object: the client
     should destroy the old inert object and may re-attach the same
     `wl_surface` to the replacement object since it belongs to the same
     `instance_id`.
2. **Surface attachment, scale and configure**: the client attaches a
   `wl_surface` with `attach_surface` (dedicated `denial_widget_v1` role). Even
   while `frozen`, the compositor immediately sends `wl_surface.enter` for the
   grid's output and `wp_fractional_scale_v1.preferred_scale` before or with
   the first `configure`, so the client knows its output density before its
   first render.
   - A `wl_surface` that has ever held the `denial_widget_v1` role for one
     `instance_id` can never be attached to a different `instance_id` (doing
     so raises fatal `error.role`). Providers must not pool `wl_surface`
     objects across widget instances.
   - `ack_configure(serial)` accepts any serial previously sent on this widget
     (acking a newer serial implicitly acks older ones).
   - While `frozen`, the client may defer `ack_configure` until it becomes
     `live` again; the compositor fits the retained buffer or snapshot into
     the new tile until a buffer for the new size arrives.
3. **Power, visibility and privacy**:
   - `live`: visible on the active home page of a lit display.
   - `frozen`: off-page (after a short grace period), covered by an app,
     shade, overview or lock screen, or display off. Commits remain legal
     while `frozen` (updating the retained image), while `wl_surface.frame`
     callbacks are withheld. Providers should stop listening for updates, stop
     clocks/animations and release GPU resources.
   - Denial stores `0600` PNG snapshots under
     `$XDG_CACHE_HOME/denial/widget-snapshots/<instance_id>.png` (directory
     mode `0700`) on disconnect or long freeze eviction, and deletes the file
     on `removed`. Snapshots are never written for widgets with
     `status_flag.time_sensitive`, and any existing snapshot is deleted as
     soon as that flag is set.
4. **Teardown and setup**:
   - `source.destroy` makes child `denial_widget_v1` objects inert (accepting
     only `destroy`, sending no further events), snapshots and unmaps their
     surfaces, and preserves the placed slots.
   - `set_status(gone)` notifies the compositor that initial setup was
     cancelled or the kind disappeared; the compositor decides whether to
     delete the slot or keep a placeholder and emits `removed` only if it
     deletes the slot.
   - Adding a widget or tapping Configure supplies a compositor-minted
     `xdg_activation_v1` token via `instance(..., activation_token)` or
     `reconfigure(activation_token)` so the provider can focus its setup
     window.

## Input and touch arbitration

Widget surfaces never take keyboard focus, but Denial accepts
`xdg_activation_v1` requests from a widget surface that holds a fresh touch
or pointer serial so tapping a widget can focus the launched application.

While a touch sequence is active on a widget surface, Denial delivers touch
events to the widget while also streaming observed events to Flutter's gesture
arena. Widgets declare scrollable sub-rectangles (such as a vertical
`ListView`) via `set_gesture_regions(axis, region)` (`axis.vertical` or
`axis.horizontal`). When Flutter's gesture arena claims a contact (for a page
swipe, long-press to resize/move, or shade/drawer pull outside a scrollable
region), Denial sends `cancel_touch` on that specific `denial_widget_v1`
(never client-wide `wl_touch.cancel`), silently retires those touch slots so
no further `wl_touch` events (never a `wl_touch.up`) are delivered for them,
and hands the contact to Flutter.
