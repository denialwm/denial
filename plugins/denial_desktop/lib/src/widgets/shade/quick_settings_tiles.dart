import 'dart:math' as math;

import 'package:flutter/gestures.dart' show LongPressGestureRecognizer;
import 'package:material_ui/material_ui.dart'
    show CircularProgressIndicator, Icons, IconData;
import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:denial_flutter_sdk/glass_configuration.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/effects.dart';

import '../../state/mobile_quick_tile_layout.dart';
import '../liquid/liquid.dart';
import '../liquid/water_reveal.dart';
import 'shade_reference_geometry.dart';

/// Tiles inside a dialog share its glass and the grid of its header.
class QuickTileDialogGrid extends InheritedWidget {
  const QuickTileDialogGrid({
    required this.geometry,
    required super.child,
    super.key,
  });

  final QuickTileGridGeometry geometry;

  static QuickTileGridGeometry? maybeOf(BuildContext context) => context
      .dependOnInheritedWidgetOfExactType<QuickTileDialogGrid>()
      ?.geometry;

  @override
  bool updateShouldNotify(QuickTileDialogGrid oldWidget) =>
      geometry.column != oldWidget.geometry.column ||
      geometry.gutter != oldWidget.geometry.gutter ||
      geometry.capsule != oldWidget.geometry.capsule;
}

/// A single item placed in the mobile quick-settings grid.
class QuickSettingsGridItem {
  const QuickSettingsGridItem({
    required this.id,
    required this.span,
    required this.child,
  });

  final String id;
  final QuickTileSpan span;
  final Widget child;
}

typedef QuickTileMoveCallback = void Function(
  String id, {
  required bool toVisible,
  required int toIndex,
});

/// The grid of quick-settings tiles. Purely presentational in normal mode;
/// in [editing] mode it shows hidden tiles below a thin horizontal separator
/// line and allows long-press dragging any tile to reorder or toggle visibility.
class QuickSettingsTiles extends ConsumerStatefulWidget {
  const QuickSettingsTiles({
    super.key,
    required this.visibleTiles,
    this.hiddenTiles = const <QuickSettingsGridItem>[],
    this.editing = false,
    this.onMoveTile,
    this.scrollController,
    this.expansionProgress,
    this.heightFactor = 1,
  });

  final List<QuickSettingsGridItem> visibleTiles;
  final List<QuickSettingsGridItem> hiddenTiles;
  final bool editing;
  final QuickTileMoveCallback? onMoveTile;
  final ScrollController? scrollController;
  final Animation<double>? expansionProgress;

  /// Taller tiles keep the same text size and gaps between rows.
  final double heightFactor;

  @override
  ConsumerState<QuickSettingsTiles> createState() => _QuickSettingsTilesState();
}

