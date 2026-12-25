/// How present an app is over home, 0 on home to 1 with the app filling the
/// screen, from the motion of the app's card, and what the home wallpaper
/// makes of it.
library;

/// How much larger the wallpaper is under an app than on home: enough to read
/// as depth when an app closes over the length of a screen, and little enough
/// that the picture's own framing hardly changes.
const double homeWallpaperZoomAmount = 0.08;

/// The wallpaper's scale about the screen's centre. Never below 1, where its
/// edges would show, and exactly 1 on home.
double homeWallpaperScale(double presence) =>
    1 + homeWallpaperZoomAmount * _unit(presence);

/// How far a card [width] wide has grown from [from], its icon or the card it
/// opened on, to the [full] screen, 0 to 1.
double cardGrowth(double width, {required double from, required double full}) =>
    full - from <= 1 ? 1 : _unit((width - from) / (full - from));

/// Presence while the app deck draws the apps.
///
/// [open] is how far they have shrunk into recents cards, each of which has
/// grown [card] from an icon. [homeward] is how far recents has slid out to
/// home, and [homeShare] how much of the middle of the row is home, or the
/// place of an app that flies home on its own.
double deckPresence({
  required double open,
  required double card,
  required double homeward,
  required double homeShare,
}) =>
    (1 - _unit(homeShare)) *
    (1 + (_unit(card) - 1) * _unit(open)) *
    (1 - _unit(homeward));

/// Presence of an app flying between its icon and the screen, [grown] that
/// far.
///
/// A flight takes over at [grown] = [at] from a presence of [value], and runs
/// from there to 0 at the icon and to 1 at the screen, whichever way it
/// turns.
double flightPresence(
  double grown, {
  required double at,
  required double value,
}) {
  final g = _unit(grown);
  if (at > 0 && g <= at) return _unit(value * g / at);
  if (at >= 1) return _unit(value);
  return _unit(value + (1 - value) * (g - at) / (1 - at));
}

double _unit(double value) =>
    value <= 0 ? 0 : (value >= 1 ? 1 : value.toDouble());
