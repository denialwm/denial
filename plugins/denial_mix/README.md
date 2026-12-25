# Mix

Denial's own theme engine. For each piece of the shell it lets the user pick a
drawing in Settings: Denial's own, or one of the components for that piece.

| Piece | Drawings that come with Mix |
| --- | --- |
| Volume and brightness | Slim |
| Lock screen clock | Dial |
| Battery | Ring |
| Media seek bar | Wave, Glow, Slim |

Everything starts on Denial's own drawing, so turning Mix on changes nothing
until the user picks something.

Other plugins add drawings by providing `ShellComponent` from
`package:denial_flutter_sdk/theme_engine.dart`. When the plugin a choice came
from is gone, Denial's drawing shows, and the choice counts again when the plugin
is back.

Only one theme engine can be selected at a time: turn Mix off to use another.
Mix uses nothing but the public SDK, so it is also the example for writing one.
See "Change how the shell looks" in `docs/PLUGIN_DEVELOPMENT.md`.