class _QuickSettingsTilesState extends ConsumerState<QuickSettingsTiles>
    with SingleTickerProviderStateMixin {
  static const Duration _dragHoldDuration = Duration(milliseconds: 280);
  static const double _autoScrollEdge = 64.0;
  static const double _autoScrollMaxSpeed = 480.0;

  final GlobalKey _gridKey = GlobalKey(debugLabel: 'quick-settings-tiles-grid');
  late final Ticker _autoScrollTicker = createTicker(_onAutoScrollTick);
  Duration _lastAutoScrollElapsed = Duration.zero;
  double _autoScrollVelocity = 0;

  String? _dragId;
  // The lifted tile overlaps the grid until its drop animation finishes.
  // Its glass must sample the tiles below it, outside their shared frost.
  final _liftedBackdrop = BackdropKey();
  String? _liftedId;
  QuickTileSpan _dragSpan = QuickTileSpan.square;
  Size _dragSize = Size.zero;
  Offset _dragGrabOffset = Offset.zero;
  Offset _dragPointerLocal = Offset.zero;
  Offset _dragGlobalPosition = Offset.zero;

  QuickTileGridGeometry? _geometry;
  double _dividerHeight = 36;
  List<QuickTileGridEntry> _visibleEntries = const <QuickTileGridEntry>[];
  List<QuickTileGridEntry> _hiddenEntries = const <QuickTileGridEntry>[];
  List<({String id, QuickTileSpan span, QuickTileBox box, bool visible})>
  _placed =
      const <
        ({String id, QuickTileSpan span, QuickTileBox box, bool visible})
      >[];

  @override
  void didUpdateWidget(covariant QuickSettingsTiles oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.editing && !widget.editing) {
      _liftedId = null;
      _endDrag(notify: false);
    }
  }

  @override
  void dispose() {
    _autoScrollTicker.dispose();
    super.dispose();
  }

  void _endDrag({bool notify = true}) {
    _stopAutoScroll();
    if (_dragId == null) return;
    if (notify && mounted) {
      setState(() => _dragId = null);
    } else {
      _dragId = null;
    }
  }

  void _stopAutoScroll() {
    _autoScrollVelocity = 0;
    _lastAutoScrollElapsed = Duration.zero;
    if (_autoScrollTicker.isActive) {
      _autoScrollTicker.stop();
    }
  }

  void _handleLongPressStart(LongPressStartDetails details) {
    if (!widget.editing) return;
    final box = _gridKey.currentContext?.findRenderObject() as RenderBox?;
    if (box == null || !box.hasSize) return;
    final local = box.globalToLocal(details.globalPosition);
    for (final tile in _placed) {
      if (tile.box.contains(local.dx, local.dy)) {
        ref.read(hapticsServiceProvider).heavyClick();
        setState(() {
          _dragId = tile.id;
          _dragSpan = tile.span;
          _dragSize = Size(tile.box.width, tile.box.height);
          _dragGrabOffset = local - Offset(tile.box.left, tile.box.top);
          _dragPointerLocal = local;
          _dragGlobalPosition = details.globalPosition;
        });
        return;
      }
    }
  }

  void _handleLongPressMoveUpdate(LongPressMoveUpdateDetails details) {
    if (_dragId == null || !widget.editing) return;
    final box = _gridKey.currentContext?.findRenderObject() as RenderBox?;
    if (box == null || !box.hasSize) return;
    _dragGlobalPosition = details.globalPosition;
    _dragPointerLocal = box.globalToLocal(details.globalPosition);
    _updateDropTarget();
    _syncAutoScroll();
    setState(() {});
  }

  void _handleLongPressEnd(LongPressEndDetails _) => _endDrag();

  void _handleLongPressCancel() => _endDrag();

  void _updateDropTarget() {
    final dragId = _dragId;
    final geometry = _geometry;
    if (dragId == null || geometry == null) return;
    final topLeft = _dragPointerLocal - _dragGrabOffset;
    final centerX = topLeft.dx + _dragSize.width / 2;
    final centerY = topLeft.dy + _dragSize.height / 2;
    final target = findQuickTileDropTarget(
      dragId: dragId,
      dragSpan: _dragSpan,
      centerX: centerX,
      centerY: centerY,
      visibleEntries: _visibleEntries,
      hiddenEntries: _hiddenEntries,
      geometry: geometry,
      dividerHeight: _dividerHeight,
    );
    widget.onMoveTile?.call(
      dragId,
      toVisible: target.visible,
      toIndex: target.index,
    );
  }

  void _syncAutoScroll() {
    final controller = widget.scrollController;
    if (_dragId == null || controller == null || !controller.hasClients) {
      _stopAutoScroll();
      return;
    }
    final scrollable = Scrollable.maybeOf(context);
    final viewportBox = scrollable?.context.findRenderObject() as RenderBox?;
    if (viewportBox == null || !viewportBox.hasSize) {
      _stopAutoScroll();
      return;
    }
    final local = viewportBox.globalToLocal(_dragGlobalPosition);
    final height = viewportBox.size.height;
    double velocity = 0;
    if (local.dy < _autoScrollEdge &&
        controller.offset > controller.position.minScrollExtent) {
      final factor = (1 - local.dy / _autoScrollEdge).clamp(0.0, 1.0);
      velocity = -_autoScrollMaxSpeed * factor;
    } else if (local.dy > height - _autoScrollEdge &&
        controller.offset < controller.position.maxScrollExtent) {
      final factor = (1 - (height - local.dy) / _autoScrollEdge).clamp(
        0.0,
        1.0,
      );
      velocity = _autoScrollMaxSpeed * factor;
    }
    _autoScrollVelocity = velocity;
    if (velocity == 0) {
      _stopAutoScroll();
    } else if (!_autoScrollTicker.isActive) {
      _lastAutoScrollElapsed = Duration.zero;
      _autoScrollTicker.start();
    }
  }

  void _onAutoScrollTick(Duration elapsed) {
    final controller = widget.scrollController;
    if (_dragId == null ||
        _autoScrollVelocity == 0 ||
        controller == null ||
        !controller.hasClients) {
      _stopAutoScroll();
      return;
    }
    final dt = _lastAutoScrollElapsed == Duration.zero
        ? 0.0
        : (elapsed - _lastAutoScrollElapsed).inMicroseconds / 1e6;
    _lastAutoScrollElapsed = elapsed;
    if (dt <= 0) return;
    final position = controller.position;
    final next = (controller.offset + _autoScrollVelocity * dt).clamp(
      position.minScrollExtent,
      position.maxScrollExtent,
    );
    if (next == controller.offset) {
      _stopAutoScroll();
      return;
    }
    controller.jumpTo(next);
    final box = _gridKey.currentContext?.findRenderObject() as RenderBox?;
    if (box != null && box.hasSize) {
      _dragPointerLocal = box.globalToLocal(_dragGlobalPosition);
      _updateDropTarget();
      if (mounted) setState(() {});
    }
  }

  @override
  Widget build(BuildContext context) {
    final animDuration = MediaQuery.disableAnimationsOf(context)
        ? Duration.zero
        : Motion.cardSettle;
    final theme = ShellTheme.of(context);

    return LayoutBuilder(
      builder: (context, constraints) {
        // Water runs down the grid with the shade: each row starts filling
        // a little after the one above, and within a row left to right.
        // Closing, the lowest rows drain first, all of it before the
        // shade's blur fades.
        // On a sheet the tiles come down whole with it instead, and their
        // liquid arrives as each one comes into view.
        Widget reveal(Widget child, {required (int, int) cell}) {
          final progress = widget.expansionProgress;
          if (progress == null) return child;
          final (row, column) = cell;
          return liquidPanelReveal(
            context,
            progress: progress,
            start: 0.33 + 0.05 * row + 0.01 * column,
            child: child,
          );
        }

        final width = constraints.maxWidth;
        final geometry = QuickSettingsGridMetrics.forWidth(
          width,
          widget.heightFactor,
        );

        final itemById = <String, QuickSettingsGridItem>{
          for (final item in widget.visibleTiles) item.id: item,
          for (final item in widget.hiddenTiles) item.id: item,
        };
        final visibleEntries = [
          for (final item in widget.visibleTiles)
            QuickTileGridEntry(id: item.id, span: item.span),
        ];
        final visiblePacked = packQuickTileGrid(visibleEntries, geometry);

        if (!widget.editing) {
          _geometry = null;
          _placed = const [];
          if (visiblePacked.tiles.isEmpty) {
            return const SizedBox.shrink();
          }
          return SizedBox(
            height: visiblePacked.totalHeight,
            child: Stack(
              children: [
                for (final placed in visiblePacked.tiles)
                  Positioned(
                    key: ValueKey('qs-tile-${placed.id}'),
                    left: placed.box.left,
                    top: placed.box.top,
                    width: placed.box.width,
                    height: placed.box.height,
                    child: reveal(
                      itemById[placed.id]!.child,
                      cell: (placed.row, placed.column),
                    ),
                  ),
              ],
            ),
          );
        }

        final hiddenEntries = [
          for (final item in widget.hiddenTiles)
            QuickTileGridEntry(id: item.id, span: item.span),
        ];
        final hiddenPacked = packQuickTileGrid(hiddenEntries, geometry);
        final dividerHeight = 36.0 * QuickSettingsGridMetrics.scaleFor(width);
        final visibleSectionHeight = widget.visibleTiles.isEmpty
            ? geometry.row
            : visiblePacked.totalHeight;
        final dividerY = visibleSectionHeight + dividerHeight / 2;
        final hiddenTop = visibleSectionHeight + dividerHeight;
        final hiddenSectionHeight = widget.hiddenTiles.isEmpty
            ? geometry.row
            : hiddenPacked.totalHeight;
        final totalHeight = hiddenTop + hiddenSectionHeight;

        final allPlaced =
            <({String id, QuickTileSpan span, QuickTileBox box, bool visible})>[
              for (final placed in visiblePacked.tiles)
                (
                  id: placed.id,
                  span: placed.span,
                  box: placed.box,
                  visible: true,
                ),
              for (final placed in hiddenPacked.tiles)
                (
                  id: placed.id,
                  span: placed.span,
                  box: placed.box.translateY(hiddenTop),
                  visible: false,
                ),
            ];

        _geometry = geometry;
        _dividerHeight = dividerHeight;
        _visibleEntries = visibleEntries;
        _hiddenEntries = hiddenEntries;
        _placed = allPlaced;

        final gridBackdrop = BackdropGroup.of(context)?.backdropKey;
        if (_dragId != null || animDuration == Duration.zero) {
          _liftedId = _dragId;
        }
        final lifted = allPlaced
            .where((tile) => tile.id == _liftedId)
            .firstOrNull;
        final ordered = [
          for (final tile in allPlaced)
            if (tile.id != _liftedId) tile,
          ?lifted,
        ];

        return RawGestureDetector(
          key: _gridKey,
          behavior: HitTestBehavior.opaque,
          gestures: <Type, GestureRecognizerFactory>{
            LongPressGestureRecognizer:
                GestureRecognizerFactoryWithHandlers<
                  LongPressGestureRecognizer
                >(
                  () => LongPressGestureRecognizer(
                    duration: _dragHoldDuration,
                    debugOwner: this,
                  ),
                  (recognizer) {
                    recognizer
                      ..onLongPressStart = _handleLongPressStart
                      ..onLongPressMoveUpdate = _handleLongPressMoveUpdate
                      ..onLongPressEnd = _handleLongPressEnd
                      ..onLongPressCancel = _handleLongPressCancel;
                  },
                ),
          },
          child: SizedBox(
            height: totalHeight,
            child: Stack(
              clipBehavior: Clip.none,
              children: [
                AnimatedPositioned(
                  key: const ValueKey('qs-edit-divider'),
                  duration: animDuration,
                  curve: Curves.easeOutCubic,
                  left: 0,
                  right: 0,
                  top: dividerY - 0.75,
                  height: 1.5,
                  child: IgnorePointer(
                    child: DecoratedBox(
                      decoration: BoxDecoration(
                        color: context.shellColors.panelText.withValues(
                          alpha: 0.24,
                        ),
                        borderRadius: BorderRadius.circular(1),
                      ),
                    ),
                  ),
                ),
                if (lifted case final slot? when _dragId != null)
                  AnimatedPositioned(
                    key: const ValueKey('qs-edit-placeholder'),
                    duration: animDuration,
                    curve: Curves.easeOutCubic,
                    left: slot.box.left,
                    top: slot.box.top,
                    width: slot.box.width,
                    height: slot.box.height,
                    child: IgnorePointer(
                      child: DecoratedBox(
                        decoration: BoxDecoration(
                          color: theme.accent.withValues(alpha: 0.12),
                          borderRadius: BorderRadius.circular(
                            theme.scaledRadius(
                              ShadeReferenceGeometry.cardRadius,
                            ),
                          ),
                          border: Border.all(
                            color: theme.accent.withValues(alpha: 0.45),
                            width: 1.5,
                          ),
                        ),
                      ),
                    ),
                  ),
                for (final placed in ordered)
                  AnimatedPositioned(
                    key: ValueKey('qs-tile-${placed.id}'),
                    duration: placed.id == _dragId
                        ? Duration.zero
                        : animDuration,
                    curve: Curves.easeOutCubic,
                    left: placed.id == _dragId
                        ? _dragPointerLocal.dx - _dragGrabOffset.dx
                        : placed.box.left,
                    top: placed.id == _dragId
                        ? _dragPointerLocal.dy - _dragGrabOffset.dy
                        : placed.box.top,
                    width: placed.id == _dragId
                        ? _dragSize.width
                        : placed.box.width,
                    height: placed.id == _dragId
                        ? _dragSize.height
                        : placed.box.height,
                    child: IgnorePointer(
                      child: AnimatedScale(
                        scale: placed.id == _dragId ? 1.05 : 1.0,
                        duration: animDuration,
                        curve: Curves.easeOutCubic,
                        onEnd: () {
                          if (_dragId == null && placed.id == _liftedId) {
                            setState(() => _liftedId = null);
                          }
                        },
                        child: AnimatedOpacity(
                          opacity: placed.id == _dragId
                              ? 0.96
                              : placed.visible
                              ? 1.0
                              : 0.52,
                          duration: animDuration,
                          child: BackdropGroup(
                            backdropKey: placed.id == _liftedId
                                ? _liftedBackdrop
                                : gridBackdrop,
                            child: itemById[placed.id]!.child,
                          ),
                        ),
                      ),
                    ),
                  ),
              ],
            ),
          ),
        );
      },
    );
  }
}

