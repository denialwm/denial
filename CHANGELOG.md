# Changelog

This file records user-visible changes to Denial. Denial is currently a public
beta: native APIs, the Flutter shell contract, configuration, and package
boundaries may change before 1.0.

## [Unreleased]

### Added

- `denial-flutter-engine` also provides `denial-flutter-dart`, the Dart
  version of its engine (3.14.3), in every package format. A Flutter app
  built with the stock SDK against the stock embedder API can depend on it
  instead of on `denial-flutter-engine-abi`: Denial's own engine changes then
  install without waiting for the app's rebuild.
- Version 3 of `denial-insets-v1` tells an app how much of its window the
  mobile status bar and home pill cover (`get_system_insets`): 48 and 24
  logical pixels on the phone, zero on a desk, in the desktop layout and for
  a full-screen window. Droidloom gives these to Android apps, so they lay
  out around the bars only where there are bars.
- Direct scanout: when a fullscreen client's buffer is opaque, covers a
  whole output and has no cursor above it, Denial shows that buffer on the
  display's primary plane instead of drawing it into its own frame. It does
  so once the driver has accepted the arrangement in a test commit and the
  arrangement has held for half a second. What the shell draws above it,
  such as the gesture handle, goes in a transparent buffer on an overlay
  plane. YCbCr video, such as the video wallpaper, and scaled or
  pre-rotated buffers can go direct too. Screen captures, screenshots and
  screen wakes still get composed frames. A buffer the display refuses is
  composed for the rest of the session, and eight refused arrangements in
  a row turn direct scanout off until Denial restarts. It is on by
  default; `DENIAL_PLANES=observe` or `off` composes every frame.
- Refresh rate switching without a modeset: where the driver switches an
  output between refresh rates of its mode on an ordinary flip, a
  fullscreen window whose content names its frame rate gets that rate, or
  the highest whole multiple of it up to the user's rate. The output goes
  back to the user's rate when the window leaves fullscreen. Only rates
  the driver accepts this way are used, so the screen does not blank.
  Device services can hold the built-in panels at one of those rates with
  `refresh.hold` and `refresh.release` on the control socket; a hold ends
  with the process that asked for it.
- CPU floors for fullscreen games: for the focused fullscreen window,
  Denial measures the CPU cycles its busy threads spend per frame and
  sets a utilization floor (`sched_util_min`) on them. The floor rises at
  once when a frame misses and moves slowly otherwise. Native games are
  handled for Wayland and X11 windows; a client that draws for another
  process, such as Droidloom, names that process's threads through the
  frame timeline protocol.
- `denial_frame_timeline_v1` version 4: outputs announce the rates they
  switch between and surfaces name their frame rate (version 2), a
  window's content makers get its CPU floor (version 3), and clients can
  hand over the threads of another process (version 4).
- `wl_compositor` version 6: surfaces are told their output's buffer
  transform and integer scale.
