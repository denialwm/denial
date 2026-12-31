part of 'notification_banner.dart';

/// The notification that comes up at the top of a phone now.
({
  DesktopNotification? notification,
  NotificationPreviewMode previewMode,
  bool locked,
})
_watchMobileBanner(WidgetRef ref) {
  final (:notifications, :previewMode, :locked) = _watchBanners(ref);
  final shadeVisible = ref.watch(
    referenceShellProvider.select((state) => state.quickSettingsEngaged),
  );
  return (
    notification: shadeVisible ? null : notifications.firstOrNull,
    previewMode: previewMode,
    locked: locked,
  );
}

/// Denial's own banner on a phone.
class _MobileBanner extends ConsumerWidget {
  const _MobileBanner();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final (:notification, :previewMode, :locked) = _watchMobileBanner(ref);
    return _MobileBannerView(
      notification: notification,
      timeout: ref.read(_bannerTimeoutProvider),
      previewMode: previewMode,
      interactive: !locked,
    );
  }
}

/// Hides a phone's banner when its time is up, whatever draws it.
class _BannerTimeout {
  _BannerTimeout(this._hide);

  final ValueChanged<int> _hide;
  DesktopNotification? _notification;
  Timer? _timer;

  /// [notification] is the banner now, if there is one. A quiet update keeps
  /// the time it has left.
  void show(DesktopNotification? notification) {
    final previous = _notification;
    _notification = notification;
    if (previous?.id != notification?.id ||
        (notification != null &&
            notification.alert &&
            !identical(previous, notification))) {
      start();
    }
  }

  /// Stops the time while a finger has the banner.
  void hold() => _timer?.cancel();

  /// Gives it its full time.
  void start() {
    _timer?.cancel();
    final notification = _notification;
    // A critical banner, such as a call ringing, stays until it is closed.
    if (notification == null ||
        notification.historyOnly ||
        notification.bannerDuration == null) {
      return;
    }
    _timer = Timer(const Duration(seconds: 5), () => _hide(notification.id));
  }
}

final _bannerTimeoutProvider = Provider<_BannerTimeout>((ref) {
  final timeout = _BannerTimeout(
    (id) => ref.read(desktopNotificationsProvider.notifier).hideBanner(id),
  );
  ref.onDispose(timeout.hold);
  return timeout;
});

/// A single mobile heads-up card. The top inset travels with the card, so its
/// starting position is above the screen rather than clipped at the safe area.
class _MobileBannerView extends ConsumerStatefulWidget {
  const _MobileBannerView({
    required this.notification,
    required this.timeout,
    required this.previewMode,
    required this.interactive,
  });

  final DesktopNotification? notification;
  final _BannerTimeout timeout;
  final NotificationPreviewMode previewMode;
  final bool interactive;

  @override
  ConsumerState<_MobileBannerView> createState() => _MobileBannerViewState();
}

class _MobileBannerViewState extends ConsumerState<_MobileBannerView> {
  bool _ready = false;

