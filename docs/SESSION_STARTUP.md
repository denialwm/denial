# Session startup and locking

`denial-session` is the supported entry point for an installed Denial
session. It resolves the DRM device, initializes and validates the user's
output configuration, selects the packaged Flutter bundle, and then starts
`deniald`. Normal sessions should not invoke `deniald` directly.

## Display-manager sessions

The installed Wayland session entry starts Denial directly:

```sh
/usr/bin/denial-session
```

Once the compositor has selected its sockets, it publishes the complete
session environment to D-Bus activation. After the Flutter shell is alive and
every initial output has accepted a real atomic commit, Denial also publishes
the environment to an available systemd user manager and starts its packaged
`denial-session.target`. That target binds to the standard
`graphical-session.target`, allowing portals and other desktop services to
start against the discovered sockets. It pulls in and waits for
`graphical-session-pre.target` before the graphical session starts, then
starts systemd's
`xdg-desktop-autostart.target`, so the user manager launches the effective
desktop entries from `$XDG_CONFIG_HOME/autostart` and the `autostart` child of
every directory in `$XDG_CONFIG_DIRS` only after Denial is ready. Entries can
target Denial with `OnlyShowIn=Denial;`. Denial stops the graphical-session
target on shutdown, and the launcher provides a cleanup fallback after the
compositor process exits. It also restores the systemd user-manager environment
that preceded Denial, so its display, desktop, cursor and Qt platform-theme
values do not reach a later graphical session while the same user manager
remains alive.

That user manager outlives the login when the user lingers, and stopping the
target only queues the stop: a slow unit can hold it for its whole stop
timeout while the user is already logging in again. A start request would
replace the stop jobs still waiting, and units ordered to stop after the
target, such as `denial-polkit-agent.service`, would keep serving the login
that ended. So before a new login takes the display, Denial stops a
`denial-session.target` that is still up and waits up to 20 seconds for the
user manager's stop jobs to finish, then starts the target afresh.

The D-Bus-activated `denial-portal.service` is part of that target. It connects
to deniald's private appearance-state socket before owning the Settings portal
bus name, then stops when the compositor disconnects. XDG desktop portal
routing selects it for `org.freedesktop.impl.portal.Settings` with GTK as the
fallback for keys Denial does not implement, and for
`org.freedesktop.impl.portal.Access` with GTK as the fallback, and for
`org.freedesktop.impl.portal.RemoteDesktop`,
`org.freedesktop.impl.portal.ScreenCast` and
`org.freedesktop.impl.portal.Inhibit`. It also owns `org.freedesktop.ScreenSaver`
when no other program does, so apps that call it directly keep the screen on
too. No portal process is placed on the compositor render or input path.

Besides what apps ask for, two things hold idling off by themselves. Sound
that plays to the user, or a recording from a microphone, keeps the system
awake: a stream that is not paused, not muted and above silence holds idle
sleep, as an app holding suspend through the Inhibit portal does, while the
screen still goes dark and locks on time. And the focused full-screen window,
while it is shown and makes 10 frames a second or more for three seconds in a
row, keeps the screen on and unlocked like an app's inhibitor: a video or a
game that asked for nothing. It holds until two seconds after its last frame,
so a still full-screen window, a paused video or a terminal, idles as usual.

On a system without a systemd user manager, such as a runit system using
elogind, the launcher remains the session process parent and therefore owns
the compositor lifecycle directly. D-Bus-activated desktop services still
receive the same discovered Wayland, X11, desktop, and control endpoints.
The Denial portal D-Bus file also carries a direct `Exec` fallback, so its
lifetime remains bounded by the private compositor connection without
requiring a user service manager.

Denial does not implement a second XDG autostart runner. On systems without a
systemd user manager, desktop entries in the XDG autostart directories are not
started by Denial; use that system's session-service mechanism or an explicit
launcher instead. This does not affect D-Bus activation or applications
launched from the Denial shell.

