import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_state.dart';
import 'package:denial_desktop/src/state/reference_shell_metrics.dart';

import 'dart:math' as math;

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:motor/motor.dart' as motor;

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/shell_color_scheme.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../burn_in_shift.dart';
import 'shade_expansion_motion.dart';
import 'shade_reference_geometry.dart';
import 'status_glyphs.dart';

/// The status row's geometry and its path into the shade header, shared by
/// [ShadeStatusBar] and [ShadeHeaderStatusLayer].
class _StatusGeometry {
  _StatusGeometry.of(BuildContext context)
    : topPadding = MediaQuery.paddingOf(context).top,
      referenceScale = colorOsShadeScaleForViewport(MediaQuery.sizeOf(context));

  final double topPadding;
  final double referenceScale;

  double get collapsedTop => topPadding + 10;
  static const collapsedHeight = ReferenceShellMetrics.statusBarHeight - 18;
  double get expandedTop => math.max(40 * referenceScale, topPadding);
  double get expandedHeight => 18 * referenceScale;

  /// The closed bar's strip; the open shade's header row reaches lower.
  double get closedHitHeight =>
      topPadding + ReferenceShellMetrics.statusBarHeight;
  double get openHitHeight =>
      math.max(closedHitHeight, expandedTop + expandedHeight);

  /// The status row at [progress] of the shade, in screen coordinates.
  List<Widget> foreground(
    BuildContext context,
    double progress,
    Color foreground,
  ) {
    final fraction = ColorOsShadeMotion.translationFraction(progress);
    final color = _statusColorAt(context, foreground, progress);
    return [_cluster(fraction, color), ..._clock(context, fraction, color)];
  }

  /// The icons rise with the row into the shade header.
  Widget _cluster(double fraction, Color color) {
    final horizontal = 20 + (35 * referenceScale - 20) * fraction;
    return Positioned(
      top: collapsedTop + (expandedTop - collapsedTop) * fraction,
      left: horizontal,
      right: horizontal,
      height: collapsedHeight + (expandedHeight - collapsedHeight) * fraction,
      child: Row(
        children: [
          const Spacer(),
          _StatusCluster(color: color),
        ],
      ),
    );
  }

  /// The clock leaves the status row: it grows from its slot into the shade
  /// header, in line with the tiles, and carries the date.
  List<Widget> _clock(BuildContext context, double fraction, Color color) {
    const clockSize = ShadeHeaderClock.fontSize;
    final clockStartTop = collapsedTop + (collapsedHeight - clockSize) / 2;
    final clockEndTop =
        expandedTop +
        expandedHeight +
        ShadeHeaderClock.statusGap * referenceScale;
    final clockTop = clockStartTop + (clockEndTop - clockStartTop) * fraction;
    final clockStart =
        20 + (ShadeHeaderClock.inset * referenceScale - 20) * fraction;
    final clockScale = 1 + (ShadeHeaderClock.expandedScale - 1) * fraction;
    final dateAlpha = unit((fraction - 0.6) / 0.4);
    return [
      PositionedDirectional(
        start: clockStart,
        top: clockTop,
        child: Transform.scale(
          scale: clockScale,
          alignment: AlignmentDirectional.topStart,
          child: _StatusClock(color: color),
        ),
      ),
      if (dateAlpha > 0)
        PositionedDirectional(
          start: clockStart,
          top: clockTop + clockSize * clockScale + ShadeHeaderClock.dateGap,
          child: _StatusDate(
            color: context.shellColors.textSecondary.withValues(
              alpha: context.shellColors.textSecondary.a * dateAlpha,
            ),
          ),
        ),
    ];
  }
}

/// The status foreground over the current app, or white over a dark scene.
Color _statusForeground(BuildContext context, WidgetRef ref) {
  final statusColorArgb = ref.watch(
    referenceShellProvider.select(
      (state) => state.foregroundWindow?.statusColorArgb,
    ),
  );
  final forceWhiteForeground = ref.watch(
    referenceShellProvider.select(
      (state) =>
          state.overviewVisible ||
          state.launchTransitionActive ||
          state.gesture == GestureDragPhase.up ||
          state.homeTransitionActive,
    ),
  );
  return forceWhiteForeground
      ? ShellMediaColors.contrastLight
      : _statusForegroundFor(context.shellColors, statusColorArgb);
}

/// The status color blends into the panel text as the shade opens.
Color _statusColorAt(BuildContext context, Color foreground, double progress) {
  return Color.lerp(
    foreground,
    context.shellColors.panelText,
    ColorOsShadeMotion.blurFraction(progress),
  )!;
}