/// A single quick-settings tile. Animates its surface between the off and
/// active (accent) states.
class QuickTile extends StatefulWidget {
  const QuickTile({
    super.key,
    required this.icon,
    required this.title,
    required this.active,
    required this.onTap,
    this.onLongPress,
    this.subtitle,
    this.wide = false,
    this.enabled = true,
    this.busy = false,
    this.onDetails,
    this.detailsExpanded,
    this.isAction = false,
    this.semanticLabel,
  });

  final IconData icon;
  final String title;
  final String? subtitle;
  final bool active;
  final VoidCallback onTap;
  final VoidCallback? onLongPress;
  final bool wide;
  final bool enabled;
  final bool busy;
  final VoidCallback? onDetails;
  final bool? detailsExpanded;
  final bool isAction;
  final String? semanticLabel;

  @override
  State<QuickTile> createState() => _QuickTileState();
}

class _QuickTileState extends State<QuickTile>
    with SingleTickerProviderStateMixin {
  bool _focused = false;
  late final _TilePour _pour = _TilePour(this, widget.active);

  /// Where the last tap landed across the tile, 0 to 1; the liquid pours
  /// in or drains out there. A state that changes much later, or from
  /// elsewhere, pours from the middle.
  double _tapAt = 0.5;
  DateTime _tappedAt = DateTime(0);

  ValueListenable<double>? _reveal;
  double _revealAmount = 1;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _pour
      ..reduced = liquidMotionReducedOf(context)
      ..subtle = liquidMotionSubtleOf(context);
    final reveal = LiquidRevealScope.maybeOf(context);
    if (reveal != _reveal) {
      _reveal?.removeListener(_revealChanged);
      _reveal = reveal?..addListener(_revealChanged);
      _revealAmount = reveal?.value ?? 1;
    }
  }

  /// While the shade carries the tile, a lit tile's liquid rides below the
  /// brim and sloshes with the motion; at rest it is simply full.
  void _revealChanged() {
    final amount = _reveal!.value;
    _pour.stir(amount, amount - _revealAmount, fromEmpty: _revealAmount <= 0);
    _revealAmount = amount;
  }

  @override
  void didUpdateWidget(covariant QuickTile oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.active == widget.active) return;
    final recent =
        DateTime.now().difference(_tappedAt) < const Duration(seconds: 3);
    _pour.turn(widget.active, at: recent ? _tapAt : 0.5);
    _tappedAt = DateTime(0);
  }

  @override
  void dispose() {
    _reveal?.removeListener(_revealChanged);
    _pour.dispose();
    super.dispose();
  }

  void _noteTap(TapUpDetails details) {
    final width = context.size?.width ?? 0;
    if (width <= 0) return;
    _tapAt = (details.localPosition.dx / width).clamp(0.05, 0.95).toDouble();
    _tappedAt = DateTime.now();
  }

  @override
  Widget build(BuildContext context) {
    final theme = ShellTheme.of(context);
    final accent = theme.accentPalette;
    final off = _TileInk(
      foreground: context.shellColors.panelText,
      secondary: context.shellColors.textTertiary,
    );
    final on = _TileInk(
      foreground: accent.onPrimary,
      secondary: accent.onPrimary.withValues(alpha: 0.78),
    );
    final radius = theme.scaledRadius(ShadeReferenceGeometry.cardRadius);

    return Semantics(
      button: true,
      explicitChildNodes: widget.onDetails != null,
      enabled: widget.enabled || widget.onLongPress != null,
      toggled: widget.isAction ? null : widget.active,
      label:
          widget.semanticLabel ??
          (widget.subtitle == null
              ? widget.title
              : context.l10n.commonTitleAndSubtitle(
                  widget.title,
                  widget.subtitle!,
                )),
      child: FocusableActionDetector(
        enabled: widget.enabled,
        mouseCursor: widget.enabled
            ? SystemMouseCursors.click
            : SystemMouseCursors.basic,
        onShowFocusHighlight: (focused) => setState(() => _focused = focused),
        shortcuts: const <ShortcutActivator, Intent>{
          SingleActivator(LogicalKeyboardKey.enter): ActivateIntent(),
          SingleActivator(LogicalKeyboardKey.space): ActivateIntent(),
        },
        actions: <Type, Action<Intent>>{
          ActivateIntent: CallbackAction<ActivateIntent>(
            onInvoke: (_) {
              if (widget.enabled) {
                widget.onTap();
              }
              return null;
            },
          ),
        },
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTapUp: widget.enabled ? _noteTap : null,
          onTap: widget.enabled ? widget.onTap : null,
          // A locked SIM or a busy radio can still open its Settings page.
          onLongPress: widget.onLongPress,
          onSecondaryTap: widget.onLongPress,
          // A tile repaints every frame its liquid moves. On its own layer
          // the other tiles keep their recorded pictures, and the engine
          // reuses what it rendered for them.
          child: RepaintBoundary(
            child: widget.wide
                ? _buildWide(off, on, radius)
                : _buildSmall(off, on, radius),
          ),
        ),
      ),
    );
  }

  Widget _buildWide(_TileInk off, _TileInk on, double radius) {
    final visualScale = ShadeReferenceGeometry.tileIconScaleOf(context);
    return _animatedSurface(
      radius: radius,
      content: (ink) => Padding(
        padding: const EdgeInsets.fromLTRB(8, 0, 6, 0),
        child: Row(
          children: [
            SizedBox.square(
              dimension: 38,
              child: Center(
                child: widget.busy
                    ? SizedBox.square(
                        dimension: 20 * visualScale,
                        child: CircularProgressIndicator(
                          strokeWidth: 2 * visualScale,
                          color: ink.foreground,
                        ),
                      )
                    : Icon(
                        widget.icon,
                        color: ink.foreground,
                        size: 24 * visualScale,
                      ),
              ),
            ),
            const SizedBox(width: 2),
            Expanded(
              child: Column(
                mainAxisAlignment: MainAxisAlignment.center,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    widget.title,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      color: ink.foreground,
                      fontSize: 18,
                      height: 1.08,
                      fontWeight: FontWeight.w600,
                      decoration: TextDecoration.none,
                    ),
                  ),
                  if (widget.subtitle != null) ...[
                    const SizedBox(height: 3),
                    Text(
                      widget.subtitle!,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        color: ink.secondary,
                        fontSize: 14,
                        height: 1,
                        decoration: TextDecoration.none,
                      ),
                    ),
                  ],
                ],
              ),
            ),
            if (widget.onDetails != null)
              _TileDetailsButton(
                label: context.l10n.quickSettingsOpenDetails(widget.title),
                foreground: ink.foreground,
                expanded: widget.detailsExpanded,
                onPressed: widget.onDetails!,
              ),
          ],
        ),
      ),
      off: off,
      on: on,
    );
  }

  Widget _buildSmall(_TileInk off, _TileInk on, double radius) {
    final visualScale = ShadeReferenceGeometry.tileIconScaleOf(context);
    return _animatedSurface(
      radius: radius,
      off: off,
      on: on,
      content: (ink) => Center(
        child: widget.busy
            ? SizedBox.square(
                dimension: 22 * visualScale,
                child: CircularProgressIndicator(
                  strokeWidth: 2 * visualScale,
                  color: ink.foreground,
                ),
              )
            : Icon(widget.icon, color: ink.foreground, size: 30 * visualScale),
      ),
    );
  }

  /// The tile's surface: off glass, with the accent poured in as liquid
  /// when it turns on and drained out when it turns off. The contents are
  /// drawn in the off ink above the liquid and in the on ink beneath it.
  Widget _animatedSurface({
    required double radius,
    required _TileInk off,
    required _TileInk on,
    required Widget Function(_TileInk ink) content,
  }) {
    final theme = ShellTheme.of(context);
    final accent = theme.accentPalette;
    final glass = theme.transparencyMode == ShellTransparencyMode.glass;
    final inDialog = QuickTileDialogGrid.maybeOf(context) != null;
    final colors = _TileSurfaceColors(
      off: inDialog
          ? context.shellColors.panelText.withValues(alpha: 0.12)
          : theme.cardColor(context.shellColors.tileOff),
      on: accent.primary,
      offBorder: _focused
          ? accent.primary
          : glass
          ? null
          : context.shellColors.hairlineSoft,
      onBorder: _focused || !glass ? accent.primary : null,
      borderWidth: _focused ? 1.5 : 1,
    );
    // The liquid moves in the clippers and the painter; the tree is rebuilt
    // only when the tile turns full, empty or in between.
    return ValueListenableBuilder<_PourPhase>(
      valueListenable: _pour.phase,
      builder: (context, phase, _) {
        final dry = phase.dry;
        final wet = phase.wet;
        Widget layer(_TileInk ink, bool liquid, bool shown) => Visibility(
          visible: shown,
          maintainState: true,
          maintainAnimation: true,
          maintainSize: true,
          // Only the layer of the state the tile is turning to takes input;
          // a hidden layer's spinner does not tick.
          child: TickerMode(
            enabled: shown,
            child: IgnorePointer(
              ignoring: liquid != widget.active,
              child: ExcludeSemantics(
                excluding: liquid != widget.active,
                child: ClipPath(
                  clipper: _PourClipper(_pour, liquid: liquid),
                  clipBehavior: dry && wet ? Clip.antiAlias : Clip.none,
                  child: content(ink),
                ),
              ),
            ),
          ),
        );
        // Only an off tile frosts its backdrop, as before the liquid: a lit
        // tile sloshing below its brim does not pay for a blur.
        return ShellBackdropBlur(
          grouped: BackdropGroup.of(context) != null,
          blur:
              !inDialog &&
              !widget.active &&
              glass &&
              theme.effectivePanelOpacity < 1,
          borderRadius: BorderRadius.circular(radius),
          // The painter rounds the tile itself.
          clipUnfiltered: false,
          child: RepaintBoundary(
            child: CustomPaint(
              painter: _TileSurfacePainter(_pour, colors, radius),
              child: Stack(
                fit: StackFit.expand,
                children: [layer(off, false, dry), layer(on, true, wet)],
              ),
            ),
          ),
        );
      },
    );
  }
}