- Fedora 45 has a package repository, and the setup script recognizes it
  ([#351](https://github.com/denialwm/denial/issues/351)).
- Where Phonewave's steinerd is absent, Denial reads the device's
  orientation, light and proximity from iio-sensor-proxy, so laptops and
  tablets on other distributions rotate their built-in panel. Light in
  vendor units does not drive automatic brightness. steinerd takes over
  when it starts
  ([#391](https://github.com/denialwm/denial/issues/391)).

### Changed

- Denial's engine and shell move to Flutter 3.50.3 and Dart 3.14.3. The
  engine compatibility capability is now
  `denial-flutter-engine-abi=3.50.3.denial1`, and `pacman -Syu` updates the
  engine and Denial together.
- A focused fullscreen window that paces its frames to its own rate no
  longer gets the interaction CPU floor on its threads or the GPU floor
  from input.

### Fixed

- A touch during the GPU driver's own short boost could leave the GPU's
  minimum frequency raised for good, at about twice its idle clock. Denial
  now clears the minimum after an interaction and when it starts, which
  also clears a minimum an earlier Denial left raised.

## [0.6.12] - 2026-11-30

Everything since 0.5.1. Releases 0.6.0 through 0.6.12 each published this
section as it stood at their tag.

### Changed

- The `denial` package requires the engine with per-output frames and
  scene-change reports: the engine compatibility capability is now
  `denial-flutter-engine-abi=3.47.5.denial3`, and `pacman -Syu` updates
  both together.
- Settings and Welcome are a new program, the same one on the desktop and the
  phones, written with GPUI. It comes with the `denial` package as before and
  `denial-settings` still starts it; its windows are now named
  `org.denialwm.Settings` and `org.denialwm.Welcome`, so a window rule or a
  launcher pin that named `dev.denial.Settings` needs the new name. It draws
  with Vulkan: the packages now depend on the Vulkan loader. The Flutter
  Settings application is gone. On a phone the package takes the place of
  `denial-app-settings`.
- Roundness is two settings: one for window corners and the outer corners
  of the shell's panels, such as the Dashboard, the launcher, flyouts, menus
  and notification banners, so panels and windows share one shape
  (`appearance.windowCornerRadiusScale`, 0.5, shown as 25%), and one for
  everything inside them, such as cards, tiles and buttons
  (`appearance.interfaceCornerRadiusScale`, 1.2, shown as 60%). Both
  hold on the desktop, on a phone and on a monitor beside a phone; inside
  their windows, apps round their islands, groups and controls with the
  interface roundness. The roundness kept before
  (`cornerRadiusScale`, `monitorCornerRadiusScale`,
  `desktopCornerRadiusScale`, `mobileCornerRadiusScale`) is no longer read,
  so both start from their defaults.
- The shell shows no hover tooltips: buttons, tiles, the clock, the
  workspaces and the Dashboard's profile no longer open a text bubble
  when the pointer rests on them. Screen readers still read their labels.

### Added

- Bypass charging belongs to Denial: the charger runs the device and the
  battery neither charges nor drains, on a battery whose driver offers
  `inhibit-charge`. Switched on for now (`charging.bypass`), it holds the
  charge until the charger is pulled, which turns it off, so a later charger
  is not left silently not charging. For apps (`charging.bypassForApps`) it
  holds while one of them (`charging.bypassApps`, the app ids of their
  windows) is on screen, or, with `charging.bypassOtherSessions`, while
  another session has the seat, as a game started on a display of its own;
  that stays on across chargers. Either one holds. A game that draws more
  than the charger gives drains a held battery: below
  `charging.bypassFloor` (20 %) it charges, `charging.bypassMargin` (10)
  points up, and holds again. Denial writes the battery's
  `charge_behaviour`, which the device's packaging lets it do.
- The always-on display can be turned off: Settings, Display, Always-on
  display, Show the clock while locked
  (`lockScreen.alwaysOnDisplay`, on by default). With it off, a phone with
  an under-display fingerprint sensor still shows the sensor's ring on the
  dark screen, so you know where to touch (Show the fingerprint sensor,
  `lockScreen.fingerprintWhileDark`, on by default). That picture never
  changes, so the panel is not lit each minute for it. Both rows show only
  on phones whose panel keeps a picture while off.
- Over a moving wallpaper, such as a video, the always-on display shows the
  time and the date on black, with the fingerprint ring, instead of turning
  the screen off.
- A shortcut action steps a scrolling-layout column through preset widths,
  a third, a half and two thirds of the screen, then a third again
  (`cyclePresetWindowWidth`, `Super+R`; a configuration that already uses
  `Super+R` keeps it). A floating window steps the same way
  ([#215](https://github.com/denialwm/denial/issues/215)).
- The phone shade comes down as one sheet of glass: real glass over the
  live scene with rounded bottom corners, it carries the header, the
  notifications and the quick settings under the finger, slides over the
  status row and covers the screen to its bottom when open. The earlier
  shade, which fades in over a frosted copy of the scene, stays as a
  choice: Settings, Wallpaper and style, Motion, Phone shade, Fade in
  (`animations.shadeStyle`, `sheet` by default, or `fade`).
  Home's icons and widgets stay in place beneath it.
- Translucent apps on a phone can show their glass live: Settings,
  Wallpaper and style, Material effects, Show real glass/blur under apps
  (`appearance.appsRealGlass`, off by default). On, an app in front or its
  card in recents filters the scene behind it, a moving wallpaper too,
  instead of a frost taken once, and so does the fade-in shade.
- A live wallpaper can pause while an app is open, even a translucent one:
  Settings, Wallpaper and style, Pause live wallpaper under apps
  (`appearance.pauseLiveWallpaperUnderApps`, off by default). It keeps its
  last frame and plays on when no app shows over it.
- New defaults, for anyone who has not chosen otherwise: glass blurs at
  15.9 (26.1 on a new phone before), 30 thick, with refraction 0.4 and no
  accent tint; translucent apps show real glass/blur; a notification no
  longer wakes the screen; holding the power button opens the power menu
  on the desktop too; and automatic rotation starts locked, in the
  display's natural orientation, until it is turned on.
- The phone's edge Back gesture shows a black drop swelling out of the
  screen edge, its ends tapering into the edge, with a back arrow in it;
  going back pinches the drop off and it carries on inward as it fades.
  It was a round pill with an arrow pointing at the edge.
- In the glass sheet shade, the quick settings tiles and header buttons
  fill with water over the last part of the pull, under the finger, where
  they come into view; they filled off screen at the first touch.
- On a phone's home screen, a swipe down from empty space pulls the shade:
  on the right half it opens on the quick settings, on the left half on the
  notifications (the other way around in a right-to-left language).
- Liquid animations can be switched off: Settings, Wallpaper and style,
  Motion, Liquid animations (`appearance.liquidAnimations`, on by
  default). Off, the volume HUD, the quick settings sliders and tiles, the
  home pill, the color tuning controls and the workspace indicator move
  plainly, and the shade's tiles appear behind a straight edge instead of
  pouring in ([#288](https://github.com/denialwm/denial/issues/288)).
- Any number of shell plugins reserve window space, each on its own edge:
  `ShellWorkArea` is a collection, so a dock or taskbar reserves beside the
  top bar. Where two meet on one edge, the thickest counts.
- The width of a new scrolling-layout column is a setting,
  `layout.scrollingLayoutDefaultColumnWidth` (default 0.6), and **Reset window
  width** returns to it.
- `wp_single_pixel_buffer_manager_v1`: clients such as GTK 4 and nested
  KWin fill a surface with one solid color, a one-pixel buffer stretched with
  `wp_viewport`, without shared memory.
- The on-screen keyboard shows the letters of the active keyboard layout:
  AZERTY, QWERTZ, the Nordic, Spanish, Portuguese, Turkish, South Slavic,
  Cyrillic, Greek, Hebrew and Arabic layouts, Dvorak and Colemak. A long
  press offers the layout language's accents. With more than one layout set,
  a language key switches to the next, for the hardware keyboard too, and the
  space bar names the current one.
  While an input method such as Fcitx serves the text field, the keyboard
  types through it and leaves suggestions, corrections and capitals to it.
- An app size apart from the shell's (`apps.scale`, 1 to 3). Apps opened
  after a change draw that many times larger than the screen's scale, at full
  sharpness; X11 apps follow through their DPI. The shell and Droidloom keep
  the screen's scale, and so do clients that make layer surfaces, such as
  panels.
- Packages for ARM64 (AArch64). The Pacman, APT and DNF repositories carry
  `denial`, `denial-flutter-engine` and `denial-plugin-manager` for ARM64
  beside x86-64, and each machine downloads only its own architecture. The
  setup script configures ARM64 machines, Arch Linux ARM included. Alpine
  packages stay x86-64.
- A phone running the mobile shell keeps working as a phone when a monitor is
  plugged in: the monitor runs the desktop shell beside it. Apps open on the
  screen they were started from. A recents card's monitor button, or opening
  the app from the monitor's launcher, moves an app to the monitor; dropping
  a window on the phone's screen, or opening it from the phone, brings it
  back. With the monitor in use the power button turns off only the phone,
  each screen dims on its own, and unplugging moves the monitor's windows to
  the phone until it returns. The monitor has its own wallpaper, placed and
  zoomed apart from the phone's (`outputZooms` in the wallpaper file). See
  [docs/PHONE_AND_MONITOR.md](docs/PHONE_AND_MONITOR.md).
- Color management. Output buffers are 10-bit where the display planes allow
  it, and each display gets the desktop converted from sRGB to its own gamut,
  read from its EDID. `denialctl color correction off` and `on` compare a
  display with and without it. Screenshots and screen capture stay sRGB.
- `denialctl color lut load FILE.cube` grades the whole desktop with a 3D LUT,
  and `denialctl color app APP_ID lut load FILE.cube` grades one app's
  windows. Display color settings are saved and applied again at the next
  start.
- HDR on displays whose EDID offers PQ. `denialctl color hdr OUTPUT on`
  switches the output to BT.2100 with SDR content at a chosen white (203 cd/m²
  by default), and HDR windows keep the display's headroom. `srgb` is for
  displays that ignore BT.2020 and show PQ with sRGB primaries.
- Apps can describe their colors through `wp_color_management_v1` and
  `wp_color_representation_v1`; Denial converts tagged windows into the
  desktop's colors.
- A color tuning panel, opened with Super+Alt+P or `denialctl color tune`,
  grades the desktop or a tapped app live: lift, gamma and gain wheels and
  exposure, contrast, saturation, vibrance, warmth and tint sliders, over a
  base look from `~/.local/share/denial/luts`. It has built-in looks (Warm,
  Cool, Logix, Matte, Film, Night and Mono), shows the target ungraded while
  Before is held, and saves on release.
- Mouse & touchpad settings can switch mouse acceleration off, which gives
  libinput's flat pointer profile.
- `zwp_input_timestamps_v1`: clients get libinput's microsecond time for each
  key, pointer and touch event.
- `denial_keyboard_inset_v1` lets an app follow the on-screen keyboard's
  height as it opens, closes and is dragged, and lay itself out around the
  keys instead of being moved above them.
- Input deck: a touch display can become a full-screen keyboard and touchpad
  for the desktop shown on another display.
- Remote desktops, virtual machines and other apps that ask for it through
  `zwp_keyboard_shortcuts_inhibit_v1` can now receive Super and Denial's other
  shortcuts while they have focus. Denial asks first: Allow once, Always allow,
  Decline once or Never allow. The pointer release shortcut (Super+Escape by default), VT
  switching, the emergency exit and the volume and brightness keys stay with
  Denial, and the release shortcut gives the shortcuts back until the app is
  focused again.
- Settings has a Permissions page. It lists the apps that asked for Denial's
  keyboard shortcuts and sets each to Ask, Always allow or Never allow,
  effective at once.
- `denial-portal` now implements `org.freedesktop.impl.portal.Access`, so
  portal permission questions, such as camera access for sandboxed apps,
  appear in Denial's own dialog.
- Notifications stay until they are closed, are grouped, and open their app
  on tap. A notification alerts once; an update alerts again only when its
  summary, body or image changed.
- The mobile keyboard is rewritten. Each touch goes to the key whose area
  holds it, gaps and edges included, and a strip above the keys suggests
  words. Space or punctuation corrects a mistyped word and the next Backspace
  takes the correction back; a long press on a vowel offers its accents, and a
  double tap on Shift locks capitals. English is built in; another language
  turns on when `denial/dictionaries/<language>.words.gz` is installed in a
  data directory.
- The mobile lock screen asks for a six-digit PIN; a PIN of 4 to 12 digits set
  earlier keeps working until it is changed. Fingerprint unlock needs that PIN,
  shows scan feedback and retries at once after a rejected scan. The SIM PIN is
  asked on the lock screen's own keypad, the newest notifications show there
  and swipe away, and a double tap turns the screen off. An account with no
  password, PIN or fingerprint still locks, and opens with a swipe.
- Always-on display for the mobile shell, on panels that keep showing their
  last frame while the output is off. `/etc/denial/ambient-display.json` names
  the output; the locked phone then shows the time, the date, the wallpaper's
  subject and the fingerprint mark on black, and the clock moves on each
  minute.
- With Phonewave's optional `wallpaper-depth` program installed, the lock
  screen draws its clock behind the wallpaper's subject. The mask is made in
  the background when the wallpaper picker closes and kept for that file.
- The mobile shell moves as one app deck: opening, switching, recents and
  going home follow the finger and settle with its speed, and apps open from
  their icon. The volume indicator, quick settings tiles, toggles and sliders
  move like liquid.
- On the mobile shell, Power plus Volume Down takes a screenshot.
- The shade has a Screen recording tile when Phonewave's `screen-record` is
  installed, and the shell's clocks can show 24-hour time.
- The mobile home screen keeps its own layout for portrait and for landscape,
  and in landscape its cells shrink to fit and the keyboard gets taller rows.
- On the mobile shell an app that asks for full screen gets the whole screen
  and the status bar steps aside; a swipe down from the top edge still opens
  the shade.
- Wallpapers can be zoomed in, from 1 to 4 times, about their alignment point.
- During a phone call the volume keys and the on-screen slider set the call's
  volume, through Phonewave's `callaudio`, and the slider shows its level;
  ringing and everything after hangup stay on media volume. On the lock
  screen the keys still reach the call. Settings shows In-call volume beside
  Media under Sound, during or between calls.
- Phone shoulder triggers that send `KEY_MACRO1` and `KEY_MACRO2` touch the
  screen where the user placed them for the app in front. The shade's
  Trigger points tile opens the editor over the app: drag L and R to their
  spots, hold one to clear it. The spots are kept per app under
  `phoneTriggers`.
- Settings has a Lights page for a device's own multicolor LEDs, such as a
  phone's logo, fan or trigger lights, shown only where there are some. Each
  light is on or off in a colour, purple until another is chosen, and the
  lights can go dark with the screen. Denial sets them at startup and
  keeps them as chosen (`lights`).
- Settings switches bypass charging on batteries whose driver offers it and
  whose `charge_behaviour` the session may write, as Phonewave's udev rule
  allows on a phone: the device runs from the charger and the battery
  neither charges nor drains.

### Changed

- Output views are composed from retained slices by default.
- Client buffers are released as soon as the last frame that sampled them is
  done. Denial follows upstream Smithay instead of a fork.
- An idle Denial wakes far less often. deniald, the polkit agent, the X11 tray,
  the lock check and the input device scans wait for events instead of
  polling, and shell telemetry and the thread priority guard sleep while the
  outputs are off.
- While any screen is lit, Denial holds Wi-Fi power save off on drivers that
  offer `power_save_allowed`, so a reply after a quiet gap no longer waits for
  the chip to wake. Power save comes back once every screen is dark.
- Minimized mobile windows pause, and on the mobile shell every app stays
  suspended while the session is locked.
- On the mobile shell the power button only turns the screen off and on.
- Auto-rotation follows Phonewave's `steinerd` (`org.steinerd.Sensors1`)
  instead of iio-sensor-proxy.
- Do not disturb, lock-screen previews, waking the screen for notifications,
  keyboard vibration and fingerprint unlock are keys in the settings
  document; the separate notification-policy file is gone. On a phone,
  `idleLockEnabled` turns locking on or off and `screenOffLockDelaySeconds`
  sets how long a dark screen stays unlocked.
- In landscape the mobile shade shows notifications and quick settings side
  by side, each one and a half phones wide, with quick tiles one and a half
  times as tall. Recents is the same row of cards as in portrait, overlapping,
  newer over older, so a swipe crosses them faster. The card in the middle
  follows the finger while newer cards travel faster and older ones slower
  and smaller, so the stack moves as it scrolls.
- A notification in the mobile shade or on the lock screen swipes away
  toward the start edge only.
- The mobile home screen starts with one page; empty pages after the last
  icon no longer count.
- A phone or tablet in landscape, or any tablet, locks with the mobile lock
  screen and its PIN pad. The desktop lock screen is for desktop view and a
  second screen. In landscape the PIN pad stays up in the last third, beside
  a larger clock and the notifications, and the fingerprint works until a
  PIN is being typed.

### Removed

- Denial no longer installs a Wi-Fi country helper or a polkit action for
  Settings. The Wi-Fi country row shows only where the system provides the
  helper, as Phonewave does on a phone; elsewhere the country is the
  system's to set.
- The Skia renderer. Denial engines are Impeller-only Slimpeller builds, and
  deniald no longer accepts `--flutter-renderer`; `denial-app` no longer
  accepts `--renderer`.

### Fixed

- On an NVIDIA GPU composing with GLES, windows of apps that render on
  another GPU draw again instead of staying empty: NVIDIA imports their
  linear buffers only as external textures, which Denial now samples as such
  ([#253](https://github.com/denialwm/denial/issues/253)).
- Alpine packages build again with the plugin manager written in Rust, and
  their Polkit agent is adapted to Alpine as Settings is.
- Phone notifications whose picture is transparent show the glass behind
  it instead of the app's own icon plate.
- A phone notification's details chevron sits inside the card, in its
  bottom right corner, instead of under it; its action buttons are glass,
  like the card, instead of solid grey.
- On a phone a notification swipes away in either direction, on the lock
  screen and in the shade; a tablet keeps the swipe toward the start edge.
- Lock screen notifications keep their blur while the screen fades to the
  always-on display and back.
- The icons of the shade's brightness and volume sliders no longer flash
  while the shade slides between its notifications and its quick settings.
- On glass, the phone shade is as dark as home's app drawer; it was lighter
  and showed more of the wallpaper's colour.
- With an app open, the dim behind recents no longer flashes dark while
  the card follows the finger: the engine drew a fading picture it reused
  at full opacity.
- Opening an app from home fades home's clock and icons out as the app
  grows, instead of hiding them at once when it fills the screen.
- A new swipe between the shade's notifications and quick settings catches
  the pages where they are, instead of snapping them to the end of the last
  swipe and starting again.
- The lock screen's PIN keys are live glass: a moving wallpaper shows
  through them.
- Turning a phone off, such as with a double tap, no longer shows the lock
  screen first: what was shown fades out to the dark picture, and the lock
  screen appears when the phone wakes.
- The screen turns off as soon as the dark picture is up, without the
  always-on profile's extra hold; `settle_ms` in
  `/etc/denial/ambient-display.json` is still accepted and no longer waited
  for.
- Waking from the always-on display over a moving wallpaper no longer
  fades out the darkness meant for a still wallpaper's subject.
- Input devices exist from the start of a session: after a restart or a
  resume, the touchscreen, keyboards and pointers were added only when some
  other input or udev event arrived, so until then the shell saw no keyboard
  and no pointer. The log names each device added or removed
  ([#297](https://github.com/denialwm/denial/issues/297)).
- An X11 window that asks to start fullscreen or maximized, as games and
  Steam's Big Picture do, now starts that way. Denial applied the state only
  when a window asked for it after it was shown, so these windows kept a
  normal frame under the top bar
  ([#299](https://github.com/denialwm/denial/issues/299)).
- A tray icon that the shell once failed to find, because its icon theme was
  not installed yet or the application named it before shipping it, is
  looked up again instead of staying blank until the shell restarts
  ([#237](https://github.com/denialwm/denial/issues/237)).
- On a phone, the volume keys and shoulder triggers no longer light the dark
  screen, so a brush in a pocket leaves it off. Only the power button and the
  double-tap wake do. The volume keys still change the volume while the
  screen is dark; a trigger does nothing then
  ([#307](https://github.com/denialwm/denial/issues/307)).
- A window restored on a phone or tablet no longer stays frozen on its last
  frame. A window that drew while minimized, as Chrome does, now shows that
  frame as soon as it is restored. Until then Denial kept showing the older
  frame and held its buffer, and Chrome draws again only once it gets that
  buffer back ([#297](https://github.com/denialwm/denial/issues/297)).
- A pen works on the shell: over the home screen, the launcher and the
  shell's other surfaces its tip taps and drags like a finger, and a drag
  that starts on the shell stays there until the tip lifts. Apps get the pen
  through tablet-v2 as before
  ([#290](https://github.com/denialwm/denial/issues/290)).
- A hardware keyboard types into the mobile lock screen's PIN pad and the
  SIM PIN pad: digits, the number pad, Backspace and Escape
  ([#290](https://github.com/denialwm/denial/issues/290)).
- The packaged session's log goes to the journal (`journalctl -t deniald`)
  instead of the display manager's session file, and without color codes,
  which made journald keep each record as binary data.
- Logging out and straight back in no longer leaves the authentication
  agent serving the session that ended, where `pkexec` and other PolicyKit
  prompts found no agent. When the user manager lingers, Denial now waits
  for the previous session's services to stop before starting its session
  target again.
- The `denial` package requires the engine it was built for. 0.6.9 talks to
  the engine through the scene composer, but still accepted the 0.6.8
  engine, which leaves the shell blank; the engine compatibility capability
  is now `denial-flutter-engine-abi=3.47.5.denial2`.
- The on-screen keyboard types the character on its key whatever the
  keyboard layout. It used to type through US key positions, so with French
  set `a` typed `q`. A character the layout reaches only with AltGr, such as
  `@` on the Italian layout, is typed with AltGr.
- A click through an app's transparent part, such as around a desktop pet,
  reaches the top bar or whatever else of the shell is below it. An X11
  window that lets clicks through part of itself is drawn without Denial's
  frame, rounded corners and shadow (#286).
- Qt and other Xlib apps under Xwayland are scaled: Denial also sets
  `Xft.dpi` in the X resources, which they read instead of XSETTINGS.
- A quick flick in mobile recents reaches the next card however short it
  is; it no longer springs back unless the finger slows before release.
- An app opening from its icon lets the icon go before it is twice its size,
  on a tablet as on a phone, not several times larger.
- Plugin Manager no longer reports a job as interrupted while its worker is
  still starting.
- On a large mobile screen the first row of home icons opens again: the
  closed status bar no longer takes touches below its own height.
- Logging in to Denial from LightDM no longer drops back to the greeter with
  "libseat did not activate the current TTY session". Display managers that
  start the session before logind activates it are now waited for, also with
  libseat 0.8 (#185).
- Returning to full brightness, and quitting Denial, restore the display's
  original gamma LUT instead of leaving the output dimmed (#176).
- When the session ends, Denial gives the systemd user manager back the
  environment it replaced, so a later Plasma login no longer waits about two
  minutes on the portal (#152).
- A monitor that disconnects while it sleeps no longer disconnects every
  Wayland client, Xwayland included, with "Invalid binding of wl_output".
- A client that renders faster than the display no longer stalls on buffers
  Denial held; Denial keeps only its newest frame.
- Coming back from another VT no longer logs "could not acquire Flutter
  embedder backing store ... MissingAuthorization".
- An output no longer stays black after a frame ends without presenting.
- When a shell bundle refresh fails, Denial starts the shell again.
- Presentation times stay in order on drivers that repeat the previous
  completion timestamp, such as msm.
- With Fcitx, a modifier released after the input method dropped its grab no
  longer stays held.
- The Plugin Manager runs with the Dart SDK it was built with, not whichever
  Dart comes first on `PATH`.
- Android apps under Droidloom no longer show a notification twice after it
  times out.
- Started through UWSM, Denial finds its logind session: `loginctl
  lock-session` locks it, logind sees whether it is locked, and it no longer
  retries the lookup every two seconds.
- In the stacking layout, moving or resizing a maximized window with Super
  and the mouse starts from its maximized size instead of snapping back to
  its earlier size first. Super+W and the restore button still bring the
  earlier size back.
- On a machine with two GPUs, Denial no longer opens the other card's driver:
  a session on a Radeon kept `/dev/nvidia0` open. Applications Denial starts
  can still use either GPU.

## [0.5.1] - 2026-10-11

Everything since 0.2.6. Releases 0.3.0 through 0.5.1 each published this
section as it stood at their tag.

### Added

- Denial can now compose its Flutter shell from typed built-in and external
  plugins. The optional `denial-plugin-manager` package provides the graphical
  manager, CLI, version-matched compiler kit, validated Apply/recovery flow,
  and Git-based installation without publishing Denial SDKs on pub.dev.
- After a Denial update, your plugins now come back on their own. Denial keeps
  them and their settings, rebuilds them for the new release in the
  background while its standard desktop runs, and switches back at a quiet
  moment without a logout. One notification follows the rebuild; if it cannot
  finish, it explains why and offers Try again, Check for updates, and Open
  Plugins, and it waits for a network connection when downloads are needed.
- Plugins now discovers the public `denialwm/denial-plugins` collection by
  default. Its first entry is the independently installable Windows-style
  Taskbar; catalog discovery never installs or enables a plugin automatically.
- Mouse & touchpad settings can now tune the scrolling layout's continuous
  three-finger swipe speed independently from two-finger content scrolling.
- Workspace transitions can now move horizontally or vertically, and
  four-finger workspace gestures work on either axis.
- Systemd-managed Denial sessions now launch standard XDG desktop autostart
  entries after the compositor and its discovered display endpoints are ready.
- Settings can configure environment variables for applications launched by
  Denial, globally or for a selected desktop application. Rust validates and
  atomically persists rules keyed by standard desktop-file IDs; variables can
  be set, set to an empty string, or removed without changing the compositor
  or systemd activation environment. Shortcut Application targets preserve the
  same identity and receive the selected application's rules.
- End-to-end fractional display scaling now keeps Flutter, native Wayland clients, and Xwayland sharp and consistently sized.
- `Super+Shift+S` now opens a compositor-native region screenshot workflow with direct Wayland screencopy support.
- Shortcuts can now toggle the focused window's always-on-top state in both
  stacking and managed layouts.
- Settings now runs as a built-in local Flutter application that can be launched from the desktop and mobile home surfaces.
- Mobile mode now has a dedicated wallpaper browser with preview, drag positioning, fine alignment controls, and per-display targeting.
- Simplified Chinese localization and a live language selector are now available throughout the shell and Settings.
- Appearance settings now include live wallpaper selection and physical cursor-size controls.
- The desktop system bar now hosts StatusNotifier/AppIndicator items and
  legacy XEmbed tray icons, including menus and pointer actions.
- Alpine Linux 3.24 is now a supported x86-64 package target, with native APK
  packages, OpenRC session integration, installation documentation, and a
  no-compile release-promotion path.

### Changed

- The reference desktop, top bar, launcher, and clock are first-party plugins
  built against the extracted `denial_sdk` and `denial_flutter_sdk` contracts.
  Release validation now builds and verifies the separate Plugin Manager for
  Pacman, APT, DNF, Alpine direct downloads, and Nix.
- Denial environment variables now prefer the consistent `DENIAL_*` prefix
  while accepting every existing `DENIA_*` spelling as a compatibility alias.
- Clipboard history now provides searchable text, image and file cards, drag-to-drop actions, privacy states, and accessible controls.
- KMS and rendering devices can now be selected independently, with automatic display-owned scanout allocation for split-GPU hardware.
- Flutter frame delivery now uses stricter backpressure, preserved logical damage, kernel presentation timing, and safer multi-output buffer ownership.
- The shell keyboard now routes text editing and native key actions correctly between local Flutter surfaces and Wayland clients.
- Window content rendering now cleanly separates embedded Flutter applications from compositor-supplied Wayland textures.
- Distribution guidance now documents a reusable packaging boundary and an initial Debian delivery plan.
- Branch and release validation now build and independently verify Alpine APK
  payloads in a pinned Alpine minirootfs on the CachyOS runner.

### Fixed

- KMS-only compositor builds now keep shared hotplug and Wayland behavior
  available without the Flutter shell, and scheduler setup supports musl's
  extended `sched_param` layout.
- Installed sessions now detect VMware `vmwgfx` render devices and select
  Mesa's KMS software renderer before GBM/EGL initialization, avoiding an
  immediate compositor abort when accelerated EGL is unavailable.
- Switching to a workspace with no focus history now activates a visible
  window, so focused-window shortcuts work before the first pointer click.
- Scrolling layouts now retain each workspace's active viewport, column order,
  and resized widths when workspace or output membership is reconciled.
- Direct-boot diagnostic sessions now detect unbound primary planes and start
  without requiring a predecessor framebuffer. `DENIAL_NO_PREDECESSOR=1`
  remains available to force that path on unusual DRM implementations.
- UI workspace setup now honors `DENIAL_CONTROL_TOOL` and
  `DENIAL_DEVELOPMENT_TOOL`, allowing installations outside `/usr/bin` to use
  the shell's built-in setup action.
- Delayed display edges can no longer replay stale frame ticks or supersede a ready Flutter frame before presentation.
- Mobile edge panels, status text, wallpaper queries, and local-application home-grid persistence now behave consistently across compact layouts.
- Denial now keeps the Wayland session alive when every DRM output disconnects
  and rebuilds the display state when an output returns.
- Physical keyboard lock LEDs now follow the compositor's XKB state.
- Overview transitions now interpolate window layout geometry without making
  frames and shadows jump to their destination before the animation finishes.

## [0.2.6] - 2026-08-07

### Added

- A compositor-integrated Impeller GLES path for Flutter's desktop-wide GBM
  atlas, including exact embedder FBO presentation, preserved partial damage,
  backdrop-filter support, native synchronization, and external-texture
  lifetime.
- Backdrop blur now has a configurable minimum effective window-opacity
  threshold, including an unconditional no-blur path for fully invisible
  windows.

### Changed

- Impeller is now Denial's default Flutter renderer. The retained Skia/Ganesh
  path remains available through `--flutter-renderer skia` or the packaged
  `DENIA_FLUTTER_RENDERER=skia` session override.
- High-rate external-texture frames now preserve precise rotating-atlas
  damage, reuse cached layer-diff metadata for only the dirty textures, and
  avoid redundant Ganesh flushes when cached texture bindings need no GL work.
- Output ticks use maintained per-output window membership, and output-control
  snapshots are rebuilt only after state changes.
- The guided Arch setup now stops after trusting the release key and adding
  the signed repository. Package installation remains an explicit
  `sudo pacman -Syu denial` command.
- Signed tags now provide package and user-visible runtime versions without a
  predictive Cargo, Dart, PKGBUILD, manual-page, or changelog version bump.
- `dev` candidates are never published. After an exact validated merge,
  `main` independently builds the production candidate; a later signed tag
  versions and publishes those exact compiled payloads without rebuilding.

### Fixed

- Managed X11 toplevels now always receive Denial's frame, rounded corners,
  and shadow, preventing decoration-free Xwayland windows from corrupting
  Impeller backdrop blur and shadow damage when minimized.
- Retained window-frame layers now include their shadow outset in partial
  repaint damage instead of clipping repair to the window's layout bounds.
- Denial now clears non-primary DRM planes inherited from the display manager
  before its first compositor frame, preventing a stale hardware cursor or
  overlay image from remaining latched above the Flutter desktop.
- Retained builder checkouts now run Flutter revision-transition hooks with
  the pinned depot_tools environment instead of depending on a host-global
  `vpython3` command.
- DPMS wake now absorbs transient connector disconnects while monitors retrain
  their links, preserving Wayland outputs and client windows across display
  power cycles.
- Fully opaque client content no longer requests backdrop blur merely because
  its shadow, rounded corners, or antialiased border carries alpha.
- Complex Flutter damage regions no longer collapse touching L-shaped output
  repairs into a full-atlas repaint.
- Failed local tag-signing attempts now reliably erase the decrypted recovery
  kit and temporary keyring after function scope unwinds.
- Arch packages now disable host-default debug-package rewriting explicitly,
  keeping tag-promoted payloads independent of the build host.

## [0.2.1] - 2026-07-29

### Added

- The optional UI development package now includes and enables the
  version-matched browser DevTools frontend for Flutter Inspector and
  performance profiling.

### Changed

- The native compositor plus Flutter's display and raster threads now request
  minimum-priority `SCHED_RR` only under a non-fatal realtime envelope, with
  RTKit-backed high-priority normal scheduling as the fallback. Realtime
  overruns demote Denial instead of terminating the graphical session;
  background workers and launched applications remain ordinary tasks.
- Signed release tags now directly version the Denial, Flutter Engine, and UI
  development archives. The engine's Flutter ABI remains separate metadata,
  and a Pacman epoch safely migrates from its former Flutter-numbered package.

### Fixed

- Powering off the final output now moves Flutter into its standard hidden
  lifecycle and cancels stale frame authorization. The shell stops producing
  invisible frames while Wayland applications remain alive for wake.

## [0.2.0] - 2026-07-27

### Added

- `denialctl`, a native compositor status, control, and recovery client which
  remains usable when the Flutter shell cannot render.
- A Developer page in Settings and a versioned native protocol for selecting,
  preparing, starting, inspecting, and restoring Flutter shell runtimes.
- In-process switching between the official optimized AOT shell and a JIT
  development shell without ending the Wayland session or its applications.
- The optional `denial-ui-development` package with a pinned JIT engine,
  curated Flutter and Dart tooling, locked shell dependencies, editor
  configuration, source metadata, and licenses.
- `denialctl ui setup`, which creates a version-matched editable Git checkout,
  prepares it with the packaged toolchain, selects it, and enters live
  development.
- VSCodium hot reload on save and Flutter Inspector support for the running
  desktop shell.
- `denial-session --start-locked` for autologin and direct-start setups which
  need Denial's native security gate closed before Flutter presents its first
  frame.
- A repository-owned guided installer which verifies the complete signing-key
  fingerprint, rejects conflicting Pacman configuration, and installs Denial
  through a normal full-system upgrade.

### Changed

- Denial's supported editor attachment is deliberately non-pausing. It keeps
  hot reload and Inspector functionality without granting DAP breakpoint,
  pause, stepping, or expression-evaluation control over the desktop isolate.
- Output configuration and runtime state now remain available through the
  native control path independently of Flutter Settings.
- Every login starts from the official optimized shell; live development must
  be enabled explicitly.
- The desktop shell is now the fail-safe default. The mobile shell is selected
  only by an exact, explicit `DENIA_SHELL_PROFILE=mobile` request.
- Normal display-manager sessions start unlocked after the display manager has
  authenticated the user; unattended startup can opt into Denial's own initial
  lock instead of imposing a duplicate password prompt on every login.
- Main-branch and signed-release validation now build, inspect, and retain the
  optional development package alongside the two required runtime packages.
- The packaged Flutter tool snapshot is built in a cleared, fixed environment
  and verified by checksum, preventing host locale, identity, and XDG settings
  from changing the development toolchain artifact.
- The packaged Flutter command-line tool now uses a deterministic AOT image
  and pinned `dartaotruntime`, removing host-specific warmed-JIT heap state
  while reducing its uncompressed payload.
- The Flutter tool snapshot now targets Dart's generic x86-64 CPU profile so
  development packages do not vary with builder-specific instruction sets.
- Flutter's optional package-map version metadata is now normalized to the
  pinned SDK version, so fresh and previously initialized toolchains produce
  the same development snapshot.
- The repository-level Rust toolchain pin now applies consistently to both the
  compositor and `cargo xtask`, including hardened builders with no default
  Rustup toolchain.
- Main validation now binds the exact verified push SHA to a local `main`
  branch so development packages record a cloneable source ref without
  weakening detached release-tag validation.
- Trusted `dev` pushes now run the complete production-shaped build, package,
  artifact, and independent-verification lane before promotion to `main`.
  Installable `dev` candidates use package release `0` and are excluded from
  the signed-tag publication path.
- Builder qualification now exercises Bubblewrap's private-network namespace
  before accepting work, and the runner permits the capability-free
  `AF_NETLINK` access required to initialize that isolated namespace.
- The alpha contribution policy now explicitly defers pull requests until
  Denial exits alpha while continuing to welcome issue reports and technical
  feedback.

### Safety and recovery

- Failed JIT preparation or startup falls back to the packaged optimized
  shell.
- `denialctl ui restore` provides a native recovery path from a terminal or
  virtual console.
- VM-service discovery remains authenticated, loopback-only, unadvertised over
  mDNS, and stored in a user-private runtime file.

### Known limitations

- Denial and `denial-ui-development` remain Arch Linux x86-64 public-alpha
  packages.
- Live development consumes substantially more storage, memory, and CPU than
  the optimized shell.
- Native file watching, one-click optimized custom builds, last-working custom
  rollback, and a stable third-party shell compatibility contract are not yet
  implemented.
- A custom Flutter shell and direct VM-service access are trusted local-user
  capabilities, not a sandbox for untrusted code.

[Unreleased]: https://github.com/denialwm/denial/compare/v0.2.6...HEAD
[0.2.6]: https://github.com/denialwm/denial/compare/v0.2.1...v0.2.6
[0.2.1]: https://github.com/denialwm/denial/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/denialwm/denial/compare/v0.1.0...v0.2.0