The same publication is the readiness contract UWSM discovers when a user
elects to run Denial inside UWSM; no launcher flag or separate finalization
command is needed.

## Application environment

Denial can override the environment of processes launched by its application
launcher and native shortcuts. Configure the default rules and optional
per-application rules on the **App environment** page in Settings. A value
sets the variable, including to an empty string; **Hide variable** removes an
inherited variable from the child process.

Flutter does not open or write a configuration file. It submits the desired
rules through the settings bridge, and deniald validates and atomically commits
the `applicationEnvironment` object inside its Rust-owned
`$XDG_CONFIG_HOME/denial/settings.json` document. Its stored shape is:

```json
{
  "default": {
    "QT_QPA_PLATFORM": "wayland;xcb",
    "DISPLAY": null
  },
  "applications": {
    "org.mozilla.firefox.desktop": {
      "MOZ_ENABLE_WAYLAND": "1",
      "QT_QPA_PLATFORM": "wayland"
    }
  }
}
```

The document may also be edited directly while Denial is running. Denial
watches the containing directory, validates the complete saved document, and
applies valid changes live. `version` and `revision` are Denial-owned metadata;
an editor does not need to increment `revision`. Invalid edits are left intact
for correction and do not replace the running last known-good settings.
Deleting the file restores and recreates the defaults.

The `default` map applies to every process launched by Denial. Each entry in
`applications` is a delta keyed by the standard freedesktop desktop-file ID;
it applies after the default map when that desktop entry is launched from the
shell. Deleting a per-application rule restores inheritance from `default`.
Shortcuts configured with the **Application** target carry the same desktop-file
identity and therefore receive that application's map. Raw **Program** and
**Shell command** shortcuts are generic commands and receive only the default
map. Denial does not edit desktop files or guess application identity from
executable names.

Settings lists the effective launchable desktop entries from the XDG data
directories and retains configured IDs whose desktop files have disappeared,
so stale rules can still be removed. Values are literal: Denial does not
perform shell expansion. The authoritative settings document is read for
every new launch, so changes affect subsequent launches without restarting the
compositor. Invalid environment data is rejected before Rust writes it. An
invalid settings file encountered at launch is reported in the Denial log and
ignored rather than making the application launcher unusable.

These overrides intentionally do not change deniald's own environment and are
not published to systemd or D-Bus activation. Consequently, they do not affect
applications launched through `xdg-desktop-autostart.target`. Put variables in
the login environment instead when every process in the graphical session must
inherit them.

## Running out of memory

Every open window goes with the compositor, so running out of memory never
ends a Denial session. At startup `deniald` asks systemd for
`denial-protect@PID.service`, which the package's polkit rule allows without a
password. It runs `denial-protect-session` as root, which

- sets `oom_score_adj` to -1000 for `deniald`, Xwayland and what started them
  in the same login, so the kernel's OOM killer never picks them;
- marks their control group for systemd-oomd with `ManagedOOMPreference=omit`.

The exemption is Denial's alone. An application it launches gets 200, as the
user's own systemd services do, and a scope of its own under `app.slice`
(`denial-NAME-PID.scope`), so both killers take the program that used up the
memory. Those scopes belong to the user's systemd: a program left running at
logout ends with it unless the user lingers (`loginctl enable-linger`).

Without systemd there is no systemd-oomd, and the kernel takes every launched
application before Denial.

```sh
systemctl status 'denial-protect@*'
cat /proc/$(pgrep -x deniald)/oom_score_adj   # -1000
```

## Clipboard display boundary

Denial authorizes clipboard reads according to the display backend that owns
keyboard focus. When a native Wayland surface is focused, every X11 request for
the Wayland-owned clipboard is rejected, including requests from a hidden Xlib
client in the same process tree. Native Wayland applications must read through
the Wayland data-device protocol instead of using Xwayland as a side channel.

