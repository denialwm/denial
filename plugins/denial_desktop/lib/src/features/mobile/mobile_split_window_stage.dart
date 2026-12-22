import 'dart:ui' show lerpDouble;

import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/motion.dart' show ShellSprings;
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/system_services.dart'
    show hapticsServiceProvider;
import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/rendering.dart' show RenderStack;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:motor/motor.dart' as motor;

import '../../state/mobile_split_state.dart';
import '../../state/phone_desk.dart';
import '../../state/reference_shell_controller.dart';
import 'mobile_primary_window_stage.dart';

/// Starting phone-local rectangle for a window morphing between standalone and
/// tiled split geometry (or between split layouts) in Recents.
typedef MobileSplitTileTransition = ({
  Rect from,
  int generation,
  DateTime expiresAt,
});

bool _rectClose(Rect a, Rect b) =>
    (a.left - b.left).abs() < 1.0 &&
    (a.top - b.top).abs() < 1.0 &&
    (a.right - b.right).abs() < 1.0 &&
    (a.bottom - b.bottom).abs() < 1.0;

bool _rectMapChanged(Map<int, Rect> a, Map<int, Rect> b) {
  if (a.length != b.length) return true;
  for (final entry in a.entries) {
    final other = b[entry.key];
    if (other == null || !_rectClose(entry.value, other)) return true;
  }
  return false;
}

/// Multi-pane mobile split view stage.
///
/// Renders every tiled window in the active split group at its compositor
/// rectangle (or live 120 Hz projected rectangle while dragging a handle),
/// smoothly spring-animating layout changes (closing a pane or double-tapping a
/// divider to reset to 50/50) with rounded corners, subtle active-pane
/// highlighting, and frosted pill resize handles centered in every internal gap.
class MobileSplitWindowStage extends ConsumerStatefulWidget {
  const MobileSplitWindowStage({
    super.key,
    required this.groupId,
    required this.windows,
    required this.dividers,
    required this.windowsOver,
    required this.focusedRootObjectId,
    required this.opacity,
    this.fullscreenWindow,
    this.resizeApps = false,
  });

  final int groupId;
  final List<DenialWindow> windows;
  final List<DenialSplitDivider> dividers;
  final Map<int, List<DenialWindow>> windowsOver;
  final int? focusedRootObjectId;
  final double opacity;
  final DenialWindow? fullscreenWindow;
  final bool resizeApps;

  @override
  ConsumerState<MobileSplitWindowStage> createState() =>
      _MobileSplitWindowStageState();
}

