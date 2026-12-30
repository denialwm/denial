part of 'notification_banner.dart';

/// How much a [NotificationCard] shows.
enum NotificationLook {
  /// The newest of a stacked group, for all of it.
  group,
  card,

  /// All of its text, and what it can do.
  details,
}

class NotificationCard extends StatelessWidget {
  const NotificationCard({
    required this.notification,
    super.key,
    this.previewMode = NotificationPreviewMode.full,
    this.announce = false,
    this.compact = false,
    this.mobile = false,
    this.groupedBackdrop = false,
    this.cachedBackdrop = false,
    this.look = NotificationLook.card,
    this.openLook,
    this.opening,
    this.group,
    this.onExpandGroup,
    this.onDismiss,
    this.onDefaultAction,
    this.onAction,
    this.fade,
    this.cornerControl,
  });

  final DesktopNotification notification;
  final NotificationPreviewMode previewMode;
  final bool announce;
  final bool compact;
  final bool mobile;
  final bool groupedBackdrop;

  /// Draw the enclosing [WindowBackdropCache]'s frost as the glass instead
  /// of filtering the live scene, when one is in scope.
  final bool cachedBackdrop;

  final NotificationLook look;

  /// The one it has open, where [opening] moves it from [look].
  final NotificationLook? openLook;
  final NotificationOpening? opening;

  /// The stacked group this card, its newest member, stands for as
  /// [NotificationLook.group]: a header with app, count and time, and lines
  /// for the next members.
  final DesktopNotificationGroup? group;

  /// A tap on a stacked card shows the group's members instead of opening.
  final VoidCallback? onExpandGroup;

  final VoidCallback? onDismiss;
  final VoidCallback? onDefaultAction;
  final ValueChanged<String>? onAction;

  /// A phone card's own fade: its live glass and its content fade apart,
  /// so the glass keeps blurring the scene behind it. An enclosing
  /// snapshot or opacity group would leave the blur nothing to read.
  final Animation<double>? fade;

  /// A phone card's control in its bottom right corner, such as the
  /// details chevron; the copy keeps clear of it.
  final Widget? cornerControl;