@immutable
class _TileInk {
  const _TileInk({required this.foreground, required this.secondary});

  final Color foreground;
  final Color secondary;
}

@immutable
class _TileSurfaceColors {
  const _TileSurfaceColors({
    required this.off,
    required this.on,
    required this.offBorder,
    required this.onBorder,
    required this.borderWidth,
  });

  final Color off;
  final Color on;
  final Color? offBorder;
  final Color? onBorder;
  final double borderWidth;

  @override
  bool operator ==(Object other) =>
      other is _TileSurfaceColors &&
      other.off == off &&
      other.on == on &&
      other.offBorder == offBorder &&
      other.onBorder == onBorder &&
      other.borderWidth == borderWidth;

  @override
  int get hashCode => Object.hash(off, on, offBorder, onBorder, borderWidth);
}

/// The accent liquid in a tile: its level rises to full when the tile
/// turns on and falls to empty when it turns off, its surface bulging
/// where the tap landed and ringing as it settles.
class _TilePour extends ChangeNotifier {
  _TilePour(TickerProvider vsync, bool active)
    : _level = LiquidSpring(active ? 1 : 0, stiffness: 200, dampingRatio: 0.8) {
    _ticker = vsync.createTicker(_tick);
  }

  late final Ticker _ticker;
  Duration _last = Duration.zero;
  final LiquidSpring _level;

