# Denial always-on protocol v1

`denial-ambient-v1` (`compositor/protocol/denial-ambient-v1.xml`) lets an
app keep a picture on the always-on display, the dim clock a phone shows
while it is off: a pet in its room, a slow clock face, the weather.

Nothing in it is specific to one app.

## What the app does

1. Makes a layer surface (`zwlr_layer_shell_v1`) of the picture's size, in
   buffer pixels at scale 1, with an empty input region. Its namespace is
   the app's desktop entry id without `.desktop`, such as
   `org.example.Pet`: that is how the user's choice finds it.
2. Gives it the always-on role: `get_ambient_surface`. The surface is then
   never shown anywhere else, and its anchors, margins, layer and
   exclusive zone are ignored.
3. Says how often its picture is worth changing: `set_interval_hint`, in
   milliseconds.
4. Commits a first picture, so the shell knows it before the always-on
   display starts.
5. Waits. While the always-on clock shows, a `frame` event comes once each
   interval with the frame's show time and until time (`CLOCK_BOOTTIME`).
   The app draws its world as it looks at the show time and commits it.
   The first commit with a buffer after a frame answers it.

Between frames the app should not run at all. A picture that would not
change need not be sent: an unanswered frame leaves the last picture on
screen, and the display stays dark.

## How the user picks it

An app that can draw the always-on display says so in its desktop entry,
with the systemd user unit that keeps it running:

```ini
X-Denial-AlwaysOn=org.example.Pet.service
```

Settings lists the apps with that key. Picking one enables and starts its
unit, stops and disables the one picked before, and writes the choice in
`~/.config/denial/settings.json`:

| `lockScreen.alwaysOnContent` | The always-on display shows |
| --- | --- |
| `wallpaper` | The time and date over the darkened lock-screen picture, its subject lit |
| `clock` | The time and date on black |
| `app` | The same, with the always-on surface whose namespace is `lockScreen.alwaysOnApp`; without one, the clock on black |
| missing | The newest always-on surface, whatever its namespace; without one, the wallpaper, or the clock on black over a moving wallpaper |

A surface that is not chosen gets no `configure` and no `frame`, and never
lights the display. A choice made while the always-on display is up counts
from the next time it starts.

## Who decides what

| Part | Its job |
| --- | --- |
| The app | Draws, on the frame events and only then. Animates by the show time, never by counting frames |
| The compositor | Picks the surface that shows, by the user's choice. Grants it the interval: the app's hint rounded up to a whole number of seconds that divides a minute, a minute without a hint. Sends `configure` with it before the first frame and when it changes, then a `frame` on its grid in wall time, together with the clock's minute. Waits up to 300 ms for the app's answer before the minute's own refresh, so both share one wake |
| The shell | Shows that surface in the middle of the always-on display: scaled by the largest whole number within a share of the screen's width, nearest neighbour, cut to a squircle whose edge fades into the black, dimmed, and moved with the burn-in shift. Lights the output for each answered frame |

Only one app's picture shows at a time. A tap on it only wakes the phone.

Device, user and battery limits on the interval come later; `configure`
already lets them in. Until Settings has them, the presentation is tuned
in `~/.config/denial/ambient-picture.json`: `{"fade": 0.1, "corner": 0.5,
"width": 0.6, "brightness": 0.8}`.

## Animating at a low rate

Each frame is a photo of the app's world, held until the next.

- Anything that moves is a function of the show time.
- Anything periodic whose period is close to the interval, or a whole
  fraction of it, shows the same phase in every photo or crawls in slow
  motion. Give it a new pose per frame, from the frame's serial, or make
  it a still.
- Movement jumps, it never crawls: at a frame a minute, each photo finds
  a moving thing somewhere new.

## Shell wire

The compositor publishes the shown always-on surface as a layer in
`Window` (`protocol/denial.fbs`) with `ambient` set and `ambient_frame`, the
frame its current picture answers (zero before any). Other always-on
surfaces are not published. The SDK keeps the shown one apart from the
layer surfaces, in `ShellState.ambientSurface`.
