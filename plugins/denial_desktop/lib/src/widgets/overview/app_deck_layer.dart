import 'package:denial_desktop/src/state/app_deck.dart';
import 'package:denial_desktop/src/state/mobile_split_state.dart';
import 'package:denial_desktop/src/state/status_bar_height.dart';

import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' show lerpDouble;

import 'package:flutter/foundation.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart' show Icons;
import 'package:motor/motor.dart' as motor;

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';

import '../../features/mobile/mobile_split_window_stage.dart';
import 'overview_card_label.dart';
import 'overview_chrome.dart';
import 'recents_stats_panel.dart';

/// Draws the open apps and split groups wherever the [deck] has them, while it
/// presents: switching, lifting into recents, recents itself, a card opening,
/// and recents leaving for home. At rest with an app or split filling the
/// screen it draws nothing, and the primary/split stage shows it.
///
/// In recents:
///  * tap opens a card (and focuses the tapped pane of a split card),
///  * swipe up closes the card's app (or all apps in a split card),
///  * horizontal drag scrolls the row,
///  * holding a preview for 500ms lifts it to follow the finger: releasing
///    over another preview creates or extends a split group, releasing in a gap
///    reorders cards, and lifting a tile out of a split card separates it.
class AppDeckLayer extends StatefulWidget {
  const AppDeckLayer({
    super.key,
    required this.deck,
    required this.cards,
    this.windowsOver = const <int, List<DenialWindow>>{},
    this.sceneOrigin = Offset.zero,
    required this.homeIconSize,
    required this.recents,
    this.backdrop,
    required this.onPresentationChanged,
    this.onProgressChanged,
    required this.onCloseRecents,
    required this.onLeaveCard,
    required this.onDismissCard,
    required this.onOpenCard,
    this.onMoveWindowToDesk,
    this.onBeginLiftFromSplit,
    this.onJoinSplit,
    this.onLeaveSplit,
    this.onReorderCard,
    this.onHoldPrewarm,
    this.onHoldActivated,
    this.onDropTargetTick,
    this.onSplitCreatedHaptic,
    this.showSystemStats = false,
    this.statsOccluded,
  });

  final AppDeck deck;

  /// Standalone apps and composite mobile split groups shown in the deck.
  final List<MobileDeckCard> cards;

  /// Windows drawn over an app on its card, such as its dialog, by root objectId.
  final Map<int, List<DenialWindow>> windowsOver;

  /// Phone scene origin in compositor atlas coordinates (zero unless beside a desk).
  final Offset sceneOrigin;

  /// The size of the home icons the cards grow from.
  final double homeIconSize;

  /// Recents is open or opening, and takes touches.
  final bool recents;

  /// The scene behind recents, frosted once. Translucent apps draw slices of
  /// it as their glass instead of filtering the scene on every frame.
  final ValueListenable<FrostedBackdrop?>? backdrop;
  final ValueChanged<bool> onPresentationChanged;

  /// How far recents is open, for the launcher beneath.
  final ValueChanged<double>? onProgressChanged;
  final VoidCallback onCloseRecents;

  /// A card was thrown away and is leaving the screen.
  final ValueChanged<MobileDeckCard> onLeaveCard;

  /// A thrown card has left the screen.
  final ValueChanged<MobileDeckCard> onDismissCard;
  final void Function(MobileDeckCard card, {DenialWindow? tappedWindow})
  onOpenCard;

  /// Moves a standalone app to the monitor beside the phone; none without a monitor.
  final ValueChanged<DenialWindow>? onMoveWindowToDesk;

  /// Immediately detaches [window] from its split group when lifted in Recents
  /// so the remaining split preview updates live while the user still holds it.
  final ValueChanged<DenialWindow>? onBeginLiftFromSplit;

  /// Joins [dragged] into a mobile split group with [target] on [direction].
  final void Function(
    DenialWindow dragged,
    DenialWindow target,
    DenialSplitDirection direction,
  )?
  onJoinSplit;

  /// Separates [window] out of its split group into standalone slot [insertIndex].
  final void Function(DenialWindow window, int? insertIndex)? onLeaveSplit;

  /// Reorders [cardId] to [insertIndex] in the Recents row.
  final void Function(int cardId, int insertIndex)? onReorderCard;

  /// Haptic cues for the 500ms hold-to-drag gesture.
  final VoidCallback? onHoldPrewarm;
  final VoidCallback? onHoldActivated;
  final VoidCallback? onDropTargetTick;
  final VoidCallback? onSplitCreatedHaptic;

  /// Whether to show live hardware charts once recents is fully open.
  final bool showSystemStats;

  /// True while another full-screen layer (such as the shade) covers recents.
  final ValueListenable<bool>? statsOccluded;

  @override
  State<AppDeckLayer> createState() => _AppDeckLayerState();
}