class _MobileSplitWindowStageState extends ConsumerState<MobileSplitWindowStage>
    with SingleTickerProviderStateMixin {
  late final motor.SingleMotionController _reflow =
      motor.SingleMotionController(
        motion: ShellSprings.appStrip,
        vsync: this,
        initialValue: 1.0,
      );

  int _lastGroupId = 0;
  Size _lastViewSize = Size.zero;
  Map<int, Rect> _fromRects = const <int, Rect>{};
  Map<int, Rect> _toRects = const <int, Rect>{};
  Map<int, Rect> _fromDividerRects = const <int, Rect>{};
  Map<int, Rect> _toDividerRects = const <int, Rect>{};
  bool _hadPreview = false;

  @override
  void dispose() {
    _reflow.dispose();
    super.dispose();
  }

  Map<int, Rect> _currentAnimatedRects() {
    final t = _reflow.value;
    if (t >= 0.999 && !_reflow.isAnimating) return _toRects;
    return <int, Rect>{
      for (final entry in _toRects.entries)
        entry.key: Rect.lerp(
          _fromRects[entry.key] ?? entry.value,
          entry.value,
          t,
        )!,
    };
  }

  Map<int, Rect> _currentAnimatedDividerRects() {
    final t = _reflow.value;
    if (t >= 0.999 && !_reflow.isAnimating) return _toDividerRects;
    return <int, Rect>{
      for (final entry in _toDividerRects.entries)
        entry.key: Rect.lerp(
          _fromDividerRects[entry.key] ?? entry.value,
          entry.value,
          t,
        )!,
    };
  }

  void _syncBaseTargets({
    required Map<int, Rect> baseTileRects,
    required List<DenialSplitDivider> baseDividers,
    required Size viewSize,
    required bool previewActive,
  }) {
    final nextDividerRects = <int, Rect>{
      for (final divider in baseDividers) divider.path: divider.rect,
    };
    final groupOrViewChanged =
        _lastGroupId != widget.groupId || _lastViewSize != viewSize;
    final rectsChanged = _rectMapChanged(_toRects, baseTileRects);

    if (_toRects.isEmpty ||
        groupOrViewChanged ||
        previewActive ||
        _hadPreview) {
      _fromRects = baseTileRects;
      _toRects = baseTileRects;
      _fromDividerRects = nextDividerRects;
      _toDividerRects = nextDividerRects;
      _lastGroupId = widget.groupId;
      _lastViewSize = viewSize;
      _hadPreview = previewActive;
      if (_reflow.value != 1.0 || _reflow.isAnimating) {
        _reflow.stop(canceled: true);
        _reflow.value = 1.0;
      }
      return;
    }

    _hadPreview = false;
    if (rectsChanged) {
      _fromRects = _currentAnimatedRects();
      _toRects = baseTileRects;
      _fromDividerRects = _currentAnimatedDividerRects();
      _toDividerRects = nextDividerRects;
      _reflow.value = 0.0;
      _reflow.animateTo(1.0);
    } else {
      _toDividerRects = nextDividerRects;
    }
  }

  @override
  Widget build(BuildContext context) {
    final fullscreen = widget.fullscreenWindow;
    if (fullscreen != null) {
      return MobilePrimaryWindowStage(
        currentWindow: fullscreen,
        opacity: widget.opacity,
        resizeApps: widget.resizeApps,
      );
    }

    final viewSize = MediaQuery.sizeOf(context);
    final sceneOrigin =
        ref.watch(phoneDeskProvider)?.phoneRect.topLeft ?? Offset.zero;
    final controller = ref.read(referenceShellProvider.notifier);
    final baseTileRects = localSplitTileRects(
      widget.windows,
      sceneOrigin,
      viewSize,
    );
    final baseDividers = localSplitDividers(widget.dividers, sceneOrigin);
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final tileRadius = theme.windowRadius;
    final borderRadius = BorderRadius.circular(tileRadius);

    return Opacity(
      opacity: widget.opacity,
      child: ValueListenableBuilder<MobileSplitDividerPreview?>(
        valueListenable: controller.splitDividerPreview,
        builder: (context, preview, _) {
          final previewForGroup =
              preview != null && preview.groupId == widget.groupId;
          _syncBaseTargets(
            baseTileRects: baseTileRects,
            baseDividers: baseDividers,
            viewSize: viewSize,
            previewActive: previewForGroup,
          );

          return AnimatedBuilder(
            animation: _reflow,
            builder: (context, _) {
              var tileRects = baseTileRects;
              var activeDividers = baseDividers;
              if (previewForGroup) {
                final dragged = baseDividers
                    .where((divider) => divider.path == preview.path)
                    .firstOrNull;
                if (dragged != null) {
                  final projected = projectSplitDividerDrag(
                    tileRects: baseTileRects,
                    dividers: baseDividers,
                    dragged: dragged,
                    ratio: preview.ratio,
                  );
                  tileRects = projected.tileRects;
                  activeDividers = projected.dividers;
                }
              } else if (_reflow.value < 0.999 || _reflow.isAnimating) {
                final t = _reflow.value;
                tileRects = <int, Rect>{
                  for (final entry in baseTileRects.entries)
                    entry.key: Rect.lerp(
                      _fromRects[entry.key] ?? entry.value,
                      entry.value,
                      t,
                    )!,
                };
                activeDividers = <DenialSplitDivider>[
                  for (final divider in baseDividers)
                    if (_fromDividerRects[divider.path] case final fromRect?)
                      divider.copyWith(
                        rect: Rect.lerp(fromRect, divider.rect, t)!,
                      )
                    else
                      divider,
                ];
              }

              return Stack(
                fit: StackFit.expand,
                children: [
                  for (final window in widget.windows)
                    if (tileRects[window.objectId] case final rect?)
                      Positioned.fromRect(
                        key: ValueKey<int>(window.objectId),
                        rect: rect,
                        child: _SplitTileFrame(
                          window: window,
                          over:
                              widget.windowsOver[window.objectId] ??
                              const <DenialWindow>[],
                          focused:
                              window.objectId == widget.focusedRootObjectId,
                          borderRadius: borderRadius,
                          focusedBorderColor: theme.focusedWindowBorderEnabled
                              ? theme.accent.withValues(alpha: 0.6)
                              : colors.textPrimary.withValues(alpha: 0.24),
                          unfocusedBorderColor: colors.textPrimary.withValues(
                            alpha: 0.08,
                          ),
                        ),
                      ),
                  for (final divider in activeDividers)
                    _MobileSplitDividerHandle(
                      key: ValueKey<int>(divider.path),
                      divider: divider,
                      baseDivider:
                          baseDividers
                              .where((base) => base.path == divider.path)
                              .firstOrNull ??
                          divider,
                      viewSize: viewSize,
                      activeDrag:
                          preview != null &&
                          preview.dragging &&
                          preview.groupId == widget.groupId &&
                          preview.path == divider.path,
                      onPreview: controller.updateSplitDividerPreview,
                      onCommit: controller.commitSplitDividerResize,
                      onCancel: controller.cancelSplitDividerPreview,
                      onResetHalf: () => controller.resetSplitDividerRatio(
                        widget.groupId,
                        divider.path,
                      ),
                    ),
                ],
              );
            },
          );
        },
      ),
    );
  }
}

