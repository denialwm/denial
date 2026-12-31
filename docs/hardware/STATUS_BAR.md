# The status bar's height

A phone's status bar is 48 logical pixels tall. Where the front camera reaches
below that, apps would begin under the hole, so whoever builds the system for the
phone may say in `/etc/denial/status-bar.json` how far down the bar goes:

```json
{
  "panel_width": 1080,
  "height": 120
}
```

- `panel_width`: the panel's shorter side in pixels.
- `height`: the height of the bar in those pixels, from the top of the panel, with
  the phone upright. For a camera in the way, its lowest pixel and a few more.

Both are whole numbers. The hole stays where it is in the glass, whatever the
display's scale, and so does the end of the bar: 120 pixels are 60 logical ones at
scale 2 and 54 at 2.25, rounded up to a whole one. The bar never gets shorter than
the 48 its clock and marks need, so at a scale of 2.5 and more this one is as usual.

Only the phone's own upright screen has the taller bar. On its side the camera is
not at the top, and a monitor has none: there the bar is 48.

Without the file the bar is 48 everywhere. So it is with a file that makes no sense,
a height of zero or of more than a quarter of the panel's width among them, and
Denial says so once in its log. Denial and its shell each read the file once, as
they start.

Everything follows from it: where apps begin and what they are told of the bar
([MOBILE_APP_INSETS.md](../MOBILE_APP_INSETS.md)), Android apps among them, split
apps, home, and how far down the clock and the marks can go to be level with
[the camera](FRONT_CAMERA.md).
