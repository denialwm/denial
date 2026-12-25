import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'app_deck.dart';
import 'app_presence_motion.dart';
import 'reference_shell_controller.dart';

final appPresenceProvider = Provider<AppPresence>((ref) {
  final presence = AppPresence(
    deck: ref.read(appDeckProvider),
    appInFront: () => ref.read(referenceShellProvider).primaryWindow != null,
  );
  ref.onDispose(presence.dispose);
  return presence;
});

/// How present an app is over home, 0 on home to 1 with the app filling the
/// screen. The home wallpaper's scale follows it.
///
/// It has no motion of its own. Whatever moves the apps says how present they
/// are: the deck its cards, [flights] the apps flying between their icons and
/// the screen, [arrival] an app that comes to the front in place. The most
/// present one counts, so one motion takes over from another where it is.
class AppPresence extends ChangeNotifier implements ValueListenable<double> {
  AppPresence({required this.deck, required this.appInFront}) {
    deck.addListener(notifyListeners);
  }

  final AppDeck deck;

  /// Whether an app is in front at rest. Whoever sees that change calls
  /// [appInFrontChanged].
  final ValueGetter<bool> appInFront;

  void appInFrontChanged() => notifyListeners();

  /// The most present app in flight.
  double get flights => _flights;
  double _flights = 0;
  set flights(double value) {
    if (value == _flights) return;
    _flights = value;
    notifyListeners();
  }

  /// How far the app in front has come in, when it came without a flight or
  /// the deck: 1 at rest.
  double get arrival => _arrival;
  double _arrival = 1;
  set arrival(double value) {
    if (value == _arrival) return;
    _arrival = value;
    notifyListeners();
  }

  /// Of the app the deck has in the middle.
  double get ofDeck => deck.presence * _arrival;

  @override
  double get value {
    final front = deck.presenting.value
        ? ofDeck
        : appInFront()
        ? _arrival
        : 0.0;
    return math.max(front, math.max(deck.leavingPresence, _flights));
  }

  /// [value] as the wallpaper's scale.
  double get wallpaperScale => homeWallpaperScale(value);

  @override
  void dispose() {
    deck.removeListener(notifyListeners);
    super.dispose();
  }
}