Hybrid applications must therefore select their native Wayland window and
clipboard backend. For example, launch Linux QQ with
`--ozone-platform=wayland`; merely running inside a Wayland session does not
prevent QQ from selecting Xwayland for its windows. Any hidden Xlib clipboard
reader still receives an ordinary failed X11 selection response and is not
treated as part of the focused Wayland client.

Session clipboard tools may publish and observe the clipboard through both
`ext-data-control-v1` and `zwlr-data-control-v1`. This lets tools such as
`wl-copy` own data without mapping a temporary surface and taking keyboard
focus merely to obtain a data-device serial.

When an Xwayland window owns keyboard focus, Denial instead permits clipboard
reads from that shared Xwayland server. X11 clients within the server form one
legacy trust domain because upstream Smithay does not identify the requesting
client in its selection policy callback. X11 clients that own a selection
remain able to export it to Wayland; the focus policy controls reads from a
clipboard that Denial has published into Xwayland.

Before launching an application, Denial checks Xwayland's `XIM_SERVERS`
registrations when neither the inherited environment nor the applicable
application-environment rules select `XMODIFIERS`. If exactly one registered
XIM server still owns its advertised selection, Denial derives the standard
`@im=...` modifier for that launch. Stale, missing, or ambiguous registrations
are ignored. This makes an already-running Fcitx, IBus, or other conforming XIM
server available to Denial-launched Xwayland applications without requiring a
manual environment override.

GTK input-method selection is scoped to the display backend instead of being
forced into every child process through `GTK_IM_MODULE`. Native Wayland GTK
applications leave that variable unset and automatically select GTK's Wayland
text-input path. Denial publishes `Gtk/IMModule=xim` through the XSettings
manager owned by Xwayland, so GTK applications using X11 select the standard
XIM bridge without a per-application override. An inherited or configured
`GTK_IM_MODULE` still takes precedence over XSettings. Discovery of the active
XIM server and launch-time `XMODIFIERS` selection remain conditional as
described above.

## Qt application theming

Qt does not necessarily consult the desktop Settings portal merely because the
portal is available. Denial therefore selects Qt's standard portal-backed
platform theme provider by default:

```sh
QT_QPA_PLATFORMTHEME=xdgdesktopportal
```

The launcher exports that value before starting the compositor. Denial also
publishes it with the discovered Wayland/X11 endpoints to D-Bus and systemd
activation, and applies it to applications launched directly by the shell.
The provider reads `org.freedesktop.appearance/color-scheme`; Denial does not
write KDE's `kdeglobals`, force a Qt widget style, or duplicate dark/light
palette state in an environment variable.

An inherited value or an assignment in `/etc/denial/session.conf` takes
precedence. For example, `QT_QPA_PLATFORMTHEME=kde` selects an installed KDE
provider, while `QT_QPA_PLATFORMTHEME=` deliberately restores Qt's toolkit
default. A session restart is required because the provider is selected when
each Qt process starts. Colour-scheme changes inside Denial Settings remain
live for portal-aware providers and do not require restarting the session.

This path starts unlocked. That is intentional: a display manager such as GDM
or SDDM has already authenticated the user before it launches the selected
session. Adding another startup lock to that entry would normally ask for the
same password twice without establishing a stronger login boundary.

## Boot animation

A boot animation that is still on screen when the session starts, such as the
one Phonewave phones show from their early userspace, keeps the FIFO
`/run/boot-animation`, locked while it shows. Before the first start of
`deniald`, the launcher writes to it to ask for the animation's end and waits
for the lock, two seconds at most, so the animation leaves the screen before
Denial takes it. Without that FIFO, or when nothing holds its lock, the launcher
goes on at once.

## Autologin and direct startup

If a session manager starts Denial without authenticating the user first, it
must request Denial's own startup lock:

```sh
/usr/bin/denial-session --start-locked
```

`--start-locked` initializes the native authentication state and security gate
as locked before Flutter starts. The shell's first visual state is therefore
the lock screen, and the user must authenticate through Denial's password or
fingerprint unlock flow before using the session.

For example, a greetd autologin can use:

