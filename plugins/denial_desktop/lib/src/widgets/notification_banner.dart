import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/status_bar_height.dart';

import 'dart:async';

import 'package:flutter/gestures.dart'
    show
        GestureDisposition,
        HorizontalDragGestureRecognizer,
        PointerEvent,
        PointerUpEvent,
        TapGestureRecognizer;
import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/controls.dart'
    show TrimmedEllipsisSpan, TrimmedEllipsisText;
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart'
    show MprisPlaybackState, mediaPlaybackProvider, mediaPlayerServiceProvider;
import 'package:denial_flutter_sdk/surfaces.dart' show ShellScaleViewport;
import 'package:denial_flutter_sdk/glass_configuration.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import 'burn_in_shift.dart';
import 'mobile_ui_metrics.dart';
import 'notification_media.dart';
import 'notification_open.dart';
import 'notification_opening.dart';

export 'notification_open.dart'
    show openLockNotification, openMediaPlayer, openNotification;

import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/rendering.dart'
    show FadeSnapshot, WindowBackdropCache, WindowBackdropSlice;

import 'shade/shade_backdrop_scene.dart';
import 'shade/status_bar.dart'
    show
        StatusBarReach,
        statusBarLine,
        statusBarReachProvider,
        statusBarRoom,
        statusBarRow,
        statusBarTakenProvider;
import '../state/phone_desk.dart';

part 'notification_card.dart';
part 'notification_reveal.dart';
part 'notification_card_controls.dart';
part 'notification_transition.dart';
part 'mobile_notification_banner.dart';
part 'mobile_notification_card.dart';
part 'mobile_media_card.dart';
part 'top_overlay_layer.dart';

class NotificationBannerLayer extends ConsumerWidget {
  const NotificationBannerLayer({super.key, this.mobile = false});

  final bool mobile;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    if (!showsTransientOverlay(context, ref)) return const SizedBox.shrink();
    if (mobile) {
      // A theme engine's drawing has a layer of its own, TopOverlayLayer, which
      // is behind the lock screen.
      return ShellPieceSlot.drawn(ref, ShellPieces.topOverlay) &&
              !ref.watch(
                referenceShellProvider.select(
                  (state) => state.lockLayerVisible,
                ),
              )
          ? const SizedBox.shrink()
          : const _MobileBanner();
    }
    final (:notifications, :previewMode, :locked) = _watchBanners(ref);
    final controller = ref.read(desktopNotificationsProvider.notifier);
    final placement = ref.watch(
      shellSettingsProvider.select(
        (settings) => settings.overlays.notifications,
      ),
    );
    final part = ShellPart.of(context);
    final mainOutput = ref.watch(
      sceneDisplayLayoutProvider(part).select((layout) => layout?.mainOutput),
    );
    final shellScale = ref.watch(
      sceneDisplayLayoutProvider(part).select(
        (layout) => mainOutput == null
            ? 1.0
            : layout?.shellScaleOf(mainOutput.monitorId) ?? 1.0,
      ),
    );

