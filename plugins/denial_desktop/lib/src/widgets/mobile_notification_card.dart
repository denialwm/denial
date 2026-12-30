part of 'notification_banner.dart';

/// The same card presentation and expansion controls in heads-up and history.
class MobileNotificationCard extends StatefulWidget {
  const MobileNotificationCard({
    required this.notification,
    super.key,
    this.previewMode = NotificationPreviewMode.full,
    this.interactive = true,
    this.announce = false,
    this.groupedBackdrop = false,
    this.cachedBackdrop = false,
    this.surfaceBuilder,
    this.group,
    this.folded = true,
    this.groupOpening,
    this.onExpandGroup,
    this.holdGroup,
    this.onSettleGroup,
    this.sliding,
    this.onDefaultAction,
    this.onAction,
    this.fade,
  });

  static const horizontalMargin = MobileNotificationMetrics.horizontalMargin;

  final DesktopNotification notification;
  final NotificationPreviewMode previewMode;
  final bool interactive;
  final bool announce;
  final bool groupedBackdrop;
  final bool cachedBackdrop;
  final Widget Function(BuildContext, Widget)? surfaceBuilder;

  /// The group this card is the newest of. [folded], it stands for all of it,
  /// and a tap runs [onExpandGroup].
  final DesktopNotificationGroup? group;
  final bool folded;

  /// While the group it is in, its newest or not, is on its way open or closed.
  final NotificationOpening? groupOpening;
  final VoidCallback? onExpandGroup;

  /// A finger takes [group] to slide it open, and lets go of it.
  final NotificationOpening Function()? holdGroup;
  final void Function(NotificationOpening opening, bool open, double velocity)?
  onSettleGroup;

  /// Null where a finger can't slide the card.
  final NotificationSliding? sliding;

  final VoidCallback? onDefaultAction;
  final ValueChanged<String>? onAction;

  /// The card's own fade, glass included: [NotificationCard.fade].
  final Animation<double>? fade;

  @override
  State<MobileNotificationCard> createState() => _MobileNotificationCardState();
}

class _MobileNotificationCardState extends State<MobileNotificationCard>
    with SingleTickerProviderStateMixin {
  /// The details, once they were first opened.
  NotificationOpening? _details;

  bool get _grouped => widget.group?.stacked ?? false;

  /// It stands for its group, or a finger or a tap has only begun to open that.
  bool get _standsForGroup =>
      _grouped && !(widget.groupOpening?.open ?? !widget.folded);

  NotificationOpening _holdDetails() => _details ??= NotificationOpening(
    vsync: this,
    onChanged: () {
      if (mounted) setState(() {});
    },
  );

  void _settle(NotificationOpening opening, bool open, double velocity) =>
      opening.settle(
        open: open,
        velocity: velocity,
        animate: !MediaQuery.disableAnimationsOf(context),
      );

  void _toggleDetails() {
    final details = _holdDetails();
    _settle(details, !details.open, 0);
  }

  @override
  void didUpdateWidget(MobileNotificationCard oldWidget) {
    super.didUpdateWidget(oldWidget);
    // A group folds with its cards closed.
    final folds =
        widget.folded && !oldWidget.folded ||
        widget.groupOpening != null && !widget.groupOpening!.open;
    if (folds && (_details?.open ?? false)) {
      _settle(_details!, false, 0);
    }
  }

  @override
  void dispose() {
    _details?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final notification = widget.notification;
    final standsForGroup = _standsForGroup;
    final canOpen =
        !standsForGroup &&
        widget.interactive &&
        widget.previewMode == NotificationPreviewMode.full &&
        widget.onDefaultAction != null &&
        notification.opensApp;
    final details = _details;
    final expanded = !standsForGroup && (details?.open ?? false);
    final groupOpening = _grouped ? widget.groupOpening : null;
    final opensDetails = details != null && (details.open || details.moving);
    final opening = groupOpening ?? (opensDetails ? details : null);
    final card = NotificationCard(
      notification: notification,
      mobile: true,
      announce: widget.announce,
      groupedBackdrop: widget.groupedBackdrop,
      cachedBackdrop: widget.cachedBackdrop,
      look: _grouped && (widget.folded || groupOpening != null)
          ? NotificationLook.group
          : NotificationLook.card,
      openLook: groupOpening == null || opensDetails
          ? NotificationLook.details
          : NotificationLook.card,
      opening: opening,
      previewMode: widget.previewMode,
      fade: widget.fade,
      group: widget.group,
      onExpandGroup: standsForGroup && widget.interactive
          ? widget.onExpandGroup
          : null,
      onDefaultAction: canOpen ? widget.onDefaultAction : null,
      onAction: widget.interactive ? widget.onAction : null,
      // A tap opens the app, so the details open from the card's corner.
      cornerControl: canOpen
          ? _MobileNotificationDetailsButton(
              label: context.l10n.quickSettingsOpenDetails(
                notification.summary,
              ),
              progress: details?.progress,
              onPressed: _toggleDetails,
            )
          : null,
    );
    return Semantics(
      expanded: standsForGroup ? null : expanded,
      child: NotificationSlide(
        sliding: widget.interactive ? widget.sliding : null,
        isOpen: standsForGroup
            ? (widget.holdGroup == null ? null : false)
            : expanded,
        hold: standsForGroup ? widget.holdGroup! : _holdDetails,
        onSettle: standsForGroup ? widget.onSettleGroup! : _settle,
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: !standsForGroup && !canOpen && widget.interactive
              ? _toggleDetails
              : null,
          child: widget.surfaceBuilder?.call(context, card) ?? card,
        ),
      ),
    );
  }
}

class _MobileNotificationDetailsButton extends StatelessWidget {
  const _MobileNotificationDetailsButton({
    required this.label,
    required this.progress,
    required this.onPressed,
  });

  final String label;

  /// How far open the details are; null when they never were.
  final Animation<double>? progress;
  final VoidCallback onPressed;

  static final _halfTurn = Tween<double>(begin: 0, end: 0.5);

  @override
  Widget build(BuildContext context) {
    final metrics = MobileUiMetrics.of(context);
    return Semantics(
      button: true,
      label: label,
      child: FocusableActionDetector(
        mouseCursor: SystemMouseCursors.click,
        shortcuts: const {
          SingleActivator(LogicalKeyboardKey.enter): ActivateIntent(),
          SingleActivator(LogicalKeyboardKey.space): ActivateIntent(),
        },
        actions: {
          ActivateIntent: CallbackAction<ActivateIntent>(
            onInvoke: (_) {
              onPressed();
              return null;
            },
          ),
        },
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: onPressed,
          child: SizedBox.square(
            dimension: metrics.visual(MobileNotificationMetrics.detailsExtent),
            child: RotationTransition(
              turns: (progress ?? kAlwaysDismissedAnimation).drive(_halfTurn),
              child: Icon(
                Icons.expand_more_rounded,
                color: context.shellColors.textSecondary,
                size: metrics.visual(MobileNotificationMetrics.detailsIcon),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