```toml
[initial_session]
command = "/usr/bin/denial-session --start-locked"
user = "alice"
```

The regular, authenticated greeter path should continue to launch
`denial-session` without `--start-locked`.

A service that starts Denial again by itself, for an update or after a crash,
can have the session come back as it was, locked or unlocked, for as long as
the device stays on. It gives Denial the directory `/run/denial`, owned by the
session's user:

```ini
[Service]
ExecStart=/usr/bin/denial-session --start-locked
RuntimeDirectory=denial
RuntimeDirectoryMode=0700
RuntimeDirectoryPreserve=yes
```

There Denial keeps the file `unlocked` exactly while the session is unlocked.
The first start after a boot finds none and is locked; without the directory
every start is. An encrypted home that waits for its PIN is locked whatever
the file says, and that PIN opens the session too. Setup (see "First start")
never locks and leaves the session it hands over unlocked. An account without
a password, fingerprint or PIN opens the lock screen with a swipe.

A session started this way gave no password to a display manager, so a keyring
that opens with the login password stays closed. Unlocking with the password
runs the authentication step of the `login` PAM service: a keyring module in
that stack, such as `pam_gnome_keyring.so`, opens the keyring then. Denial
checks a PIN itself, outside PAM. To open a keyring with the PIN, set the
keyring's password to the PIN and add the service `denial-pin`:

```text
# /etc/pam.d/denial-pin
auth optional pam_exec.so expose_authtok quiet /usr/bin/true
auth optional pam_gnome_keyring.so
```

Such a module reads a password an earlier module has asked for and never asks
itself, so `pam_exec.so` stands before it: it takes the PIN from Denial and
keeps it for the modules after it. The program it runs needs its full path;
where there is no `/usr/bin/true`, as on NixOS, name another that does nothing.

With GNOME Keyring, two more things have to be right:

- its daemon already runs when the PIN is entered, for example from a user unit
  that starts with the session. Leave `auto_start` off the module, or it starts
  a second daemon;
- the keyring's id is `login`, in lower case. For any other id the module makes
  a second, empty keyring.

Where this service exists, Denial runs its authentication step with every PIN
that unlocked the session, after the lock screen opened. Its result does not
affect the unlock. A keyring opened this way is only as strong as the PIN.
Fingerprints open no keyring.

Denial handles logind and elogind session `Lock` requests, including
`loginctl lock-session` and `loginctl lock-sessions`, through the same native
security gate as an explicit shell lock. It resolves its own session by PID,
accepts signals only from logind's unique bus owner for that session, and
publishes `LockedHint` after lock and unlock transitions. The camera opens
over the lock screen only once logind has taken the hint
(`LOCK_SCREEN_CAMERA.md`). Logind `Unlock`
signals do not unlock Denial; password or fingerprint authentication is still
required.

Automatic idle, power-button display-off, and suspend locks check cached account
capability before locking. For the default `login` PAM service, Denial queries
AccountsService, falling back to the native user's read-only `passwd -S` status
when that service is unavailable. A locked password, an absent password, or a
password which must be set at next login disables automatic locking unless an
enrolled fingerprint can also pass PAM account validation. Denial logs a warning
when it skips automatic locking. Display blanking and suspend still work.
Explicit shell locks, logind locks, and `--start-locked` remain unconditional.

The probe runs off the compositor thread, checks again every 30 seconds, and
defers automatic locking until its initial check finishes. Unknown account
metadata and a custom `DENIAL_PAM_SERVICE` retain the configured locking policy;
local account metadata cannot establish what an arbitrary PAM stack supports.
A failed metadata refresh retains a previously known unavailable unlock method.
This is an advisory check, not proof that a password or biometric will succeed.

