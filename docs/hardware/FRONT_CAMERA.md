# The front camera

Nothing the kernel offers says where a phone's front camera is in its screen, so
whoever builds the system for a phone says it in `/etc/denial/front-camera.json`:

```json
{
  "panel_width": 1264,
  "panel_height": 2780,
  "center_x": 632,
  "center_y": 79
}
```

- `panel_width` and `panel_height`: the panel's pixels, with the phone upright.
- `center_x` and `center_y`: the middle of the camera in those pixels, from the
  top left. A fraction of a pixel is fine.
- `radius`: how far the hole reaches from there, in the same pixels. Without it the
  camera counts as 4% of the screen's width, which is more than most take.
- `under_display`: `true` for a camera behind the pixels, where nothing of it is seen.
  Leave it out for a hole in the screen.

Without the file, or with a place that is not on the panel, there is no camera as
far as Denial knows. A tablet with its camera in the frame needs no file. The shell
reads it once, as it starts.

With the phone upright, the clock and the marks of the status bar and of the lock
screen are level with the camera, as far as the bar is tall, and begin after one in
a corner. The icons of waiting notifications, after the clock, end before one in the
middle. A camera behind the pixels changes nothing there. The corners themselves
have [a file of their own](SCREEN_CORNERS.md), and so does
[the bar's height](STATUS_BAR.md), for a camera that reaches below it.

The desktop's bar on the phone's own screen keeps everything beside the camera,
whichever edge the bar is on and however the phone is turned. With a camera in the
middle the workspaces and the tray are before it and the cards after it.

`frontCameraProvider` in `environment.dart` gives it to plugins, as fractions of the
upright screen, so it holds at any scale. `holeIn` says where the hole is in an
output as it is turned now, and that a monitor has none. Mix's island sits around a camera in the middle
with it, and is glass from the start on a phone whose camera is under the display.
What the user sets on the island's page counts from there. With a camera in a corner
the island stays in the middle, on purpose: [Mix's README](../../plugins/denial_mix/README.md#the-island)
says why.
