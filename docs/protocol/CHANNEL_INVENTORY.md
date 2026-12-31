# Denial platform-channel inventory

Custom `denial/*` channels use the encodings listed below. Framework-owned
Flutter channels are outside this inventory.

| Channel | Direction | Encoding | Purpose |
| --- | --- | --- | --- |
| `denial/wire/to_native` | Dart → native | FlatBuffers `DENW` | Input layout, window requests, OSK keys, notification commands, revisioned settings requests |
| `denial/wire/to_flutter` | Native → Dart | FlatBuffers `DENW` or fixed `DENP` | Window/display state, actions, cursor state, notifications, settings state, ordered placement |
| `denial/input_deck` | Dart → native | UTF-8 JSON, at most 1 KiB | Embedded-shell input display selection, raw evdev keys, relative motion, buttons, finger axes, palm-rest areas and touch-cancellation acknowledgements |
| `denial/input_deck_state` | Native → Dart | UTF-8 JSON | Mapped touch outputs, availability, active reservation and current XKB key legends |
| `denial/weather_state` | Native → Dart | UTF-8 JSON | Validated weather snapshot from the optional session D-Bus provider `org.denialwm.Weather1` (`weather-v1.md`) |
| `denial/rotation_offer` | Native → Dart | 1 byte | Quarter turns a rotation lock keeps back while the device is held another way, 0 for none |
| `denial/rotation_accept` | Dart → native | 1 byte | The offered turns the user took; the lock moves to the way the device is held |
| `denial/input_method_panel_state` | Native → Dart | UTF-8 JSON | fcitx5's candidates and preedit for the keyboard's suggestion strip, and its input methods for the language key (see "Input method candidates") |
| `denial/input_method_panel` | Dart → native | at most 257 bytes | Pick a candidate (`0` and a little-endian `int32` index), turn to the previous (`1`) or next (`2`) page, or switch input methods (`3` and the method's UTF-8 name) |
| `denial/haptics` | Dart → native | 1 byte | Prewarm, click, tick, heavy click, texture tick or vibration strength through the optional hapticd system D-Bus service |
| `denial/audio` | Dart → native | bounded fixed packet | Read/set default output, enumerate/control application streams, set active call playback (opcode 6 and a little-endian uint32 step), set ring volume (opcode 12 and a percent 0..100), read call volume snapshot (opcode 13), set call volume without raising the HUD (opcode 14 and a little-endian uint32 step), or set alarm volume (opcode 15 and a percent 0..100) |
| `denial/audio_state` | Native → Dart | 9 bytes | Media level, request serial, mute, limit reached, hardware key flag, and whether the level came with a new audio service or output, so nobody changed it |
| `denial/call_volume_state` | Native → Dart | 3 little-endian uint32 values | Previous, applied and maximum hardware call volume steps for the on-screen slider |
| `denial/call_volume_snapshot` | Native → Dart | 9 bytes (availability byte + step and maximum little-endian uint32) | Current hardware call volume snapshot for Quick Settings without showing the transient volume HUD |
| `denial/ring_volume_state` | Native → Dart | 2 bytes | Previous and applied ring volume percents (0..100) for the on-screen slider while ringing |
| `denial/alarm_volume_state` | Native → Dart | 2 bytes | The same for the alarm volume, while an alarm or timer rings |
| `denial/audio_streams_state` | Native → Dart | bounded length-prefixed packet | Application stream identities, names, level, and mute state |
| `denial/authentication` | Dart → native | bounded `DAUT` packet | Synchronize, lock, begin, respond to, or cancel a native PAM attempt |
| `denial/authentication_state` | Native → Dart | bounded `DAUT` packet | Authoritative lock state, PAM prompts, results, retry cooldown, and advisory fingerprint feedback |
| `denial/user_verification` | Bidirectional | bounded little-endian records | Show, reject or close a client's PIN or password sheet; return what the user typed or that they cancelled (`user-verify-v1.md`) |
| `denial/lock_frame` | Bidirectional | UTF-8 decimal token (`StringCodec`); `sync` query | Prepare a settled lock layout while KMS remains off, then acknowledge the current wake token after layout |
| `denial/lock_camera` | Dart → native | 1 byte | From the phone's lock screen: `1` asks for the camera over it, `2` says that the person went home or back from it. Denial decides (`../LOCK_SCREEN_CAMERA.md`) |
| `denial/lock_camera_state` | Native → Dart | 10 bytes | Phase (0 closed, 1 starting, 2 showing, 3 refused: ask for the PIN, 4 unlocked with the window in front), the request's serial, and the window ID (little-endian `uint64`, 0 without one) |
| `denial/clipboard` | Dart → native → reply | bounded `DCLP` request / `DCLS` response | Search/read clipboard history and activate, pin, delete, clear, or pause it |
| `denial/clipboard_state` | Native → Dart | bounded `DCLS` snapshot | Authoritative, lock-redacted clipboard-history metadata |
| `denial/brightness` | Dart → native | little-endian `float64` | Absolute level for the output under the cursor |
| `denial/brightness_state` | Native → Dart | monitor ID + level | Authoritative native brightness update |
| `denial/idle_policy` | Dart → native | 32 bytes, version 4: flags (lock, display off, suspend, lock after screen off), suspend mode, power button action, `uint32` screen-off lock delay ms, then `uint64` lock, display-off and suspend timeouts ms (little-endian); versions 1–3 and a bare `uint64` display-off timeout still decode | Configure native idle locking, display power-off and suspend, and how long a dark screen stays unlocked |
| `denial/display_power` | Dart → native | one byte: 1 off, 2 on | Turn the screen off as the power button does until the next input, or light the dark displays as an input would |
| `denial/stay_awake` | Bidirectional | one byte: 1 on, 0 off | The "Stay awake" quick tile asks Denial to keep the screen on, unlocked and the system awake, or to stop; Denial answers with whether it holds. The hold ends when the session locks, the user turns the screen off or the system sleeps, and is never saved |
| `denial/ui_development/control` | Dart → native | bounded versioned packet | Query or change the Flutter workspace/runtime and request development or recovery actions |
| `denial/ui_development/state` | Native → Dart | bounded versioned packet | Active/desired runtime, capabilities, operation progress, VM-service URI, errors, and source diagnostics |
| `denial/system_command` | Dart → native | bounded length-prefixed packet | Launch application, toggle OSK, take screenshot, or log out |
| `denial/launch_end` | Native → Dart | little-endian `uint64` launch request ID, then 1 byte: 1 the program failed, 0 it ended well | A launched program ended before its window came. Not sent while the window may still take long: when the program left something running, or only asked a service for the application |
| `denial/backdrop_sample` | Dart → native | version 1, count, then 32 bytes per request (little-endian): `uint32` id, `int64` view id, left, top, right, bottom in physical pixels (`float32`), columns and rows (1 to 8), `uint16` interval ms; at most 16; an empty list stops sampling | What the shell's `BackdropSampler`s want sampled behind them (`STAGECRAFT.md`, "Backdrop samples") |
| `denial/backdrop_sample_state` | Native → Dart | version 1, count, then per sample `uint32` id, columns, rows, and per cell linear red, green, blue and coverage (`float32`) | The samples Stagecraft took, the newest per request |
| `denial/window_close_complete` | Dart → native | little-endian nonzero `uint64` window ID | Release native texture leases after Flutter's close animation |

Structured messages are limited to 1 MiB, 4,096 windows, 8,192 input regions,
32,768 visible surfaces, and 4,096 bytes per string. Native verifies schema,
direction, version, counts, enums, identities, geometry, flags, and ordering
before use.

The settings request/response tables carry either a JSON shell document
(limited to 256 KiB) or a typed keyboard configuration. Requests use nonzero
revision tokens. Keyboard responses may also be unsolicited (`request_id=0`)
when the active XKB group changes. Rust remains the only process that opens
the settings file.

## Haptic feedback

The `denial/haptics` packet is one byte: `0` to prewarm, `1` for a click (a press or a confirm), `2` for a tick (keys, detents, limits) `3` for a heavy click (a long press taking hold, a rejected PIN) or `5` for a texture tick (a swiping finger crossing a key). Each plays hapticd's stored effect of that name (`click`, `tick`, `heavy-click`, `texture-tick`) where the actuator has one, and otherwise the same short tap pattern (a shorter, fainter one for the texture tick). The list of effects is asked for on each prewarm and again, at most every five seconds, while a touch finds none. Two bytes, `4` and a percent (0 to 200), set the user's vibration strength (`sound.vibration`, `sound.vibrationStrength`): it scales pattern intensities and stored effects (which top out at 100 %), and 0 turns every Denial vibration off, deniald's own fingerprint rejection included.
Native uses a persistent system D-Bus connection to `org.hapticd`, object
`/org/hapticd/Haptics`, interface `org.hapticd.Haptics1`. Install and configure
hapticd separately; its default actuator handles 15 ms taps at 30% intensity.
A trusted fingerprint rejection in the current lock epoch requests two 35 ms
pulses at 70%, separated by 60 ms. The bounded worker drops stale feedback;
missing hardware or a stopped service never blocks input or authentication.

## Input method candidates

deniald owns `org.fcitx.Fcitx5.VirtualKeyboard` on the session bus and serves fcitx5's own on-screen keyboard interface, `org.fcitx.Fcitx5.VirtualKeyboard1`, at `/org/fcitx/virtualkeyboard/impanel`. While the shell keyboard is up over an editor an input method serves, it asks fcitx (`org.fcitx.Fcitx5`, `/virtualkeyboard`, `org.fcitx.Fcitx.VirtualKeyboard1.ShowVirtualKeyboard`) for on-screen keyboard mode, and the shell keyboard's keys go to fcitx's `org.fcitx.Fcitx5.VirtualKeyboardBackend1.ProcessKeyEvent` rather than the input method's keyboard grab: a key arriving that way would send fcitx back to its own popup. Keys go as a physical keyboard's would, Shift and AltGr pressed and released around a key, and fcitx hands a key it does not use back to the editor. Text no key of the layout types is committed as it is. When the keyboard hides deniald asks fcitx to hide its keyboard, which puts it back in physical keyboard mode.

The state is `{"candidates": [...], "previous": bool, "next": bool, "cursor": int, "preedit": "...", "methods": [...], "current": "..."}`: at most 512 candidates of at most 512 bytes each, from fcitx's unique name only. An index picks from that list (all of a bulk list, otherwise the page). Without fcitx, or with an fcitx that lacks the `virtualkeyboard` addon, nothing changes.

`methods` are the input methods of fcitx's current group (`org.fcitx.Fcitx.Controller1` at `/controller`), at most 64, each `{"name", "label", "short", "layout", "variant"}`; `current` names the active one. deniald reads them when fcitx appears, when its groups change, and when fcitx reports an editor's focus or a newly active input method. Each types in fcitx's layout for it: its own in the group, else a `keyboard-` method's, else the group's default. While fcitx composes the editor and has two or more, the keyboard's language key switches to the next (`SetCurrentIM`), the space bar names the active one, and the letters follow its layout. An input method whose layout differs from the group's default makes fcitx read keys by keycode in that layout, as it does a physical keyboard's: the shell keyboard then sends that layout's keycodes and the keysym Denial's own layout gives each key, so fcitx commits its own layout's character where the two differ.

## System-command packet

The packet is at most 64 KiB and contains at most 64 arguments:

| Offset | Bytes | Field |
| ---: | ---: | --- |
| 0 | 1 | command: launch `0`, toggle keyboard `1`, screenshot `2`, logout `3` |
| 1 | 8 | optional launch request ID, little-endian |
| 9 | 4 | argument count, little-endian |
| 13 | variable | repeated `uint32 byte_length` plus UTF-8 bytes |

Each argument is non-empty, contains no NUL, and is at most 4,096 bytes. Only
launch accepts arguments or a request ID. Native starts applications without
passing the arguments through a shell; logout exits through the compositor's
normal restore and teardown path. Embedded Dart never invokes `Process.run` or
`Process.start`.

## Clipboard-history packets

Clipboard requests begin with `DCLP`, protocol version `1`, a command byte,
and a zero flags byte. Direct replies and native state publications begin with
`DCLS`, version `1`, a response-kind byte, and a status byte. Every integer is
little-endian and every string is a length-prefixed, bounded UTF-8 value.

The request commands are snapshot/search, read representation, activate,
set-pinned, delete, clear, and set-paused. Snapshot entries include stable
session ID, capture time, retained byte count, image dimensions, Wayland/X11/
Flutter origin, content kind, pinned/active flags, bounded text preview,
source application identity, and retained MIME types. Representation bytes
are returned only by an explicit read request; unsolicited state messages
carry metadata only.

Native history is limited to 100 items and 64 MiB total. Text representations
are limited to 1 MiB, image representations to 16 MiB, and a multi-
representation item to 24 MiB. Only validated UTF-8 plain text/URI lists and
bounded PNG, JPEG, or WebP images are retained. Requests are at most 4 KiB,
capture and send file descriptors are nonblocking and time-bounded, and a
locked session publishes an empty redacted snapshot. Clipboard contents are
never written to disk.

## UI-development packets

Both UI-development directions use protocol version `1`, little-endian
integers, strict packet-length equality, bounded UTF-8 strings, and zeroed
reserved fields. No request or state packet may exceed 64 KiB.

The 12-byte control header contains version, command, flags, nonzero request
ID, workspace byte length, and a reserved `uint16`. Commands are query, enable
or disable live development, set workspace, hot reload, hot restart, build and
activate optimized, restore official, revert last working, and set automatic
reload. Only set-workspace carries a payload, limited to 4,096 bytes with no
NUL. Only set-auto-reload uses its one-bit flags field.

The 40-byte state header contains active and desired runtime modes, current
operation, capability flags, optional basis-point progress, runtime
generation, state revision, acknowledged request ID, four string lengths,
diagnostic count, and a reserved `uint16`. Its strings are workspace, local
authenticated VM-service URI, status, and error. At most 64 diagnostics follow
with severity, source line/column, path length, message length, and their UTF-8
payloads.

The VM service binds to IPv4 loopback, keeps Flutter's authentication code,
and disables mDNS publication. Native also writes its URI to a mode-`0600`
file below `$XDG_RUNTIME_DIR/denial/` for same-user editor tooling, and removes
it when the live runtime ends.

### Fingerprint feedback

The `DAUT` native-to-Flutter extension kind `0x84` carries `no-match` for a
rejected fingerprint from the current lock epoch. Its argument is zero. Flutter
treats it only as transient feedback: it cannot modify the authoritative lock
state, replace a PAM prompt, or apply a password cooldown. Older shells ignore
this unknown event kind; the existing success result still unlocks them.

### Fingerprint presentation scene

`denial/fingerprint_scene` is an internal StringCodec channel carrying a JSON
scene snapshot (epoch, logical output/target rectangles, external texture ID,
black background, authenticated black-scene reveal and target fade flags). Flutter replies with the
current epoch after layout and schedules a replacement frame after native
acknowledgement. This is a rendering acknowledgement, never authentication.
The compositor's external Wayland protocol remains the privileged hardware
presentation API; fprintd and native PAM/account checks own unlock decisions.