For simultaneous lock and display-off deadlines, the native input gate closes
immediately and the output scheduler stops new submissions before powering off.
On locked wake, Flutter resumes rendering while KMS remains physically off.
The `denial/lock_frame` handshake asks the secure stage to settle its lock
entrance, then acknowledge the current wake token after layout. Only subsequent
render authorizations carry that token. Earlier frames are discarded with their
GPU fence ownership preserved; a matching frame must finish rendering before it
can perform the KMS wake modeset. Re-lock and a new wake invalidate old tokens.
This avoids showing the desktop on wake or flashing the lock UI before power-off.
Native and Flutter bundles must both support this handshake; a missing or stale
acknowledgement keeps a locked display off rather than presenting old content.

Denial also holds a logind-compatible `sleep` delay inhibitor and observes
`PrepareForSleep` for system suspend and hibernation. Before releasing that
inhibitor, the native authentication gate closes when automatic locking is
available, and every output which was on
is cleared through DRM DPMS. After resume, only those outputs are restored. For
a locked session, the same lock-frame handshake keeps KMS off until Flutter has
produced a fresh lock frame. This covers sleep requested by Denial, logind idle policy, lid
switches, and external logind clients without flashing the lock screen before
the display goes black.

## First start

A system that starts Denial before it has a person's account runs the session
as a system account of its own and names its account helper:

```ini
Environment=DENIAL_FIRST_USER_HELPER=/usr/lib/phonewave-system/first-user
```

While the variable holds an absolute path, the shell covers its scene with
setup instead of the lock screen and home: language, time zone, Wi-Fi, the
person's name and username, a password, a lock PIN and the device's name,
then a fingerprint where the device has a reader and the person chose a PIN.
The PIN and the fingerprint may be skipped. The language applies to setup at
once. The session never locks while the variable is set: there is no account
to lock yet, so a timed-out screen just turns off, without the lock screen's
always-on picture. Finishing runs, through pkexec,

```sh
HELPER USERNAME FULL_NAME DEVICE_NAME LANGUAGE TIME_ZONE
```

with the password as the first line of standard input and the PIN, six
digits or empty for none, as the second. `LANGUAGE` is `en` or `zh`; an empty
`TIME_ZONE` keeps the system's. The helper makes the account, password
included, in one step. Its exit status: 0 made; 4 made, but the device's
name, time zone or language failed; 5 made, but the PIN was not set; 3 an
account already exists; 2 it refused what it was given; anything else the
account was not made. pkexec's 126 and 127 mean polkit did not allow the
helper. Setup shows the failure and stays, so the person can change what was
refused and finish again; with status 5 it says so and finishes without the
PIN.

`HELPER --zone TIME_ZONE` runs when the person leaves the time zone step,
before Wi-Fi shows: it sets the zone, and where the system can, the country
whose rules the Wi-Fi radios follow. Setup goes on whatever it answers. Each
touch the reader takes while a finger is added gives a haptic tap, so the
person knows when to lift.

`HELPER --fingerprint` runs `deniald --fingerprint-settings` for the new
account, its PIN the key as in Settings, and `HELPER --start` starts the
session again as that account once setup is done.

The system's polkit rules must let the setup account run the helper and add
Wi-Fi connections without a password, and the helper must refuse once a
person's account exists. Without the variable Denial never shows setup.

## Fingerprint unlock

When fprintd is installed and the session user already has a fingerprint
registered, Denial automatically verifies fingerprints while locked, including
with `--start-locked`. A completed match unlocks the existing Flutter lock
screen after PAM account validation succeeds. Successful unlock also wakes
outputs blanked by Denial and resets the idle deadlines, including when no
keyboard or pointer input occurred. Password authentication remains available
in parallel.

When a fingerprint is validated with the display off, Denial keeps the session
locked while waking the output, then waits 150 ms after the wake frame before
publishing success. This lets the unlock animation run on the lit display.
An already-lit display unlocks immediately. A new lock request cancels any
validated fingerprint waiting for display wake.

