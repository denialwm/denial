# The screen's corners

Nothing the kernel offers says how round the corners of a phone's screen are, so
whoever builds the system for a phone says it in `/etc/denial/screen-corners.json`:

```json
{
  "panel_width": 1272,
  "radius": 176
}
```

- `panel_width`: the panel's shorter side in pixels.
- `radius`: the radius of the top corners in those pixels. Where a corner is not
  quite round, take the circle that follows it best. Android has it as
  `rounded_corner_radius`.

Without the file, or with a radius that does not fit the panel, the corners are
square as far as Denial knows. The shell reads it once, as it starts.

The clock and the marks of the status bar and of the lock screen stay clear of the
corners with it. How far in they go follows from where the glass begins at their
height, so there is no setting for it.

`screenCornersProvider` in `environment.dart` gives it to plugins, as a fraction of
the screen's shorter side, so it holds at any scale. `insetAt` says how far in the
glass begins at a height.
