import 'package:denial_desktop/src/state/notification_groups.dart';
import 'package:denial_desktop/src/state/reference_shell_controller.dart';

import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/gestures.dart' show Drag, DragStartDetails;
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/controls.dart' show TrimmedEllipsisText;
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart'
    show WindowBackdropCache, WindowBackdropMotion;
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart' show ShellText;

import '../notification_banner.dart';
import '../notification_gaps.dart';
import '../notification_opening.dart';
import '../notification_rows.dart';
import '../mobile_ui_metrics.dart';
import 'notification_shade_list.dart';
import 'shade_backdrop_scene.dart';
import 'shade_dismiss_gesture.dart';
import 'shade_live_scope.dart';

/// A separate scrollable notification stack for the notification page.
/// Only a completed close rearms the staggered entrance, never a drag reversal.
class MobileNotificationHistory extends ConsumerStatefulWidget {
  const MobileNotificationHistory({
    required this.progress,
    required this.closed,
    this.active = true,
    this.live,
    this.onScrolledChanged,
    super.key,
  });

  final Animation<double> progress;

  /// The shell is in its closed state (neither open nor actively dragging).
  /// The animation must also reach zero before the next entrance is armed.
  final bool closed;
  final bool active;

  /// True while the notification page is visible or animating. When false,
  /// the widget avoids watching live notification and media providers.
  /// Defaults to `active || !closed`.
  final bool? live;

  /// Fires only when the list crosses between resting at the top (`<= 0.5`)
  /// and scrolled past the top (`> 0.5`).
  final ValueChanged<bool>? onScrolledChanged;

  @override
  ConsumerState<MobileNotificationHistory> createState() =>
      _MobileNotificationHistoryState();
}

