part of 'notification_banner.dart';

class _NotificationActivator extends StatefulWidget {
  const _NotificationActivator({
    required this.semanticLabel,
    required this.onActivate,
    required this.borderRadius,
    required this.child,
  });

  final String semanticLabel;

  /// Null when it does nothing.
  final VoidCallback? onActivate;
  final BorderRadius borderRadius;
  final Widget child;

  @override
  State<_NotificationActivator> createState() => _NotificationActivatorState();
}

class _NotificationActivatorState extends State<_NotificationActivator> {
  bool _focused = false;

  @override
  Widget build(BuildContext context) {
    final activates = widget.onActivate != null;
    return FocusableActionDetector(
      enabled: activates,
      mouseCursor: activates ? SystemMouseCursors.click : MouseCursor.defer,
      onShowFocusHighlight: (focused) => setState(() => _focused = focused),
      shortcuts: const <ShortcutActivator, Intent>{
        SingleActivator(LogicalKeyboardKey.enter): ActivateIntent(),
        SingleActivator(LogicalKeyboardKey.space): ActivateIntent(),
      },
      actions: <Type, Action<Intent>>{
        ActivateIntent: CallbackAction<ActivateIntent>(
          onInvoke: (_) {
            widget.onActivate?.call();
            return null;
          },
        ),
      },
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: widget.onActivate,
        child: DecoratedBox(
          decoration: BoxDecoration(
            borderRadius: widget.borderRadius,
            border: _focused
                ? Border.all(color: ShellTheme.of(context).accent, width: 1.5)
                : null,
          ),
          child: widget.child,
        ),
      ),
    );
  }
}

class _NotificationActionButton extends StatefulWidget {
  const _NotificationActionButton({
    required this.label,
    required this.onPressed,
    this.mobile = false,
    this.fontSize = 12,
    this.textColor,
    this.visualScale = 1,
  });

  final String label;
  final bool mobile;
  final double fontSize;
  final Color? textColor;
  final double visualScale;
  final VoidCallback onPressed;

  @override
  State<_NotificationActionButton> createState() =>
      _NotificationActionButtonState();
}

class _NotificationActionButtonState extends State<_NotificationActionButton> {
  bool _hovered = false;
  bool _focused = false;

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    // On a phone's glass card the button is glass too: the card's backing,
    // frosted over what it sits on, with the rim the glass draws.
    final glass =
        widget.mobile &&
        theme.transparencyMode == ShellTransparencyMode.glass &&
        theme.effectivePanelOpacity < 1.0;
    final radius = theme.borderRadius(
      MobileNotificationMetrics.actionRadius * widget.visualScale,
    );
    final resting = context.shellColors.surfaceContainerHighest;
    final button = AnimatedContainer(
      duration: MediaQuery.disableAnimationsOf(context)
          ? Duration.zero
          : Motion.pill,
      curve: Motion.standard,
      constraints: BoxConstraints(
        minWidth:
            MobileNotificationMetrics.actionMinimumWidth * widget.visualScale,
      ),
      padding: EdgeInsets.symmetric(
        horizontal:
            MobileNotificationMetrics.actionHorizontalInset *
            widget.visualScale,
      ),
      alignment: Alignment.center,
      decoration: BoxDecoration(
        color: _hovered || _focused
            ? theme.accentPalette.container
            : glass
            ? theme.cardColor(resting)
            : resting,
        borderRadius: radius,
        border: _focused
            ? Border.all(color: theme.accent)
            : widget.mobile &&
                  theme.transparencyMode == ShellTransparencyMode.glass
            ? null
            : Border.all(color: context.shellColors.hairlineSoft),
      ),
      child: TrimmedEllipsisText(
        widget.label,
        maxLines: 1,
        style: ShellText.cardTitle.copyWith(
          fontSize: widget.fontSize,
          color: widget.textColor,
          fontWeight: widget.textColor != null
              ? FontWeight.w700
              : FontWeight.w600,
        ),
      ),
    );
    return Semantics(
      button: true,
      label: widget.label,
      child: FocusableActionDetector(
        mouseCursor: SystemMouseCursors.click,
        onShowHoverHighlight: (hovered) => setState(() => _hovered = hovered),
        onShowFocusHighlight: (focused) => setState(() => _focused = focused),
        shortcuts: const <ShortcutActivator, Intent>{
          SingleActivator(LogicalKeyboardKey.enter): ActivateIntent(),
          SingleActivator(LogicalKeyboardKey.space): ActivateIntent(),
        },
        actions: <Type, Action<Intent>>{
          ActivateIntent: CallbackAction<ActivateIntent>(
            onInvoke: (_) {
              widget.onPressed();
              return null;
            },
          ),
        },
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: widget.onPressed,
          child: glass
              ? ShellBackdropBlur(
                  separateChild: true,
                  borderRadius: radius,
                  clipUnfiltered: false,
                  child: button,
                )
              : button,
        ),
      ),
    );
  }
}