class _AppDeckLayerState extends State<AppDeckLayer>
    with SingleTickerProviderStateMixin {
  /// How far a fling carries the recents row, in seconds of its speed.
  static const double _rowFlingProjection = 0.35;

  /// A fling coasts to its card for at least this long, in seconds; a card
  /// nearer than that is passed for the next one. Slower than the longest,
  /// a release springs to the nearest card instead.
  static const double _shortestGlide = 0.3;
  static const double _longestGlide = 1.1;

  /// A release this fast, in logical pixels per second, is a flick and
  /// reaches at least the next card it heads for: Launcher3's fling
  /// threshold, 500 dp/s.
  static const double _flickSpeed = 500;

  /// 500ms stationary hold lifts a preview under the finger.
  static const Duration _holdDelay = Duration(milliseconds: 500);
  static const Duration _holdPressHintDelay = Duration(milliseconds: 120);
  static const double _holdMoveSlop = 14.0;
  static const double _edgeScrollMargin = 68.0;
  static const double _edgeScrollMaxCardsPerSecond = 1.5;

  final _open = ValueNotifier(0.0);
  late final Animation<double> _openAnimation = Animation.fromValueListenable(
    _open,
  );
  late final Animation<double> _labelOpacity = Animation.fromValueListenable(
    _open,
    transformer: const Interval(0.7, 1).transform,
  );
  var _cards = <int, MobileDeckCard>{};
  final _poses = <int, ValueNotifier<WindowPose>>{};

  /// The cards drawn, back to front.
  List<int> _drawn = const <int>[];
  bool _presenting = false;
  bool _recentsFullyOpen = false;

  bool _rowDragging = false;
  double _rowDrag = 0;

  /// A touch stopped the recents row where it was.
  bool _rowCaught = false;

  // 500ms hold-to-drag state --------------------------------------------------
  int? _holdPointer;
  Offset _holdDownPosition = Offset.zero;
  MobileDeckCard? _holdCard;
  DenialWindow? _holdWindow;
  Timer? _holdTimer;
  Timer? _holdHintTimer;
  int? _pressingCardId;

  _RecentsDragSession? _dragSession;
  _RecentsDropFlight? _dropFlight;
  int _nextDropFlightId = 0;
  final _dragPointer = ValueNotifier<Offset>(Offset.zero);
  final _dragTarget = ValueNotifier<RecentsDropTarget>(const RecentsDropNone());
  final _activePreviewRect = ValueNotifier<Rect>(Rect.zero);
  Map<int, Rect> _windowLocalRects = const <int, Rect>{};
  final Map<int, MobileSplitTileTransition> _tileTransitions =
      <int, MobileSplitTileTransition>{};
  int _transitionGeneration = 0;
  late final Ticker _autoScrollTicker = createTicker(_tickAutoScroll);
  Duration? _lastAutoScrollElapsed;

  @override
  void initState() {
    super.initState();
    _indexCards();
    _syncDeckState(notify: false);
    widget.deck.addListener(_update);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _syncGeometry();
  }

  void _syncGeometry() {
    final theme = context.shellTheme;
    final geometry = DeckGeometry(
      size: MediaQuery.sizeOf(context),
      padding: MediaQuery.paddingOf(context),
      windowRadius: theme.windowRadius,
      switchRadius: theme.scaledRadius(18),
      ltr: Directionality.of(context) == TextDirection.ltr,
      homeIconSize: widget.homeIconSize,
    );
    if (geometry != widget.deck.geometry) {
      final sizeChanged = geometry.size != widget.deck.geometry.size;
      widget.deck.geometry = geometry;
      if (sizeChanged && !geometry.isEmpty) {
        _tileTransitions.clear();
        _windowLocalRects = _computeWindowLocalRects(geometry.size);
      }
      WidgetsBinding.instance.addPostFrameCallback((_) => _update());
    }
  }

  @override
  void didUpdateWidget(covariant AppDeckLayer oldWidget) {
    super.didUpdateWidget(oldWidget);
    final deckChanged = widget.deck != oldWidget.deck;
    if (deckChanged) {
      oldWidget.deck.removeListener(_update);
      widget.deck.addListener(_update);
    }
    if (widget.homeIconSize != oldWidget.homeIconSize) _syncGeometry();
    final cardsChanged = !identical(widget.cards, oldWidget.cards);
    if (cardsChanged) _indexCards();
    if (!widget.recents) {
      _endRowDrag(null);
      _cancelPendingHold();
      _endDragSession(deferRelease: true);
      _dropFlight = null;
      _tileTransitions.clear();
    }
    if (cardsChanged || deckChanged) {
      _syncDeckState(notify: false);
    } else {
      final fullyOpen = _computeRecentsFullyOpen();
      if (fullyOpen != _recentsFullyOpen) {
        _recentsFullyOpen = fullyOpen;
      }
    }
  }

  @override
  void dispose() {
    _cancelPendingHold();
    _stopAutoScroll();
    _autoScrollTicker.dispose();
    widget.deck.removeListener(_update);
    for (final pose in _poses.values) {
      pose.dispose();
    }
    _dragPointer.dispose();
    _dragTarget.dispose();
    _activePreviewRect.dispose();
    _open.dispose();
    super.dispose();
  }

  static bool _rectNearlyEqual(Rect a, Rect b) =>
      (a.left - b.left).abs() < 1.5 &&
      (a.top - b.top).abs() < 1.5 &&
      (a.right - b.right).abs() < 1.5 &&
      (a.bottom - b.bottom).abs() < 1.5;

  Map<int, Rect> _computeWindowLocalRects(Size viewSize) {
    if (viewSize.isEmpty) return const <int, Rect>{};
    final full = Offset.zero & viewSize;
    final rects = <int, Rect>{};
    for (final card in widget.cards) {
      if (card.isSplit) {
        rects.addAll(
          localSplitTileRects(card.windows, widget.sceneOrigin, viewSize),
        );
      } else {
        rects[card.primaryWindow.objectId] = full;
      }
    }
    return rects;
  }

  DenialWindow? _findLiveWindow(int objectId) {
    for (final card in widget.cards) {
      for (final window in card.windows) {
        if (window.objectId == objectId) return window;
      }
    }
    return null;
  }

  void _indexCards() {
    _cards = {for (final card in widget.cards) card.id: card};
    _poses.removeWhere((id, pose) {
      if (_cards.containsKey(id)) return false;
      WidgetsBinding.instance.addPostFrameCallback((_) => pose.dispose());
      return true;
    });
    if (_dragSession case final session?) {
      DenialWindow? liveWindow;
      if (session.detachedFromSplit) {
        liveWindow = _findLiveWindow(session.draggedWindow.objectId);
      } else {
        final source = _cards[session.sourceCard.id];
        if (source != null) {
          for (final window in source.windows) {
            if (window.objectId == session.draggedWindow.objectId) {
              liveWindow = window;
              break;
            }
          }
        }
      }
      if (liveWindow == null) {
        _endDragSession(deferRelease: true);
      } else if (liveWindow != session.draggedWindow) {
        _dragSession = session.copyWith(draggedWindow: liveWindow);
      }
    }
    if (_dropFlight case final flight?) {
      final liveWindow = _findLiveWindow(flight.window.objectId);
      if (liveWindow == null) {
        _dropFlight = null;
      } else if (liveWindow != flight.window) {
        _dropFlight = flight.copyWith(window: liveWindow);
      }
    }

    final viewSize = widget.deck.geometry.size;
    if (!viewSize.isEmpty) {
      final nextLocalRects = _computeWindowLocalRects(viewSize);
      final activeFlowIds = <int>{
        ?_dragSession?.draggedWindow.objectId,
        ?_dropFlight?.window.objectId,
      };
      for (final id in activeFlowIds) {
        _tileTransitions.remove(id);
      }
      if (widget.recents && _presenting && _windowLocalRects.isNotEmpty) {
        final expiresAt = DateTime.now().add(const Duration(milliseconds: 120));
        for (final entry in nextLocalRects.entries) {
          if (activeFlowIds.contains(entry.key)) continue;
          final previous = _windowLocalRects[entry.key];
          if (previous != null && !_rectNearlyEqual(previous, entry.value)) {
            _tileTransitions[entry.key] = (
              from: previous,
              generation: ++_transitionGeneration,
              expiresAt: expiresAt,
            );
          }
        }
      } else {
        _tileTransitions.clear();
      }
      _tileTransitions.removeWhere((id, _) => !nextLocalRects.containsKey(id));
      _windowLocalRects = nextLocalRects;
    }
  }

  bool _computeRecentsFullyOpen() {
    final deck = widget.deck;
    return widget.recents &&
        !deck.geometry.isEmpty &&
        !deck.open.moving &&
        !deck.open.held &&
        !deck.homeward.moving &&
        !deck.homeward.held &&
        deck.shown >= 0.999;
  }

  /// Poses every card from the deck's values, and draws those on screen
  /// newer in front of older, in the same order however the row moves.
  void _update() {
    if (!mounted) return;
    _syncDeckState(notify: true);
  }

  void _syncDeckState({required bool notify}) {
    final deck = widget.deck;
    final shown = deck.shown;
    if (shown != _open.value) {
      _open.value = shown;
      if (notify) {
        widget.onProgressChanged?.call(shown);
      }
    } else if (notify) {
      widget.onProgressChanged?.call(shown);
    }
    final presenting = deck.presenting.value;
    final fullyOpen = _computeRecentsFullyOpen();
    final geometry = deck.geometry;
    final ids = <int>[];
    if (presenting && !geometry.isEmpty) {
      final screen = geometry.screen;
      // A card thrown away is drawn over the row that closes under it.
      for (final id in [...deck.order, ...deck.leaving]) {
        if (id == deck.hidden || !_cards.containsKey(id)) continue;
        final pose = deck.poseOf(id);
        (_poses[id] ??= ValueNotifier(pose)).value = pose;
        if (pose.rect.overlaps(screen)) ids.add(id);
      }
    }
    final presentationChanged = presenting != _presenting;
    if (!presenting) {
      _tileTransitions.clear();
    }
    if (presentationChanged) {
      if (notify) {
        widget.onPresentationChanged(presenting);
      } else {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (mounted) widget.onPresentationChanged(_presenting);
        });
      }
    }
    if (_dragSession != null) {
      _recomputeDropTarget();
    }
    if (presentationChanged ||
        fullyOpen != _recentsFullyOpen ||
        !listEquals(ids, _drawn)) {
      if (notify) {
        setState(() {
          _presenting = presenting;
          _recentsFullyOpen = fullyOpen;
          _drawn = ids;
        });
      } else {
        _presenting = presenting;
        _recentsFullyOpen = fullyOpen;
        _drawn = ids;
      }
    }
  }

  // 500ms hold-to-drag in Recents ---------------------------------------------

  void _handlePointerDown(PointerDownEvent event) {
    _catchRow(event);
    if (!widget.recents ||
        _dragSession != null ||
        _holdPointer != null ||
        widget.onJoinSplit == null) {
      return;
    }
    final deck = widget.deck;
    if (deck.geometry.isEmpty ||
        deck.open.value < 0.92 ||
        deck.homeward.value > 0.05) {
      return;
    }
    final pos = event.localPosition;
    MobileDeckCard? hitCard;
    Rect? hitRect;
    for (final id in _drawn.reversed) {
      if (deck.leaving.contains(id)) continue;
      final card = _cards[id];
      final pose = _poses[id]?.value;
      if (card == null || pose == null || pose.opacity <= 0) continue;
      if (pose.rect.contains(pos)) {
        hitCard = card;
        hitRect = pose.rect;
        break;
      }
    }
    if (hitCard == null || hitRect == null) return;
    final heldWindow = hitCard.isSplit
        ? mobileSplitTileAtCardPoint(
            card: hitCard,
            cardRect: hitRect,
            pointer: pos,
            viewSize: deck.geometry.size,
            sceneOrigin: widget.sceneOrigin,
          )
        : hitCard.primaryWindow;
    if (heldWindow == null) return;

    _holdPointer = event.pointer;
    _holdDownPosition = pos;
    _holdCard = hitCard;
    _holdWindow = heldWindow;
    widget.onHoldPrewarm?.call();
    _holdHintTimer?.cancel();
    _holdHintTimer = Timer(_holdPressHintDelay, () {
      if (!mounted || _holdPointer == null || _dragSession != null) return;
      if (_pressingCardId != _holdCard?.id) {
        setState(() => _pressingCardId = _holdCard?.id);
      }
    });
    _holdTimer?.cancel();
    _holdTimer = Timer(_holdDelay, _activateHoldDrag);
  }

  void _handlePointerMove(PointerMoveEvent event) {
    if (event.pointer != _holdPointer) return;
    final session = _dragSession;
    if (session != null) {
      _dragPointer.value = event.localPosition;
      _recomputeDropTarget();
      _syncEdgeAutoScroll(event.localPosition);
      return;
    }
    if ((event.localPosition - _holdDownPosition).distance > _holdMoveSlop) {
      _cancelPendingHold();
    }
  }

  void _handlePointerUp(PointerUpEvent event) {
    _releaseCatch(event);
    if (event.pointer != _holdPointer) return;
    if (_dragSession != null) {
      _dragPointer.value = event.localPosition;
      _recomputeDropTarget();
      _commitDragSession();
    } else {
      _cancelPendingHold();
    }
  }

  void _handlePointerCancel(PointerCancelEvent event) {
    _releaseCatch(event);
    if (event.pointer != _holdPointer) return;
    if (_dragSession != null) {
      _endDragSession();
    } else {
      _cancelPendingHold();
    }
  }

  void _cancelPendingHold() {
    _holdTimer?.cancel();
    _holdTimer = null;
    _holdHintTimer?.cancel();
    _holdHintTimer = null;
    if (_dragSession == null) {
      _holdPointer = null;
      _holdCard = null;
      _holdWindow = null;
    }
    if (_pressingCardId != null) {
      if (mounted) {
        setState(() => _pressingCardId = null);
      } else {
        _pressingCardId = null;
      }
    }
  }

  void _activateHoldDrag() {
    _holdTimer = null;
    _holdHintTimer?.cancel();
    _holdHintTimer = null;
    final card = _holdCard;
    final window = _holdWindow;
    if (!mounted ||
        !widget.recents ||
        card == null ||
        window == null ||
        widget.deck.geometry.isEmpty) {
      _cancelPendingHold();
      return;
    }
    if (_rowDragging) {
      _rowDragging = false;
      widget.deck.row.settle(
        _nearestCard(widget.deck.row.value),
        ShellSprings.appStrip,
      );
    }
    widget.onHoldActivated?.call();
    final geometry = widget.deck.geometry;
    final cardSize = geometry.card.size;
    final cardPoseRect = _poses[card.id]?.value.rect ?? geometry.card;
    Size previewSize;
    Rect startRect;
    if (card.isSplit && window.geometry != null) {
      final tileRect = window.geometry!.shift(-widget.sceneOrigin);
      final sx = cardSize.width / math.max(1.0, geometry.size.width);
      final sy = cardSize.height / math.max(1.0, geometry.size.height);
      previewSize = Size(
        (tileRect.width * sx).clamp(96.0, cardSize.width * 0.68),
        (tileRect.height * sy).clamp(96.0, cardSize.height * 0.68),
      );
      startRect = projectScreenRectToCard(
        tileRect,
        cardPoseRect,
        geometry.size,
      );
    } else {
      previewSize = Size(cardSize.width * 0.60, cardSize.height * 0.60);
      startRect = cardPoseRect;
    }
    final detachedFromSplit =
        card.isSplit && widget.onBeginLiftFromSplit != null;
    _dragPointer.value = _holdDownPosition;
    _dragTarget.value = const RecentsDropNone();
    _activePreviewRect.value = startRect;
    _tileTransitions.remove(window.objectId);
    setState(() {
      _dropFlight = null;
      _pressingCardId = null;
      _dragSession = _RecentsDragSession(
        sourceCard: card,
        draggedWindow: window,
        previewSize: previewSize,
        startRect: startRect,
        detachedFromSplit: detachedFromSplit,
      );
    });
    if (detachedFromSplit) {
      widget.onBeginLiftFromSplit?.call(window);
    }
    _recomputeDropTarget();
  }

  void _recomputeDropTarget() {
    final session = _dragSession;
    if (session == null) return;
    final deck = widget.deck;
    final geometry = deck.geometry;
    if (geometry.isEmpty) return;
    final cardRects = <int, Rect>{
      for (final id in _drawn) id: ?_poses[id]?.value.rect,
    };
    final next = resolveRecentsDropTarget(
      pointer: _dragPointer.value,
      sourceCard: session.sourceCard,
      draggedWindow: session.draggedWindow,
      deckOrder: deck.order,
      drawnOrder: _drawn,
      cardsById: _cards,
      cardRects: cardRects,
      viewSize: geometry.size,
      sceneOrigin: widget.sceneOrigin,
      ltr: geometry.ltr,
      detachedFromSplit: session.detachedFromSplit,
    );
    if (next != _dragTarget.value) {
      final previous = _dragTarget.value;
      _dragTarget.value = next;
      if (next is! RecentsDropNone &&
          next.runtimeType != previous.runtimeType) {
        widget.onDropTargetTick?.call();
      } else if (next is RecentsDropJoinSplit &&
          previous is RecentsDropJoinSplit &&
          (next.targetWindow.objectId != previous.targetWindow.objectId ||
              next.direction != previous.direction)) {
        widget.onDropTargetTick?.call();
      } else if (next is RecentsDropReorder &&
          previous is RecentsDropReorder &&
          next.insertIndex != previous.insertIndex) {
        widget.onDropTargetTick?.call();
      } else if (next is RecentsDropSeparate &&
          previous is RecentsDropSeparate &&
          next.insertIndex != previous.insertIndex) {
        widget.onDropTargetTick?.call();
      }
    }
  }

  void _syncEdgeAutoScroll(Offset pointer) {
    final width = widget.deck.geometry.size.width;
    if (width <= 0 || widget.deck.length < 2) {
      _stopAutoScroll();
      return;
    }
    final nearLeft = pointer.dx < _edgeScrollMargin;
    final nearRight = pointer.dx > width - _edgeScrollMargin;
    if (nearLeft || nearRight) {
      if (!_autoScrollTicker.isActive) {
        _lastAutoScrollElapsed = null;
        _autoScrollTicker.start();
      }
    } else {
      _stopAutoScroll();
    }
  }

  void _stopAutoScroll() {
    if (_autoScrollTicker.isActive) {
      _autoScrollTicker.stop();
    }
    _lastAutoScrollElapsed = null;
  }

  void _tickAutoScroll(Duration elapsed) {
    if (!mounted || _dragSession == null) {
      _stopAutoScroll();
      return;
    }
    final previous = _lastAutoScrollElapsed;
    _lastAutoScrollElapsed = elapsed;
    if (previous == null) return;
    final dt = (elapsed - previous).inMicroseconds / 1e6;
    if (dt <= 0) return;

    final deck = widget.deck;
    final width = deck.geometry.size.width;
    if (width <= 0 || deck.length < 2) return;
    final x = _dragPointer.value.dx;
    var intensity = 0.0;
    if (x < _edgeScrollMargin) {
      intensity = -((_edgeScrollMargin - x) / _edgeScrollMargin).clamp(
        0.0,
        1.0,
      );
    } else if (x > width - _edgeScrollMargin) {
      intensity = ((x - (width - _edgeScrollMargin)) / _edgeScrollMargin).clamp(
        0.0,
        1.0,
      );
    }
    if (intensity == 0.0) return;
    final sign = deck.geometry.ltr ? 1.0 : -1.0;
    final last = math.max(0, deck.length - 1).toDouble();
    final nextRow =
        (deck.row.value + intensity * sign * _edgeScrollMaxCardsPerSecond * dt)
            .clamp(0.0, last);
    if (nextRow != deck.row.value) {
      deck.row.hold(nextRow);
      _recomputeDropTarget();
    }
  }

  void _commitDragSession() {
    final session = _dragSession;
    final target = _dragTarget.value;
    final pointer = _dragPointer.value;
    final geometry = widget.deck.geometry;
    final fromRect = !_activePreviewRect.value.isEmpty
        ? _activePreviewRect.value
        : session == null
        ? Rect.zero
        : Rect.fromCenter(
            center: pointer.translate(0.0, -16.0),
            width: session.previewSize.width,
            height: session.previewSize.height,
          );
    _RecentsDropFlight? flight;
    if (session != null && !geometry.isEmpty && !fromRect.isEmpty) {
      final startRadius = math.max(12.0, geometry.windowRadius * 0.78);
      final cardSize = geometry.card.size;
      switch (target) {
        case RecentsDropJoinSplit(:final targetCard, :final highlightRect):
          final targetCardRect = _poses[targetCard.id]?.value.rect;
          Rect? normalizedInCard;
          if (targetCardRect != null &&
              targetCardRect.width > 0 &&
              targetCardRect.height > 0) {
            normalizedInCard = Rect.fromLTRB(
              (highlightRect.left - targetCardRect.left) / targetCardRect.width,
              (highlightRect.top - targetCardRect.top) / targetCardRect.height,
              (highlightRect.right - targetCardRect.left) /
                  targetCardRect.width,
              (highlightRect.bottom - targetCardRect.top) /
                  targetCardRect.height,
            );
          }
          flight = _RecentsDropFlight(
            id: ++_nextDropFlightId,
            window: session.draggedWindow,
            startRect: fromRect,
            fallbackTargetRect: highlightRect,
            targetCardId: targetCard.id,
            normalizedInCard: normalizedInCard,
            isSplitJoin: true,
            startRadius: startRadius,
            targetRadius: math.max(
              8.0,
              geometry.windowRadius *
                  (cardSize.width / math.max(1.0, geometry.size.width)),
            ),
          );
        case RecentsDropSeparate(
          :final indicatorX,
          :final indicatorTop,
          :final indicatorHeight,
        ):
          final clampedX = indicatorX
              .clamp(
                cardSize.width / 2.0,
                math.max(
                  cardSize.width / 2.0,
                  geometry.size.width - cardSize.width / 2.0,
                ),
              )
              .toDouble();
          flight = _RecentsDropFlight(
            id: ++_nextDropFlightId,
            window: session.draggedWindow,
            startRect: fromRect,
            fallbackTargetRect: Rect.fromCenter(
              center: Offset(clampedX, indicatorTop + indicatorHeight / 2.0),
              width: cardSize.width,
              height: cardSize.height,
            ),
            targetCardId: session.draggedWindow.objectId,
            isSplitJoin: false,
            startRadius: startRadius,
            targetRadius: geometry.windowRadius,
          );
        case RecentsDropReorder():
          flight = _RecentsDropFlight(
            id: ++_nextDropFlightId,
            window: session.draggedWindow,
            startRect: fromRect,
            fallbackTargetRect:
                _poses[session.sourceCard.id]?.value.rect ?? geometry.card,
            targetCardId: session.sourceCard.id,
            isSplitJoin: false,
            startRadius: startRadius,
            targetRadius: geometry.windowRadius,
          );
        case RecentsDropNone():
          final targetId = session.detachedFromSplit
              ? session.draggedWindow.objectId
              : session.sourceCard.id;
          flight = _RecentsDropFlight(
            id: ++_nextDropFlightId,
            window: session.draggedWindow,
            startRect: fromRect,
            fallbackTargetRect:
                _poses[targetId]?.value.rect ?? session.startRect,
            targetCardId: targetId,
            isSplitJoin: false,
            startRadius: startRadius,
            targetRadius: geometry.windowRadius,
          );
      }
      _tileTransitions.remove(session.draggedWindow.objectId);
    }
    _endDragSession(committed: true, nextFlight: flight);
    if (session == null) return;
    switch (target) {
      case RecentsDropJoinSplit(:final targetWindow, :final direction):
        widget.onSplitCreatedHaptic?.call();
        widget.onJoinSplit?.call(
          session.draggedWindow,
          targetWindow,
          direction,
        );
      case RecentsDropSeparate(:final insertIndex):
        widget.onHoldActivated?.call();
        widget.onLeaveSplit?.call(session.draggedWindow, insertIndex);
      case RecentsDropReorder(:final insertIndex):
        widget.onDropTargetTick?.call();
        widget.onReorderCard?.call(session.sourceCard.id, insertIndex);
      case RecentsDropNone():
        if (session.detachedFromSplit) {
          widget.onLeaveSplit?.call(session.draggedWindow, null);
        }
    }
  }

  Rect _resolveDropFlightTargetRect(_RecentsDropFlight flight) {
    final geometry = widget.deck.geometry;
    if (flight.isSplitJoin) {
      for (final card in _cards.values) {
        if (card.isSplit && card.containsWindow(flight.window.objectId)) {
          final pose = _poses[card.id]?.value;
          final liveWindow =
              card.windows
                  .where((w) => w.objectId == flight.window.objectId)
                  .firstOrNull ??
              flight.window;
          if (pose != null &&
              !geometry.isEmpty &&
              liveWindow.geometry != null) {
            return projectScreenRectToCard(
              liveWindow.geometry!.shift(-widget.sceneOrigin),
              pose.rect,
              geometry.size,
            );
          }
        }
      }
      final targetPose = _poses[flight.targetCardId]?.value;
      final normalized = flight.normalizedInCard;
      if (targetPose != null && normalized != null) {
        final r = targetPose.rect;
        return Rect.fromLTRB(
          r.left + normalized.left * r.width,
          r.top + normalized.top * r.height,
          r.left + normalized.right * r.width,
          r.top + normalized.bottom * r.height,
        );
      }
      return flight.fallbackTargetRect;
    }
    return _poses[flight.targetCardId]?.value.rect ?? flight.fallbackTargetRect;
  }

  void _endDragSession({
    bool committed = false,
    bool deferRelease = false,
    _RecentsDropFlight? nextFlight,
  }) {
    final abandoned = !committed ? _dragSession : null;
    _stopAutoScroll();
    _holdTimer?.cancel();
    _holdTimer = null;
    _holdHintTimer?.cancel();
    _holdHintTimer = null;
    _holdPointer = null;
    _holdCard = null;
    _holdWindow = null;
    if (widget.deck.row.held) {
      widget.deck.row.settle(
        _nearestCard(widget.deck.row.value),
        ShellSprings.appStrip,
      );
    }
    _dragTarget.value = const RecentsDropNone();
    if (_dragSession != null || _pressingCardId != null || nextFlight != null) {
      if (mounted) {
        setState(() {
          _dragSession = null;
          _pressingCardId = null;
          if (nextFlight != null) {
            _dropFlight = nextFlight;
          }
        });
      } else {
        _dragSession = null;
        _pressingCardId = null;
        if (nextFlight != null) {
          _dropFlight = nextFlight;
        }
      }
    }
    if (abandoned != null && abandoned.detachedFromSplit) {
      final release = widget.onLeaveSplit;
      if (release != null) {
        if (deferRelease) {
          WidgetsBinding.instance.addPostFrameCallback((_) {
            if (mounted) release(abandoned.draggedWindow, null);
          });
        } else {
          release(abandoned.draggedWindow, null);
        }
      }
    }
  }

  // The recents row under the finger --------------------------------------

  void _catchRow(PointerDownEvent event) {
    final row = widget.deck.row;
    if (!widget.recents || !row.moving || row.held) return;
    row.grab();
    _rowCaught = true;
  }

  void _releaseCatch(PointerEvent event) {
    if (!_rowCaught || _rowDragging) return;
    _rowCaught = false;
    final row = widget.deck.row;
    if (row.held && _dragSession == null) {
      row.settle(_nearestCard(row.value), ShellSprings.appStrip);
    }
  }

  void _startRowDrag(DragStartDetails details) {
    final deck = widget.deck;
    if (!widget.recents || deck.length == 0 || _dragSession != null) {
      return;
    }
    _cancelPendingHold();
    if (!deck.row.held) deck.row.grab();
    _rowDragging = true;
    _rowCaught = false;
    _rowDrag = 0;
  }

  void _moveRow(DragUpdateDetails details) {
    if (!_rowDragging || _dragSession != null) return;
    final deck = widget.deck;
    _rowDrag += details.delta.dx;
    final position = deck.row.grabbedAt + deck.geometry.rowDelta(_rowDrag, 1);
    deck.row.hold(_stretch(position));
  }

  /// A fling coasts on to the card nearest where it would come to rest, at
  /// least the next one it heads for, or runs past the first or last card
  /// and bounces back; a slow release springs to the nearest card.
  void _endRowDrag(DragEndDetails? details) {
    if (!_rowDragging) return;
    _rowDragging = false;
    final deck = widget.deck;
    final row = deck.row;
    final speed = details?.velocity.pixelsPerSecond.dx ?? 0;
    final rate = deck.geometry.rowDelta(speed, 1);
    final last = math.max(0, deck.length - 1).toDouble();
    var target = (row.value + rate * _rowFlingProjection).roundToDouble();
    if (speed.abs() >= _flickSpeed) {
      target = rate > 0
          ? math.max(target, row.value.floorToDouble() + 1)
          : math.min(target, row.value.ceilToDouble() - 1);
    }
    if (row.glideTime(target, rate) < _shortestGlide) target += rate.sign;
    if (target < 0 || target > last) {
      // Already past the end, the stretch springs back on its own.
      final outside = row.value < 0 || row.value > last;
      row.settle(
        target < 0 ? 0.0 : last,
        ShellSprings.recentsEdge,
        velocity: outside ? 0 : rate,
      );
    } else if (row.glideTime(target, rate) <= _longestGlide) {
      row.glide(target, rate);
    } else {
      row.settle(target, ShellSprings.appStrip, velocity: rate);
    }
  }

  double _nearestCard(double position) =>
      position.roundToDouble().clamp(0.0, math.max(0, widget.deck.length - 1));

  /// Past the first and last card the row stretches elastically.
  double _stretch(double position) {
    final deck = widget.deck;
    final last = math.max(0, deck.length - 1).toDouble();
    final edge = position.clamp(0.0, last).toDouble();
    final stride = deck.geometry.strideAt(1);
    final extent = deck.geometry.size.width;
    final past = (position - edge) * stride;
    if (past == 0 || stride <= 0 || extent <= 0) return edge;
    const resistance = 0.55;
    final stretch = 1 - 1 / (past.abs() * resistance / extent + 1);
    return edge + past.sign * stretch * extent / stride;
  }

  @override
  Widget build(BuildContext context) {
    if (!_presenting) return const SizedBox.shrink();
    final deck = widget.deck;
    final geometry = deck.geometry;
    final interactive = widget.recents;
    final dragSession = _dragSession;
    final dropFlight = _dropFlight;
    return Positioned.fill(
      child: IgnorePointer(
        ignoring: !interactive,
        child: Listener(
          onPointerDown: _handlePointerDown,
          onPointerMove: _handlePointerMove,
          onPointerUp: _handlePointerUp,
          onPointerCancel: _handlePointerCancel,
          child: GestureDetector(
            onHorizontalDragStart: dragSession == null ? _startRowDrag : null,
            onHorizontalDragUpdate: dragSession == null ? _moveRow : null,
            onHorizontalDragEnd: dragSession == null ? _endRowDrag : null,
            onHorizontalDragCancel: dragSession == null
                ? () => _endRowDrag(null)
                : null,
            child: ValueListenableBuilder<FrostedBackdrop?>(
              valueListenable:
                  widget.backdrop ??
                  const AlwaysStoppedAnimation<FrostedBackdrop?>(null),
              builder: (context, backdrop, stack) => WindowBackdropCache(
                backdrop: backdrop,
                motion: deck,
                overlayColor: OverviewScrim.colorOf(context),
                overlayOpacity: _open,
                child: stack!,
              ),
              child: Stack(
                fit: StackFit.expand,
                children: [
                  IgnorePointer(
                    ignoring: dragSession != null,
                    child: OverviewScrim(
                      opacity: _openAnimation,
                      onTap: widget.onCloseRecents,
                    ),
                  ),
                  if (deck.length == 0)
                    EmptyOverviewState(progress: _openAnimation),
                  if (widget.showSystemStats && !geometry.isEmpty)
                    _RecentsStatsDockSlot(
                      geometry: geometry,
                      fullyOpen: _recentsFullyOpen,
                      occluded: widget.statsOccluded,
                    ),
                  for (final id in _drawn)
                    if ((_cards[id], _poses[id]) case (
                      final card?,
                      final pose?,
                    ))
                      IgnorePointer(
                        key: ValueKey<int>(id),
                        ignoring: dragSession != null,
                        child: _DeckCard(
                          card: card,
                          windowsOver: widget.windowsOver,
                          sceneOrigin: widget.sceneOrigin,
                          viewSize: geometry.size,
                          pose: pose,
                          labelWidth: geometry.card.width,
                          labelOpacity: _labelOpacity,
                          dragActive: dragSession != null,
                          pressing: _pressingCardId == id,
                          dimmedSource:
                              dragSession != null &&
                              !dragSession.detachedFromSplit &&
                              !card.isSplit &&
                              dragSession.sourceCard.id == id,
                          hiddenByDropFlight:
                              dropFlight != null &&
                              !dropFlight.isSplitJoin &&
                              !card.isSplit &&
                              dropFlight.targetCardId == id,
                          liftedLocalFlutter:
                              !card.isSplit &&
                              card.primaryWindow.isLocalFlutter &&
                              ((dragSession != null &&
                                      !dragSession.detachedFromSplit &&
                                      dragSession.sourceCard.id == id) ||
                                  (dropFlight != null &&
                                      !dropFlight.isSplitJoin &&
                                      dropFlight.targetCardId == id)),
                          hiddenTileWindowId:
                              dragSession != null &&
                                  card.isSplit &&
                                  dragSession.sourceCard.id == id
                              ? dragSession.draggedWindow.objectId
                              : (dropFlight != null &&
                                    dropFlight.isSplitJoin &&
                                    card.isSplit &&
                                    card.containsWindow(
                                      dropFlight.window.objectId,
                                    ))
                              ? dropFlight.window.objectId
                              : null,
                          tileTransitions: _tileTransitions,
                          standaloneTransition: !card.isSplit
                              ? _tileTransitions[card.primaryWindow.objectId]
                              : null,
                          onOpen: widget.onOpenCard,
                          onLeaving: widget.onLeaveCard,
                          onDismissed: widget.onDismissCard,
                          onMoveToDesk: card.isSplit
                              ? null
                              : widget.onMoveWindowToDesk,
                        ),
                      ),
                  if (dragSession != null) ...[
                    _RecentsDropOverlay(
                      targetListenable: _dragTarget,
                      cardRadius: geometry.windowRadius,
                    ),
                    _RecentsDraggedPreview(
                      session: dragSession,
                      pointerListenable: _dragPointer,
                      activeRectOut: _activePreviewRect,
                      windowsOver: widget.windowsOver,
                      radius: geometry.windowRadius,
                    ),
                  ],
                  if (dropFlight != null)
                    _RecentsDropFlightOverlay(
                      key: ValueKey<int>(dropFlight.id),
                      flight: dropFlight,
                      deck: deck,
                      windowsOver: widget.windowsOver,
                      resolveTargetRect: () =>
                          _resolveDropFlightTargetRect(dropFlight),
                      onComplete: () {
                        if (mounted && _dropFlight?.id == dropFlight.id) {
                          setState(() => _dropFlight = null);
                        }
                      },
                    ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _RecentsDragSession {
  const _RecentsDragSession({
    required this.sourceCard,
    required this.draggedWindow,
    required this.previewSize,
    required this.startRect,
    this.detachedFromSplit = false,
  });

  final MobileDeckCard sourceCard;
  final DenialWindow draggedWindow;
  final Size previewSize;
  final Rect startRect;
  final bool detachedFromSplit;

  _RecentsDragSession copyWith({DenialWindow? draggedWindow}) =>
      _RecentsDragSession(
        sourceCard: sourceCard,
        draggedWindow: draggedWindow ?? this.draggedWindow,
        previewSize: previewSize,
        startRect: startRect,
        detachedFromSplit: detachedFromSplit,
      );
}

class _RecentsDropFlight {
  const _RecentsDropFlight({
    required this.id,
    required this.window,
    required this.startRect,
    required this.fallbackTargetRect,
    required this.targetCardId,
    this.normalizedInCard,
    required this.isSplitJoin,
    required this.startRadius,
    required this.targetRadius,
  });

  final int id;
  final DenialWindow window;
  final Rect startRect;
  final Rect fallbackTargetRect;
  final int targetCardId;
  final Rect? normalizedInCard;
  final bool isSplitJoin;
  final double startRadius;
  final double targetRadius;

  _RecentsDropFlight copyWith({DenialWindow? window}) => _RecentsDropFlight(
    id: id,
    window: window ?? this.window,
    startRect: startRect,
    fallbackTargetRect: fallbackTargetRect,
    targetCardId: targetCardId,
    normalizedInCard: normalizedInCard,
    isSplitJoin: isSplitJoin,
    startRadius: startRadius,
    targetRadius: targetRadius,
  );
}

/// Animated visual highlight for split join zones and reorder/separate bars.
class _RecentsDropOverlay extends StatefulWidget {
  const _RecentsDropOverlay({
    required this.targetListenable,
    required this.cardRadius,
  });

  final ValueListenable<RecentsDropTarget> targetListenable;
  final double cardRadius;

  @override
  State<_RecentsDropOverlay> createState() => _RecentsDropOverlayState();
}

class _RecentsDropOverlayState extends State<_RecentsDropOverlay>
    with TickerProviderStateMixin {
  late final motor.MotionController<Rect> _joinRect =
      motor.MotionController<Rect>(
        motion: ShellSprings.appStrip,
        vsync: this,
        converter: const RectCenterSizeConverter(),
        initialValue: Rect.zero,
      );
  late final motor.SingleMotionController _joinFade =
      motor.SingleMotionController(
        motion: ShellSprings.contentFade,
        vsync: this,
        initialValue: 0.0,
      );
  late final motor.SingleMotionController _barX = motor.SingleMotionController(
    motion: ShellSprings.appStrip,
    vsync: this,
    initialValue: 0.0,
  );
  late final motor.SingleMotionController _barFade =
      motor.SingleMotionController(
        motion: ShellSprings.contentFade,
        vsync: this,
        initialValue: 0.0,
      );

  bool _hasJoinRect = false;
  DenialSplitDirection _joinDirection = DenialSplitDirection.right;
  bool _hasBar = false;
  double _barTop = 0.0;
  double _barHeight = 64.0;

  @override
  void initState() {
    super.initState();
    widget.targetListenable.addListener(_onTargetChanged);
    _onTargetChanged();
  }

  @override
  void didUpdateWidget(covariant _RecentsDropOverlay oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.targetListenable != widget.targetListenable) {
      oldWidget.targetListenable.removeListener(_onTargetChanged);
      widget.targetListenable.addListener(_onTargetChanged);
      _onTargetChanged();
    }
  }

  void _onTargetChanged() {
    final target = widget.targetListenable.value;
    switch (target) {
      case RecentsDropJoinSplit(:final highlightRect, :final direction):
        _joinDirection = direction;
        final deflated = highlightRect.deflate(4.0);
        if (!_hasJoinRect || _joinFade.value <= 0.05) {
          _hasJoinRect = true;
          _joinRect.value = deflated;
        } else {
          _joinRect.animateTo(deflated);
        }
        _joinFade.animateTo(1.0);
        _barFade.animateTo(0.0);
      case RecentsDropSeparate(
            :final indicatorX,
            :final indicatorTop,
            :final indicatorHeight,
          ) ||
          RecentsDropReorder(
            :final indicatorX,
            :final indicatorTop,
            :final indicatorHeight,
          ):
        _barTop = indicatorTop;
        _barHeight = indicatorHeight;
        if (!_hasBar || _barFade.value <= 0.05) {
          _hasBar = true;
          _barX.value = indicatorX;
        } else {
          _barX.animateTo(indicatorX);
        }
        _barFade.animateTo(1.0);
        _joinFade.animateTo(0.0);
      case RecentsDropNone():
        _joinFade.animateTo(0.0);
        _barFade.animateTo(0.0);
    }
  }

  @override
  void dispose() {
    widget.targetListenable.removeListener(_onTargetChanged);
    _joinRect.dispose();
    _joinFade.dispose();
    _barX.dispose();
    _barFade.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final accent = context.shellTheme.accent;
    final colors = context.shellColors;
    final listenable = Listenable.merge([
      _joinRect,
      _joinFade,
      _barX,
      _barFade,
    ]);
    return IgnorePointer(
      child: AnimatedBuilder(
        animation: listenable,
        builder: (context, _) {
          final joinAlpha = _joinFade.value.clamp(0.0, 1.0);
          final barAlpha = _barFade.value.clamp(0.0, 1.0);
          if (joinAlpha <= 0.005 && barAlpha <= 0.005) {
            return const SizedBox.shrink();
          }
          return Stack(
            fit: StackFit.expand,
            children: [
              if (joinAlpha > 0.005 && !_joinRect.value.isEmpty)
                Positioned.fromRect(
                  rect: _joinRect.value,
                  child: DecoratedBox(
                    decoration: BoxDecoration(
                      color: accent.withValues(alpha: 0.24 * joinAlpha),
                      borderRadius: BorderRadius.circular(
                        math.max(12.0, widget.cardRadius * 0.72),
                      ),
                      border: Border.all(
                        color: accent.withValues(alpha: 0.92 * joinAlpha),
                        width: 2.5,
                      ),
                    ),
                    child: Center(
                      child: Transform.scale(
                        scale: lerpDouble(0.82, 1.0, joinAlpha)!,
                        child: Container(
                          width: 44,
                          height: 44,
                          decoration: BoxDecoration(
                            color: colors.surfaceContainerHigh.withValues(
                              alpha: 0.88 * joinAlpha,
                            ),
                            shape: BoxShape.circle,
                            border: Border.all(
                              color: accent.withValues(alpha: 0.75 * joinAlpha),
                              width: 1.5,
                            ),
                          ),
                          child: Icon(
                            _joinDirection == DenialSplitDirection.left ||
                                    _joinDirection == DenialSplitDirection.right
                                ? Icons.vertical_split_rounded
                                : Icons.horizontal_split_rounded,
                            size: 22,
                            color: colors.textPrimary.withValues(
                              alpha: colors.textPrimary.a * joinAlpha,
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
                ),
              if (barAlpha > 0.005)
                Positioned(
                  left: _barX.value - 3.0,
                  top: _barTop + 16.0,
                  width: 6.0,
                  height: math.max(32.0, _barHeight - 32.0),
                  child: DecoratedBox(
                    decoration: BoxDecoration(
                      color: accent.withValues(alpha: accent.a * barAlpha),
                      borderRadius: BorderRadius.circular(3.0),
                      boxShadow: [
                        BoxShadow(
                          color: accent.withValues(alpha: 0.65 * barAlpha),
                          blurRadius: 12.0,
                          spreadRadius: 1.0,
                        ),
                      ],
                    ),
                  ),
                ),
            ],
          );
        },
      ),
    );
  }
}

/// Floating lifted preview that springs smoothly off its card/tile on pickup
/// and tracks the finger at 120 Hz.
class _RecentsDraggedPreview extends ConsumerStatefulWidget {
  const _RecentsDraggedPreview({
    required this.session,
    required this.pointerListenable,
    required this.activeRectOut,
    required this.windowsOver,
    required this.radius,
  });

  final _RecentsDragSession session;
  final ValueListenable<Offset> pointerListenable;
  final ValueNotifier<Rect> activeRectOut;
  final Map<int, List<DenialWindow>> windowsOver;
  final double radius;

  @override
  ConsumerState<_RecentsDraggedPreview> createState() =>
      _RecentsDraggedPreviewState();
}

class _RecentsDraggedPreviewState extends ConsumerState<_RecentsDraggedPreview>
    with SingleTickerProviderStateMixin {
  late final motor.SingleMotionController _pickup =
      motor.SingleMotionController(
        motion: ShellSprings.cardPickup,
        vsync: this,
        initialValue: 0.0,
      );

  @override
  void initState() {
    super.initState();
    _pickup.animateTo(1.0);
  }

  @override
  void dispose() {
    _pickup.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final startRadius = widget.radius;
    final liftedRadius = math.max(12.0, widget.radius * 0.78);
    final window = widget.session.draggedWindow;
    final over = widget.windowsOver[window.objectId] ?? const <DenialWindow>[];
    final contentPadding = window.inSplitGroup
        ? EdgeInsets.zero
        : EdgeInsets.only(top: statusBarHeightOf(context, ref));
    final size = widget.session.previewSize;

    final listenable = Listenable.merge([widget.pointerListenable, _pickup]);
    return IgnorePointer(
      child: AnimatedBuilder(
        animation: listenable,
        builder: (context, _) {
          final t = _pickup.value;
          final clampedT = t.clamp(0.0, 1.0);
          final pointer = widget.pointerListenable.value;
          final targetRect = Rect.fromCenter(
            center: pointer.translate(0.0, -16.0),
            width: size.width,
            height: size.height,
          );
          final rect = Rect.lerp(widget.session.startRect, targetRect, t)!;
          widget.activeRectOut.value = rect;
          final currentRadius = lerpDouble(
            startRadius,
            liftedRadius,
            clampedT,
          )!;
          final borderRadius = BorderRadius.circular(currentRadius);
          return Stack(
            fit: StackFit.expand,
            children: [
              Positioned.fromRect(
                rect: rect,
                child: RepaintBoundary(
                  child: DecoratedBox(
                    decoration: BoxDecoration(
                      borderRadius: borderRadius,
                      boxShadow: [
                        BoxShadow(
                          color: Color.fromRGBO(0, 0, 0, 0.40 * clampedT),
                          blurRadius: 28.0 * clampedT,
                          spreadRadius: 2.0 * clampedT,
                          offset: Offset(0, 12.0 * clampedT),
                        ),
                      ],
                    ),
                    child: ClipRRect(
                      borderRadius: borderRadius,
                      child: Stack(
                        fit: StackFit.expand,
                        children: [
                          WindowContentRect(
                            window: window,
                            borderRadius: borderRadius,
                            contentPadding: contentPadding,
                          ),
                          for (final child in over)
                            WindowContentRect(
                              window: child,
                              borderRadius: borderRadius,
                              applyBackdrop: false,
                              contentPadding: contentPadding,
                            ),
                          DecoratedBox(
                            decoration: BoxDecoration(
                              borderRadius: borderRadius,
                              border: Border.all(
                                color: theme.accent.withValues(
                                  alpha: 0.72 * clampedT,
                                ),
                                width: 2.0,
                              ),
                              color: colors.surfaceContainerHigh.withValues(
                                alpha: 0.04 * clampedT,
                              ),
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
                ),
              ),
            ],
          );
        },
      ),
    );
  }
}

/// Spring flight carrying a released Recents preview smoothly from under the
/// finger into its landing split half or standalone card slot.
class _RecentsDropFlightOverlay extends ConsumerStatefulWidget {
  const _RecentsDropFlightOverlay({
    super.key,
    required this.flight,
    required this.deck,
    required this.windowsOver,
    required this.resolveTargetRect,
    required this.onComplete,
  });

  final _RecentsDropFlight flight;
  final AppDeck deck;
  final Map<int, List<DenialWindow>> windowsOver;
  final Rect Function() resolveTargetRect;
  final VoidCallback onComplete;

  @override
  ConsumerState<_RecentsDropFlightOverlay> createState() =>
      _RecentsDropFlightOverlayState();
}

class _RecentsDropFlightOverlayState
    extends ConsumerState<_RecentsDropFlightOverlay>
    with SingleTickerProviderStateMixin {
  late final motor.SingleMotionController _motion =
      motor.SingleMotionController(
        motion: ShellSprings.appStrip,
        vsync: this,
        initialValue: 0.0,
      );
  bool _completed = false;

  @override
  void initState() {
    super.initState();
    _motion.addStatusListener(_onStatus);
    _motion.addListener(_checkDone);
    _motion.animateTo(1.0);
  }

  void _onStatus(AnimationStatus status) {
    if (status == AnimationStatus.completed) {
      _finish();
    }
  }

  void _checkDone() {
    if (!_completed && _motion.value >= 0.995 && !_motion.isAnimating) {
      _finish();
    }
  }

  void _finish() {
    if (_completed) return;
    _completed = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted) widget.onComplete();
    });
  }

  @override
  void dispose() {
    _motion.removeStatusListener(_onStatus);
    _motion.removeListener(_checkDone);
    _motion.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final flight = widget.flight;
    final window = flight.window;
    final over = widget.windowsOver[window.objectId] ?? const <DenialWindow>[];
    final contentPadding = window.inSplitGroup
        ? EdgeInsets.zero
        : EdgeInsets.only(top: statusBarHeightOf(context, ref));
    final listenable = Listenable.merge([_motion, widget.deck]);

    return IgnorePointer(
      child: AnimatedBuilder(
        animation: listenable,
        builder: (context, _) {
          final t = _motion.value;
          final clampedT = t.clamp(0.0, 1.0);
          final targetRect = widget.resolveTargetRect();
          final rect = Rect.lerp(flight.startRect, targetRect, t)!;
          final currentRadius = lerpDouble(
            flight.startRadius,
            flight.targetRadius,
            clampedT,
          )!;
          final borderRadius = BorderRadius.circular(currentRadius);
          final chromeFade = (1.0 - clampedT).clamp(0.0, 1.0);
          return Stack(
            fit: StackFit.expand,
            children: [
              Positioned.fromRect(
                rect: rect,
                child: RepaintBoundary(
                  child: DecoratedBox(
                    decoration: BoxDecoration(
                      borderRadius: borderRadius,
                      boxShadow: [
                        if (chromeFade > 0.01)
                          BoxShadow(
                            color: Color.fromRGBO(0, 0, 0, 0.40 * chromeFade),
                            blurRadius: 28.0 * chromeFade,
                            spreadRadius: 2.0 * chromeFade,
                            offset: Offset(0, 12.0 * chromeFade),
                          ),
                      ],
                    ),
                    child: ClipRRect(
                      borderRadius: borderRadius,
                      child: Stack(
                        fit: StackFit.expand,
                        children: [
                          WindowContentRect(
                            window: window,
                            borderRadius: borderRadius,
                            contentPadding: contentPadding,
                          ),
                          for (final child in over)
                            WindowContentRect(
                              window: child,
                              borderRadius: borderRadius,
                              applyBackdrop: false,
                              contentPadding: contentPadding,
                            ),
                          if (chromeFade > 0.01)
                            DecoratedBox(
                              decoration: BoxDecoration(
                                borderRadius: borderRadius,
                                border: Border.all(
                                  color: theme.accent.withValues(
                                    alpha: 0.72 * chromeFade,
                                  ),
                                  width: 2.0,
                                ),
                              ),
                            ),
                        ],
                      ),
                    ),
                  ),
                ),
              ),
            ],
          );
        },
      ),
    );
  }
}

/// One card (standalone app or composite split group) as the deck poses it.
/// In recents a tap opens it, and a swipe up throws it away.
class _DeckCard extends ConsumerStatefulWidget {
  const _DeckCard({
    required this.card,
    required this.windowsOver,
    required this.sceneOrigin,
    required this.viewSize,
    required this.pose,
    required this.labelWidth,
    required this.labelOpacity,
    required this.dragActive,
    required this.pressing,
    required this.dimmedSource,
    required this.hiddenByDropFlight,
    required this.liftedLocalFlutter,
    required this.hiddenTileWindowId,
    required this.tileTransitions,
    required this.standaloneTransition,
    required this.onOpen,
    required this.onLeaving,
    required this.onDismissed,
    this.onMoveToDesk,
  });

  final MobileDeckCard card;
  final Map<int, List<DenialWindow>> windowsOver;
  final Offset sceneOrigin;
  final Size viewSize;
  final ValueListenable<WindowPose> pose;
  final double labelWidth;

  /// The card's icon and name above it; none without it.
  final Animation<double>? labelOpacity;
  final bool dragActive;
  final bool pressing;
  final bool dimmedSource;
  final bool hiddenByDropFlight;
  final bool liftedLocalFlutter;
  final int? hiddenTileWindowId;
  final Map<int, MobileSplitTileTransition> tileTransitions;
  final MobileSplitTileTransition? standaloneTransition;
  final void Function(MobileDeckCard card, {DenialWindow? tappedWindow}) onOpen;

  /// The card was thrown away: the row may close over it at once.
  final ValueChanged<MobileDeckCard> onLeaving;

  /// The thrown card has left the screen: its app(s) close.
  final ValueChanged<MobileDeckCard> onDismissed;
  final ValueChanged<DenialWindow>? onMoveToDesk;

  @override
  ConsumerState<_DeckCard> createState() => _DeckCardState();
}

class _DeckCardState extends ConsumerState<_DeckCard>
    with TickerProviderStateMixin {
  // Android 16 TaskViewDismissTouchController: half the off-screen travel,
  // 25dp undershoot, and BaseSwipeDetector's 1dp/ms release threshold.
  static const double _downwardRubberBandLimit = 25.0;
  static const double _dismissDistanceRatio = 0.5;
  static const double _dismissFlingVelocity = 1000.0;
  static const double _offscreenMargin = 16.0;

  /// A card swiped away shrinks as it leaves.
  static const double _dismissShrink = 0.1;

  /// How far the card is thrown up, in logical pixels, negative upward.
  late final motor.SingleMotionController _throw;
  late final motor.SingleMotionController _expand;
  late final _CardPose _pose;
  Rect? _expandFromRect;
  int? _appliedStandaloneGeneration;
  double _drag = 0;
  double _exit = -double.maxFinite;
  bool _leaving = false;
  bool _dismissed = false;

  @override
  void initState() {
    super.initState();
    _throw = motor.SingleMotionController(
      motion: ShellSprings.cardReturn,
      vsync: this,
      initialValue: 0,
    )..addListener(_checkGone);
    _expand = motor.SingleMotionController(
      motion: ShellSprings.appStrip,
      vsync: this,
      initialValue: 1.0,
    )..addStatusListener(_onExpandStatus);
    _pose = _CardPose(widget.pose, _throw);
    _maybeStartStandaloneExpand();
  }

  void _onExpandStatus(AnimationStatus status) {
    if (status == AnimationStatus.completed &&
        _expandFromRect != null &&
        mounted) {
      setState(() => _expandFromRect = null);
    }
  }

  void _maybeStartStandaloneExpand() {
    if (widget.card.isSplit || widget.hiddenByDropFlight) return;
    final transition = widget.standaloneTransition;
    if (transition == null ||
        DateTime.now().isAfter(transition.expiresAt) ||
        transition.generation == _appliedStandaloneGeneration) {
      return;
    }
    _appliedStandaloneGeneration = transition.generation;
    _expandFromRect = transition.from;
    _expand.value = 0.0;
    _expand.animateTo(1.0);
  }

  @override
  void didUpdateWidget(covariant _DeckCard oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.pose != oldWidget.pose) _pose.base = widget.pose;
    if (widget.dragActive && !oldWidget.dragActive && !_leaving) {
      _settleBack();
    }
    if (widget.hiddenByDropFlight && _expandFromRect != null) {
      _expandFromRect = null;
      _expand.stop(canceled: true);
      _expand.value = 1.0;
    } else {
      _maybeStartStandaloneExpand();
    }
  }

  @override
  void dispose() {
    if (_leaving && !_dismissed) {
      // Taken off screen before it got out: the row has closed over it, so
      // its app(s) still close.
      final (close, card) = (widget.onDismissed, widget.card);
      WidgetsBinding.instance.addPostFrameCallback((_) => close(card));
    }
    _pose.dispose();
    _expand.removeStatusListener(_onExpandStatus);
    _expand.dispose();
    _throw.dispose();
    super.dispose();
  }

  void _startDrag(DragStartDetails details) {
    if (_leaving || widget.dragActive) return;
    _throw.stop(canceled: true);
    _pose.length = math.max(
      1.0,
      _pose.base.value.rect.bottom + _offscreenMargin,
    );
    final value = _throw.value;
    final length = _pose.length;
    // Continue from where the card is, also inside its downward stretch.
    _drag = value <= 0
        ? value
        : length *
              (1 -
                  math.sqrt(
                    1 - (value / _downwardRubberBandLimit).clamp(0.0, 1.0),
                  ));
  }

  void _moveDrag(DragUpdateDetails details) {
    if (_leaving || widget.dragActive) return;
    _drag += details.delta.dy;
    final length = _pose.length;
    if (_drag <= 0) {
      _throw.value = _drag.clamp(-length, 0.0);
    } else {
      // Resistance unwinds smoothly when the finger reverses.
      final fraction = (_drag / length).clamp(0.0, 1.0);
      _throw.value =
          _downwardRubberBandLimit * Curves.decelerate.transform(fraction);
    }
  }

  void _endDrag(DragEndDetails details) {
    if (_leaving || widget.dragActive) return;
    final velocity = details.velocity.pixelsPerSecond.dy.clamp(-8000.0, 8000.0);
    final passed = _throw.value < -_pose.length * _dismissDistanceRatio;
    final flingUp = velocity < -_dismissFlingVelocity;
    final flingDown = velocity > _dismissFlingVelocity;
    // The release's direction comes before distance: thrown back down, a
    // card returns even past the threshold.
    if (flingUp || (passed && !flingDown)) {
      _leaving = true;
      _exit = -_pose.length;
      _throw
        ..motion = ShellSprings.cardDismiss
        ..animateTo(_exit, withVelocity: velocity);
      widget.onLeaving(widget.card);
    } else {
      _settleBack(velocity);
    }
  }

  void _settleBack([double velocity = 0]) {
    if (_leaving) return;
    _throw
      ..motion = ShellSprings.cardReturn
      ..animateTo(0, withVelocity: velocity);
  }

  /// The app closes as soon as its card has left the screen; the spring's
  /// tail past that would only delay it.
  void _checkGone() {
    if (!_leaving || _dismissed || _throw.value > _exit + _offscreenMargin) {
      return;
    }
    _dismissed = true;
    final card = widget.card;
    // Present this last frame before releasing the app's surface.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      _throw.stop(canceled: true);
      widget.onDismissed(card);
    });
  }

  void _handleTapUp(TapUpDetails details) {
    if (_leaving || widget.dragActive) return;
    final card = widget.card;
    if (!card.isSplit) {
      widget.onOpen(card);
      return;
    }
    final tapped = mobileSplitTileAtCardPoint(
      card: card,
      cardRect: _pose.value.rect,
      pointer: details.localPosition,
      viewSize: widget.viewSize,
      sceneOrigin: widget.sceneOrigin,
    );
    widget.onOpen(card, tappedWindow: tapped);
  }

  Widget _buildCardContent() {
    final card = widget.card;
    if (widget.liftedLocalFlutter) {
      return widget.hiddenByDropFlight
          ? const SizedBox.shrink()
          : ColoredBox(
              color: context.shellColors.surfaceContainerHigh.withValues(
                alpha: 0.25,
              ),
            );
    }
    if (card.isSplit) {
      return MobileSplitCompositeSurface(
        windows: card.windows,
        dividers: card.dividers,
        windowsOver: widget.windowsOver,
        sceneOrigin: widget.sceneOrigin,
        viewSize: widget.viewSize,
        hiddenWindowId: widget.hiddenTileWindowId,
        animateLayout: true,
        tileTransitions: widget.tileTransitions,
      );
    }
    final primary = card.primaryWindow;
    final over = widget.windowsOver[primary.objectId] ?? const <DenialWindow>[];
    Widget buildStandalone(EdgeInsets contentPadding) => over.isEmpty
        ? WindowSurface(window: primary, contentPadding: contentPadding)
        : Stack(
            fit: StackFit.expand,
            children: [
              for (final window in [primary, ...over])
                WindowSurface(
                  key: ValueKey<int>(window.objectId),
                  window: window,
                  // Glass would hide the app beneath.
                  applyBackdrop: window == primary,
                  contentPadding: contentPadding,
                ),
            ],
          );

    final statusBar = statusBarHeightOf(context, ref);
    final fromRect = _expandFromRect;
    if (fromRect != null && !widget.viewSize.isEmpty) {
      final full = Offset.zero & widget.viewSize;
      final splitRadius = context.shellTheme.windowRadius;
      return AnimatedBuilder(
        animation: _expand,
        builder: (context, _) {
          final t = _expand.value;
          final clampedT = t.clamp(0.0, 1.0);
          final rect = Rect.lerp(fromRect, full, t)!;
          final radius = lerpDouble(splitRadius, 0.0, clampedT)!;
          final padding = EdgeInsets.only(top: statusBar * clampedT);
          final surface = buildStandalone(padding);
          return Stack(
            fit: StackFit.expand,
            children: [
              Positioned.fromRect(
                rect: rect,
                child: radius > 0.5
                    ? ClipRRect(
                        borderRadius: BorderRadius.circular(radius),
                        child: surface,
                      )
                    : surface,
              ),
            ],
          );
        },
      );
    }
    return buildStandalone(EdgeInsets.only(top: statusBar));
  }

  @override
  Widget build(BuildContext context) {
    final labelOpacity = widget.labelOpacity;
    final onMoveToDesk = widget.onMoveToDesk;
    final card = widget.card;
    final cardSurface = PosedWindow(
      pose: _pose,
      child: AnimatedScale(
        scale: widget.pressing ? 0.965 : 1.0,
        duration: const Duration(milliseconds: 160),
        curve: Curves.easeOutCubic,
        child: _buildCardContent(),
      ),
    );
    final surfaceOpacity = widget.hiddenByDropFlight
        ? 0.0
        : (widget.dimmedSource ? 0.28 : 1.0);
    return Stack(
      fit: StackFit.expand,
      children: [
        IgnorePointer(
          child: WindowBackdropMotion(
            motion: _pose,
            child: surfaceOpacity >= 0.999
                ? cardSurface
                : Opacity(opacity: surfaceOpacity, child: cardSurface),
          ),
        ),
        if (labelOpacity != null)
          Positioned(
            left: 0,
            top: 0,
            width: widget.labelWidth,
            height: OverviewCardLabel.height,
            child: IgnorePointer(
              child: CompositedTranslation(
                translation: _pose.label,
                devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
                child: OverviewCardLabel(
                  window: card.primaryWindow,
                  splitWindows: card.isSplit
                      ? card.windows
                      : const <DenialWindow>[],
                  trailingSpace: onMoveToDesk == null
                      ? 0
                      : _MoveToDeskButton.size + OverviewCardLabel.gap,
                  opacity: labelOpacity,
                  opacityMultiplier: widget.hiddenByDropFlight
                      ? 0.0
                      : (widget.dimmedSource ? 0.35 : 1.0),
                ),
              ),
            ),
          ),
        _PoseHitRegion(
          pose: _pose,
          child: GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTapUp: widget.dragActive ? null : _handleTapUp,
            onVerticalDragStart: widget.dragActive ? null : _startDrag,
            onVerticalDragUpdate: widget.dragActive ? null : _moveDrag,
            onVerticalDragEnd: widget.dragActive ? null : _endDrag,
            onVerticalDragCancel: widget.dragActive ? null : _settleBack,
          ),
        ),
        if (labelOpacity != null && onMoveToDesk != null)
          // The translation spans the deck, so a tap on the button is tested
          // where the label is drawn, not at the label's untranslated slot.
          Positioned.fill(
            child: CompositedTranslation(
              translation: _pose.label,
              devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
              child: Stack(
                children: [
                  Positioned(
                    left: 0,
                    top: 0,
                    width: widget.labelWidth,
                    height: OverviewCardLabel.height,
                    child: Align(
                      alignment: AlignmentDirectional.centerEnd,
                      child: _MoveToDeskButton(
                        opacity: labelOpacity,
                        onTap: () {
                          if (!_leaving) onMoveToDesk(card.primaryWindow);
                        },
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
      ],
    );
  }
}

/// The deck's pose of a card, thrown up and shrinking as it leaves.
class _CardPose extends ChangeNotifier implements ValueListenable<WindowPose> {
  _CardPose(this._base, this._throw) {
    _base.addListener(_changed);
    _throw.addListener(_changed);
    _changed();
  }

  ValueListenable<WindowPose> _base;
  final Animation<double> _throw;

  /// How far the card travels to leave the screen.
  double length = 1;

  /// Where the card's label goes: above its top edge.
  final label = ValueNotifier(Offset.zero);

  ValueListenable<WindowPose> get base => _base;
  set base(ValueListenable<WindowPose> value) {
    if (identical(value, _base)) return;
    _base.removeListener(_changed);
    _base = value..addListener(_changed);
    _changed();
  }

  @override
  WindowPose get value {
    final pose = _base.value;
    final dy = _throw.value;
    if (dy == 0) return pose;
    final shrink =
        1 - _DeckCardState._dismissShrink * (-dy / length).clamp(0.0, 1.0);
    final rect = pose.rect;
    return WindowPose(
      Rect.fromCenter(
        center: rect.center.translate(0, dy),
        width: rect.width * shrink,
        height: rect.height * shrink,
      ),
      pose.radius * shrink,
      opacity: pose.opacity,
    );
  }

  void _changed() {
    final rect = value.rect;
    label.value = Offset(
      rect.left,
      rect.top - OverviewCardLabel.gap - OverviewCardLabel.height,
    );
    notifyListeners();
  }

  @override
  void dispose() {
    _base.removeListener(_changed);
    _throw.removeListener(_changed);
    label.dispose();
    super.dispose();
  }
}

/// Takes touches only inside its [pose], in the screen's coordinates.
class _PoseHitRegion extends SingleChildRenderObjectWidget {
  const _PoseHitRegion({required this.pose, super.child});

  final ValueListenable<WindowPose> pose;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderPoseHitRegion(pose);

  @override
  void updateRenderObject(BuildContext context, RenderObject renderObject) {
    (renderObject as _RenderPoseHitRegion).pose = pose;
  }
}

class _RenderPoseHitRegion extends RenderProxyBox {
  _RenderPoseHitRegion(this.pose);

  ValueListenable<WindowPose> pose;

  @override
  bool hitTest(BoxHitTestResult result, {required Offset position}) {
    final current = pose.value;
    if (current.opacity <= 0 ||
        !RRect.fromRectAndRadius(
          current.rect,
          Radius.circular(current.radius),
        ).contains(position)) {
      return false;
    }
    return super.hitTest(result, position: position);
  }
}

/// Places [RecentsStatsPanel] in the open band below the recents preview card.
class _RecentsStatsDockSlot extends StatelessWidget {
  const _RecentsStatsDockSlot({
    required this.geometry,
    required this.fullyOpen,
    required this.occluded,
  });

  final DeckGeometry geometry;
  final bool fullyOpen;
  final ValueListenable<bool>? occluded;

  @override
  Widget build(BuildContext context) {
    final landscape = geometry.size.width > geometry.size.height;
    final top = geometry.card.bottom + (landscape ? 6.0 : 8.0);
    final bottomInset = math.max(
      geometry.padding.bottom,
      landscape ? 18.0 : 24.0,
    );
    final availableHeight = math.max(
      0.0,
      geometry.size.height - top - bottomInset,
    );
    return Positioned(
      left: 0,
      right: 0,
      top: top,
      bottom: bottomInset,
      child: ValueListenableBuilder<bool>(
        valueListenable: occluded ?? const AlwaysStoppedAnimation<bool>(false),
        builder: (context, hiddenByShade, _) => RecentsStatsPanel(
          active: fullyOpen && !hiddenByShade,
          availableWidth: geometry.size.width,
          availableHeight: availableHeight,
        ),
      ),
    );
  }
}

/// Sends a card's app to the monitor beside the phone.
class _MoveToDeskButton extends StatelessWidget {
  const _MoveToDeskButton({required this.opacity, required this.onTap});

  static const double size = 40;

  final Animation<double> opacity;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final dark = ShellTheme.of(context).brightness == Brightness.dark;
    final ink = dark ? const Color(0xFFF5F5F7) : const Color(0xFF1C1C1E);
    final fill = dark ? const Color(0x73000000) : const Color(0x8CFFFFFF);
    final border = dark ? const Color(0x24FFFFFF) : const Color(0x1F000000);
    final label = context.l10n.moveToMonitor;
    return AnimatedBuilder(
      animation: opacity,
      builder: (context, _) {
        final alpha = opacity.value.clamp(0.0, 1.0);
        if (alpha <= 0.0) {
          return const IgnorePointer(child: SizedBox.square(dimension: size));
        }
        return Semantics(
          button: true,
          label: label,
          child: GestureDetector(
            behavior: HitTestBehavior.opaque,
            onTap: onTap,
            child: Container(
              width: size,
              height: size,
              decoration: BoxDecoration(
                shape: BoxShape.circle,
                color: fill.withValues(alpha: fill.a * alpha),
                border: Border.all(
                  color: border.withValues(alpha: border.a * alpha),
                ),
              ),
              child: Icon(
                Icons.desktop_windows_rounded,
                size: 20,
                color: ink.withValues(alpha: ink.a * alpha),
              ),
            ),
          ),
        );
      },
    );
  }
}
