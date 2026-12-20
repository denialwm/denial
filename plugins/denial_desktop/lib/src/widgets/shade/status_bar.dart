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
import 'shade_live_scope.dart';
import 'plugin_status_marks.dart';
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

  static const double collapsedHorizontalInset = 20;

  double get collapsedTop => topPadding + 10;
  static const collapsedHeight = ReferenceShellMetrics.statusBarHeight - 18;
  double get expandedTop => math.max(40 * referenceScale, topPadding);
  double get expandedHeight => 18 * referenceScale;

  double get collapsedCenterY => collapsedTop + collapsedHeight / 2;
  double get expandedCenterY => expandedTop + expandedHeight / 2;
  double get expandedClusterInset => 35 * referenceScale;

  double get clockStartTop =>
      collapsedTop + (collapsedHeight - ShadeHeaderClock.fontSize) / 2;
  double get clockEndTop =>
      expandedTop +
      expandedHeight +
      ShadeHeaderClock.statusGap * referenceScale;
  double get expandedClockInset => ShadeHeaderClock.inset * referenceScale;

  double get dateStartTop =>
      clockStartTop + ShadeHeaderClock.fontSize + ShadeHeaderClock.dateGap;
  double get dateEndTop =>
      clockEndTop +
      ShadeHeaderClock.expandedFontSize +
      ShadeHeaderClock.dateGap;

  /// The closed bar's strip; the open shade's header row reaches lower.
  double get closedHitHeight =>
      topPadding + ReferenceShellMetrics.statusBarHeight;
  double get openHitHeight =>
      math.max(closedHitHeight, expandedTop + expandedHeight);

  Offset clusterTranslation(double fraction, TextDirection direction) {
    final sign = direction == TextDirection.ltr ? 1.0 : -1.0;
    return Offset(
      -sign * (expandedClusterInset - collapsedHorizontalInset) * fraction,
      (expandedCenterY - collapsedCenterY) * fraction,
    );
  }

  Offset clockTranslation(double fraction, TextDirection direction) {
    final sign = direction == TextDirection.ltr ? 1.0 : -1.0;
    return Offset(
      sign * (expandedClockInset - collapsedHorizontalInset) * fraction,
      (clockEndTop - clockStartTop) * fraction,
    );
  }

  Offset dateTranslation(double fraction, TextDirection direction) {
    final sign = direction == TextDirection.ltr ? 1.0 : -1.0;
    return Offset(
      sign * (expandedClockInset - collapsedHorizontalInset) * fraction,
      (dateEndTop - dateStartTop) * fraction,
    );
  }

  /// The closed status bar's row, in screen coordinates.
  List<Widget> collapsedForeground(Color foreground) => [
    Positioned(
      top: collapsedTop,
      left: collapsedHorizontalInset,
      right: collapsedHorizontalInset,
      height: collapsedHeight,
      child: Row(
        children: [
          const Spacer(),
          _StatusCluster(color: foreground),
        ],
      ),
    ),
    PositionedDirectional(
      start: collapsedHorizontalInset,
      top: clockStartTop,
      child: _StatusClock(color: foreground),
    ),
  ];

  @override
  bool operator ==(Object other) =>
      other is _StatusGeometry &&
      other.topPadding == topPadding &&
      other.referenceScale == referenceScale;

  @override
  int get hashCode => Object.hash(topPadding, referenceScale);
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
Color _statusColorAt(Color foreground, Color panelText, double progress) {
  return Color.lerp(
    foreground,
    panelText,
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
                      children: geometry.collapsedForeground(foreground),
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
class ShadeHeaderStatusLayer extends ConsumerStatefulWidget {
  const ShadeHeaderStatusLayer({super.key, required this.progress});

  final Animation<double> progress;

  @override
  ConsumerState<ShadeHeaderStatusLayer> createState() =>
      _ShadeHeaderStatusLayerState();
}

class _ShadeHeaderStatusLayerState
    extends ConsumerState<ShadeHeaderStatusLayer> {
  final _clusterOffset = ValueNotifier<Offset>(Offset.zero);
  final _clockOffset = ValueNotifier<Offset>(Offset.zero);
  final _dateOffset = ValueNotifier<Offset>(Offset.zero);
  late final _dateOpacity = ValueNotifier<double>(_dateAlpha());

  late bool _shown = widget.progress.value > 0;
  _StatusGeometry? _geometry;
  TextDirection? _direction;
  Widget? _frozen;

  double _dateAlpha() {
    final fraction = ColorOsShadeMotion.translationFraction(
      widget.progress.value,
    );
    return unit((fraction - 0.6) / 0.4);
  }

  void _syncOffsets() {
    final geometry = _geometry;
    final direction = _direction;
    if (geometry == null || direction == null) return;
    final fraction = ColorOsShadeMotion.translationFraction(
      widget.progress.value,
    );
    _clusterOffset.value = geometry.clusterTranslation(fraction, direction);
    _clockOffset.value = geometry.clockTranslation(fraction, direction);
    _dateOffset.value = geometry.dateTranslation(fraction, direction);
  }

  void _onProgress() {
    final shown = widget.progress.value > 0;
    if (shown) {
      _dateOpacity.value = _dateAlpha();
      _syncOffsets();
    }
    if (shown != _shown && mounted) {
      setState(() => _shown = shown);
    }
  }

  @override
  void initState() {
    super.initState();
    widget.progress.addListener(_onProgress);
  }

  @override
  void didUpdateWidget(covariant ShadeHeaderStatusLayer oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.progress != widget.progress) {
      oldWidget.progress.removeListener(_onProgress);
      widget.progress.addListener(_onProgress);
      _shown = widget.progress.value > 0;
      _dateOpacity.value = _dateAlpha();
      _syncOffsets();
    }
  }

  @override
  void dispose() {
    widget.progress.removeListener(_onProgress);
    _clusterOffset.dispose();
    _clockOffset.dispose();
    _dateOffset.dispose();
    _dateOpacity.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    if (!ShadeLiveScope.of(context)) {
      return _frozen ?? const SizedBox.shrink();
    }
    final foreground = _statusForeground(context, ref);
    final panelText = context.shellColors.panelText;
    final dateColor = context.shellColors.textSecondary;
    final geometry = _StatusGeometry.of(context);
    final direction = Directionality.of(context);
    if (_geometry != geometry || _direction != direction) {
      _geometry = geometry;
      _direction = direction;
      _syncOffsets();
    }
    return _frozen = IgnorePointer(
      child: RepaintBoundary(
        child: !_shown
            ? const SizedBox.expand()
            : Stack(
                fit: StackFit.expand,
                clipBehavior: Clip.none,
                children: [
                  Positioned(
                    top: geometry.collapsedTop,
                    left: _StatusGeometry.collapsedHorizontalInset,
                    right: _StatusGeometry.collapsedHorizontalInset,
                    height: _StatusGeometry.collapsedHeight,
                    child: CompositedTranslation(
                      translation: _clusterOffset,
                      child: Row(
                        children: [
                          const Spacer(),
                          _AnimatedStatusColor(
                            progress: widget.progress,
                            from: foreground,
                            to: panelText,
                            builder: (_, color) => _StatusCluster(color: color),
                          ),
                        ],
                      ),
                    ),
                  ),
                  PositionedDirectional(
                    start: _StatusGeometry.collapsedHorizontalInset,
                    top: geometry.clockStartTop,
                    child: CompositedTranslation(
                      translation: _clockOffset,
                      child: AnimatedBuilder(
                        animation: widget.progress,
                        child: _AnimatedStatusColor(
                          progress: widget.progress,
                          from: foreground,
                          to: panelText,
                          builder: (_, color) => _StatusClock(color: color),
                        ),
                        builder: (context, child) {
                          final fraction =
                              ColorOsShadeMotion.translationFraction(
                                widget.progress.value,
                              );
                          return Transform.scale(
                            scale:
                                1 +
                                (ShadeHeaderClock.expandedScale - 1) * fraction,
                            alignment: AlignmentDirectional.topStart,
                            child: child,
                          );
                        },
                      ),
                    ),
                  ),
                  PositionedDirectional(
                    start: _StatusGeometry.collapsedHorizontalInset,
                    top: geometry.dateStartTop,
                    child: CompositedTranslation(
                      translation: _dateOffset,
                      child: ValueListenableBuilder<double>(
                        valueListenable: _dateOpacity,
                        builder: (context, alpha, _) {
                          if (alpha <= 0) return const SizedBox.shrink();
                          return _StatusDate(
                            color: alpha >= 1
                                ? dateColor
                                : dateColor.withValues(
                                    alpha: dateColor.a * alpha,
                                  ),
                          );
                        },
                      ),
                    ),
                  ),
                ],
              ),
      ),
    );
  }
}

/// Rebuilds only when the status foreground's blended color actually changes
/// along [progress] (never when [from] equals [to], and never past the blur
/// ramp).
class _AnimatedStatusColor extends StatefulWidget {
  const _AnimatedStatusColor({
    required this.progress,
    required this.from,
    required this.to,
    required this.builder,
  });

  final Animation<double> progress;
  final Color from;
  final Color to;
  final Widget Function(BuildContext context, Color color) builder;

  @override
  State<_AnimatedStatusColor> createState() => _AnimatedStatusColorState();
}

class _AnimatedStatusColorState extends State<_AnimatedStatusColor> {
  late Color _color = _compute();

  Color _compute() =>
      _statusColorAt(widget.from, widget.to, widget.progress.value);

  @override
  void initState() {
    super.initState();
    widget.progress.addListener(_onProgress);
  }

  @override
  void didUpdateWidget(covariant _AnimatedStatusColor oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.progress != widget.progress) {
      oldWidget.progress.removeListener(_onProgress);
      widget.progress.addListener(_onProgress);
    }
    _color = _compute();
  }

  void _onProgress() {
    final next = _compute();
    if (next != _color && mounted) {
      setState(() => _color = next);
    }
  }

  @override
  void dispose() {
    widget.progress.removeListener(_onProgress);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => widget.builder(context, _color);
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
  Widget? _frozen;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _cachedKey = null;
  }

  @override
  Widget build(BuildContext context) {
    if (!ShadeLiveScope.of(context)) {
      return _frozen ?? const SizedBox.shrink();
    }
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
    // The line box keeps room for descenders: the figures, not the box, sit
    // on the status marks' centre line.
    return _frozen = StatusCapCentred(
      extent: ShadeHeaderClock.fontSize,
      fontSize: ShadeHeaderClock.fontSize,
      child: Text.rich(
        TextSpan(
          children: prefix == null || suffix == null
              ? <InlineSpan>[TextSpan(text: _cachedTime!)]
              : <InlineSpan>[
                  TextSpan(text: prefix),
                  TextSpan(
                    text: suffix,
                    style: TextStyle(
                      color: widget.color.withValues(alpha: 0.62),
                    ),
                  ),
                ],
        ),
        style: _baseStyle.copyWith(color: widget.color),
      ),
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
  Widget? _frozen;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _cachedKey = null;
  }

  @override
  Widget build(BuildContext context) {
    if (!ShadeLiveScope.of(context)) {
      return _frozen ?? const SizedBox.shrink();
    }
    final now = ref.watch(clockProvider).value ?? DateTime.now();
    final key = _clockFormatKey(context, now);
    if (_cachedKey != key || _cachedDate == null) {
      _cachedKey = key;
      _cachedDate = localizedLongDate(context, now);
    }
    return _frozen = Text(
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

class _StatusCluster extends LiveGatedConsumerWidget {
  const _StatusCluster({required this.color});

  final Color color;

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        PluginStatusMarks(color: color),
        StatusCluster(battery: ref.watch(batteryProvider), color: color),
      ],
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