  /// Rings longer than the recipe's surface, so the slosh lasts.
  final LiquidSpring _surface = LiquidSpring(
    0,
    stiffness: 300,
    dampingRatio: 0.11,
    subtleAt: 0,
  );

  /// How far below the brim a lit tile's liquid rides while the shade
  /// moves it, as a fraction of its height.
  final LiquidSpring _slack = LiquidSpring(
    0,
    stiffness: 100,
    dampingRatio: 0.42,
    subtleAt: 0,
  );

  /// The fastest the surface is ever kicked, in pixels per second, and the
  /// fastest the liquid rises back to the brim, in heights per second.
  static const double _calmSwing = 90;
  static const double _calmRise = 1.5;

  bool _arriving = false;
  double _time = 0;
  double _height = 62;
  double centre = 0.5;
  bool reduced = false;
  set subtle(bool next) => [_level, _surface, _slack].makeSubtle(next);

  /// Whether the tile shows any dry glass and any liquid.
  late final ValueNotifier<_PourPhase> phase = ValueNotifier(_phaseNow());

  /// The surface of the current frame, kept for the clippers and the
  /// painter that all ask for it.
  List<Offset>? _points;
  Size _pointsSize = Size.zero;

  double get level =>
      (_level.value - math.max(0.0, _slack.value)).clamp(0.0, 1.0).toDouble();

