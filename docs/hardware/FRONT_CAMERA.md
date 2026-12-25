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
- `under_display`: `true` for a camera behind the pixels, where nothing of it is seen.
  Leave it out for a hole in the screen.

Without the file, or with a place that is not on the panel, there is no camera as
far as Denial knows. A tablet with its camera in the frame needs no file. The shell
reads it once, as it starts.

`frontCameraProvider` in `environment.dart` gives it to plugins, as fractions of the
screen, so it holds at any scale. Mix's island sits around the camera with it, and
is glass from the start on a phone whose camera is under the display. What the user
sets on the island's page counts from there.
