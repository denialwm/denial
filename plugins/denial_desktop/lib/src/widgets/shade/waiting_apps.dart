import 'package:flutter/foundation.dart' show listEquals;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/models.dart' show NotificationPreviewMode;
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart' show ShellFadeScale;
import 'package:denial_flutter_sdk/state.dart'
    show DesktopNotificationRecord, desktopNotificationsProvider;

import '../../state/reference_shell_controller.dart';
import '../../state/reference_shell_metrics.dart';
import '../notification_media.dart';
import 'shade_live_scope.dart';

/// The first applications with notifications waiting, and whether more have.
@immutable
class WaitingApps<T> {
  const WaitingApps(this.first, {this.more = false});

  final List<T> first;
  final bool more;

  @override
  bool operator ==(Object other) =>
      other is WaitingApps<T> &&
      other.more == more &&
      listEquals(other.first, first);

  @override
  int get hashCode => Object.hash(more, Object.hashAll(first));
}

/// An application, and what says which icon it has.
typedef WaitingApp = ({String id, NotificationIconRequest icon});

/// An application, and the file of its icon; null where it has none.
typedef WaitingAppIcon = ({String id, String? path});

/// The applications of [history], the shade's list, each once and in its order:
/// the newest first. What the user can't clear is there for as long as its
/// application runs, so it is not waiting for them.
WaitingApps<WaitingApp> waitingAppsIn(
  List<DesktopNotificationRecord> history, {
  int most = 4,
}) {
  final first = <WaitingApp>[];
  for (final record in history) {
    final notification = record.notification;
    if (!notification.clearable) continue;
    // What deniald tells applications apart by.
    final id = [
      notification.desktopEntry,
      notification.appName,
      notification.sender,
    ].firstWhere((name) => name.isNotEmpty, orElse: () => '');
    if (first.any((app) => app.id == id)) continue;
    if (first.length == most) return WaitingApps(first, more: true);
    first.add((
      id: id,
      icon: NotificationIconRequest(
        appIcon: notification.appIcon,
        desktopEntry: notification.desktopEntry,
        appName: notification.appName,
      ),
    ));
  }
  return WaitingApps(first);
}

/// The applications the status bar shows an icon of. It changes when one comes
/// or goes or gets another icon, not with every notification.
final waitingAppsProvider =
    NotifierProvider<WaitingAppsController, WaitingApps<WaitingAppIcon>>(
      WaitingAppsController.new,
    );

class WaitingAppsController extends Notifier<WaitingApps<WaitingAppIcon>> {
  /// The files found, by application. One stays until its next is found.
  Map<String, String?> _paths = const {};

  @override
  WaitingApps<WaitingAppIcon> build() {
    final locked = ref.watch(
      referenceShellProvider.select((state) => state.lockLayerVisible),
    );
    final waiting = ref.watch(
      desktopNotificationsProvider.select(
        (state) => locked && state.lockPreview == NotificationPreviewMode.hidden
            ? const WaitingApps<WaitingApp>([])
            : waitingAppsIn(state.history),
      ),
    );
    final paths = <String, String?>{};
    for (final app in waiting.first) {
      final found = ref.watch(notificationIconPathProvider(app.icon));
      if (found.hasValue || found.hasError) {
        paths[app.id] = found.value;
      } else if (_paths.containsKey(app.id)) {
        paths[app.id] = _paths[app.id];
      }
    }
    _paths = paths;
    return WaitingApps([
      for (final app in waiting.first)
        if (paths.containsKey(app.id)) (id: app.id, path: paths[app.id]),
    ], more: waiting.more && paths.length == waiting.first.length);
  }
}

/// As with the symbols of plugins, the drawn part is as tall as the marks: icon
/// files leave a margin around it.
const double _iconSize = 16 * ReferenceShellMetrics.statusRowScale;
const double _dotSize = 4 * ReferenceShellMetrics.statusRowScale;
const double _gap = 5 * ReferenceShellMetrics.statusRowScale;

/// How wide [icons] icons are, with the [dot] after them.
double waitingAppsWidth(int icons, {bool dot = false}) => switch (icons) {
  0 => dot ? _dotSize : 0,
  _ => icons * (_iconSize + _gap) + (dot ? _dotSize : -_gap),
};

