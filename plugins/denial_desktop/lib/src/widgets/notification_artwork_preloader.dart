import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_riverpod/misc.dart' show ProviderListenable;

import 'package:denial_flutter_sdk/rendering.dart' show precacheAppIcon;
import 'package:denial_flutter_sdk/state.dart'
    show DesktopNotificationsState, desktopNotificationsProvider;

import 'mobile_ui_metrics.dart';
import 'notification_media.dart';
import 'shade/waiting_apps.dart';

/// Has the pictures of a phone's notifications ready when its screen lights.
///
/// Nothing is built while it is dark. A card would look for its icon's file and
/// decode it only then, in front of the user and with a stand-in in its place.
class NotificationArtworkPreloader {
  NotificationArtworkPreloader(this._ref);

  /// More than a lock screen shows at once.
  static const int _most = 8;

  /// The lit cards hold what they show themselves, once they are built.
  static const Duration _handover = Duration(seconds: 2);

  final WidgetRef _ref;
  ProviderSubscription<Object?>? _notifications;
  Timer? _release;

  /// What is loaded, by the provider of its file or its [NotificationPixels],
  /// and what lets go of it.
  Map<Object, VoidCallback> _held = {};

  void follow({required bool dark}) {
    if (dark == (_notifications != null)) return;
    _release?.cancel();
    if (dark) {
      _notifications = _ref.listenManual(
        desktopNotificationsProvider.select((state) => state.history),
        (_, _) => _load(_ref.read(desktopNotificationsProvider)),
        fireImmediately: true,
      );
    } else {
      _notifications?.close();
      _notifications = null;
      _release = Timer(_handover, () => _keepOnly({}));
    }
  }

  void dispose() {
    _release?.cancel();
    // The widget's subscriptions close with it.
    _held = {};
  }

  void _load(DesktopNotificationsState state) {
    final held = <Object, VoidCallback>{};
    void hold(Object picture, VoidCallback Function() load) =>
        held[picture] ??= _held[picture] ?? load();
    for (final group in state.groups.take(_most)) {
      final notification = group.newest.notification;
      final icon = notificationIconPathProvider(
        NotificationIconRequest.of(notification),
      );
      hold(icon, () => _watch(icon, _decodeIcon));
      if (notification.imageData case final data?) {
        final pixels = NotificationPixels(data);
        hold(pixels, () {
          _decode(pixels);
          return () {};
        });
      } else if (notificationImageFile(notification.imagePath)
          case final path?) {
        final file = notificationStaticImageProvider(path);
        hold(
          file,
          () => _watch(
            file,
            (bytes) => _decode(
              notificationStaticImage(
                _ref.context,
                bytes,
                MobileNotificationMetrics.leadingArtwork,
              ),
            ),
          ),
        );
      }
    }
    _keepOnly(held);
  }

  void _keepOnly(Map<Object, VoidCallback> held) {
    for (final MapEntry(key: picture, value: close) in _held.entries) {
      if (!held.containsKey(picture)) close();
    }
    _held = held;
  }

  VoidCallback _watch<T extends Object>(
    ProviderListenable<AsyncValue<T?>> file,
    ValueSetter<T> decode,
  ) => _ref.listenManual(file, (_, next) {
    if (next.value case final found?) decode(found);
  }, fireImmediately: true).close;

  /// For a card and for the status bar.
  void _decodeIcon(String path) {
    for (final size in const [
      MobileNotificationMetrics.leadingArtwork,
      WaitingAppIcons.iconSize,
    ]) {
      unawaited(
        precacheAppIcon(
          _ref.context,
          path,
          size: size,
        ).then<void>((_) {}, onError: (_) {}),
      );
    }
  }

  void _decode(ImageProvider picture) =>
      unawaited(precacheImage(picture, _ref.context, onError: (_, _) {}));
}