  _PourPhase _phaseNow() {
    final level = this.level;
    return _PourPhase(dry: level < 1, wet: level > 0);
  }

  /// The liquid moved: drops the kept surface and tells the clippers, the
  /// painter and, when it changed, the tile.
  void _moved() {
    _points = null;
    final now = _phaseNow();
    if (now != phase.value) phase.value = now;
    notifyListeners();
  }

  double get surface => _surface.value;
  double get time => _time;

  void turn(bool active, {required double at}) {
    centre = at;
    _level.target = active ? 1 : 0;
    if (reduced) {
      _level.settle();
      _surface.set(0);
      _moved();
      return;
    }
    if (!_ticker.isActive) {
      _last = Duration.zero;
      _ticker.start();
    }
  }

  /// The shade moved the tile: [amount] is how far it is revealed and
  /// [change] the step it just took.
  void stir(double amount, double change, {required bool fromEmpty}) {
    if (_level.target < 1 || _slack.still) return;
    if (amount <= 0 || amount >= 1) {
      _arriving = false;
      _slack.target = 0;
    } else {
      // Arriving, the liquid comes in half full and stays there until the
      // tile is in, then rises to the brim.
      if (fromEmpty) {
        _arriving = true;
        _slack.value = 0.5;
      }
      _slack.target = _arriving ? 0.5 : 0.22;
      // Each step tugs the surface, but never past a gentle swing: a quick
      // swipe that opens the shade in a few frames sloshes no harder than
      // a slow one.
      _surface.velocity = (_surface.velocity + change * 900)
          .clamp(-_calmSwing, _calmSwing)
          .toDouble();
    }
    if (reduced) {
      _slack.settle();
      _surface.set(0);
      _moved();
      return;
    }
    if (!_ticker.isActive) {
      _last = Duration.zero;
      _ticker.start();
    }
  }

  /// The liquid below its surface, or with [liquid] false the dry glass
  /// above it.
  Path region(Size size, {required bool liquid}) {
    _height = size.height;
    final points = _surfaceLine(size);
    if (points.length == 2 && (points[0].dy - points[1].dy).abs() < 1e-4) {
      final y = points[0].dy;
      return Path()..addRect(
        liquid
            ? Rect.fromLTRB(0, y, size.width, size.height)
            : Rect.fromLTRB(0, 0, size.width, y),
      );
    }
    final path = Path()..moveTo(points.first.dx, points.first.dy);
    for (final point in points.skip(1)) {
      path.lineTo(point.dx, point.dy);
    }
    final edge = liquid ? size.height : 0.0;
    return path
      ..lineTo(size.width, edge)
      ..lineTo(0, edge)
      ..close();
  }

  /// The liquid's surface, left to right. Waves are sized in pixels, so a
  /// wide tile sloshes like a wide container: a taller swell where the tap
  /// landed, a tilt, and waves running across it.
  List<Offset> _surfaceLine(Size size) {
    final kept = _points;
    if (kept != null && size == _pointsSize) return kept;
    final width = size.width;
    final y = size.height * (1 - level);
    // A full or empty tile has no surface to show.
    final calm = math.min(1.0, math.min(level, 1 - level) * 6);
    final scale = (width / 76).clamp(1.0, 2.0);
    final bulge = surface * calm * scale;
    if (bulge.abs() < 0.05) {
      _pointsSize = size;
      return _points = [Offset(0, y), Offset(width, y)];
    }
    final tilt = bulge.abs() * 0.4 * math.sin(_time * 22);
    final wave = bulge.abs() * 0.3;
    final spread = (width * 0.22).clamp(14.0, 26.0);
    final steps = width > 120 ? 12 : 8;
    final points = <Offset>[];
    for (var i = 0; i <= steps; i += 1) {
      final t = i / steps;
      final x = width * t;
      final distance = (x - centre * width) / spread;
      final top =
          y -
          bulge * math.exp(-distance * distance / 2) +
          tilt * (1 - 2 * t) +
          wave * math.sin(x / 9 - _time * 9);
      points.add(Offset(x, top));
    }
    _pointsSize = size;
    return _points = points;
  }

  void _tick(Duration elapsed) {
    final dt = _last == Duration.zero
        ? 1 / 120
        : ((elapsed - _last).inMicroseconds / 1e6).clamp(0.0, 1 / 30);
    _last = elapsed;
    final prevLevel = level;
    final prevPhase = phase.value;
    _time += dt;
    _level.step(dt);
    _slack.step(dt);
    _slack.velocity = _slack.velocity.clamp(-_calmRise, _calmRise).toDouble();
    // A small tile sloshes less than a tall bar.
    _surface.target = LiquidTuning.surfaceTarget(
      (_level.velocity - _slack.velocity) * _height * 0.6,
    );
    _surface.step(dt);
    final nextLevel = level;
    final visibleSurface = nextLevel > 0 && nextLevel < 1;
    final levelResting = _level.resting(0.002) && _slack.resting(0.002);
    if (levelResting && (!visibleSurface || _surface.resting(0.05))) {
      _level.settle();
      _slack.settle();
      _surface.settle();
      _ticker.stop();
      if (visibleSurface || level != prevLevel || _phaseNow() != prevPhase) {
        _moved();
      }
      return;
    }
    // A full or empty tile shows no surface wave (calm == 0), so skip
    // repaints while consecutive frames stay clamped to the same end.
    final nowPhase = _phaseNow();
    if (visibleSurface || nextLevel != prevLevel || nowPhase != prevPhase) {
      _moved();
    }
  }

  @override
  void dispose() {
    _ticker.dispose();
    phase.dispose();
    super.dispose();
  }
}

@immutable
class _PourPhase {
  const _PourPhase({required this.dry, required this.wet});

  final bool dry;
  final bool wet;

  @override
  bool operator ==(Object other) =>
      other is _PourPhase && other.dry == dry && other.wet == wet;

  @override
  int get hashCode => Object.hash(dry, wet);
}

class _PourClipper extends CustomClipper<Path> {
  _PourClipper(this.pour, {required this.liquid}) : super(reclip: pour);