/// How many of [icons] icons fit in [room]. A dot stands for the others, and
/// for the [more] that have no icon here.
({int icons, bool dot}) fitWaitingApps(
  int icons, {
  required bool more,
  required double room,
}) {
  if (!more && waitingAppsWidth(icons) <= room) {
    return (icons: icons, dot: false);
  }
  for (var fit = more ? icons : icons - 1; fit >= 0; fit--) {
    if (waitingAppsWidth(fit, dot: true) <= room) {
      return (icons: fit, dot: true);
    }
  }
  return (icons: 0, dot: false);
}

/// A small icon for each application with notifications waiting, the newest
/// first, and a dot for those there is no room for. It takes the width it gets.
///
/// The icons keep their own colors: most fill their whole square, and in one
/// tint would be a row of equal blocks. A symbol, as Denial's own notifications
/// have, is made for a tint and takes [color], as the dot does.
class WaitingAppIcons extends LiveGatedConsumerWidget {
  const WaitingAppIcons({super.key, required this.color});

  final Color color;

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final apps = ref.watch(waitingAppsProvider);
    return ExcludeSemantics(
      child: LayoutBuilder(
        builder: (context, constraints) {
          final (:icons, :dot) = fitWaitingApps(
            apps.first.length,
            more: apps.more,
            room: constraints.maxWidth,
          );
          return _WaitingAppRow(
            color: color,
            marks: [
              for (final (index, app) in apps.first.take(icons).indexed)
                (app: app, start: index * (_iconSize + _gap)),
              if (dot) (app: null, start: icons * (_iconSize + _gap)),
            ],
          );
        },
      ),
    );
  }
}

/// An icon, or the dot where [app] is null, and how far from the start it is.
typedef _Mark = ({WaitingAppIcon? app, double start});

/// Lets [marks] come up, move aside for one another and go.
class _WaitingAppRow extends StatefulWidget {
  const _WaitingAppRow({required this.marks, required this.color});

  final List<_Mark> marks;
  final Color color;

  @override
  State<_WaitingAppRow> createState() => _WaitingAppRowState();
}

class _WaitingAppRowState extends State<_WaitingAppRow> {
  final List<_Mark> _leaving = [];

  /// Marks that are there from the start, as when the shade gives the bar back,
  /// do not come up again.
  double _from = 1;

  @override
  void didUpdateWidget(_WaitingAppRow oldWidget) {
    super.didUpdateWidget(oldWidget);
    _from = 0;
    bool stays(_Mark mark) =>
        widget.marks.any((other) => other.app?.id == mark.app?.id);
    _leaving
      ..addAll(oldWidget.marks)
      ..removeWhere(stays);
  }

  Widget _place(_Mark mark, {required bool shown}) {
    final app = mark.app;
    final size = app == null ? _dotSize : _iconSize;
    return AnimatedPositionedDirectional(
      key: ValueKey(app?.id),
      duration: Motion.cardSettle,
      curve: Motion.standard,
      start: mark.start,
      top: 0,
      bottom: 0,
      width: size,
      child: TweenAnimationBuilder<double>(
        tween: Tween(begin: _from, end: shown ? 1 : 0),
        duration: Motion.cardSettle,
        curve: Motion.standard,
        onEnd: shown ? null : () => setState(() => _leaving.remove(mark)),
        builder: (context, value, child) => ShellFadeScale(
          opacity: value,
          scale: 0.7 + 0.3 * value,
          child: child!,
        ),
        child: Center(
          child: SizedBox.square(
            dimension: size,
            child: app == null
                ? DecoratedBox(
                    decoration: BoxDecoration(
                      color: widget.color,
                      shape: BoxShape.circle,
                    ),
                  )
                : _icon(app.path),
          ),
        ),
      ),
    );
  }

  Widget _icon(String? path) {
    final icon = NotificationIconImage(path: path);
    // The icon themes' name for a picture in one color.
    return path != null && path.contains('-symbolic')
        ? ColorFiltered(
            colorFilter: ColorFilter.mode(widget.color, BlendMode.srcIn),
            child: icon,
          )
        : icon;
  }

  @override
  Widget build(BuildContext context) => Stack(
    clipBehavior: Clip.none,
    children: [
      for (final mark in _leaving) _place(mark, shown: false),
      for (final mark in widget.marks) _place(mark, shown: true),
    ],
  );
}
