# The camera over the lock screen

The two buttons at the bottom of a phone's lock screen
(`lockScreen.shortcutLeft` and `lockScreen.shortcutRight`: `none`,
`flashlight`, `camera` or `app:<desktop entry id>`) start with a press and
hold. The flashlight switches at once. An app asks for the PIN, then opens.
The camera (`lockScreen.cameraApp`, by default `org.denialwm.Camera`) opens
over the lock screen without the PIN when Denial lets it, and asks for the
PIN as any app otherwise.

`compositor/src/bin/deniald/lock_camera.rs` decides. The shell only asks, and
says when the person left (`denial/lock_camera` in
`protocol/CHANNEL_INVENTORY.md`). The phone stays locked under the camera:
the keyboard, the clipboard, the other windows and screenshots stay as the
lock screen has them.

## What a camera app needs

- `X-Denial-LockScreen=camera` in its desktop entry, installed in
  `/usr/share/applications` or `/usr/local/share/applications` as a file only
  root can write. The program `Exec` names has to be such a file too. An
  entry in the person's home, a Flatpak's included, asks for the PIN.
- Each start runs as a process of its own and opens a window of its own whose
  app id is the entry's. Only a window of the process Denial started for this
  lock shows, so an app that hands over to one already running never does.
- It draws within 8 seconds.
- While logind's `LockedHint` is true for the session, or cannot be read, it
  shows nothing older than the lock and leads to no other app. Denial starts
  it only once logind has the hint. Start out locked, before the first frame,
  and take the hint back in while running: the phone can unlock under the app
  and lock again.

## When it ends

The window goes back under the lock screen, minimized, when the person swipes
up or in from a side, when the screen turns off or shows the always-on
picture, and when a call or a ringing alarm needs the lock screen. Closing or
minimizing the window ends it too. When the phone unlocks under it, the app
stays in front as any other.
