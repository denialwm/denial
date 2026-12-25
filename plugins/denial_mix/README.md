# Mix

Denial's own theme engine. For each piece of the shell it lets the user pick a
drawing in Settings: Denial's own, or one of the components for that piece.

| Piece | Drawings that come with Mix |
| --- | --- |
| App icons | Circle, Squircle, Rounded square, Square, Teardrop, Hexagon, Flower, Cookie |
| Volume and brightness | Slim |
| Lock screen clock | Dial |
| Battery | Ring |
| Media seek bar | Wave, Glow, Slim |

Everything starts on Denial's own drawing, so turning Mix on changes nothing
until the user picks something.

App icons have two more choices, which also work with Denial's own shape:

- **Colors**: the application's own, the accent color, tinted, gray or glass. A
  plugin's drawing keeps its own colors.
- **Pack**: any icon theme installed on the system, such as Papirus. An
  application the pack does not know keeps its icon. It also applies under a
  plugin's drawing. Settings lists a pack installed since once the shell starts
  again.

Mix draws each icon again once and keeps the result, so showing one costs the
same as before. No file is written.

Other plugins add drawings by providing `ShellComponent` from
`package:denial_flutter_sdk/theme_engine.dart`. When the plugin a choice came
from is gone, Denial's drawing shows, and the choice counts again when the plugin
is back.

Only one theme engine can be selected at a time: turn Mix off to use another.
Mix uses nothing but the public SDK, so it is also the example for writing one.
See "Change how the shell looks" in `docs/PLUGIN_DEVELOPMENT.md`.