Denial talks directly to fprintd on the system bus, using the session user's
identity and the distribution's existing PolicyKit rules. No PAM fingerprint
module or additional PolicyKit grant is needed for this integration. On Arch,
install the optional `fprintd` package, which pulls in the libfprint drivers.
Missing hardware, absent enrollment, denied authorization, and service failures
leave password unlock available. While locked, unavailable-reader retries start
after one second and back off to at most 30 seconds. This avoids a long initial
delay when session authorization is still being established during startup.
Wrong fingers are counted from the last unlock, on the lock screen and for
applications together, and locking again does not clear them. The fifth opens
the PIN keypad, which says why, and from then on only the PIN or password
unlocks. The lock screen still marks the sensor, but any finger, the right one
too, only opens the keypad again and lights a dark screen for it. While the
keypad is open, Denial keeps fprintd's device claimed without scanning, so no
other client can try fingers on it. An application that asks once the session
is unlocked hears that the reader is unavailable until the next typed unlock.
Before the fifth, a rejected scan shows a localized “Fingerprint not
recognized” banner for four seconds, including before the password panel is
opened. This advisory event preserves the active password prompt and input
focus; unlock clears the banner.

The native authentication worker owns each verification and binds it to the
current lock epoch and fprintd's unique bus owner. Unlock, re-lock, and shutdown
invalidate the scan; cleanup stops verification and releases the sensor.
Fingerprint success also cancels a pending password conversation. Flutter has
no command that can assert a fingerprint match or bypass the security gate.

Settings shows a Fingerprint section only while fprintd reports a device.
Changing fingers takes the lock PIN, since Denial's lock screen leaves the
reader off without one: Settings checks it with `deniald --lock-pin check`,
the PIN on the helper's input, never in its arguments or logs. Settings then
claims fprintd's device as the session's user and calls `EnrollStart`,
`DeleteEnrolledFinger` and `ListEnrolledFingers` itself. fprintd's own polkit
action, `net.reactivated.fprint.device.enroll`, asks for the account password
before it adds or removes a finger: the PIN check is Settings' own and binds
no other program. Denial ships no rule that loosens it. Enrollment reports scan progress and supports cancellation.
Leaving the section releases the device; the PIN is asked again after five
minutes.

Where a Gatekeeper keeps the lock PIN (NX809J, below), the reader adds a
finger only once the PIN is proven to it, which needs root. There Settings
runs `sudo -n -- deniald --fingerprint-settings` over private stdin/stdout
pipes instead. The helper checks the PIN itself before reading any
enrolled-finger metadata, and accepts only listing, enrollment and deletion
of a named finger, and cancellation, for the invoking user.

The isolated fprintd mock tests run as part of `tools/denial-pc test`. They never
access the system bus or real fingerprint hardware. For the focused Rust suite:

```sh
cd compositor
DENIAL_FPRINT_TEST_BUS=1 dbus-run-session -- \
  cargo test --locked --features flutter --bin deniald authentication::
```

## Native PIN authorization

Where a phone has a hardware PIN provider, its socket is
`/run/gatekeeper/worker.sock`, and `deniald --lock-pin` uses it; without the
socket the PIN stays in software. Phonewave's `goodix-gatekeeper.socket` is
one: socket-activated, one root `goodix-gatekeeper-worker` per connection,
the socket mode 0660 for the `gatekeeper` group, which the phone's user is
in. Denial checks the server's root peer credentials. The enrollment broker
of `deniald --fingerprint-settings` listens in `/run/fingerprint-enroll`.

The user's existing lock-PIN state file stores a version-2 record containing
PIN length, enabled state, native namespace 941003, returned secure user ID and
opaque handle. PIN bytes and HATs are never stored in that record. Changes use
the current PIN and preserve the SID; credential changes are serialized and
records are replaced atomically with fsync. Native checks fail when the provider
fails. Disabling PIN unlock keeps the handle for authenticated re-enablement;
a missing/corrupt handle requires explicit recovery, not automatic enrollment.