  @override
  Widget build(BuildContext context) {
    final theme = ShellTheme.of(context);
    final mobileMetrics = MobileUiMetrics.of(context);
    final visual = mobileMetrics.visual;
    final l10n = context.l10n;
    final appName = notificationAppName(notification, l10n);
    final fullPreview = previewMode == NotificationPreviewMode.full;
    final summary = fullPreview
        ? (notification.summary.isEmpty
              ? l10n.notificationGeneric
              : notification.summary)
        : l10n.notificationNew;
    final messages = notification.messages;
    String bodyOf(NotificationLook look) => !fullPreview
        ? ''
        : messages.isEmpty
        ? plainNotificationBody(notification.body)
        : notificationMessageLines(
            messages,
            l10n,
            look == NotificationLook.details ? null : 2,
          );
    // What it is, or is becoming.
    final shown = opening?.open ?? false ? openLook ?? look : look;
    final body = bodyOf(shown);
    final stack = shown == NotificationLook.group ? group : null;
    var hasDefaultAction = false;
    final namedActions = <DesktopNotificationAction>[];
    if (fullPreview) {
      for (final action in notification.actions) {
        if (action.key != 'default') namedActions.add(action);
      }
      hasDefaultAction =
          stack == null && onDefaultAction != null && notification.opensApp;
    }
    final semanticLabel = body.isEmpty
        ? l10n.notificationSemantics(appName, summary)
        : l10n.notificationSemanticsWithBody(appName, summary, body);
    final banner = !compact && !mobile;

    final panelSurface = banner || mobile;
    final bare = mobile && BareMobileCards.of(context);
    final radius = mobile
        ? MobileUiMetrics.notificationCorners(context)
        : BorderRadius.circular(
            banner ? theme.panelRadius : theme.nestedPanelRadius,
          );

    /// The part of the copy that [of] makes for each look, moving between two
    /// unless it is the [same] in both.
    Widget part(
      String id,
      Widget? Function(NotificationLook look) of, {
      bool same = false,
      NotificationPartMotion motion = NotificationPartMotion.fade,
    }) {
      final openLook = opening == null || same ? null : this.openLook;
      return NotificationPart(
        id: id,
        opening: openLook == null ? null : opening,
        closed: of(look),
        open: openLook == null ? null : of(openLook),
        motion: motion,
      );
    }

    final copy = Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (group case final group?)
          part(
            'header',
            (look) => look != NotificationLook.group
                ? null
                : Padding(
                    padding: EdgeInsets.only(
                      bottom: mobile
                          ? visual(MobileNotificationMetrics.copySpacing)
                          : 4,
                    ),
                    child: _NotificationGroupHeader(
                      notification: notification,
                      count: group.members.length,
                      mobile: mobile,
                    ),
                  ),
          ),
        _NotificationBody(
          notification: notification,
          summary: mobile && !fullPreview ? appName : summary,
          bodyOf: mobile && !fullPreview ? (_) => l10n.notificationNew : bodyOf,
          fullPreview: fullPreview,
          compact: compact,
          mobile: mobile,
          // A conversation shows its last messages closed and all of them open.
          rewrites: messages.length > 2,
          part: (id, of, motion) => part(
            id,
            of,
            same:
                (look == NotificationLook.details) ==
                (openLook == NotificationLook.details),
            motion: motion,
          ),
        ),
        if (group case final group? when fullPreview)
          part(
            'lines',
            (look) => look != NotificationLook.group
                ? null
                : Column(
                    mainAxisSize: MainAxisSize.min,
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      for (final record in group.members.skip(1).take(2))
                        _NotificationGroupLine(
                          notification: record.notification,
                          mobile: mobile,
                        ),
                    ],
                  ),
          ),
        if (fullPreview && notification.hasProgress) ...[
          SizedBox(
            height: mobile
                ? visual(MobileNotificationMetrics.sectionSpacing)
                : 11,
          ),
          _NotificationProgress(
            value: notification.progress,
            visualScale: mobile ? visual(1) : 1,
          ),
        ],
        if (namedActions.isNotEmpty && onAction != null)
          part(
            'actions',
            (look) => _showsActions(look)
                ? _actions(context, namedActions, onAction!)
                : null,
            // Uncovered, not faded: their glass needs the scene behind it.
            motion: NotificationPartMotion.grow,
          ),
      ],
    );

    final corner = mobile ? cornerControl : null;
    // The control's icon lines up with the copy's corner; its touch target
    // reaches past it toward the card's edges.
    final cornerOffset = visual(
      MobileNotificationMetrics.horizontalContentInset -
          (MobileNotificationMetrics.detailsExtent -
                  MobileNotificationMetrics.detailsIcon) /
              2,
    );
    final decoration = DecoratedBox(
      decoration: BoxDecoration(
        color: panelSurface
            ? null
            : theme.cardColor(context.shellColors.surfaceContainerLow),
        // A phone's notifications are cards, wherever they show; in glass
        // their opacity is the panels' anyway.
        gradient: !panelSurface || bare
            ? null
            : mobile
            ? theme.cardGradient(
                context.shellColors.panelBackground,
                context.shellColors.panelBackgroundBottom,
              )
            : theme.panelGradient(
                context.shellColors.panelBackground,
                context.shellColors.panelBackgroundBottom,
              ),
        borderRadius: radius,
        border:
            bare ||
                mobile && theme.transparencyMode == ShellTransparencyMode.glass
            ? null
            : Border.all(
                color: panelSurface
                    ? context.shellColors.hairline
                    : context.shellColors.hairlineSoft,
              ),
      ),
      child: Padding(
        padding: mobile
            ? mobileMetrics.visualInsets(
                left: MobileNotificationMetrics.horizontalContentInset,
                top: MobileNotificationMetrics.verticalContentInset,
                right: MobileNotificationMetrics.horizontalContentInset,
                bottom: MobileNotificationMetrics.verticalContentInset,
              )
            : EdgeInsets.fromLTRB(
                compact ? 12 : 14,
                compact ? 11 : 13,
                compact ? 10 : 12,
                compact ? 12 : 14,
              ),
        child: mobile
            ? Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  NotificationArtwork(
                    notification: notification,
                    size: visual(MobileNotificationMetrics.leadingArtwork),
                    preferContentImage: fullPreview,
                  ),
                  SizedBox(width: visual(MobileNotificationMetrics.leadingGap)),
                  Expanded(
                    child: Padding(
                      padding: EdgeInsets.only(
                        right: cornerControl == null
                            ? 0
                            : visual(
                                MobileNotificationMetrics.detailsIcon +
                                    MobileNotificationMetrics.copySpacing,
                              ),
                      ),
                      child: copy,
                    ),
                  ),
                  if (onDismiss != null)
                    _NotificationIconButton(
                      label: l10n.notificationDismiss,
                      icon: Icons.close_rounded,
                      visualScale: visual(1),
                      onPressed: onDismiss!,
                    ),
                ],
              )
            : copy,
      ),
    );
    final surface = mobile
        ? Stack(
            fit: StackFit.passthrough,
            children: [
              decoration,
              if (corner != null)
                Positioned(
                  right: cornerOffset,
                  bottom: cornerOffset,
                  child: corner,
                ),
            ],
          )
        : decoration;

    final content = mobile
        ? mobileCardGlass(
            context,
            surface: surface,
            radius: radius,
            cachedBackdrop: cachedBackdrop,
            groupedBackdrop: groupedBackdrop,
            fade: fade,
          )
        : surface;

    final expandGroup = stack == null ? null : onExpandGroup;
    final activate = expandGroup ?? (hasDefaultAction ? onDefaultAction : null);
    return Semantics(
      container: true,
      explicitChildNodes: true,
      role: announce
          ? notification.urgency == DesktopNotificationUrgency.critical
                ? .alert
                : .status
          : null,
      button: activate != null,
      expanded: stack == null ? null : false,
      label: semanticLabel,
      onTap: activate,
      onDismiss: onDismiss,
      // Also without anything to do: it may be on its way to having it.
      child: _NotificationActivator(
        semanticLabel: stack == null
            ? l10n.notificationOpen(summary)
            : l10n.notificationGroupExpand(stack.members.length, appName),
        onActivate: activate,
        borderRadius: radius,
        child: content,
      ),
    );
  }

  bool _showsActions(NotificationLook look) => switch (look) {
    NotificationLook.group => false,
    NotificationLook.card =>
      !mobile || notification.incomingCall || notification.ringingAlarm,
    NotificationLook.details => true,
  };

  Widget _actions(
    BuildContext context,
    List<DesktopNotificationAction> actions,
    ValueChanged<String> onAction,
  ) {
    final visual = MobileUiMetrics.of(context).visual;
    return Padding(
      padding: EdgeInsets.only(
        top: mobile ? visual(MobileNotificationMetrics.sectionSpacing) : 11,
      ),
      child: SizedBox(
        height: mobile ? visual(MobileNotificationMetrics.actionHeight) : 34,
        child: ListView.separated(
          scrollDirection: Axis.horizontal,
          itemCount: actions.length,
          separatorBuilder: (_, _) => SizedBox(
            width: mobile ? visual(MobileNotificationMetrics.actionSpacing) : 7,
          ),
          itemBuilder: (context, index) {
            final action = actions[index];
            return _NotificationActionButton(
              label: action.label.isEmpty ? action.key : action.label,
              mobile: mobile,
              fontSize: mobile ? MobileNotificationMetrics.actionFontSize : 12,
              visualScale: mobile ? visual(1) : 1,
              textColor: mobile ? context.shellColors.textPrimary : null,
              onPressed: () => onAction(action.key),
            );
          },
        ),
      ),
    );
  }
}