/// Gives desktop notification cards a bidirectional swipe-to-dismiss gesture
/// without requiring the card to disappear when the dismissal request fails.
class DesktopNotificationSwipeDismiss extends StatefulWidget {
  const DesktopNotificationSwipeDismiss({
    required this.child,
    required this.onDismiss,
    super.key,
    this.enabled = true,
  });

  final Widget child;
  final bool Function() onDismiss;
  final bool enabled;

  @override
  State<DesktopNotificationSwipeDismiss> createState() =>
      _DesktopNotificationSwipeDismissState();
}

class _DesktopNotificationSwipeDismissState
    extends State<DesktopNotificationSwipeDismiss> {
  static const double _distanceThreshold = 0.24;
  static const double _velocityThreshold = 700;

  double _dragOffset = 0;
  bool _dragging = false;
  bool _dismissed = false;

  void _startDrag() {
    setState(() {
      _dragging = true;
      _dragOffset = 0;
      _dismissed = false;
    });
  }

  void _updateDrag(DragUpdateDetails details, double width) {
    setState(() {
      _dragOffset = (_dragOffset + (details.primaryDelta ?? 0))
          .clamp(-width, width)
          .toDouble();
    });
  }

  void _endDrag(DragEndDetails details, double width) {
    final velocity = details.primaryVelocity ?? 0;
    final shouldDismiss =
        _dragOffset.abs() >= width * _distanceThreshold ||
        velocity.abs() >= _velocityThreshold;
    final direction = _dragOffset == 0
        ? (velocity < 0 ? -1.0 : 1.0)
        : _dragOffset.sign;
    final dismissed = shouldDismiss && widget.onDismiss();
    setState(() {
      _dragging = false;
      _dismissed = dismissed;
      _dragOffset = dismissed ? direction * width : 0;
    });
  }

  void _cancelDrag() {
    setState(() {
      _dragging = false;
      _dragOffset = 0;
      _dismissed = false;
    });
  }

  void _dismissFromSemantics(double width) {
    if (!widget.onDismiss()) {
      return;
    }
    setState(() {
      _dragging = false;
      _dragOffset = width;
      _dismissed = true;
    });
  }

  @override
  void didUpdateWidget(covariant DesktopNotificationSwipeDismiss oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.enabled && !widget.enabled && !_dismissed) {
      _dragging = false;
      _dragOffset = 0;
    }
  }

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        final width = constraints.maxWidth > 0 && constraints.maxWidth.isFinite
            ? constraints.maxWidth
            : 1.0;
        final slide = _dragOffset / width;
        return Semantics(
          onDismiss: widget.enabled ? () => _dismissFromSemantics(width) : null,
          child: GestureDetector(
            behavior: HitTestBehavior.opaque,
            onHorizontalDragStart: widget.enabled ? (_) => _startDrag() : null,
            onHorizontalDragUpdate: widget.enabled
                ? (details) => _updateDrag(details, width)
                : null,
            onHorizontalDragEnd: widget.enabled
                ? (details) => _endDrag(details, width)
                : null,
            onHorizontalDragCancel: widget.enabled ? _cancelDrag : null,
            child: AnimatedSlide(
              offset: Offset(slide, 0),
              duration: _dragging || MediaQuery.disableAnimationsOf(context)
                  ? Duration.zero
                  : Motion.pill,
              curve: Motion.standard,
              child: widget.child,
            ),
          ),
        );
      },
    );
  }
}