  @override
  void initState() {
    super.initState();
    widget.timeout.show(widget.notification);
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) setState(() => _ready = true);
    });
  }

  @override
  void didUpdateWidget(covariant _MobileBannerView oldWidget) {
    super.didUpdateWidget(oldWidget);
    widget.timeout.show(widget.notification);
  }

  @override
  Widget build(BuildContext context) {
    final notification = widget.notification;
    final padding = MediaQuery.viewPaddingOf(context);
    final top = padding.top + statusBarHeightOf(context, ref) + 8;
    final duration =
        MediaQuery.disableAnimationsOf(context) ||
            widget.previewMode == NotificationPreviewMode.hidden
        ? Duration.zero
        : Motion.mobileNotificationBanner;
    return Align(
      alignment: Alignment.topCenter,
      child: AnimatedSwitcher(
        duration: duration,
        switchInCurve: Curves.fastOutSlowIn,
        switchOutCurve: const FlippedCurve(Curves.fastOutSlowIn),
        layoutBuilder: (current, previous) => Stack(
          alignment: Alignment.topCenter,
          clipBehavior: Clip.none,
          children: [...previous, ?current],
        ),
        // The slide repaints only its own boundary, not the overlays and
        // chrome up to the root.
        transitionBuilder: (child, animation) => RepaintBoundary(
          child: SlideTransition(
            position: Tween<Offset>(
              begin: const Offset(0, -1),
              end: Offset.zero,
            ).animate(animation),
            child: AnimatedBuilder(
              animation: animation,
              child: child,
              builder: (context, child) {
                final exiting = animation.status == AnimationStatus.reverse;
                // The banner takes input once it has arrived. A region that
                // followed the slide would republish the native input layout
                // on every frame of it.
                return ShellInputScope(
                  enabled:
                      animation.isCompleted &&
                      ShellInputScope.enabledOf(context),
                  child: IgnorePointer(
                    ignoring: exiting,
                    child: ExcludeSemantics(excluding: exiting, child: child),
                  ),
                );
              },
            ),
          ),
        ),
        child: !_ready || notification == null || notification.historyOnly
            ? const SizedBox.shrink()
            : Padding(
                key: ValueKey(notification.id),
                padding: EdgeInsets.fromLTRB(
                  padding.left + MobileNotificationCard.horizontalMargin,
                  top,
                  padding.right + MobileNotificationCard.horizontalMargin,
                  12,
                ),
                child: SizedBox(
                  width: double.infinity,
                  child: _card(notification),
                ),
              ),
      ),
    );
  }

  Widget _card(DesktopNotification notification) {
    final interactive = widget.interactive;
    final card = _MobileBannerCard(
      notification: notification,
      timeout: widget.timeout,
      previewMode: widget.previewMode,
      interactive: interactive,
    );
    return interactive
        ? ShellInputRegion(
            debugLabel: 'Mobile notification ${notification.id}',
            child: card,
          )
        : IgnorePointer(child: card);
  }
}

/// The card of a phone's banner. A swipe up hides it and one to a side
/// dismisses the notification; a finger on it stops its time.
class _MobileBannerCard extends ConsumerStatefulWidget {
  const _MobileBannerCard({
    super.key,
    required this.notification,
    required this.timeout,
    required this.previewMode,
    required this.interactive,
  });

  final DesktopNotification notification;
  final _BannerTimeout timeout;
  final NotificationPreviewMode previewMode;
  final bool interactive;

  @override
  ConsumerState<_MobileBannerCard> createState() => _MobileBannerCardState();
}

class _MobileBannerCardState extends ConsumerState<_MobileBannerCard> {
  double _verticalDrag = 0;
  double _horizontalDrag = 0;

  @override
  Widget build(BuildContext context) {
    final notification = widget.notification;
    final interactive = widget.interactive;
    final timeout = widget.timeout;
    final controller = ref.read(desktopNotificationsProvider.notifier);
    return RepaintBoundary(
      child: Semantics(
        onDismiss: interactive
            ? () => controller.hideBanner(notification.id)
            : null,
        child: GestureDetector(
          onVerticalDragStart: interactive
              ? (_) {
                  _verticalDrag = 0;
                  timeout.hold();
                }
              : null,
          onVerticalDragUpdate: interactive
              ? (event) => _verticalDrag += event.primaryDelta ?? 0
              : null,
          onVerticalDragEnd: interactive
              ? (event) {
                  if (_verticalDrag < -24 ||
                      (event.primaryVelocity ?? 0) < -300) {
                    controller.hideBanner(notification.id);
                  } else {
                    timeout.start();
                  }
                }
              : null,
          onVerticalDragCancel: timeout.start,
          onHorizontalDragStart: interactive
              ? (_) {
                  _horizontalDrag = 0;
                  timeout.hold();
                }
              : null,
          onHorizontalDragUpdate: interactive
              ? (event) => _horizontalDrag += event.primaryDelta ?? 0
              : null,
          onHorizontalDragEnd: interactive
              ? (event) {
                  if (_horizontalDrag.abs() > 64 ||
                      (event.primaryVelocity ?? 0).abs() > 500) {
                    controller.dismiss(notification.id);
                  }
                  timeout.start();
                }
              : null,
          onHorizontalDragCancel: timeout.start,
          child: MobileNotificationCard(
            notification: notification,
            interactive: interactive,
            sliding: NotificationSliding(
              onHeld: (held) => held ? timeout.hold() : timeout.start(),
            ),
            announce: true,
            previewMode: widget.previewMode,
            onDefaultAction: interactive
                ? () => openNotification(ref, notification.id)
                : null,
            onAction: interactive
                ? (key) => controller.invokeAction(notification.id, key)
                : null,
          ),
        ),
      ),
    );
  }
}