Fingerprint settings continues using fprintd's standard `EnrollStart`. Its
privileged session accepts the entered PIN on a separate private input line,
then creates a root-only one-enrollment broker before calling `EnrollStart`.
The native sensor worker submits its fresh challenge directly to that broker.
The broker asks Gatekeeper to verify the PIN for the challenge and returns the
69-byte signed HAT to the same sensor session. The worker consumes it internally,
so the libfprint helper sees the normal prepared/capture/progress records.
There is no PIN/HAT argument added to fprintd, and the broker does not publish
a reusable authorization ticket. Cancellation and completion remove the broker;
trusted PIN rejection and retry delays are reported separately.

This code is host-tested and cross-compiled. Real PIN provisioning, signed-token
acceptance and complete NX809J enrollment/matching still need hardware
validation and the NX809J libfprint/helper adapter. No deployment or credential
provisioning is performed by the build.

## Renderer selection

Denial renders the shell and composes output frames with Vulkan, or does both
with GLES on a GPU Vulkan cannot open ([Stagecraft](STAGECRAFT.md)).
`DENIAL_NO_VULKAN=1` selects GLES on any GPU, for diagnostics; software
rendering always uses GLES. The Flutter engine is a Slimpeller build: Skia's
Ganesh and Graphite renderers are not compiled in.

Denial environment variables use the `DENIAL_*` prefix. The former `DENIA_*`
spellings remain compatibility aliases during the transition; when both forms
are present, the `DENIAL_*` value takes precedence.

Machines whose display controller and GPU are exposed as different DRM nodes
can select the render node independently in `/etc/denial/session.conf`:

```sh
DENIAL_DRM_DEVICE=/dev/dri/card0
DENIAL_RENDER_DEVICE=/dev/dri/renderD128
```

Denial keeps KMS and scanout on `DENIAL_DRM_DEVICE`; GBM allocation and shell
rendering use `DENIAL_RENDER_DEVICE`. When the render override is
unset, both paths continue to use the KMS device.

When the effective render device uses the VMware `vmwgfx` kernel driver, the
installed launcher automatically passes `--software-rendering`. Mesa then uses
its KMS software rasterizer for GBM/EGL while `vmwgfx` continues to own KMS
scanout. This compatibility path avoids depending on VMware's accelerated EGL
display, which can be unavailable even when the virtual display has working
modesetting. `denial-session --check` reports the detected kernel driver and
the selected Mesa policy.

An explicitly inherited `LIBGL_ALWAYS_SOFTWARE` value or an assignment in
`/etc/denial/session.conf` takes precedence over that automatic choice. Set it
to `0` to retry VMware acceleration for diagnostics, or to `1` to force Mesa
software rendering on another driver. Direct `deniald` diagnostics can request
the same software path with `--software-rendering`.

## Xwayland scaling compatibility

Xwayland uses Denial's exact fractional output density by default. This lets
DPI-aware X11 applications render directly at scales such as 125% instead of
rendering at 200% and being reduced by the compositor.

An application that cannot handle fractional X11 DPI can use the former
integer-upscale compatibility behavior for the whole session:

```sh
DENIAL_XWAYLAND_SCALE_MODE=integer
```

The accepted values are `fractional` (the default) and `integer`. A session
restart is required because the mode is selected when Xwayland starts.

## Supported launcher modes

| Invocation | Result |
| --- | --- |
| `denial-session` | Start the packaged desktop after an authenticated display-manager login |
| `denial-session --check` | Validate the installation, discovered session lifecycle, bundle, output configuration, DRM and Mesa renderer selection, Qt platform theme, and Xwayland without starting a compositor |
| `denial-session --start-locked` | Start with Denial's native security gate and Flutter lock screen already locked, or as the session was where the service keeps `/run/denial` |

`denial-session` forwards other arguments to `deniald`. Those lower-level
switches exist for controlled development and compositor diagnostics and are
not the stable end-user configuration interface. Run `deniald --help` to
inspect the options provided by the installed build; persistent user settings
belong in Denial Settings, while administrator overrides belong in
`/etc/denial/session.conf`.