class _NotificationIconButton extends StatefulWidget {
  const _NotificationIconButton({
    required this.label,
    required this.icon,
    required this.onPressed,
    this.visualScale = 1,
  });

  final String label;
  final IconData icon;
  final VoidCallback onPressed;
  final double visualScale;

  @override
  State<_NotificationIconButton> createState() =>
      _NotificationIconButtonState();
}

class _NotificationIconButtonState extends State<_NotificationIconButton> {
  bool _hovered = false;
  bool _focused = false;

  @override
  Widget build(BuildContext context) {
    return Semantics(
      button: true,
      label: widget.label,
      child: FocusableActionDetector(
        mouseCursor: SystemMouseCursors.click,
        onShowHoverHighlight: (hovered) => setState(() => _hovered = hovered),
        onShowFocusHighlight: (focused) => setState(() => _focused = focused),
        shortcuts: const <ShortcutActivator, Intent>{
          SingleActivator(LogicalKeyboardKey.enter): ActivateIntent(),
          SingleActivator(LogicalKeyboardKey.space): ActivateIntent(),
        },
        actions: <Type, Action<Intent>>{
          ActivateIntent: CallbackAction<ActivateIntent>(
            onInvoke: (_) {
              widget.onPressed();
              return null;
            },
          ),
        },
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: widget.onPressed,
          child: AnimatedContainer(
            duration: MediaQuery.disableAnimationsOf(context)
                ? Duration.zero
                : Motion.pill,
            width: MobileNotificationMetrics.dismissExtent * widget.visualScale,
            height:
                MobileNotificationMetrics.dismissExtent * widget.visualScale,
            decoration: BoxDecoration(
              color: _hovered || _focused
                  ? context.shellColors.surfaceContainerHighest
                  : ShellMediaColors.transparentDark,
              borderRadius: context.shellTheme.borderRadius(
                MobileNotificationMetrics.dismissRadius * widget.visualScale,
              ),
              border: _focused
                  ? Border.all(color: ShellTheme.of(context).accent)
                  : null,
            ),
            child: Icon(
              widget.icon,
              size: MobileNotificationMetrics.dismissIcon * widget.visualScale,
              color: context.shellColors.textSecondary,
            ),
          ),
        ),
      ),
    );
  }
}

Offset _notificationEntryOffset(ShellPopupAnchor anchor) {
  if (anchor.vertical != 0) {
    return Offset(0, anchor.vertical.toDouble());
  }
  if (anchor.horizontal != 0) {
    return Offset(anchor.horizontal.toDouble(), 0);
  }
  return const Offset(0, -1);
}

String notificationAppName(
  DesktopNotification notification,
  AppLocalizations l10n,
) {
  if (notification.appName.isNotEmpty) {
    return notification.appName;
  }
  if (notification.desktopEntry.isNotEmpty) {
    return notification.desktopEntry;
  }
  return l10n.notificationGeneric;
}

String plainNotificationBody(String value) {
  return value
      .replaceAll(RegExp(r'<\s*br\s*/?\s*>', caseSensitive: false), '\n')
      .replaceAll(RegExp(r'<[^>]*>'), '')
      .replaceAll('&lt;', '<')
      .replaceAll('&gt;', '>')
      .replaceAll('&quot;', '"')
      .replaceAll('&apos;', "'")
      .replaceAll('&amp;', '&')
      .trim();
}