/// The phone cards in it have no background of their own, neither glass nor
/// fill: they are on something that has one.
class BareMobileCards extends InheritedWidget {
  const BareMobileCards({super.key, required super.child});

  static bool of(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<BareMobileCards>() != null;

  @override
  bool updateShouldNotify(BareMobileCards oldWidget) => false;
}

/// A phone card's glass under [surface]: the enclosing
/// [WindowBackdropCache]'s frost when [cachedBackdrop] finds one, a live
/// blur otherwise. [fade] fades glass and content apart, as
/// [NotificationCard.fade] describes.
Widget mobileCardGlass(
  BuildContext context, {
  required Widget surface,
  required BorderRadius radius,
  bool cachedBackdrop = false,
  bool groupedBackdrop = false,
  Animation<double>? fade,
}) {
  if (BareMobileCards.of(context)) return surface;
  final theme = ShellTheme.of(context);
  final cache = cachedBackdrop && theme.effectivePanelOpacity < 1.0
      ? WindowBackdropCache.maybeOf(context)
      : null;
  if (cache == null) {
    final reveal = NotificationReveal.maybeOf(context);
    final revealed = NotificationReveal.revealed(context, surface);
    return ShellBackdropBlur(
      grouped: groupedBackdrop,
      blur:
          !ShadeBackdropScene.sharesBlur(context) &&
          theme.effectivePanelOpacity < 1.0,
      separateChild: true,
      borderRadius: radius,
      opacity: fade,
      backdropOpacity: fade ?? reveal,
      child: revealed,
    );
  }
  // The shared frost replaces a live blur pass per card.
  final revealed = NotificationReveal.revealed(context, surface);
  return Stack(
    fit: StackFit.passthrough,
    children: [
      Positioned.fill(
        child: WindowBackdropSlice(
          cache: cache,
          borderRadius: radius,
          glass: theme.windowGlassShading,
          opacity: fade ?? NotificationReveal.maybeOf(context),
          fadeOverlay: true,
        ),
      ),
      if (fade == null)
        revealed
      else
        FadeTransition(opacity: fade, child: revealed),
    ],
  );
}

/// A phone card's fill and edge, wherever it shows; in glass its opacity is
/// the panels' anyway and it needs no hairline.
BoxDecoration mobileCardDecoration(BuildContext context, BorderRadius radius) {
  if (BareMobileCards.of(context)) return const BoxDecoration();
  final theme = ShellTheme.of(context);
  return BoxDecoration(
    gradient: theme.cardGradient(
      context.shellColors.panelBackground,
      context.shellColors.panelBackgroundBottom,
    ),
    borderRadius: radius,
    border: theme.transparencyMode == ShellTransparencyMode.glass
        ? null
        : Border.all(color: context.shellColors.hairline),
  );
}

class _NotificationBody extends StatelessWidget {
  const _NotificationBody({
    required this.notification,
    required this.summary,
    required this.bodyOf,
    required this.rewrites,
    required this.part,
    required this.fullPreview,
    required this.compact,
    this.mobile = false,
  });