    return LayoutBuilder(
      builder: (context, constraints) {
        final canvas = Offset.zero & constraints.biggest;
        final output = mainOutput?.logicalRect.intersect(canvas) ?? canvas;
        // Laid out in the shell's own units, drawn that many times as large.
        final rect = shellScale == 1.0
            ? placement.resolve(output)
            : placement.resolve(Offset.zero & output.size / shellScale);
        if (rect.isEmpty) {
          return const SizedBox.shrink();
        }
        final localRect = shellScale == 1.0
            ? rect.shift(-output.topLeft)
            : rect;
        return Stack(
          fit: StackFit.expand,
          children: [
            Positioned.fromRect(
              rect: output,
              child: ClipRect(
                child: ShellScaleViewport(
                  scale: shellScale,
                  child: Stack(
                    fit: StackFit.expand,
                    children: [
                      Positioned.fromRect(
                        rect: localRect,
                        child: Align(
                          alignment: placement.anchor.alignment,
                          child: SizedBox(
                            width: rect.width,
                            child: NotificationBannerView(
                              notifications: notifications,
                              previewMode: previewMode,
                              interactive: !locked,
                              entryOffset: _notificationEntryOffset(
                                placement.anchor,
                              ),
                              onHide: controller.hideBanner,
                              onDismiss: controller.dismiss,
                              onDefaultAction: (id) =>
                                  openNotification(ref, id),
                              onAction: controller.invokeAction,
                            ),
                          ),
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            ),
          ],
        );
      },
    );
  }
}

/// The banners to show now, and how much of them.
({
  List<DesktopNotification> notifications,
  NotificationPreviewMode previewMode,
  bool locked,
})
_watchBanners(WidgetRef ref) {
  final state = ref.watch(desktopNotificationsProvider);
  final locked = ref.watch(
    referenceShellProvider.select((state) => state.lockLayerVisible),
  );
  final previewMode = locked ? state.lockPreview : NotificationPreviewMode.full;
  return (
    notifications: locked && previewMode == NotificationPreviewMode.hidden
        ? const []
        : state.bannerNotifications,
    previewMode: previewMode,
    locked: locked,
  );
}

class NotificationBannerView extends StatefulWidget {
  const NotificationBannerView({
    required this.notifications,
    super.key,
    this.previewMode = NotificationPreviewMode.full,
    this.interactive = true,
    this.entryOffset = const Offset(0, -1),
    this.onHide,
    this.onDismiss,
    this.onDefaultAction,
    this.onAction,
  });

  final List<DesktopNotification> notifications;
  final NotificationPreviewMode previewMode;
  final bool interactive;
  final Offset entryOffset;

  /// Ends a banner whose time is up; the notification stays in history.
  final ValueChanged<int>? onHide;
  final bool Function(int notificationId)? onDismiss;
  final bool Function(int notificationId)? onDefaultAction;
  final bool Function(int notificationId, String actionKey)? onAction;

  @override
  State<NotificationBannerView> createState() => _NotificationBannerViewState();
}

class _NotificationBannerViewState extends State<NotificationBannerView> {
  static const int _maxPresentedNotifications =
      DesktopNotificationsState.maxVisibleBanners * 2;

  final Map<int, Timer> _removalTimers = <int, Timer>{};
  final Map<int, Timer> _hideTimers = <int, Timer>{};
  late final List<_PresentedNotification> _displayed;
  int _nextExitSequence = 1;

  @override
  void initState() {
    super.initState();
    _displayed = widget.notifications
        .take(DesktopNotificationsState.maxVisibleBanners)
        .map(_PresentedNotification.visible)
        .toList(growable: true);
    for (final entry in _displayed) {
      _armHide(entry.notification);
    }
  }

  @override
  void didUpdateWidget(covariant NotificationBannerView oldWidget) {
    super.didUpdateWidget(oldWidget);
    _synchronizeNotifications();
  }

  @override
  Widget build(BuildContext context) {
    final duration = MediaQuery.disableAnimationsOf(context)
        ? Duration.zero
        : Motion.notificationBanner;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        for (final entry in _displayed)
          _NotificationTransition(
            key: ValueKey<int>(entry.notification.id),
            duration: duration,
            notification: entry.notification,
            visible: entry.visible,
            entryOffset: widget.entryOffset,
            previewMode: widget.previewMode,
            interactive: widget.interactive,
            onDismiss: widget.onDismiss,
            onDefaultAction: widget.onDefaultAction,
            onAction: widget.onAction,
          ),
      ],
    );
  }

  void _synchronizeNotifications() {
    final incoming = widget.notifications
        .take(DesktopNotificationsState.maxVisibleBanners)
        .toList(growable: false);
    final incomingIds = incoming.map((notification) => notification.id).toSet();
    final duration = MediaQuery.disableAnimationsOf(context)
        ? Duration.zero
        : Motion.notificationBanner;

    for (final entry in _displayed) {
      final id = entry.notification.id;
      if (incomingIds.contains(id) || !entry.visible) {
        continue;
      }
      entry.visible = false;
      entry.exitSequence = _nextExitSequence++;
      _hideTimers.remove(id)?.cancel();
      _removalTimers[id]?.cancel();
      _removalTimers[id] = Timer(duration, () => _removeAfterExit(id));
    }

    for (final notification in incoming) {
      final index = _displayed.indexWhere(
        (entry) => entry.notification.id == notification.id,
      );
      if (index < 0) {
        _displayed.add(_PresentedNotification.visible(notification));
        _armHide(notification);
        continue;
      }
      final entry = _displayed[index];
      // A banner shown again, or an update that alerts, gets its full time.
      if (!entry.visible ||
          (notification.alert &&
              !identical(entry.notification, notification))) {
        _armHide(notification);
      }
      entry
        ..notification = notification
        ..visible = true
        ..exitSequence = null;
      _removalTimers.remove(notification.id)?.cancel();
    }

    _displayed.sort((left, right) {
      final leftIndex = incoming.indexWhere(
        (notification) => notification.id == left.notification.id,
      );
      final rightIndex = incoming.indexWhere(
        (notification) => notification.id == right.notification.id,
      );
      if (leftIndex >= 0 || rightIndex >= 0) {
        if (leftIndex < 0) {
          return 1;
        }
        if (rightIndex < 0) {
          return -1;
        }
        return leftIndex.compareTo(rightIndex);
      }
      return (right.exitSequence ?? 0).compareTo(left.exitSequence ?? 0);
    });

    if (_displayed.length > _maxPresentedNotifications) {
      final removed = _displayed.sublist(_maxPresentedNotifications);
      _displayed.removeRange(_maxPresentedNotifications, _displayed.length);
      for (final entry in removed) {
        _removalTimers.remove(entry.notification.id)?.cancel();
      }
    }
  }

  void _armHide(DesktopNotification notification) {
    final id = notification.id;
    _hideTimers.remove(id)?.cancel();
    final duration = notification.bannerDuration;
    if (duration == null) return;
    _hideTimers[id] = Timer(duration, () {
      _hideTimers.remove(id);
      if (mounted) widget.onHide?.call(id);
    });
  }

  void _removeAfterExit(int notificationId) {
    _removalTimers.remove(notificationId);
    if (!mounted ||
        widget.notifications.any(
          (notification) => notification.id == notificationId,
        )) {
      return;
    }
    setState(() {
      _displayed.removeWhere(
        (entry) => entry.notification.id == notificationId,
      );
    });
  }

  @override
  void dispose() {
    for (final timer in [..._removalTimers.values, ..._hideTimers.values]) {
      timer.cancel();
    }
    super.dispose();
  }
}
