import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/system_services.dart'
    show hapticsServiceProvider;
import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/rendering.dart' show RenderStack;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../state/mobile_split_state.dart';
import '../../state/phone_desk.dart';
import '../../state/reference_shell_controller.dart';
import 'mobile_primary_window_stage.dart';

/// Multi-pane mobile split view stage.
///
/// Renders every tiled window in the active split group at its compositor
/// rectangle (or live 120 Hz projected rectangle while dragging a handle) with
/// rounded corners, subtle active-pane highlighting, and frosted pill resize
/// handles centered in every internal gap.
class MobileSplitWindowStage extends ConsumerWidget {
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
  Widget build(BuildContext context, WidgetRef ref) {
    final fullscreen = fullscreenWindow;
    if (fullscreen != null) {
      return MobilePrimaryWindowStage(
        currentWindow: fullscreen,
        opacity: opacity,
        resizeApps: resizeApps,
      );
    }

    final viewSize = MediaQuery.sizeOf(context);
    final sceneOrigin =
        ref.watch(phoneDeskProvider)?.phoneRect.topLeft ?? Offset.zero;
    final controller = ref.read(referenceShellProvider.notifier);
    final baseTileRects = localSplitTileRects(windows, sceneOrigin, viewSize);
    final baseDividers = localSplitDividers(dividers, sceneOrigin);
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final tileRadius = theme.windowRadius;
    final borderRadius = BorderRadius.circular(tileRadius);

    return Opacity(
      opacity: opacity,
      child: ValueListenableBuilder<MobileSplitDividerPreview?>(
        valueListenable: controller.splitDividerPreview,
        builder: (context, preview, _) {
          var tileRects = baseTileRects;
          var activeDividers = baseDividers;
          if (preview != null && preview.groupId == groupId) {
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
          }

          return Stack(
            fit: StackFit.expand,
            children: [
              for (final window in windows)
                if (tileRects[window.objectId] case final rect?)
                  Positioned.fromRect(
                    key: ValueKey<int>(window.objectId),
                    rect: rect,
                    child: _SplitTileFrame(
                      window: window,
                      over:
                          windowsOver[window.objectId] ??
                          const <DenialWindow>[],
                      focused: window.objectId == focusedRootObjectId,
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
                      preview.groupId == groupId &&
                      preview.path == divider.path,
                  onPreview: controller.updateSplitDividerPreview,
                  onCommit: controller.commitSplitDividerResize,
                  onCancel: controller.cancelSplitDividerPreview,
                ),
            ],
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
  });

  final DenialSplitDivider divider;
  final DenialSplitDivider baseDivider;
  final Size viewSize;
  final bool activeDrag;
  final ValueChanged<MobileSplitDividerPreview> onPreview;
  final ValueChanged<MobileSplitDividerPreview> onCommit;
  final VoidCallback onCancel;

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
    widget.onCommit(
      MobileSplitDividerPreview(
        groupId: widget.baseDivider.groupId,
        path: widget.baseDivider.path,
        ratio: 0.5,
        dragging: false,
        settling: true,
      ),
    );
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

/// Static composite split surface used inside Recents cards (and dragged
/// previews), drawing every tile at its phone-local rect with rounded corners
/// and visual divider pills inside a full-screen-sized Stack (so `PosedWindow`
/// scales the entire composite card cleanly on the GPU).
class MobileSplitCompositeSurface extends StatelessWidget {
  const MobileSplitCompositeSurface({
    super.key,
    required this.windows,
    required this.dividers,
    required this.windowsOver,
    required this.sceneOrigin,
    required this.viewSize,
    this.cardBackingOpacity,
    this.hiddenWindowId,
  });

  final List<DenialWindow> windows;
  final List<DenialSplitDivider> dividers;
  final Map<int, List<DenialWindow>> windowsOver;
  final Offset sceneOrigin;
  final Size viewSize;

  /// Optional 0..1 progress used to fade a subtle composite-card backdrop in as
  /// the split view shrinks into Recents, avoiding any flash at gesture start.
  final ValueListenable<double>? cardBackingOpacity;

  /// When a single tile is being lifted out of this split card in Recents,
  /// dim its slot in-place so the remaining tiles stay anchored.
  final int? hiddenWindowId;

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final borderRadius = BorderRadius.circular(theme.windowRadius);
    final tileRects = localSplitTileRects(windows, sceneOrigin, viewSize);
    final localDividers = localSplitDividers(dividers, sceneOrigin);
    final content = Stack(
      fit: StackFit.expand,
      children: [
        for (final window in windows)
          if (tileRects[window.objectId] case final rect?)
            Positioned.fromRect(
              key: ValueKey<int>(window.objectId),
              rect: rect,
              child: Opacity(
                opacity: window.objectId == hiddenWindowId ? 0.18 : 1.0,
                child: _SplitTileFrame(
                  window: window,
                  over: windowsOver[window.objectId] ?? const <DenialWindow>[],
                  focused: false,
                  borderRadius: borderRadius,
                  focusedBorderColor: colors.textPrimary.withValues(
                    alpha: 0.12,
                  ),
                  unfocusedBorderColor: colors.textPrimary.withValues(
                    alpha: 0.10,
                  ),
                ),
              ),
            ),
        for (final divider in localDividers)
          Positioned.fromRect(
            rect: divider.rect,
            child: Center(
              child: Container(
                width: divider.axis == DenialSplitAxis.horizontal
                    ? mobileSplitHandlePillThickness
                    : mobileSplitHandlePillLength,
                height: divider.axis == DenialSplitAxis.horizontal
                    ? mobileSplitHandlePillLength
                    : mobileSplitHandlePillThickness,
                decoration: BoxDecoration(
                  color: colors.textPrimary.withValues(alpha: 0.42),
                  borderRadius: BorderRadius.circular(
                    mobileSplitHandlePillThickness,
                  ),
                ),
              ),
            ),
          ),
      ],
    );

    final backing = cardBackingOpacity;
    if (backing == null) {
      return ColoredBox(
        color: colors.background.withValues(alpha: 0.24),
        child: content,
      );
    }
    return ValueListenableBuilder<double>(
      valueListenable: backing,
      builder: (context, open, child) => ColoredBox(
        color: colors.background.withValues(alpha: 0.26 * open.clamp(0.0, 1.0)),
        child: child,
      ),
      child: content,
    );
  }
}

/// Convenience helper for converting a phone-local `ValueListenable` preview
/// or divider list into an immutable snapshot for widgets.
typedef SplitPreviewListenable = ValueListenable<MobileSplitDividerPreview?>;