class _SplitTileFrame extends StatelessWidget {
  const _SplitTileFrame({
    required this.window,
    required this.over,
    required this.focused,
    required this.borderRadius,
    required this.focusedBorderColor,
    required this.unfocusedBorderColor,
  });

  final DenialWindow window;
  final List<DenialWindow> over;
  final bool focused;
  final BorderRadius borderRadius;
  final Color focusedBorderColor;
  final Color unfocusedBorderColor;

  @override
  Widget build(BuildContext context) {
    final content = over.isEmpty
        ? WindowContentRect(
            window: window,
            borderRadius: borderRadius,
            active: focused,
          )
        : Stack(
            fit: StackFit.expand,
            children: [
              WindowContentRect(
                key: ValueKey<int>(window.objectId),
                window: window,
                borderRadius: borderRadius,
                active: false,
              ),
              for (final child in over)
                WindowContentRect(
                  key: ValueKey<int>(child.objectId),
                  window: child,
                  borderRadius: borderRadius,
                  active: focused && child == over.last,
                  applyBackdrop: false,
                ),
            ],
          );

    return RepaintBoundary(
      child: Stack(
        fit: StackFit.expand,
        children: [
          content,
          IgnorePointer(
            child: DecoratedBox(
              decoration: BoxDecoration(
                borderRadius: borderRadius,
                border: Border.all(
                  color: focused ? focusedBorderColor : unfocusedBorderColor,
                  width: focused ? 1.5 : 1.0,
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// Draggable pill handle seated inside an internal split divider gap.
class _MobileSplitDividerHandle extends ConsumerStatefulWidget {
  const _MobileSplitDividerHandle({
    super.key,
    required this.divider,
    required this.baseDivider,
    required this.viewSize,
    required this.activeDrag,
    required this.onPreview,
    required this.onCommit,
    required this.onCancel,
    required this.onResetHalf,
  });

  final DenialSplitDivider divider;
  final DenialSplitDivider baseDivider;
  final Size viewSize;
  final bool activeDrag;
  final ValueChanged<MobileSplitDividerPreview> onPreview;
  final ValueChanged<MobileSplitDividerPreview> onCommit;
  final VoidCallback onCancel;
  final VoidCallback onResetHalf;

  @override
  ConsumerState<_MobileSplitDividerHandle> createState() =>
      _MobileSplitDividerHandleState();
}

class _MobileSplitDividerHandleState
    extends ConsumerState<_MobileSplitDividerHandle> {
  double _ratio = 0.5;
  bool _snappedHalf = false;
  bool _dragging = false;

  void _startDrag(DragStartDetails details) {
    ref.read(hapticsServiceProvider).prewarm();
    _dragging = true;
    _ratio = widget.baseDivider.ratio;
    _snappedHalf = (_ratio - 0.5).abs() <= mobileSplitSnapHalfTolerance;
    widget.onPreview(
      MobileSplitDividerPreview(
        groupId: widget.baseDivider.groupId,
        path: widget.baseDivider.path,
        ratio: _ratio,
        dragging: true,
      ),
    );
  }

  void _updateDrag(DragUpdateDetails details) {
    if (!_dragging) return;
    final box = context.findRenderObject() as RenderBox?;
    final stageBox =
        context.findAncestorRenderObjectOfType<RenderStack>() ?? box;
    if (stageBox == null) return;
    final localInStage = stageBox.globalToLocal(details.globalPosition);
    final result = splitRatioFromPointer(widget.baseDivider, localInStage);
    if (result.snappedHalf && !_snappedHalf) {
      ref.read(hapticsServiceProvider).tick();
    }
    _snappedHalf = result.snappedHalf;
    _ratio = result.ratio;
    widget.onPreview(
      MobileSplitDividerPreview(
        groupId: widget.baseDivider.groupId,
        path: widget.baseDivider.path,
        ratio: _ratio,
        dragging: true,
      ),
    );
  }

  void _endDrag() {
    if (!_dragging) return;
    _dragging = false;
    widget.onCommit(
      MobileSplitDividerPreview(
        groupId: widget.baseDivider.groupId,
        path: widget.baseDivider.path,
        ratio: _ratio,
        dragging: false,
        settling: true,
      ),
    );
  }

  void _cancelDrag() {
    if (!_dragging) return;
    _dragging = false;
    widget.onCancel();
  }

  void _resetHalf() {
    ref.read(hapticsServiceProvider).tick();
    widget.onResetHalf();
  }

  @override
  Widget build(BuildContext context) {
    final hitRect = mobileSplitHandleHitRect(widget.divider, widget.viewSize);
    if (hitRect.isEmpty) return const SizedBox.shrink();
    final horizontal = widget.divider.axis == DenialSplitAxis.horizontal;
    final active = widget.activeDrag || _dragging;
    final colors = context.shellColors;
    final pillThickness = active
        ? mobileSplitHandlePillThickness + 1.5
        : mobileSplitHandlePillThickness;
    final pillLength = active
        ? mobileSplitHandlePillLength + 10.0
        : mobileSplitHandlePillLength;

    return Positioned.fromRect(
      rect: hitRect,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onDoubleTap: _resetHalf,
        onPanStart: _startDrag,
        onPanUpdate: _updateDrag,
        onPanEnd: (_) => _endDrag(),
        onPanCancel: _cancelDrag,
        child: Center(
          child: AnimatedContainer(
            duration: const Duration(milliseconds: 120),
            curve: Curves.easeOutCubic,
            width: horizontal ? pillThickness : pillLength,
            height: horizontal ? pillLength : pillThickness,
            decoration: BoxDecoration(
              color: colors.textPrimary.withValues(alpha: active ? 0.88 : 0.44),
              borderRadius: BorderRadius.circular(pillThickness),
              boxShadow: const [
                BoxShadow(
                  color: Color(0x40000000),
                  blurRadius: 6,
                  spreadRadius: 0.5,
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

/// Composite split surface used inside Recents cards and app launch/home
/// flights, drawing every tile at its phone-local rect with rounded corners
/// and visual divider pills inside a full-screen-sized Stack (so `PosedWindow`
/// scales the entire composite card cleanly on the GPU).
///
/// When [animateLayout] is true, tile and divider changes (such as attaching a
/// new pane or detaching a tile in Recents) spring smoothly from their prior
/// rectangles instead of snapping.
class MobileSplitCompositeSurface extends StatefulWidget {
  const MobileSplitCompositeSurface({
    super.key,
    required this.windows,
    required this.dividers,
    required this.windowsOver,
    required this.sceneOrigin,
    required this.viewSize,
    this.hiddenWindowId,
    this.animateLayout = false,
    this.tileTransitions = const <int, MobileSplitTileTransition>{},
  });

  final List<DenialWindow> windows;
  final List<DenialSplitDivider> dividers;
  final Map<int, List<DenialWindow>> windowsOver;
  final Offset sceneOrigin;
  final Size viewSize;

  /// When a single tile was just picked up out of this split card in Recents,
  /// or is currently flying into its slot on drop, keep its slot hidden until
  /// the compositor snapshot / drop flight finishes.
  final int? hiddenWindowId;

  /// Whether to spring-animate tile rectangles when panes attach or detach.
  final bool animateLayout;

  /// Cross-card starting rectangles for windows that just transitioned from
  /// standalone (or another layout) into this composite split card.
  final Map<int, MobileSplitTileTransition> tileTransitions;

  @override
  State<MobileSplitCompositeSurface> createState() =>
      _MobileSplitCompositeSurfaceState();
}

class _MobileSplitCompositeSurfaceState
    extends State<MobileSplitCompositeSurface>
    with SingleTickerProviderStateMixin {
  late final motor.SingleMotionController _layout =
      motor.SingleMotionController(
        motion: ShellSprings.appStrip,
        vsync: this,
        initialValue: 1.0,
      );

  Map<int, Rect> _fromRects = const <int, Rect>{};
  Map<int, Rect> _toRects = const <int, Rect>{};
  Map<int, Rect> _fromDividerRects = const <int, Rect>{};
  Map<int, Rect> _toDividerRects = const <int, Rect>{};
  Set<int> _freshWindowIds = const <int>{};
  final Map<int, int> _appliedGenerations = <int, int>{};

  Map<int, Rect> _targetTileRects() =>
      localSplitTileRects(widget.windows, widget.sceneOrigin, widget.viewSize);

  Map<int, Rect> _targetDividerRects() => <int, Rect>{
    for (final divider in localSplitDividers(
      widget.dividers,
      widget.sceneOrigin,
    ))
      divider.path: divider.rect,
  };

  @override
  void initState() {
    super.initState();
    final targetRects = _targetTileRects();
    final targetDividers = _targetDividerRects();
    _toRects = targetRects;
    _toDividerRects = targetDividers;
    if (!widget.animateLayout) {
      _fromRects = targetRects;
      _fromDividerRects = targetDividers;
      return;
    }

    final now = DateTime.now();
    final seededFrom = <int, Rect>{};
    var hasSeed = false;
    for (final window in widget.windows) {
      final id = window.objectId;
      final target = targetRects[id];
      if (target == null) continue;
      final transition = widget.tileTransitions[id];
      if (transition != null &&
          !now.isAfter(transition.expiresAt) &&
          id != widget.hiddenWindowId &&
          !_rectClose(transition.from, target)) {
        seededFrom[id] = transition.from;
        _appliedGenerations[id] = transition.generation;
        hasSeed = true;
      } else {
        seededFrom[id] = target;
      }
    }
    if (hasSeed) {
      _fromRects = seededFrom;
      _fromDividerRects = const <int, Rect>{};
      _freshWindowIds = <int>{
        for (final window in widget.windows)
          if (!widget.tileTransitions.containsKey(window.objectId) &&
              window.objectId != widget.hiddenWindowId)
            window.objectId,
      };
      _layout.value = 0.0;
      _layout.animateTo(1.0);
    } else {
      _fromRects = targetRects;
      _fromDividerRects = targetDividers;
    }
  }

  @override
  void didUpdateWidget(covariant MobileSplitCompositeSurface oldWidget) {
    super.didUpdateWidget(oldWidget);
    final nextRects = _targetTileRects();
    final nextDividers = _targetDividerRects();
    if (!widget.animateLayout) {
      _fromRects = nextRects;
      _toRects = nextRects;
      _fromDividerRects = nextDividers;
      _toDividerRects = nextDividers;
      _freshWindowIds = const <int>{};
      if (_layout.value != 1.0 || _layout.isAnimating) {
        _layout.stop(canceled: true);
        _layout.value = 1.0;
      }
      return;
    }

    final viewChanged = widget.viewSize != oldWidget.viewSize;
    if (viewChanged) {
      _fromRects = nextRects;
      _toRects = nextRects;
      _fromDividerRects = nextDividers;
      _toDividerRects = nextDividers;
      _freshWindowIds = const <int>{};
      _layout.stop(canceled: true);
      _layout.value = 1.0;
      return;
    }

    final now = DateTime.now();
    var newTransition = false;
    for (final window in widget.windows) {
      final transition = widget.tileTransitions[window.objectId];
      if (transition != null &&
          !now.isAfter(transition.expiresAt) &&
          _appliedGenerations[window.objectId] != transition.generation) {
        newTransition = true;
        break;
      }
    }

    if (!_rectMapChanged(_toRects, nextRects) && !newTransition) {
      _toDividerRects = nextDividers;
      return;
    }

    final t = _layout.value;
    final currentRects = <int, Rect>{
      for (final entry in _toRects.entries)
        entry.key: Rect.lerp(
          _fromRects[entry.key] ?? entry.value,
          entry.value,
          t,
        )!,
    };
    final currentDividers = <int, Rect>{
      for (final entry in _toDividerRects.entries)
        entry.key: Rect.lerp(
          _fromDividerRects[entry.key] ?? entry.value,
          entry.value,
          t,
        )!,
    };

    final nextFrom = <int, Rect>{};
    final fresh = <int>{};
    for (final window in widget.windows) {
      final id = window.objectId;
      final target = nextRects[id];
      if (target == null) continue;
      final transition = widget.tileTransitions[id];
      if (transition != null &&
          !now.isAfter(transition.expiresAt) &&
          _appliedGenerations[id] != transition.generation &&
          id != widget.hiddenWindowId) {
        _appliedGenerations[id] = transition.generation;
        nextFrom[id] = currentRects[id] ?? transition.from;
      } else if (currentRects[id] case final previous?) {
        nextFrom[id] = previous;
      } else {
        nextFrom[id] = target;
        if (id != widget.hiddenWindowId) {
          fresh.add(id);
        }
      }
    }

    _fromRects = nextFrom;
    _toRects = nextRects;
    _fromDividerRects = currentDividers;
    _toDividerRects = nextDividers;
    _freshWindowIds = fresh;
    _layout.value = 0.0;
    _layout.animateTo(1.0);
  }

  @override
  void dispose() {
    _layout.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final fullRadius = theme.windowRadius;
    final fullScreen = Offset.zero & widget.viewSize;
    final localDividers = localSplitDividers(
      widget.dividers,
      widget.sceneOrigin,
    );

    return AnimatedBuilder(
      animation: _layout,
      builder: (context, _) {
        final t = widget.animateLayout ? _layout.value : 1.0;
        final clampedT = t.clamp(0.0, 1.0);
        final animating =
            widget.animateLayout && (t < 0.999 || _layout.isAnimating);
        return Stack(
          fit: StackFit.expand,
          children: [
            for (final window in widget.windows)
              if (_toRects[window.objectId] case final toRect?) ...[
                () {
                  final fromRect = _fromRects[window.objectId] ?? toRect;
                  final rect = animating
                      ? Rect.lerp(fromRect, toRect, t)!
                      : toRect;
                  final wasFullScreen =
                      animating && _rectClose(fromRect, fullScreen);
                  final radius = wasFullScreen
                      ? lerpDouble(0.0, fullRadius, clampedT)!
                      : fullRadius;
                  final borderRadius = BorderRadius.circular(radius);
                  final isFresh =
                      animating && _freshWindowIds.contains(window.objectId);
                  final hidden = window.objectId == widget.hiddenWindowId;
                  final opacity = hidden ? 0.0 : (isFresh ? clampedT : 1.0);
                  final borderScale = wasFullScreen ? clampedT : 1.0;
                  Widget tile = _SplitTileFrame(
                    window: window,
                    over:
                        widget.windowsOver[window.objectId] ??
                        const <DenialWindow>[],
                    focused: false,
                    borderRadius: borderRadius,
                    focusedBorderColor: colors.textPrimary.withValues(
                      alpha: 0.12 * borderScale,
                    ),
                    unfocusedBorderColor: colors.textPrimary.withValues(
                      alpha: 0.10 * borderScale,
                    ),
                  );
                  if (isFresh) {
                    tile = Transform.scale(
                      scale: lerpDouble(0.94, 1.0, clampedT)!,
                      child: tile,
                    );
                  }
                  return Positioned.fromRect(
                    key: ValueKey<int>(window.objectId),
                    rect: rect,
                    child: opacity >= 0.999
                        ? tile
                        : Opacity(opacity: opacity, child: tile),
                  );
                }(),
              ],
            for (final divider in localDividers)
              () {
                final fromRect = _fromDividerRects[divider.path];
                final rect = animating && fromRect != null
                    ? Rect.lerp(fromRect, divider.rect, t)!
                    : divider.rect;
                final dividerOpacity = animating && fromRect == null
                    ? clampedT
                    : 1.0;
                final pill = Center(
                  child: Container(
                    width: divider.axis == DenialSplitAxis.horizontal
                        ? mobileSplitHandlePillThickness
                        : mobileSplitHandlePillLength,
                    height: divider.axis == DenialSplitAxis.horizontal
                        ? mobileSplitHandlePillLength
                        : mobileSplitHandlePillThickness,
                    decoration: BoxDecoration(
                      color: colors.textPrimary.withValues(
                        alpha: 0.42 * dividerOpacity,
                      ),
                      borderRadius: BorderRadius.circular(
                        mobileSplitHandlePillThickness,
                      ),
                    ),
                  ),
                );
                return Positioned.fromRect(
                  key: ValueKey<String>('divider-${divider.path}'),
                  rect: rect,
                  child: pill,
                );
              }(),
          ],
        );
      },
    );
  }
}

/// Convenience helper for converting a phone-local `ValueListenable` preview
/// or divider list into an immutable snapshot for widgets.
typedef SplitPreviewListenable = ValueListenable<MobileSplitDividerPreview?>;