  final _TilePour pour;
  final bool liquid;

  @override
  Path getClip(Size size) => pour.region(size, liquid: liquid);

  @override
  bool shouldReclip(_PourClipper oldClipper) =>
      oldClipper.pour != pour || oldClipper.liquid != liquid;
}

class _TileSurfacePainter extends CustomPainter {
  _TileSurfacePainter(this.pour, this.colors, this.radius)
    : super(repaint: pour);

  final _TilePour pour;
  final _TileSurfaceColors colors;
  final double radius;

  @override
  void paint(Canvas canvas, Size size) {
    final shape = RRect.fromRectAndRadius(
      Offset.zero & size,
      Radius.circular(math.min(radius, size.shortestSide / 2)),
    );
    final level = pour.level;
    if (level >= 1) {
      canvas.drawRRect(shape, Paint()..color = colors.on);
    } else {
      canvas.drawRRect(shape, Paint()..color = colors.off);
      if (level > 0) {
        canvas.save();
        canvas.clipRRect(shape);
        canvas.drawPath(
          pour.region(size, liquid: true),
          Paint()..color = colors.on,
        );
        canvas.restore();
      }
    }
    final border = Color.lerp(
      colors.offBorder ?? colors.off.withValues(alpha: 0),
      colors.onBorder ?? colors.on.withValues(alpha: 0),
      level,
    )!;
    if (border.a > 0) {
      canvas.drawRRect(
        shape.deflate(colors.borderWidth / 2),
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = colors.borderWidth
          ..color = border,
      );
    }
  }

  @override
  bool shouldRepaint(_TileSurfacePainter oldDelegate) =>
      oldDelegate.pour != pour ||
      oldDelegate.colors != colors ||
      oldDelegate.radius != radius;
}

class _TileDetailsButton extends StatefulWidget {
  const _TileDetailsButton({
    required this.expanded,
    required this.label,
    required this.foreground,
    required this.onPressed,
  });

  final String label;
  final Color foreground;
  final VoidCallback onPressed;
  final bool? expanded;

  @override
  State<_TileDetailsButton> createState() => _TileDetailsButtonState();
}

class _TileDetailsButtonState extends State<_TileDetailsButton> {
  bool _focused = false;

