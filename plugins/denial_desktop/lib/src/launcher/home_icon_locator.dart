import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/models.dart';

/// A home icon a window transition starts or ends on.
@immutable
class HomeIconTarget {
  const HomeIconTarget({
    required this.item,
    required this.rect,
    required this.tile,
    required this.paged,
  });

  /// The app, or the closed folder that holds it.
  final HomeGridItem item;

  /// The icon's bounds in global logical coordinates.
  final Rect rect;

  /// The bounds of its tile, which holds its name too.
  final Rect tile;

  /// Whether it is on one of home's pages and moves as they turn. In a
  /// shared bottom row or an open folder it stays.
  final bool paged;
}

/// Lets window transitions find an application's icon on home, and hide it
/// while they draw it themselves.
class HomeIconLocator {
  /// The home items transitions currently draw in home's place.
  ValueListenable<Set<String>> get hidden => _hidden;
  final _hidden = ValueNotifier<Set<String>>(const {});
  final _holds = <String, int>{};

  HomeIconTarget? Function(DenialWindow window)? _find;
  HomeIconTarget? Function(String itemId)? _findItem;

  /// How many of home's pages have gone by to the left, parts of one
  /// included: what a transition over a page moves along with.
  ValueListenable<double> get pagesPassed => _pagesPassed;
  final _pagesPassed = ValueNotifier(0.0);

  /// Home reports [pagesPassed] as its pages turn.
  void reportPages(double passed) => _pagesPassed.value = passed;

  /// Home answers for the icons it shows; one surface at a time.
  void attach(
    HomeIconTarget? Function(DenialWindow window) find, {
    required HomeIconTarget? Function(String itemId) item,
  }) {
    _find = find;
    _findItem = item;
  }

  void detach(HomeIconTarget? Function(DenialWindow window) find) {
    if (!identical(_find, find)) return;
    _find = null;
    _findItem = null;
  }

  /// The visible home icon of [window]'s application: on the current page,
  /// or in the open folder. Null when home does not show it.
  HomeIconTarget? iconFor(DenialWindow window) => _find?.call(window);

  /// The visible icon of the app [itemId], which it opens from. Null when that
  /// is one in the drawer.
  HomeIconTarget? iconOf(String itemId) => _findItem?.call(itemId);

  /// Hides [itemId] until each transition that hid it has revealed it.
  void hide(String itemId) {
    _holds[itemId] = (_holds[itemId] ?? 0) + 1;
    _publish();
  }

  void reveal(String itemId) {
    final holds = _holds[itemId];
    if (holds == null) return;
    if (holds > 1) {
      _holds[itemId] = holds - 1;
    } else {
      _holds.remove(itemId);
    }
    _publish();
  }

  void _publish() {
    if (!setEquals(_hidden.value, _holds.keys.toSet())) {
      _hidden.value = Set.unmodifiable(_holds.keys);
    }
  }

  void dispose() {
    _hidden.dispose();
    _pagesPassed.dispose();
  }
}

final homeIconLocatorProvider = Provider<HomeIconLocator>((ref) {
  final locator = HomeIconLocator();
  ref.onDispose(locator.dispose);
  return locator;
});

/// Whether [window] belongs to the home application [app].
bool launcherAppShowsWindow(
  HomeGridItem app,
  DenialWindow window,
  AppLauncher launcher,
) {
  if (app.localApp case final local?) {
    return local.id == window.appId;
  }
  final desktop = app.app;
  if (desktop == null) return false;
  final identity = launcherAppIdentity(window.appId);
  return launcher
      .expectedWindowAppIds(desktop)
      .any((candidate) => launcherAppIdentity(candidate) == identity);
}

/// The form in which window and desktop-entry app ids compare.
String launcherAppIdentity(String id) =>
    id.trim().toLowerCase().replaceFirst(RegExp(r'\.desktop$'), '');