  final DesktopNotification notification;
  final String summary;
  final String Function(NotificationLook look) bodyOf;

  /// The body's details begin with something else than the body does.
  final bool rewrites;
  final Widget Function(
    String id,
    Widget? Function(NotificationLook look) of,
    NotificationPartMotion motion,
  )
  part;
  final bool fullPreview;
  final bool compact;
  final bool mobile;

  @override
  Widget build(BuildContext context) {
    final visual = MobileUiMetrics.of(context).visual;
    final copy = Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        part(
          'title',
          (look) => TrimmedEllipsisText(
            summary,
            maxLines: look == NotificationLook.details
                ? null
                : (mobile ? 1 : 2),
            style: ShellText.cardTitle.copyWith(
              color: mobile ? context.shellColors.textPrimary : null,
              fontSize: mobile
                  ? MobileNotificationMetrics.titleFontSize
                  : (compact ? 13.5 : 14.5),
              fontWeight: mobile ? FontWeight.w700 : FontWeight.w600,
              height: 1.2,
              letterSpacing: 0,
            ),
          ),
          NotificationPartMotion.grow,
        ),
        if (bodyOf(NotificationLook.card).isNotEmpty) ...[
          SizedBox(
            height: mobile ? visual(MobileNotificationMetrics.copySpacing) : 4,
          ),
          part(
            'body',
            (look) => TrimmedEllipsisText(
              bodyOf(look),
              maxLines: look == NotificationLook.details
                  ? null
                  : (mobile || compact ? 2 : 3),
              style: ShellText.base.copyWith(
                color: mobile
                    ? context.shellColors.textPrimary
                    : context.shellColors.textSecondary,
                fontSize: mobile
                    ? MobileNotificationMetrics.bodyFontSize
                    : (compact ? 12 : 12.5),
                fontWeight: FontWeight.w400,
                height: 1.34,
              ),
            ),
            rewrites
                ? NotificationPartMotion.fade
                : NotificationPartMotion.grow,
          ),
        ],
      ],
    );
    if (mobile) {
      return copy;
    }
    return Row(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        NotificationArtwork(
          notification: notification,
          size: compact ? 58 : 68,
          preferContentImage: fullPreview,
        ),
        const SizedBox(width: 11),
        Expanded(child: copy),
      ],
    );
  }
}