  @override
  Widget build(BuildContext context) {
    final accent = ShellTheme.of(context).accent;
    return Semantics(
      button: true,
      label: widget.label,
      expanded: widget.expanded,
      child: FocusableActionDetector(
        mouseCursor: SystemMouseCursors.click,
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
          child: DecoratedBox(
            decoration: BoxDecoration(
              color: _focused
                  ? context.shellTheme.cardColor(
                      context.shellColors.surfaceContainerHighest,
                    )
                  : const Color(0x00000000),
              borderRadius: context.shellTheme.borderRadius(10),
              border: _focused ? Border.all(color: accent) : null,
            ),
            child: SizedBox.square(
              dimension: widget.expanded == null ? 24 : 44,
              child: Icon(
                switch (widget.expanded) {
                  null => Icons.chevron_right_rounded,
                  true => Icons.expand_less_rounded,
                  false => Icons.expand_more_rounded,
                },
                size: 17 * ShadeReferenceGeometry.tileIconScaleOf(context),
                color: widget.foreground,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Compact shade actions. Application-count prose belongs in the overview,
/// not in quick settings.
class ShadeActions extends StatefulWidget {
  const ShadeActions({
    super.key,
    required this.onOpenSettings,
    required this.onEdit,
    required this.onSave,
    required this.onOpenPower,
    this.editing = false,
  });

  final VoidCallback onOpenSettings;
  final VoidCallback onEdit;
  final VoidCallback onSave;
  final VoidCallback onOpenPower;
  final bool editing;

  @override
  State<ShadeActions> createState() => _ShadeActionsState();
}

class _ShadeActionsState extends State<ShadeActions>
    with SingleTickerProviderStateMixin {
  static const Duration _transitionDuration = Duration(milliseconds: 340);
  static const double _exitScale = 0.72;

  late final AnimationController _controller = MotionController(
    vsync: this,
    duration: Motion.scaled(_transitionDuration),
    value: widget.editing ? 1.0 : 0.0,
  );

  @override
  void didUpdateWidget(covariant ShadeActions oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.editing != widget.editing) {
      if (MediaQuery.disableAnimationsOf(context)) {
        _controller.value = widget.editing ? 1.0 : 0.0;
      } else if (widget.editing) {
        _controller.forward();
      } else {
        _controller.reverse();
      }
    }
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  /// Shapes a button's opacity and scale for [raw] in `0..1` (0 hidden, 1 shown).
  (double opacity, double scale) _shape(double raw, {required bool entering}) {
    if (raw <= 0.0) return (0.0, _exitScale);
    if (raw >= 1.0) return (1.0, 1.0);
    if (entering) {
      final opacity = Curves.easeOutCubic.transform(raw);
      final scale =
          _exitScale + (1.0 - _exitScale) * Curves.easeOutBack.transform(raw);
      return (opacity, scale);
    }
    final exit = Curves.easeInCubic.transform(1.0 - raw);
    return (1.0 - exit, 1.0 - (1.0 - _exitScale) * exit);
  }

  Widget _animatedButton({
    required double raw,
    required bool entering,
    required bool interactive,
    required String label,
    required IconData icon,
    bool primary = false,
    required VoidCallback? onPressed,
  }) {
    if (raw <= 0.0) {
      return const SizedBox.square(dimension: ShadeHeaderClock.actionSize);
    }
    final (opacity, scale) = _shape(raw, entering: entering);
    Widget built = _RoundButton(
      label: label,
      icon: icon,
      primary: primary,
      opacity: opacity.clamp(0.0, 1.0),
      onPressed: onPressed,
    );
    if (scale != 1.0) {
      built = Transform.scale(scale: scale, child: built);
    }
    if (!interactive) {
      built = IgnorePointer(child: ExcludeSemantics(child: built));
    }
    return built;
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    return AnimatedBuilder(
      animation: _controller,
      builder: (context, _) {
        final t = _controller.value;
        final toEdit =
            _controller.status == AnimationStatus.forward ||
            _controller.status == AnimationStatus.completed;
        // Normal buttons cascade out over 0.00..0.44; the save button blooms
        // in after they are gone over 0.52..1.00 (and symmetrically on exit).
        final settingsRaw = (1.0 - t / 0.34).clamp(0.0, 1.0);
        final editRaw = (1.0 - (t - 0.05) / 0.34).clamp(0.0, 1.0);
        final powerRaw = (1.0 - (t - 0.10) / 0.34).clamp(0.0, 1.0);
        final saveRaw = ((t - 0.52) / 0.48).clamp(0.0, 1.0);

        final normalInteractive = !widget.editing && t < 0.05;
        final saveInteractive = widget.editing && t > 0.95;

        return SizedBox(
          width: ShadeHeaderClock.actionsWidth,
          height: ShadeHeaderClock.actionSize,
          child: Stack(
            alignment: AlignmentDirectional.centerEnd,
            clipBehavior: Clip.none,
            children: [
              Row(
                mainAxisSize: MainAxisSize.min,
                mainAxisAlignment: MainAxisAlignment.end,
                children: [
                  _animatedButton(
                    raw: settingsRaw,
                    entering: !toEdit,
                    interactive: normalInteractive,
                    label: l10n.settingsShortcutActionOpenSettings,
                    icon: Icons.settings_rounded,
                    onPressed: widget.onOpenSettings,
                  ),
                  const SizedBox(width: ShadeHeaderClock.actionGap),
                  _animatedButton(
                    raw: editRaw,
                    entering: !toEdit,
                    interactive: normalInteractive,
                    label: l10n.settingsShortcutInputCategoryEditing,
                    icon: Icons.edit_rounded,
                    onPressed: widget.onEdit,
                  ),
                  const SizedBox(width: ShadeHeaderClock.actionGap),
                  _animatedButton(
                    raw: powerRaw,
                    entering: !toEdit,
                    interactive: normalInteractive,
                    label: l10n.desktopOpenPowerControls,
                    icon: Icons.power_settings_new_rounded,
                    onPressed: widget.onOpenPower,
                  ),
                ],
              ),
              if (saveRaw > 0.0)
                _animatedButton(
                  raw: saveRaw,
                  entering: toEdit,
                  interactive: saveInteractive,
                  label: l10n.lockEditorDone,
                  icon: Icons.check_rounded,
                  primary: true,
                  onPressed: widget.onSave,
                ),
            ],
          ),
        );
      },
    );
  }
}

class _RoundButton extends StatefulWidget {
  const _RoundButton({
    required this.label,
    required this.icon,
    this.primary = false,
    this.opacity = 1.0,
    this.onPressed,
  });

  final String label;
  final IconData icon;
  final bool primary;
  final double opacity;
  final VoidCallback? onPressed;

  @override
  State<_RoundButton> createState() => _RoundButtonState();
}

class _RoundButtonState extends State<_RoundButton> {
  bool _focused = false;

  @override
  Widget build(BuildContext context) {
    final enabled = widget.onPressed != null;
    final theme = ShellTheme.of(context);
    final accent = theme.accentPalette;
    final radius = theme.borderRadius(18);
    final alpha = widget.opacity.clamp(0.0, 1.0);
    Color fade(Color c) => alpha >= 1.0 ? c : c.withValues(alpha: c.a * alpha);
    final fillColor = widget.primary
        ? accent.primary
        : theme.cardColor(context.shellColors.chip);
    final borderColor = _focused
        ? accent.primary
        : widget.primary ||
              theme.transparencyMode == ShellTransparencyMode.glass
        ? null
        : context.shellColors.hairlineSoft;
    final iconColor = widget.primary
        ? accent.onPrimary
        : context.shellColors.panelText;
    final surface = DecoratedBox(
      decoration: BoxDecoration(
        color: fade(fillColor),
        borderRadius: radius,
        border: borderColor == null
            ? null
            : Border.all(color: fade(borderColor)),
      ),
      child: SizedBox(
        width: 36,
        height: 36,
        child: Icon(
          widget.icon,
          color: fade(iconColor),
          size: 20 * ShadeReferenceGeometry.inverseScaleOf(context),
        ),
      ),
    );
    return Semantics(
      button: true,
      enabled: enabled,
      label: widget.label,
      child: FocusableActionDetector(
        enabled: enabled,
        mouseCursor: enabled
            ? SystemMouseCursors.click
            : SystemMouseCursors.basic,
        onShowFocusHighlight: (focused) => setState(() => _focused = focused),
        shortcuts: const <ShortcutActivator, Intent>{
          SingleActivator(LogicalKeyboardKey.enter): ActivateIntent(),
          SingleActivator(LogicalKeyboardKey.space): ActivateIntent(),
        },
        actions: <Type, Action<Intent>>{
          ActivateIntent: CallbackAction<ActivateIntent>(
            onInvoke: (_) {
              widget.onPressed?.call();
              return null;
            },
          ),
        },
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: widget.onPressed,
          child: ShellBackdropBlur(
            grouped: BackdropGroup.of(context) != null,
            blur:
                !widget.primary &&
                theme.transparencyMode == ShellTransparencyMode.glass &&
                theme.effectivePanelOpacity < 1,
            borderRadius: radius,
            clipUnfiltered: false,
            child: RepaintBoundary(child: surface),
          ),
        ),
      ),
    );
  }
}

IconData quickSettingsProfileIcon(String profile) => switch (profile) {
  PowerProfile.powerSave => Icons.energy_savings_leaf_rounded,
  PowerProfile.performance => Icons.speed_rounded,
  _ => Icons.balance_rounded,
};

String quickSettingsProfileLabel(String profile, AppLocalizations l10n) =>
    switch (profile) {
      PowerProfile.powerSave => l10n.quickSettingsBatterySaver,
      PowerProfile.performance => l10n.quickSettingsHighPerformance,
      _ => l10n.quickSettingsBalanced,
    };