/// The always-on top status bar. Dragging it down opens the quick-settings
/// shade. Time and battery are isolated into their own consumers so their
/// periodic updates never rebuild the drag surface.
///
/// While the shade is open, the shade draws the whole row beneath its
/// notifications through [ShadeHeaderStatusLayer]; the bar keeps only its
/// drag surface. Over a full-screen app the row slides up out of sight and
/// comes back down when the app leaves full screen.
class ShadeStatusBar extends ConsumerStatefulWidget {
  const ShadeStatusBar({
    super.key,
    this.shadeProgress,
    this.onDragStart,
    this.underSheet = false,
  });

  final Animation<double>? shadeProgress;
  final ValueChanged<Offset>? onDragStart;

  /// The shade comes down as a sheet over this bar, with its own header:
  /// the row stays as it is until the sheet's edge has passed it.
  final bool underSheet;

  @override
  ConsumerState<ShadeStatusBar> createState() => _ShadeStatusBarState();
}

class _ShadeStatusBarState extends ConsumerState<ShadeStatusBar> {
  SelectedListenable<bool>? _shadeHidden;
  (Animation<double>, bool, double, double)? _shadeWatchKey;

  SelectedListenable<bool> _watchShadeHidden(
    Animation<double> progress,
    double screenHeight,
    double closedHitHeight,
  ) {
    final underSheet = widget.underSheet;
    final key = (progress, underSheet, screenHeight, closedHitHeight);
    final current = _shadeHidden;
    if (current != null && _shadeWatchKey == key) return current;
    if (current != null) {
      WidgetsBinding.instance.addPostFrameCallback((_) => current.dispose());
    }
    _shadeWatchKey = key;
    return _shadeHidden = SelectedListenable<bool>(
      progress,
      () => underSheet
          ? progress.value * screenHeight >= closedHitHeight
          : progress.value > 0,
    );
  }