class _NotificationProgress extends StatelessWidget {
  const _NotificationProgress({required this.value, this.visualScale = 1});

  final int value;
  final double visualScale;

  @override
  Widget build(BuildContext context) {
    final normalized = value.clamp(0, 100).toInt();
    return Semantics(
      label: context.l10n.notificationProgress(normalized),
      value: context.l10n.settingsPercent(normalized),
      child: ClipRRect(
        borderRadius: context.shellTheme.borderRadius(2 * visualScale),
        child: SizedBox(
          height: MobileNotificationMetrics.progressHeight * visualScale,
          child: Stack(
            fit: StackFit.expand,
            children: [
              ColoredBox(color: context.shellColors.surfaceContainerHighest),
              FractionallySizedBox(
                alignment: Alignment.centerLeft,
                widthFactor: normalized / 100,
                child: ColoredBox(color: ShellTheme.of(context).accent),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// A conversation's last [count] messages, one per line; all when null.
String notificationMessageLines(
  List<DesktopNotificationMessage> messages,
  AppLocalizations l10n, [
  int? count,
]) {
  final shown = count == null || messages.length <= count
      ? messages
      : messages.sublist(messages.length - count);
  return [
    for (final message in shown)
      message.sender.isEmpty
          ? message.text
          : l10n.notificationMessage(message.sender, message.text),
  ].join('\n');
}

/// App, count and time of the newest member, above a stacked group's card.
class _NotificationGroupHeader extends StatelessWidget {
  const _NotificationGroupHeader({
    required this.notification,
    required this.count,
    required this.mobile,
  });

  final DesktopNotification notification;
  final int count;
  final bool mobile;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final header = l10n.notificationGroupHeader(
      notificationAppName(notification, l10n),
      count,
    );
    final time = notification.timeMs > 0
        ? _notificationTime(
            context,
            DateTime.fromMillisecondsSinceEpoch(notification.timeMs),
          )
        : null;
    return TrimmedEllipsisText(
      time == null ? header : '$header · $time',
      maxLines: 1,
      style: ShellText.base.copyWith(
        color: context.shellColors.textSecondary,
        fontSize: mobile ? MobileNotificationMetrics.groupHeaderFontSize : 11.5,
        fontWeight: FontWeight.w600,
        height: 1.2,
      ),
    );
  }
}

String _notificationTime(BuildContext context, DateTime time) {
  final now = DateTime.now();
  final today =
      time.year == now.year && time.month == now.month && time.day == now.day;
  return today
      ? localizedTime(context, time)
      : localizedShortDate(context, time);
}

/// One more member of a stacked group, on a single line under the newest.
class _NotificationGroupLine extends StatelessWidget {
  const _NotificationGroupLine({
    required this.notification,
    required this.mobile,
  });

  final DesktopNotification notification;
  final bool mobile;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final messages = notification.messages;
    final detail = messages.isEmpty
        ? plainNotificationBody(notification.body)
        : notificationMessageLines(messages, l10n, 1);
    final visual = MobileUiMetrics.of(context).visual;
    final fontSize = mobile ? MobileNotificationMetrics.bodyFontSize : 12.0;
    return Padding(
      padding: EdgeInsets.only(
        top: mobile ? visual(MobileNotificationMetrics.copySpacing) : 3,
      ),
      child: TrimmedEllipsisText.spans(
        [
          TrimmedEllipsisSpan(
            notification.summary.isEmpty
                ? l10n.notificationGeneric
                : notification.summary,
            style: const TextStyle(fontWeight: FontWeight.w600),
          ),
          if (detail.isNotEmpty)
            TrimmedEllipsisSpan('  ${detail.split('\n').first}'),
        ],
        maxLines: 1,
        style: ShellText.base.copyWith(
          color: context.shellColors.textSecondary,
          fontSize: fontSize,
          fontWeight: FontWeight.w400,
          height: 1.3,
        ),
      ),
    );
  }
}
