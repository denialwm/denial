import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart' show Rect;
import 'package:flutter_riverpod/flutter_riverpod.dart';

final windowMinimizeTargetsProvider = Provider<WindowMinimizeTargets>(
  (ref) => WindowMinimizeTargets(),
);

/// Where plugins show windows, for them to minimize into and come back from.
/// Asked only when a window goes or comes back, so nothing follows a dock that
/// moves.
final class WindowMinimizeTargets {
  final Map<int, List<Rect? Function()>> _targets =
      <int, List<Rect? Function()>>{};

  /// The newest target that has a place counts. Returns its release.
  VoidCallback add(int windowId, Rect? Function() target) {
    Rect? ask() => target();
    (_targets[windowId] ??= <Rect? Function()>[]).add(ask);
    return () {
      final targets = _targets[windowId];
      if (targets == null) return;
      targets.remove(ask);
      if (targets.isEmpty) _targets.remove(windowId);
    };
  }

  /// In the scene's coordinates.
  Rect? of(int windowId) {
    for (final ask in (_targets[windowId] ?? const []).reversed) {
      try {
        final rect = ask();
        if (rect != null && rect.isFinite && !rect.isEmpty) return rect;
      } catch (exception, stack) {
        FlutterError.reportError(
          FlutterErrorDetails(
            exception: exception,
            stack: stack,
            library: 'denial shell plugins',
            context: ErrorDescription('while asking for a minimize target'),
          ),
        );
      }
    }
    return null;
  }
}
