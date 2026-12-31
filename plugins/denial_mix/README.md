# Mix

Denial's own theme engine. For each part of the shell it lets the user pick in
Settings: Denial's own, or one of the components for that part.

| Part | What comes with Mix |
| --- | --- |
| App icons | Circle, Squircle, Rounded square, Square, Teardrop, Hexagon, Flower, Cookie |
| Volume and brightness | Slim |
| Lock screen clock | Dial |
| Battery | Ring |
| Media seek bar | Wave, Glow, Slim |
| Apps opening and closing | Quick, Calm, Bouncy, Arc, From below, From the middle |
| Lock screen leaving | Curtain, Down, Left, Right, Shrink, Grow, Fall |
| Home after unlocking | Pop, Burst, Rise, Rain, From the sides, Deal, Whirl, Gather, Flip |

All of these start on Denial's own. What Mix brings from the start is the island,
on phones and tablets, and the highlight color, which is the accent color until
the user picks another, in the icons of Denial's own apps.

App icons have five more choices, which also work with Denial's own shape:

- **Colors**: the application's own, the highlight color, tinted with it, gray or
  glass. A plugin's drawing keeps its own colors.
- **Highlight color**: the accent color, or any other, black and white included. It
  changes the icons and nothing else.
- **Denial's app icons**: light, also in the dark theme, or dark.
- **Highlight Denial's apps**: the light icons of Denial's own apps have the
  highlight color itself in place of their strong purple and a pale tint of it in
  place of their lavender; the dark ones have it in place of the lavender. A
  color that would be lost on the tile goes darker or lighter, so white is gray on
  the white tile, and black on the dark one. On at the start, and only while
  Colors is on the application's own.
- **Pack**: any icon theme installed on the system, such as Papirus. An
  application the pack does not know keeps its icon. It also applies under a
  plugin's drawing. Settings lists a pack installed since once the shell starts
  again.

Mix draws each icon again once and keeps the result, so showing one costs the
same as before. No file is written.

## The island

The island is a black shape at the top of a phone or tablet. It is there
only while there is something to show: a notification, a call, a screen
recording, music, the flashlight, a charger, an unlock. A tap makes it a card with
controls, a swipe up sends it away, and a pull down still opens the shade. While
two things go on, the second is a small circle beside it. The pill is black, and an
opened card is glass when the shell is. **Glass when small too** makes all of it
glass, for a camera hidden under the screen; it starts on where the phone says that
its camera is there.

It has a page of its own in Mix's settings, with a switch for the island first and
one for each kind of thing. Without its notifications, Denial's banner shows them
as before. When another plugin brings a version of the top of the screen and the
user picks it, that one shows instead.

The island is a wide pill in the middle of the screen, not a small square and not
only a cover for the camera. It sits around a camera that is in the middle, where
the phone says so ([FRONT_CAMERA.md](../../docs/hardware/FRONT_CAMERA.md)), and in
line with the clock on every other phone. **Position** moves it down or up from
there. A ring shows on it while it moves, and when the island is turned on.

It does not move to a camera in a corner. The clock is there, and a card opens from
the middle. Whoever wants something around such a camera can draw it in a plugin of
their own, with `topOverlay`
([PLUGIN_DEVELOPMENT.md](../../docs/PLUGIN_DEVELOPMENT.md)) and the camera's place
from `frontCameraProvider`.

## Animations

The last three in the table work on phones and tablets. The lock screen and home
can be combined freely. Denial's own lock screen pulls home up behind it, so once
home arrives in a way of its own and the lock screen is still on Denial's, Mix uses
Curtain: the lock screen goes up and home stays in place.

## For plugin writers

Other plugins add more by providing `ShellComponent` from
`package:denial_flutter_sdk/theme_engine.dart`. When the plugin a choice came
from is gone, Denial's own shows, and the choice counts again when the plugin
is back.

Only one theme engine can be selected at a time: turn Mix off to use another.
Mix uses nothing but the public SDK, so it is also the example for writing one.
See "Change how the shell looks" in `docs/PLUGIN_DEVELOPMENT.md`.

## Credits

The island, the icon packs and shapes, and the choice of animations are ideas
from [homek1llua's theme for Denial](https://github.com/homek1llua/denial-theme-client)
(GPL-3.0). The icon shapes and the island's music bars are adapted from its code.