class _MobileNotificationHistoryState
    extends ConsumerState<MobileNotificationHistory>
    with TickerProviderStateMixin {
  late final AnimationController _entrance;
  final ScrollController _scroll = ScrollController();
  final _rowMotion = NotificationMotion();
  late final _gaps = NotificationGaps(
    vsync: this,
    onChanged: () => setState(() => _rowsRevision++),
  );
  late final _openings = NotificationGroupOpenings(
    vsync: this,
    onChanged: () => setState(() => _rowsRevision++),
  );
  late final _sliding = NotificationSliding(
    opens: _slideOpens,
    closes: _slideCloses,
    past: _scrollOn,
  );
  int _rowsRevision = 0;
  Animation<double>? _motionProgress;
  Listenable? _motion;
  bool _armed = true;
  bool _reducedMotion = false;
  bool _acknowledgeScheduled = false;
  bool _scopeLive = true;
  bool _scrolled = false;
  Widget? _frozen;
  Object? _frozenKey;

  @override
  void initState() {
    super.initState();
    _entrance = MotionController(
      vsync: this,
      duration:
          Motion.notificationHistorySlide +
          Motion.notificationHistoryStagger *
              Motion.notificationHistoryMaxStagger,
    );
    _scroll.addListener(_observeScroll);
    widget.progress.addListener(_observeProgress);
  }

  void _observeScroll() {
    final scrolled =
        _scroll.hasClients &&
        _scroll.position.hasPixels &&
        _scroll.offset > 0.5;
    if (scrolled == _scrolled) return;
    _scrolled = scrolled;
    widget.onScrolledChanged?.call(scrolled);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _scopeLive = ShadeLiveScope.of(context);
    _reducedMotion = MediaQuery.disableAnimationsOf(context);
    if (_reducedMotion) _entrance.value = 1;
    _observeProgress();
  }

  @override
  void didUpdateWidget(covariant MobileNotificationHistory oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.progress != widget.progress) {
      oldWidget.progress.removeListener(_observeProgress);
      widget.progress.addListener(_observeProgress);
    }
    _observeProgress();
  }

  bool get _isLive =>
      (widget.live ?? (widget.active || !widget.closed)) && _scopeLive;

  void _observeProgress() {
    if (widget.closed && widget.progress.value <= 0) _armed = true;
    if (!_isLive) return;
    if (_armed && widget.progress.value > 0) {
      _armed = false;
      if (_reducedMotion) {
        _entrance.value = 1;
      } else {
        _entrance.forward(from: 0);
      }
    }
    _scheduleAcknowledgement();
  }

  void _scheduleAcknowledgement() {
    if (_acknowledgeScheduled || !widget.active || widget.progress.value <= 0) {
      return;
    }
    _acknowledgeScheduled = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _acknowledgeScheduled = false;
      if (!mounted ||
          !widget.active ||
          widget.progress.value <= 0 ||
          ref.read(referenceShellProvider).lockLayerVisible) {
        return;
      }
      final state = ref.read(desktopNotificationsProvider);
      final controller = ref.read(desktopNotificationsProvider.notifier);
      // A notification already shown in the drawer must not pop up again
      // when the drawer closes. Its history and active actions remain intact.
      for (final id in state.bannerQueue) {
        controller.hideBanner(id);
      }
      if (widget.progress.value >= 1) controller.markAllRead();
    });
  }

  /// With more of the list above, a slide down brings that.
  bool _slideOpens() =>
      !_scroll.hasClients || _scroll.position.extentBefore < 1;

  /// With more of the card below, a slide up brings that.
  bool _slideCloses(RenderBox card) {
    if (!_scroll.hasClients) return true;
    final list =
        _scroll.position.context.storageContext.findRenderObject()!
            as RenderBox;
    final bottom = card.localToGlobal(
      Offset(0, card.size.height),
      ancestor: list,
    );
    return bottom.dy <= list.size.height + 1;
  }

  Drag? _scrollOn(DragStartDetails details) =>
      _scroll.hasClients && _scroll.position.extentAfter >= 1
      ? _scroll.position.drag(details, () {})
      : null;

  /// A finger let go of the group [key].
  void _settleGroup(
    String key,
    NotificationOpening opening,
    bool open,
    double velocity,
  ) {
    opening.settle(open: open, animate: !_reducedMotion, velocity: velocity);
    final groups = ref.read(expandedNotificationGroupsProvider.notifier);
    open ? groups.expand(key) : groups.collapse(key);
  }

  /// Everything that moves a card on screen without repainting it, for the
  /// cached glass slices: the shade, the entrance, scrolling, and row layout
  /// or dismissal. The same merge while the shade progress is unchanged.
  Listenable _motionFor(Animation<double> progress) {
    if (!identical(progress, _motionProgress)) {
      _motionProgress = progress;
      _motion = Listenable.merge([progress, _entrance, _scroll, _rowMotion]);
    }
    return _motion!;
  }

  @override
  Widget build(BuildContext context) {
    _scopeLive = ShadeLiveScope.of(context);
    if (!_isLive) {
      return _frozen ?? const SizedBox.shrink();
    }
    final state = ref.watch(desktopNotificationsProvider);
    final theme = context.shellTheme;
    final cachedGlass =
        theme.effectivePanelOpacity < 1 &&
        WindowBackdropCache.maybeOf(context) != null;
    final controller = ref.read(desktopNotificationsProvider.notifier);
    final locked = ref.watch(
      referenceShellProvider.select((state) => state.lockLayerVisible),
    );
    final preview = locked ? state.lockPreview : NotificationPreviewMode.full;
    final expanded = ref.watch(expandedNotificationGroupsProvider);
    ref.listen(expandedNotificationGroupsProvider, (before, after) {
      _openings.follow(
        before ?? const {},
        after,
        stacks: (key) => ref
            .read(desktopNotificationsProvider)
            .groups
            .any((group) => group.key == key && group.stacked),
        // Before the shade shows, a group it is to show open simply is.
        animate: !_reducedMotion && !locked && widget.progress.value > 0,
      );
      setState(() => _rowsRevision++);
    });
    // The playing media leads the list, as its own card.
    final media = ref.watch(
      mediaPlaybackProvider.select(
        (playback) => playback.value?.available ?? false,
      ),
    );
    final viewPadding = MediaQuery.viewPaddingOf(context);
    final textDirection = Directionality.of(context);
    final metrics = MobileUiMetrics.of(context);
    final buildKey = (
      widget.progress,
      state.groups,
      preview,
      locked,
      expanded,
      media,
      cachedGlass,
      _rowsRevision,
      viewPadding,
      textDirection,
      theme,
      metrics.visual(1),
    );
    if (_frozen != null && _frozenKey == buildKey) {
      _scheduleAcknowledgement();
      return _frozen!;
    }
    final groups = preview == NotificationPreviewMode.hidden
        ? const <DesktopNotificationGroup>[]
        : state.groups;
    // Locked, groups stay folded and history only shows.
    final rows = notificationHistoryRows(
      groups,
      locked ? const <String>{} : expanded,
      moving: locked ? const [] : _openings.keys,
      // As many of the shortest cards as fill the screen.
      reach:
          MediaQuery.sizeOf(context).height ~/
          metrics.visual(
            MobileNotificationMetrics.leadingArtwork +
                MobileNotificationMetrics.verticalContentInset * 2,
          ),
    );
    final first = media ? 1 : 0;
    final items = _gaps.among(rows);
    final indices = <Object, int>{
      if (media) mediaPlayerOpenKey: 0,
      for (final (i, item) in items.indexed)
        if (item is NotificationHistoryRow) item.key: first + i,
    };
    _scheduleAcknowledgement();
    _frozenKey = buildKey;
    // Clamping physics only installs a scroll drag recognizer when content
    // actually overflows. Otherwise the parent moves the shade with the finger.
    return _frozen = ShadeDismissGesture(
      progress: widget.progress,
      canDrag: () =>
          _scroll.hasClients &&
          _scroll.position.hasContentDimensions &&
          _scroll.position.maxScrollExtent <= _scroll.position.minScrollExtent,
      child: WindowBackdropMotion(
        motion: _motionFor(widget.progress),
        child: NotificationListener<ScrollMetricsNotification>(
          onNotification: (_) {
            _observeScroll();
            return false;
          },
          child: CustomScrollView(
            key: const PageStorageKey('mobile-notification-history'),
            controller: _scroll,
            physics: const _HistoryScrollPhysics(),
            primary: false,
            clipBehavior: Clip.none,
            slivers: [
              NotificationShadeList(
                progress: widget.progress,
                entrance: _entrance,
                opaqueRows: cachedGlass,
                onRowsMoved: _rowMotion.moved,
                delegate: SliverChildBuilderDelegate(
                  (context, index) {
                    if (media && index == 0) {
                      return _ColorOsNotificationReveal(
                        reveal: _revealOf(0),
                        index: 0,
                        cachedGlass: cachedGlass,
                        child: _HistoryMedia(
                          key: const ValueKey<Object>(mediaPlayerOpenKey),
                          showDetails: preview == NotificationPreviewMode.full,
                          onOpen: locked
                              ? null
                              : (from) {
                                  openMediaPlayer(ref, from: from);
                                  ref
                                      .read(referenceShellProvider.notifier)
                                      .closeQuickSettings();
                                },
                        ),
                      );
                    }
                    final itemIndex = index - first;
                    if (itemIndex == items.length) {
                      final padding = MediaQuery.viewPaddingOf(context);
                      final metrics = MobileUiMetrics.of(context);
                      return _ColorOsNotificationReveal(
                        reveal: _revealOf(index),
                        index: index,
                        cachedGlass: cachedGlass,
                        child: Padding(
                          padding: EdgeInsets.fromLTRB(
                            padding.left +
                                metrics.visual(
                                  MobileNotificationCard.horizontalMargin,
                                ),
                            0,
                            padding.right +
                                metrics.visual(
                                  MobileNotificationCard.horizontalMargin,
                                ),
                            metrics.visual(
                              MobileNotificationMetrics.rowSpacing,
                            ),
                          ),
                          child: Builder(
                            builder: (context) => NotificationReveal.revealed(
                              context,
                              const Align(
                                alignment: Alignment.centerRight,
                                child: ClearNotificationHistoryButton(),
                              ),
                            ),
                          ),
                        ),
                      );
                    }
                    final item = items[itemIndex];
                    if (item is NotificationGap) {
                      return NotificationGapSpace(item);
                    }
                    final row = item as NotificationHistoryRow;
                    void leave(double height) =>
                        _gaps.open(rows.indexOf(row), height);
                    return _ColorOsNotificationReveal(
                      // The outermost, for the list to find it by.
                      key: ValueKey<Object>(row.key),
                      reveal: _revealOf(index),
                      index: index,
                      cachedGlass: cachedGlass,
                      child: switch (row) {
                        NotificationGroupHeaderRow(:final group) =>
                          _HistoryGroupHeader(
                            group: group,
                            opening: _openings[group.key],
                            hold: () => _openings.of(group.key, open: true),
                            onSettle: (opening, open, velocity) => _settleGroup(
                              group.key,
                              opening,
                              open,
                              velocity,
                            ),
                            sliding: NotificationSliding(past: _scrollOn),
                            onCollapse: () => ref
                                .read(
                                  expandedNotificationGroupsProvider.notifier,
                                )
                                .collapse(group.key),
                          ),
                        NotificationGroupRow(:final group) =>
                          _HistoryNotification(
                            record: group.newest,
                            group: group,
                            groupOpening: _openings[group.key],
                            holdGroup: () =>
                                _openings.of(group.key, open: false),
                            onSettleGroup: (opening, open, velocity) =>
                                _settleGroup(
                                  group.key,
                                  opening,
                                  open,
                                  velocity,
                                ),
                            sliding: _sliding,
                            preview: preview,
                            interactive: !locked,
                            onDismiss: () =>
                                controller.dismissGroupFromHistory(group.key),
                            // One that keeps what can't be cleared stays.
                            onDismissed: (height) {
                              if (!ref
                                  .read(desktopNotificationsProvider)
                                  .hasGroup(group.key)) {
                                leave(height);
                              }
                            },
                            onExpand: () => ref
                                .read(
                                  expandedNotificationGroupsProvider.notifier,
                                )
                                .expand(group.key),
                          ),
                        NotificationRow(:final record, :final group) =>
                          _HistoryNotification(
                            record: record,
                            group: identical(record, group?.newest)
                                ? group
                                : null,
                            folded: false,
                            groupOpening: group == null
                                ? null
                                : _openings[group.key],
                            sliding: _sliding,
                            preview: preview,
                            interactive: !locked,
                            onDismiss: () => controller.dismissFromHistory(
                              record.notification.id,
                            ),
                            onDismissed: leave,
                            onOpen: () {
                              if (openNotification(
                                ref,
                                record.notification.id,
                              )) {
                                ref
                                    .read(referenceShellProvider.notifier)
                                    .closeQuickSettings();
                              }
                            },
                            onAction: (key) => controller.invokeAction(
                              record.notification.id,
                              key,
                            ),
                          ),
                      },
                    );
                  },
                  childCount:
                      first +
                      items.length +
                      (rows.isNotEmpty && !locked ? 1 : 0),
                  findChildIndexCallback: (key) =>
                      key is ValueKey && indices.containsKey(key.value)
                      ? indices[key.value]
                      : null,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  /// Rows past the last stagger share one reveal.
  Animation<double> _revealOf(int index) {
    final stagger = index.clamp(0, Motion.notificationHistoryMaxStagger);
    return _reveals[stagger] ??= _entrance.drive(
      Animatable.fromCallback(
        (entrance) => _ColorOsNotificationReveal.revealAt(entrance, stagger),
      ),
    );
  }

  final _reveals = <int, Animation<double>>{};

  @override
  void dispose() {
    widget.progress.removeListener(_observeProgress);
    _scroll.removeListener(_observeScroll);
    _entrance.dispose();
    _scroll.dispose();
    _rowMotion.dispose();
    _gaps.dispose();
    _openings.dispose();
    super.dispose();
  }
}

/// Separate notification rows reveal with alpha, scale, and negative vertical
/// spacing. This mirrors ColorOS' NotificationPanelSeparateAnimation instead
/// of treating the notification center as a horizontally sliding drawer.
class _ColorOsNotificationReveal extends StatelessWidget {
  const _ColorOsNotificationReveal({
    required this.reveal,
    required this.index,
    required this.cachedGlass,
    required this.child,
    super.key,
  });

  /// The row's eased reveal: [revealAt] its stagger.
  final Animation<double> reveal;
  final int index;

  /// Over cached glass the row fades through [NotificationReveal], without
  /// an opacity layer, and its text scales as an image.
  final bool cachedGlass;
  final Widget child;

  /// The row's eased reveal at [entrance], after its stagger.
  static double revealAt(double entrance, int index) {
    final staggerIndex = index.clamp(0, Motion.notificationHistoryMaxStagger);
    final duration = Motion.notificationHistorySlide.inMilliseconds;
    final stagger = Motion.notificationHistoryStagger.inMilliseconds;
    final total = duration + stagger * Motion.notificationHistoryMaxStagger;
    final phase = ((entrance * total - staggerIndex * stagger) / duration)
        .clamp(0.0, 1.0)
        .toDouble();
    return Curves.easeOutCubic.transform(phase);
  }

  @override
  Widget build(BuildContext context) {
    return AnimatedBuilder(
      animation: reveal,
      child: NotificationReveal(reveal: reveal, child: child),
      builder: (context, child) {
        final staggerIndex = index.clamp(
          0,
          Motion.notificationHistoryMaxStagger,
        );
        final value = reveal.value;
        final initialScale = (0.85 - staggerIndex * 0.1)
            .clamp(0.0, 1.0)
            .toDouble();
        final baseSpacing = -30.0 * staggerIndex;
        final initialSpacing =
            baseSpacing - (1 - initialScale) * baseSpacing.abs();
        return Transform.translate(
          offset: Offset(0, initialSpacing * (1 - value)),
          child: Transform.scale(
            scale: initialScale + (1 - initialScale) * value,
            alignment: Alignment.topCenter,
            child: child,
          ),
        );
      },
    );
  }
}

/// The playing media's card in the history: not dismissible, its controls
/// work locked too; a tap opens the player when [onOpen] is set.
class _HistoryMedia extends LiveGatedConsumerWidget {
  const _HistoryMedia({required this.showDetails, this.onOpen, super.key});

  final bool showDetails;
  final ValueChanged<Rect?>? onOpen;

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final playback = ref.watch(mediaPlaybackProvider).value;
    if (playback == null || !playback.available) {
      return const SizedBox.shrink();
    }
    final padding = MediaQuery.viewPaddingOf(context);
    final metrics = MobileUiMetrics.of(context);
    final radius = MobileUiMetrics.notificationCorners(context);
    return Padding(
      padding: EdgeInsets.fromLTRB(
        padding.left + metrics.visual(MobileNotificationCard.horizontalMargin),
        0,
        padding.right + metrics.visual(MobileNotificationCard.horizontalMargin),
        metrics.visual(MobileNotificationMetrics.rowSpacing),
      ),
      child: NotificationShadeSurface(
        borderRadius: radius,
        child: ShadeBackdropRegion(
          borderRadius: radius,
          child: MobileMediaCard(
            playback: playback,
            showDetails: showDetails,
            groupedBackdrop: true,
            cachedBackdrop: true,
            onOpen: onOpen,
          ),
        ),
      ),
    );
  }
}

class _HistoryNotification extends StatelessWidget {
  const _HistoryNotification({
    required this.record,
    required this.preview,
    required this.interactive,
    required this.onDismiss,
    required this.onDismissed,
    this.onOpen,
    this.onAction,
    this.group,
    this.folded = true,
    this.groupOpening,
    this.onExpand,
    this.holdGroup,
    this.onSettleGroup,
    this.sliding,
  });

  final DesktopNotificationRecord record;
  final NotificationPreviewMode preview;
  final bool interactive;
  final bool Function() onDismiss;

  /// It has gone, and was this tall.
  final ValueChanged<double> onDismissed;
  final VoidCallback? onOpen;
  final ValueChanged<String>? onAction;

  /// The stacked group this row is the newest of; [folded], it stands for all
  /// of it, and a tap runs [onExpand].
  final DesktopNotificationGroup? group;
  final bool folded;

  /// While the group it is in is on its way open or closed.
  final NotificationOpening? groupOpening;
  final VoidCallback? onExpand;
  final NotificationOpening Function()? holdGroup;
  final void Function(NotificationOpening opening, bool open, double velocity)?
  onSettleGroup;
  final NotificationSliding? sliding;

  void _dismiss(BuildContext context) {
    final height = context.size!.height;
    if (onDismiss()) onDismissed(height);
  }

  @override
  Widget build(BuildContext context) {
    final notification = record.notification;
    final padding = MediaQuery.viewPaddingOf(context);
    final metrics = MobileUiMetrics.of(context);
    final clearable =
        interactive &&
        ((folded ? group?.clearable : null) ?? notification.clearable);
    final row = Padding(
      padding: EdgeInsets.fromLTRB(
        padding.left + metrics.visual(MobileNotificationCard.horizontalMargin),
        0,
        padding.right + metrics.visual(MobileNotificationCard.horizontalMargin),
        metrics.visual(MobileNotificationMetrics.rowSpacing),
      ),
      child: Dismissible(
        key: ValueKey(notification.id),
        direction: clearable
            ? MobileUiMetrics.notificationDismissDirection(context)
            : DismissDirection.none,
        onUpdate: (_) => NotificationShadeList.invalidateOcclusion(context),
        confirmDismiss: (_) async {
          // The controller removes the row only if the request succeeds.
          // Do not leave a dismissed widget in the tree on bridge failure.
          _dismiss(context);
          return false;
        },
        child: Semantics(
          onDismiss: clearable ? () => _dismiss(context) : null,
          child: MobileNotificationCard(
            notification: notification,
            interactive: interactive,
            groupedBackdrop: true,
            cachedBackdrop: true,
            previewMode: preview,
            group: group,
            folded: folded,
            groupOpening: groupOpening,
            onExpandGroup: onExpand,
            holdGroup: holdGroup,
            onSettleGroup: onSettleGroup,
            sliding: sliding,
            onDefaultAction: onOpen,
            onAction: onAction,
            surfaceBuilder: (context, card) {
              final radius = MobileUiMetrics.notificationCorners(context);
              return NotificationShadeSurface(
                borderRadius: radius,
                child: ShadeBackdropRegion(borderRadius: radius, child: card),
              );
            },
          ),
        ),
      ),
    );
    // The group's other cards come out from behind its first.
    return NotificationPart(
      id: notification.id,
      opening: group == null ? groupOpening : null,
      motion: NotificationPartMotion.emerge,
      open: row,
    );
  }
}

/// Above an opened group's members: its app and count, and a button that
/// folds it back into one card.
class _HistoryGroupHeader extends StatelessWidget {
  const _HistoryGroupHeader({
    required this.group,
    required this.opening,
    required this.sliding,
    required this.hold,
    required this.onSettle,
    required this.onCollapse,
  });

  final DesktopNotificationGroup group;

  /// While [group] is on its way open or closed.
  final NotificationOpening? opening;
  final NotificationSliding sliding;
  final NotificationOpening Function() hold;
  final void Function(NotificationOpening opening, bool open, double velocity)
  onSettle;
  final VoidCallback onCollapse;

  @override
  Widget build(BuildContext context) {
    final padding = MediaQuery.viewPaddingOf(context);
    final metrics = MobileUiMetrics.of(context);
    final l10n = context.l10n;
    final appName = notificationAppName(group.newest.notification, l10n);
    final header = Padding(
      padding: EdgeInsets.fromLTRB(
        padding.left +
            metrics.visual(
              MobileNotificationCard.horizontalMargin +
                  MobileNotificationMetrics.horizontalContentInset,
            ),
        0,
        padding.right + metrics.visual(MobileNotificationCard.horizontalMargin),
        0,
      ),
      child: Builder(
        builder: (context) => NotificationReveal.revealed(
          context,
          Row(
            children: [
              Expanded(
                child: TrimmedEllipsisText(
                  l10n.notificationGroupHeader(appName, group.members.length),
                  maxLines: 1,
                  style: ShellText.base.copyWith(
                    color: context.shellColors.textSecondary,
                    fontSize: MobileNotificationMetrics.groupHeaderFontSize,
                    fontWeight: FontWeight.w600,
                    height: 1.2,
                  ),
                ),
              ),
              _HistoryButton(
                label: l10n.notificationGroupCollapse(appName),
                icon: Icons.expand_less_rounded,
                onPressed: onCollapse,
              ),
            ],
          ),
        ),
      ),
    );
    // Its first card uncovers it on the way down.
    return NotificationPart(
      id: 'group',
      opening: opening,
      open: NotificationSlide(
        sliding: sliding,
        isOpen: opening?.open ?? true,
        hold: hold,
        onSettle: onSettle,
        child: header,
      ),
    );
  }
}

class _HistoryButton extends StatelessWidget {
  const _HistoryButton({
    required this.label,
    required this.icon,
    required this.onPressed,
  });

  final String label;
  final IconData icon;
  final VoidCallback onPressed;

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
            child: Icon(
              icon,
              color: context.shellColors.textSecondary,
              size: metrics.visual(MobileNotificationMetrics.detailsIcon),
            ),
          ),
        ),
      ),
    );
  }
}

class ClearNotificationHistoryButton extends LiveGatedConsumerWidget {
  const ClearNotificationHistoryButton({super.key});
  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final canClear = ref.watch(
      desktopNotificationsProvider.select(
        (s) => s.history.any((record) => record.notification.clearable),
      ),
    );
    final locked = ref.watch(
      referenceShellProvider.select((s) => s.lockLayerVisible),
    );
    if (!canClear || locked) return const SizedBox.shrink();
    return _HistoryButton(
      label: context.l10n.notificationsClearAll,
      icon: Icons.clear_all_rounded,
      onPressed: ref.read(desktopNotificationsProvider.notifier).clearAll,
    );
  }
}

/// Avoid inheriting an always-scrollable platform physics for a short history.
/// The presence of a vertical scroll recognizer must match actual overflow.
class _HistoryScrollPhysics extends ClampingScrollPhysics {
  const _HistoryScrollPhysics({super.parent});

  @override
  _HistoryScrollPhysics applyTo(ScrollPhysics? ancestor) =>
      _HistoryScrollPhysics(parent: buildParent(ancestor));

  @override
  bool shouldAcceptUserOffset(ScrollMetrics position) =>
      position.maxScrollExtent > position.minScrollExtent;
}
