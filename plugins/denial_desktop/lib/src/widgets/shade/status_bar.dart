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
  double _screenHeight = 0;
  double _closedHitHeight = 0;
  bool _covered = false;

  bool _isCovered() {
    final progress = widget.shadeProgress?.value ?? 0;
    return widget.underSheet
        ? _closedHitHeight > 0 && progress * _screenHeight >= _closedHitHeight
        : progress > 0;
  }

  void _onProgress() {
    final covered = _isCovered();
    if (covered != _covered && mounted) setState(() => _covered = covered);
  }

  @override
  void initState() {
    super.initState();
    widget.shadeProgress?.addListener(_onProgress);
  }

  @override
  void didUpdateWidget(covariant ShadeStatusBar oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.shadeProgress != widget.shadeProgress) {
      oldWidget.shadeProgress?.removeListener(_onProgress);
      widget.shadeProgress?.addListener(_onProgress);
    }
  }

  @override
  void dispose() {
    widget.shadeProgress?.removeListener(_onProgress);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final controller = ref.read(referenceShellProvider.notifier);
    final foreground = _statusForeground(context, ref);
    final geometry = _StatusGeometry.of(context);
    _screenHeight = MediaQuery.sizeOf(context).height;
    _closedHitHeight = geometry.closedHitHeight;
    _covered = _isCovered();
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
              child: gone || _covered
                  ? const SizedBox.expand()
                  : Stack(
                      fit: StackFit.expand,
                      clipBehavior: Clip.none,
                      children: geometry.foreground(context, 0, foreground),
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

typedef _ClockFormatKey = ({
  int year,
  int month,
  int day,
  int hour,
  int minute,
  Locale? locale,
});

_ClockFormatKey _clockFormatKey(BuildContext context, DateTime now) => (
  year: now.year,
  month: now.month,
  day: now.day,
  hour: now.hour,
  minute: now.minute,
  locale: Localizations.maybeLocaleOf(context),
);

class _StatusClock extends ConsumerStatefulWidget {
  const _StatusClock({required this.color});

  final Color color;

  @override
  ConsumerState<_StatusClock> createState() => _StatusClockState();
}

class _StatusClockState extends ConsumerState<_StatusClock> {
  static final TextStyle _baseStyle = ShellText.statusClock.copyWith(
    fontSize: ShadeHeaderClock.fontSize,
    fontWeight: FontWeight.w700,
    letterSpacing: 0.2,
  );

  _ClockFormatKey? _cachedKey;
  String? _cachedTime;
  String? _cachedPrefix;
  String? _cachedSuffix;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _cachedKey = null;
  }

  @override
  Widget build(BuildContext context) {
    final now = ref.watch(clockProvider).value ?? DateTime.now();
    final key = _clockFormatKey(context, now);
    if (_cachedKey != key || _cachedTime == null) {
      final time = localizedTime(context, now);
      final separator = time.indexOf(':');
      _cachedKey = key;
      _cachedTime = time;
      if (separator <= 0 || separator == time.length - 1) {
        _cachedPrefix = null;
        _cachedSuffix = null;
      } else {
        _cachedPrefix = time.substring(0, separator + 1);
        _cachedSuffix = time.substring(separator + 1);
      }
    }
    final prefix = _cachedPrefix;
    final suffix = _cachedSuffix;
    return Text.rich(
      TextSpan(
        children: prefix == null || suffix == null
            ? <InlineSpan>[TextSpan(text: _cachedTime!)]
            : <InlineSpan>[
                TextSpan(text: prefix),
                TextSpan(
                  text: suffix,
                  style: TextStyle(color: widget.color.withValues(alpha: 0.62)),
                ),
              ],
      ),
      style: _baseStyle.copyWith(color: widget.color),
    );
  }
}

class _StatusDate extends ConsumerStatefulWidget {
  const _StatusDate({required this.color});

  final Color color;

  @override
  ConsumerState<_StatusDate> createState() => _StatusDateState();
}

class _StatusDateState extends ConsumerState<_StatusDate> {
  _ClockFormatKey? _cachedKey;
  String? _cachedDate;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _cachedKey = null;
  }

  @override
  Widget build(BuildContext context) {
    final now = ref.watch(clockProvider).value ?? DateTime.now();
    final key = _clockFormatKey(context, now);
    if (_cachedKey != key || _cachedDate == null) {
      _cachedKey = key;
      _cachedDate = localizedLongDate(context, now);
    }
    return Text(
      _cachedDate!,
      maxLines: 1,
      style: ShellText.base.copyWith(
        color: widget.color,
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