  @override
  void dispose() {
    _shadeHidden?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final controller = ref.read(referenceShellProvider.notifier);
    final foreground = _statusForeground(context, ref);
    final progress = widget.shadeProgress ?? const AlwaysStoppedAnimation(0);
    final geometry = _StatusGeometry.of(context);
    final shadeHidden = _watchShadeHidden(
      progress,
      MediaQuery.sizeOf(context).height,
      geometry.closedHitHeight,
    );
    final hidden = ref.watch(
      referenceShellProvider.select((state) => state.statusBarHidden),
    );
    // A closed shade's strip ends with the bar, above home's first row.
    final open = ref.watch(
      referenceShellProvider.select((state) => state.quickSettingsEngaged),
    );

    return Positioned(
      left: 0,
      right: 0,
      top: 0,
      height: open ? geometry.openHitHeight : geometry.closedHitHeight,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onVerticalDragStart: (details) {
          widget.onDragStart?.call(details.localPosition);
          controller.startQuickSettingsDrag(
            progress: widget.shadeProgress?.value,
          );
        },
        onVerticalDragUpdate: (details) {
          controller.updateQuickSettingsDrag(
            Offset(
              0.0,
              details.delta.dy *
                  ReferenceShellMetrics.quickSettingsDragScale(
                    MediaQuery.sizeOf(context),
                  ),
            ),
          );
        },
        onVerticalDragEnd: (details) {
          controller.endQuickSettingsDrag(details.primaryVelocity ?? 0.0);
        },
        onVerticalDragCancel: () => controller.endQuickSettingsDrag(0.0),
        // A clock or battery change repaints only the status bar; sharing a
        // picture with the rest of the chrome would damage everything down
        // to the home pill.
        child: _StatusBarSlide(
          hidden: hidden,
          distance: geometry.closedHitHeight,
          builder: (context, gone) => BurnInShift(
            child: RepaintBoundary(
              child: gone
                  ? const SizedBox.expand()
                  : ValueListenableBuilder<bool>(
                      valueListenable: shadeHidden,
                      child: Stack(
                        fit: StackFit.expand,
                        clipBehavior: Clip.none,
                        children: geometry.foreground(context, 0, foreground),
                      ),
                      builder: (_, covered, child) =>
                          covered ? const SizedBox.expand() : child!,
                    ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Slides the status row up by [distance] while [hidden], and back down when
/// it shows again, on a spring that keeps its speed when the request turns
/// around midway. Only the row's layer moves; [builder] learns when the row
/// is wholly out of sight, so it stops drawing the clock there.
class _StatusBarSlide extends StatefulWidget {
  const _StatusBarSlide({
    required this.hidden,
    required this.distance,
    required this.builder,
  });

  final bool hidden;
  final double distance;
  final Widget Function(BuildContext context, bool gone) builder;

  @override
  State<_StatusBarSlide> createState() => _StatusBarSlideState();
}

class _StatusBarSlideState extends State<_StatusBarSlide>
    with SingleTickerProviderStateMixin {
  /// 0 shown, 1 out of sight above the screen.
  late final motor.SingleMotionController _slide;
  final _translation = ValueNotifier(Offset.zero);
  late bool _gone = widget.hidden;

  @override
  void initState() {
    super.initState();
    _slide = motor.SingleMotionController(
      motion: ShellSprings.statusBar,
      vsync: this,
      initialValue: widget.hidden ? 1 : 0,
    )..addListener(_moved);
    _moved();
  }

  @override
  void didUpdateWidget(covariant _StatusBarSlide oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.hidden != oldWidget.hidden) {
      _slide.animateTo(widget.hidden ? 1 : 0);
    }
    if (widget.distance != oldWidget.distance) _moved();
  }

  void _moved() {
    final value = unit(_slide.value);
    _translation.value = Offset(0, -widget.distance * value);
    final gone = value >= 1;
    if (gone != _gone && mounted) setState(() => _gone = gone);
  }

  @override
  void dispose() {
    _slide.dispose();
    _translation.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return CompositedTranslation(
      translation: _translation,
      devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
      child: widget.builder(context, _gone),
    );
  }
}

/// The status row of an open shade: icons, clock and date, which the shade
/// draws beneath its notifications so they scroll over it. It continues the
/// status bar exactly, in the same screen coordinates.
class ShadeHeaderStatusLayer extends ConsumerWidget {
  const ShadeHeaderStatusLayer({super.key, required this.progress});

  final Animation<double> progress;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final foreground = _statusForeground(context, ref);
    final geometry = _StatusGeometry.of(context);
    return IgnorePointer(
      child: RepaintBoundary(
        child: AnimatedBuilder(
          animation: progress,
          builder: (context, _) {
            if (progress.value <= 0) return const SizedBox.expand();
            return Stack(
              fit: StackFit.expand,
              clipBehavior: Clip.none,
              children: geometry.foreground(
                context,
                progress.value,
                foreground,
              ),
            );
          },
        ),
      ),
    );
  }
}

class _StatusClock extends ConsumerWidget {
  const _StatusClock({required this.color});

  final Color color;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final now = ref.watch(clockProvider).value ?? DateTime.now();
    final time = localizedTime(context, now);
    final base = ShellText.statusClock.copyWith(
      fontSize: ShadeHeaderClock.fontSize,
      fontWeight: FontWeight.w700,
      letterSpacing: 0.2,
    );
    final separator = time.indexOf(':');
    return Text.rich(
      TextSpan(
        children: separator <= 0 || separator == time.length - 1
            ? <InlineSpan>[TextSpan(text: time)]
            : <InlineSpan>[
                TextSpan(text: time.substring(0, separator + 1)),
                TextSpan(
                  text: time.substring(separator + 1),
                  style: TextStyle(color: color.withValues(alpha: 0.62)),
                ),
              ],
      ),
      style: base.copyWith(color: color),
    );
  }
}

class _StatusDate extends ConsumerWidget {
  const _StatusDate({required this.color});

  final Color color;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final now = ref.watch(clockProvider).value ?? DateTime.now();
    return Text(
      localizedLongDate(context, now),
      maxLines: 1,
      style: ShellText.base.copyWith(
        color: color,
        fontSize: ShadeHeaderClock.dateFontSize,
        height: 1,
        fontWeight: FontWeight.w500,
      ),
    );
  }
}

class _StatusCluster extends ConsumerWidget {
  const _StatusCluster({required this.color});

  final Color color;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    return StatusCluster(
      battery: ref.watch(batteryProvider),
      color: color,
      scale: 1.1,
    );
  }
}

Color _statusForegroundFor(ShellColorScheme colors, int? statusColorArgb) {
  if (statusColorArgb == null) {
    return colors.textPrimary;
  }

  final background = Color.alphaBlend(
    Color(statusColorArgb),
    colors.background,
  );
  return background.computeLuminance() > 0.52
      ? ShellMediaColors.darkness
      : ShellMediaColors.contrastLight;
}
