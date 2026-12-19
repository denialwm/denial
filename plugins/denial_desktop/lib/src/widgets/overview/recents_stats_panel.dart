import 'dart:math' as math;
import 'dart:ui' show lerpDouble;

import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_color_scheme.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';

import 'recents_system_stats.dart';

/// Minimal floating hardware telemetry bars shown in the mobile recents view
/// once recents has fully settled open.
///
/// Drawn directly over the dimmed recents scrim with no backing card. Polling
/// runs exclusively inside a background isolate while [active] is true and the
/// display is visible, stopping immediately on close.
class RecentsStatsPanel extends StatefulWidget {
  const RecentsStatsPanel({
    super.key,
    required this.active,
    required this.availableWidth,
    required this.availableHeight,
    this.sessionBuilder,
  });

  /// True only while recents is fully open, settled, and visible.
  final bool active;
  final double availableWidth;
  final double availableHeight;

  /// Optional test seam for injecting a custom [RecentsStatsSession].
  final RecentsStatsSession Function(
    void Function(RecentsSystemStats stats) onStats,
  )?
  sessionBuilder;

  @override
  State<RecentsStatsPanel> createState() => _RecentsStatsPanelState();
}

class _RecentsStatsPanelState extends State<RecentsStatsPanel>
    with TickerProviderStateMixin {
  static const Duration _entranceDuration = Duration(milliseconds: 220);
  static const Duration _exitDuration = Duration(milliseconds: 120);
  static const Duration _sampleBlendDuration = Duration(milliseconds: 320);

  late final AnimationController _entrance;
  late final AnimationController _sampleBlend;
  late final CurvedAnimation _entranceCurve;
  late final CurvedAnimation _blendCurve;
  late final Listenable _paintAnimation;
  late final RecentsStatsSession _session;
  AppLifecycleListener? _lifecycleListener;

  RecentsSystemStats _previousStats = RecentsSystemStats.empty;
  RecentsSystemStats _currentStats = RecentsSystemStats.empty;
  bool _displayVisible = true;
  bool _reduceMotion = false;

  @override
  void initState() {
    super.initState();
    _entrance = MotionController(
      vsync: this,
      duration: Motion.scaled(_entranceDuration),
      reverseDuration: Motion.scaled(_exitDuration),
      value: 0,
    )..addStatusListener(_onEntranceStatus);
    _sampleBlend = MotionController(
      vsync: this,
      duration: Motion.scaled(_sampleBlendDuration),
      value: 1,
    );
    _entranceCurve = CurvedAnimation(
      parent: _entrance,
      curve: Motion.standard,
      reverseCurve: Curves.easeIn,
    );
    _blendCurve = CurvedAnimation(
      parent: _sampleBlend,
      curve: Curves.easeOutCubic,
    );
    _paintAnimation = Listenable.merge([_entranceCurve, _blendCurve]);
    _session =
        widget.sessionBuilder?.call(_onStats) ??
        RecentsStatsSession(onStats: _onStats);
    _displayVisible = _isLifecycleVisible(
      WidgetsBinding.instance.lifecycleState,
    );
    _lifecycleListener = AppLifecycleListener(
      onStateChange: (state) {
        final visible = _isLifecycleVisible(state);
        if (visible == _displayVisible) return;
        _displayVisible = visible;
        _syncSession();
      },
    );
    _syncActive(animate: true);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _reduceMotion = MediaQuery.disableAnimationsOf(context);
  }

  @override
  void didUpdateWidget(covariant RecentsStatsPanel oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.active != oldWidget.active) {
      _syncActive(animate: true);
    }
  }

  @override
  void dispose() {
    _lifecycleListener?.dispose();
    _lifecycleListener = null;
    _session.dispose();
    _entrance.removeStatusListener(_onEntranceStatus);
    _entranceCurve.dispose();
    _blendCurve.dispose();
    _entrance.dispose();
    _sampleBlend.dispose();
    super.dispose();
  }

  static bool _isLifecycleVisible(AppLifecycleState? state) =>
      state == null ||
      state == AppLifecycleState.resumed ||
      state == AppLifecycleState.inactive;

  void _onEntranceStatus(AnimationStatus status) {
    if (status == AnimationStatus.dismissed && mounted) {
      setState(() {});
    }
  }

  void _syncActive({required bool animate}) {
    _syncSession();
    if (widget.active) {
      if (_reduceMotion || !animate) {
        _entrance.value = 1;
      } else {
        _entrance.forward();
      }
      setState(() {});
    } else {
      if (_reduceMotion || !animate) {
        _entrance.value = 0;
        setState(() {});
      } else {
        _entrance.reverse();
      }
    }
  }

  void _syncSession() {
    if (widget.active && _displayVisible) {
      if (!_session.running) {
        _previousStats = RecentsSystemStats.empty;
        _currentStats = RecentsSystemStats.empty;
        _session.start();
      }
    } else {
      _session.stop();
    }
  }

  void _onStats(RecentsSystemStats next) {
    if (!mounted || !widget.active) return;
    setState(() {
      _previousStats = _currentStats;
      _currentStats = next;
    });
    if (_reduceMotion) {
      _sampleBlend.value = 1;
    } else {
      _sampleBlend.forward(from: 0);
    }
  }

  @override
  Widget build(BuildContext context) {
    if (!widget.active && _entrance.isDismissed) {
      return const SizedBox.shrink();
    }
    if (widget.availableWidth < 220 || widget.availableHeight < 36) {
      return const SizedBox.shrink();
    }

    final compactRow =
        widget.availableHeight < 88 || widget.availableWidth >= 680;
    final maxWidth = compactRow ? 660.0 : 380.0;
    final contentWidth = math.min(
      math.max(220.0, widget.availableWidth - 48.0),
      maxWidth,
    );

    return IgnorePointer(
      child: RepaintBoundary(
        child: AnimatedBuilder(
          animation: _paintAnimation,
          builder: (context, _) {
            final t = _entranceCurve.value.clamp(0.0, 1.0);
            if (t <= 0.0) return const SizedBox.shrink();
            final dy = (1.0 - t) * 6.0;
            final blend = _blendCurve.value;
            return Transform.translate(
              offset: Offset(0, dy),
              child: Center(
                child: SizedBox(
                  width: contentWidth,
                  child: compactRow
                      ? _CompactStatsRow(
                          previous: _previousStats,
                          current: _currentStats,
                          blend: blend,
                          opacity: t,
                        )
                      : _MinimalStatsGrid(
                          previous: _previousStats,
                          current: _currentStats,
                          blend: blend,
                          opacity: t,
                        ),
                ),
              ),
            );
          },
        ),
      ),
    );
  }
}

class _MinimalStatsGrid extends StatelessWidget {
  const _MinimalStatsGrid({
    required this.previous,
    required this.current,
    required this.blend,
    required this.opacity,
  });

  final RecentsSystemStats previous;
  final RecentsSystemStats current;
  final double blend;
  final double opacity;

  @override
  Widget build(BuildContext context) {
    return Column(
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        Row(
          crossAxisAlignment: CrossAxisAlignment.end,
          children: <Widget>[
            Expanded(
              child: _CpuStat(
                previous: previous,
                current: current,
                blend: blend,
                opacity: opacity,
              ),
            ),
            const SizedBox(width: 24),
            Expanded(
              child: _GpuStat(
                previous: previous,
                current: current,
                blend: blend,
                opacity: opacity,
              ),
            ),
          ],
        ),
        const SizedBox(height: 14),
        Row(
          crossAxisAlignment: CrossAxisAlignment.end,
          children: <Widget>[
            Expanded(
              child: _RamStat(
                previous: previous,
                current: current,
                blend: blend,
                opacity: opacity,
              ),
            ),
            const SizedBox(width: 24),
            Expanded(
              child: _TempStat(
                previous: previous,
                current: current,
                blend: blend,
                opacity: opacity,
              ),
            ),
          ],
        ),
      ],
    );
  }
}

class _CompactStatsRow extends StatelessWidget {
  const _CompactStatsRow({
    required this.previous,
    required this.current,
    required this.blend,
    required this.opacity,
  });

  final RecentsSystemStats previous;
  final RecentsSystemStats current;
  final double blend;
  final double opacity;

  @override
  Widget build(BuildContext context) {
    return Row(
      crossAxisAlignment: CrossAxisAlignment.end,
      children: <Widget>[
        Expanded(
          child: _CpuStat(
            previous: previous,
            current: current,
            blend: blend,
            opacity: opacity,
            compact: true,
          ),
        ),
        const SizedBox(width: 20),
        Expanded(
          child: _GpuStat(
            previous: previous,
            current: current,
            blend: blend,
            opacity: opacity,
            compact: true,
          ),
        ),
        const SizedBox(width: 20),
        Expanded(
          child: _RamStat(
            previous: previous,
            current: current,
            blend: blend,
            opacity: opacity,
            compact: true,
          ),
        ),
        const SizedBox(width: 20),
        Expanded(
          child: _TempStat(
            previous: previous,
            current: current,
            blend: blend,
            opacity: opacity,
            compact: true,
          ),
        ),
      ],
    );
  }
}

class _CpuStat extends StatelessWidget {
  const _CpuStat({
    required this.previous,
    required this.current,
    required this.blend,
    required this.opacity,
    this.compact = false,
  });

  final RecentsSystemStats previous;
  final RecentsSystemStats current;
  final double blend;
  final double opacity;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final usage = current.cpuTotalUsage;
    final reading = usage == null ? '--' : '${(usage * 100).round()}%';
    final cores = _lerpCoreLists(
      previous.cpuPerCoreUsage,
      current.cpuPerCoreUsage,
      blend,
    );
    final slots = current.cpuCoreCount > 0
        ? current.cpuCoreCount
        : (cores.isNotEmpty ? cores.length : 8);

    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        _StatHeader(
          label: 'CPU',
          opacity: opacity,
          trailing: Text(
            reading,
            maxLines: 1,
            style: _metricStyle(
              colors,
              opacity: opacity,
              color: usage != null
                  ? _loadTextColor(colors, usage)
                  : colors.textSecondary,
            ),
          ),
        ),
        const SizedBox(height: 6),
        SizedBox(
          height: compact ? 13 : 16,
          child: CustomPaint(
            painter: _CpuCoreBarsPainter(
              cores: cores,
              coreSlots: slots,
              accent: _fade(theme.accent, opacity),
              warning: _fade(colors.performanceWarning, opacity),
              hot: _fade(colors.performanceBad, opacity),
              track: _fade(_trackColor(colors), opacity),
            ),
          ),
        ),
      ],
    );
  }
}

class _GpuStat extends StatelessWidget {
  const _GpuStat({
    required this.previous,
    required this.current,
    required this.blend,
    required this.opacity,
    this.compact = false,
  });

  final RecentsSystemStats previous;
  final RecentsSystemStats current;
  final double blend;
  final double opacity;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final usage = current.gpuUsage;
    final freqText = _formatFreq(current.gpuFreqHz, compact: compact);
    final usageText = usage == null ? null : '${(usage * 100).round()}%';

    final animatedUsage = usage == null
        ? null
        : lerpDouble(previous.gpuUsage ?? usage, usage, blend);
    final freqFrac = current.gpuFreqFraction;
    final animatedFreq = freqFrac == null
        ? null
        : lerpDouble(previous.gpuFreqFraction ?? freqFrac, freqFrac, blend);

    final freqColor = Color.lerp(theme.accent, colors.performanceGood, 0.55)!;

    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        _StatHeader(
          label: 'GPU',
          opacity: opacity,
          trailing: Row(
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              if (freqText != null)
                Text(
                  freqText,
                  maxLines: 1,
                  style: _subMetricStyle(colors, opacity: opacity),
                ),
              if (freqText != null && usageText != null)
                const SizedBox(width: 6),
              Text(
                usageText ?? (freqText == null ? '--' : ''),
                maxLines: 1,
                style: _metricStyle(
                  colors,
                  opacity: opacity,
                  color: usage != null
                      ? _loadTextColor(colors, usage)
                      : colors.textSecondary,
                ),
              ),
            ],
          ),
        ),
        const SizedBox(height: 6),
        SizedBox(
          height: compact ? 13 : 16,
          child: Align(
            alignment: Alignment.bottomCenter,
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: <Widget>[
                _GrowingLine(
                  fraction: animatedUsage ?? animatedFreq ?? 0.0,
                  color: _fade(
                    animatedUsage != null
                        ? _loadBarColor(
                            theme.accent,
                            colors,
                            animatedUsage.clamp(0.0, 1.0),
                          )
                        : freqColor,
                    opacity,
                  ),
                  track: _fade(_trackColor(colors), opacity),
                  height: 3.5,
                ),
                if (animatedUsage != null && animatedFreq != null) ...<Widget>[
                  const SizedBox(height: 4),
                  _GrowingLine(
                    fraction: animatedFreq,
                    color: _fade(freqColor.withValues(alpha: 0.85), opacity),
                    track: _fade(_trackColor(colors), opacity),
                    height: 2.2,
                  ),
                ],
              ],
            ),
          ),
        ),
      ],
    );
  }
}

class _RamStat extends StatelessWidget {
  const _RamStat({
    required this.previous,
    required this.current,
    required this.blend,
    required this.opacity,
    this.compact = false,
  });

  final RecentsSystemStats previous;
  final RecentsSystemStats current;
  final double blend;
  final double opacity;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final fraction = current.ramFraction;
    final animatedFraction = fraction == null
        ? 0.0
        : lerpDouble(previous.ramFraction ?? fraction, fraction, blend)!;
    final amountText = _formatRam(
      current.ramUsedBytes,
      current.ramTotalBytes,
      compact: compact,
    );
    final pctText = fraction == null ? null : '${(fraction * 100).round()}%';
    final barColor = fraction == null
        ? theme.accent
        : _memoryColor(theme.accent, colors, fraction);

    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        _StatHeader(
          label: 'RAM',
          opacity: opacity,
          trailing: Row(
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              if (amountText != null)
                Text(
                  amountText,
                  maxLines: 1,
                  style: _subMetricStyle(colors, opacity: opacity),
                ),
              if (!compact && amountText != null && pctText != null)
                const SizedBox(width: 6),
              if (!compact || amountText == null)
                Text(
                  pctText ?? '--',
                  maxLines: 1,
                  style: _metricStyle(
                    colors,
                    opacity: opacity,
                    color: fraction != null
                        ? _ramTextColor(colors, fraction)
                        : colors.textSecondary,
                  ),
                ),
            ],
          ),
        ),
        const SizedBox(height: 6),
        _GrowingLine(
          fraction: animatedFraction,
          color: _fade(barColor, opacity),
          track: _fade(_trackColor(colors), opacity),
          height: 3.5,
        ),
      ],
    );
  }
}

class _TempStat extends StatelessWidget {
  const _TempStat({
    required this.previous,
    required this.current,
    required this.blend,
    required this.opacity,
    this.compact = false,
  });

  static const double _minC = 20.0;
  static const double _maxC = 95.0;

  final RecentsSystemStats previous;
  final RecentsSystemStats current;
  final double blend;
  final double opacity;
  final bool compact;

  static double _norm(double tempC) =>
      ((tempC - _minC) / (_maxC - _minC)).clamp(0.0, 1.0);

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final gpuBaseColor = Color.lerp(
      theme.accent,
      colors.performanceGood,
      0.55,
    )!;

    final sensors = <_ThermalBarData>[
      if (current.cpuTempC case final temp?)
        _ThermalBarData(
          tag: 'C',
          tempC: temp,
          fraction: lerpDouble(
            _norm(previous.cpuTempC ?? temp),
            _norm(temp),
            blend,
          )!,
          color: _thermalColor(theme.accent, colors, temp),
        ),
      if (current.gpuTempC case final temp?)
        _ThermalBarData(
          tag: 'G',
          tempC: temp,
          fraction: lerpDouble(
            _norm(previous.gpuTempC ?? temp),
            _norm(temp),
            blend,
          )!,
          color: _thermalColor(gpuBaseColor, colors, temp),
        ),
      if (!compact && current.batteryTempC != null)
        _ThermalBarData(
          tag: 'B',
          tempC: current.batteryTempC!,
          fraction: lerpDouble(
            _norm(previous.batteryTempC ?? current.batteryTempC!),
            _norm(current.batteryTempC!),
            blend,
          )!,
          color: _thermalColor(
            colors.textSecondary,
            colors,
            current.batteryTempC!,
          ),
        ),
    ];

    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        _StatHeader(
          label: 'TEMP',
          opacity: opacity,
          trailing: sensors.isEmpty
              ? Text(
                  '--',
                  maxLines: 1,
                  style: _metricStyle(
                    colors,
                    opacity: opacity,
                    color: colors.textSecondary,
                  ),
                )
              : Row(
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    for (var i = 0; i < sensors.length; i++) ...<Widget>[
                      if (i > 0) const SizedBox(width: 6),
                      Text(
                        '${sensors[i].tag} ${sensors[i].tempC.round()}°',
                        maxLines: 1,
                        style: _metricStyle(
                          colors,
                          opacity: opacity,
                          fontSize: 10.0,
                          color: _tempTextColor(colors, sensors[i].tempC),
                        ),
                      ),
                    ],
                  ],
                ),
        ),
        const SizedBox(height: 6),
        if (sensors.isEmpty)
          _GrowingLine(
            fraction: 0.0,
            color: _fade(theme.accent, opacity),
            track: _fade(_trackColor(colors), opacity),
            height: 3.5,
          )
        else
          Row(
            children: <Widget>[
              for (var i = 0; i < sensors.length; i++) ...<Widget>[
                if (i > 0) const SizedBox(width: 6),
                Expanded(
                  child: _GrowingLine(
                    fraction: sensors[i].fraction,
                    color: _fade(sensors[i].color, opacity),
                    track: _fade(_trackColor(colors), opacity),
                    height: 3.5,
                  ),
                ),
              ],
            ],
          ),
      ],
    );
  }
}

final class _ThermalBarData {
  const _ThermalBarData({
    required this.tag,
    required this.tempC,
    required this.fraction,
    required this.color,
  });

  final String tag;
  final double tempC;
  final double fraction;
  final Color color;
}

class _StatHeader extends StatelessWidget {
  const _StatHeader({
    required this.label,
    required this.trailing,
    required this.opacity,
  });

  final String label;
  final Widget trailing;
  final double opacity;

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    return SizedBox(
      height: 13,
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.center,
        children: <Widget>[
          Text(
            label,
            maxLines: 1,
            style: TextStyle(
              color: _fade(colors.textSecondary, opacity),
              fontSize: 10,
              fontWeight: FontWeight.w600,
              letterSpacing: 0.7,
              height: 1,
              decoration: TextDecoration.none,
              shadows: _subtleTextShadows(colors, opacity: opacity),
            ),
          ),
          const SizedBox(width: 6),
          Expanded(
            child: Align(
              alignment: Alignment.centerRight,
              child: FittedBox(
                fit: BoxFit.scaleDown,
                alignment: Alignment.centerRight,
                child: trailing,
              ),
            ),
          ),
        ],
      ),
    );
  }
}

class _GrowingLine extends StatelessWidget {
  const _GrowingLine({
    required this.fraction,
    required this.color,
    required this.track,
    required this.height,
  });

  final double fraction;
  final Color color;
  final Color track;
  final double height;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      height: height,
      child: CustomPaint(
        painter: _HorizontalBarPainter(
          fraction: fraction,
          color: color,
          track: track,
        ),
      ),
    );
  }
}

class _HorizontalBarPainter extends CustomPainter {
  const _HorizontalBarPainter({
    required this.fraction,
    required this.color,
    required this.track,
  });

  final double fraction;
  final Color color;
  final Color track;

  @override
  void paint(Canvas canvas, Size size) {
    if (size.isEmpty) return;
    final radius = Radius.circular(size.height * 0.5);
    final rect = Offset.zero & size;
    canvas.drawRRect(
      RRect.fromRectAndRadius(rect, radius),
      Paint()..color = track,
    );
    final clamped = fraction.clamp(0.0, 1.0);
    if (clamped <= 0.005) return;
    final fillWidth = math.max(size.height, size.width * clamped);
    canvas.drawRRect(
      RRect.fromRectAndRadius(
        Rect.fromLTWH(0, 0, fillWidth, size.height),
        radius,
      ),
      Paint()..color = color,
    );
  }

  @override
  bool shouldRepaint(covariant _HorizontalBarPainter oldDelegate) {
    return oldDelegate.fraction != fraction ||
        oldDelegate.color != color ||
        oldDelegate.track != track;
  }
}

/// Minimal vertical per-core CPU bars floating on subtle translucent tracks.
class _CpuCoreBarsPainter extends CustomPainter {
  const _CpuCoreBarsPainter({
    required this.cores,
    required this.coreSlots,
    required this.accent,
    required this.warning,
    required this.hot,
    required this.track,
  });

  final List<double> cores;
  final int coreSlots;
  final Color accent;
  final Color warning;
  final Color hot;
  final Color track;

  @override
  void paint(Canvas canvas, Size size) {
    if (size.isEmpty || coreSlots <= 0) return;

    final gap = coreSlots <= 8 ? 5.0 : (coreSlots <= 16 ? 3.0 : 2.0);
    final totalGap = gap * (coreSlots - 1);
    final barWidth = ((size.width - totalGap) / coreSlots).clamp(2.2, 16.0);
    final usedWidth = barWidth * coreSlots + totalGap;
    final startX = (size.width - usedWidth) * 0.5;
    final radius = Radius.circular(math.min(barWidth * 0.5, 2.5));

    final trackPaint = Paint()..color = track;
    for (var i = 0; i < coreSlots; i++) {
      final x = startX + i * (barWidth + gap);
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromLTWH(x, 0, barWidth, size.height),
          radius,
        ),
        trackPaint,
      );

      if (i >= cores.length) continue;
      final value = cores[i].clamp(0.0, 1.0);
      final minBar = value > 0.01 ? 2.5 : 1.5;
      final fillHeight = math.max(minBar, size.height * value);
      final fillRect = Rect.fromLTWH(
        x,
        size.height - fillHeight,
        barWidth,
        fillHeight,
      );
      canvas.drawRRect(
        RRect.fromRectAndRadius(fillRect, radius),
        Paint()..color = _barColor(value),
      );
    }
  }

  Color _barColor(double load) {
    if (load >= 0.88) {
      return Color.lerp(warning, hot, ((load - 0.88) / 0.12).clamp(0.0, 1.0))!;
    }
    if (load >= 0.68) {
      return Color.lerp(
        accent,
        warning,
        ((load - 0.68) / 0.20).clamp(0.0, 1.0),
      )!;
    }
    return accent;
  }

  @override
  bool shouldRepaint(covariant _CpuCoreBarsPainter oldDelegate) {
    return oldDelegate.coreSlots != coreSlots ||
        oldDelegate.accent != accent ||
        oldDelegate.warning != warning ||
        oldDelegate.hot != hot ||
        oldDelegate.track != track ||
        !_doubleListEquals(oldDelegate.cores, cores);
  }
}

List<double> _lerpCoreLists(List<double> from, List<double> to, double t) {
  if (to.isEmpty) return const <double>[];
  if (t >= 1.0 || from.length != to.length) return to;
  return List<double>.generate(
    to.length,
    (index) => lerpDouble(from[index], to[index], t)!,
    growable: false,
  );
}

bool _doubleListEquals(List<double> a, List<double> b) {
  if (identical(a, b)) return true;
  if (a.length != b.length) return false;
  for (var i = 0; i < a.length; i++) {
    if (a[i] != b[i]) return false;
  }
  return true;
}

Color _fade(Color color, double opacity) =>
    opacity >= 1.0 ? color : color.withValues(alpha: color.a * opacity);

Color _trackColor(ShellColorScheme colors) =>
    colors.brightness == Brightness.dark
    ? const Color(0x2AFFFFFF)
    : const Color(0x26000000);

List<Shadow> _subtleTextShadows(
  ShellColorScheme colors, {
  double opacity = 1.0,
}) => <Shadow>[
  Shadow(
    color: _fade(
      colors.brightness == Brightness.dark
          ? const Color(0x55000000)
          : const Color(0x24000000),
      opacity,
    ),
    blurRadius: 4,
  ),
];

TextStyle _metricStyle(
  ShellColorScheme colors, {
  Color? color,
  double fontSize = 10.5,
  double opacity = 1.0,
}) {
  return TextStyle(
    color: _fade(color ?? colors.textPrimary, opacity),
    fontSize: fontSize,
    fontWeight: FontWeight.w600,
    height: 1,
    decoration: TextDecoration.none,
    fontFeatures: const <FontFeature>[FontFeature.tabularFigures()],
    shadows: _subtleTextShadows(colors, opacity: opacity),
  );
}

TextStyle _subMetricStyle(ShellColorScheme colors, {double opacity = 1.0}) {
  return TextStyle(
    color: _fade(colors.textSecondary, opacity),
    fontSize: 9.5,
    fontWeight: FontWeight.w500,
    height: 1,
    decoration: TextDecoration.none,
    fontFeatures: const <FontFeature>[FontFeature.tabularFigures()],
    shadows: _subtleTextShadows(colors, opacity: opacity),
  );
}

Color _loadTextColor(ShellColorScheme colors, double load) {
  if (load >= 0.90) return colors.performanceBad;
  if (load >= 0.72) return colors.performanceWarning;
  return colors.textPrimary;
}

Color _loadBarColor(Color accent, ShellColorScheme colors, double load) {
  if (load >= 0.90) return colors.performanceBad;
  if (load >= 0.72) return colors.performanceWarning;
  return accent;
}

Color _ramTextColor(ShellColorScheme colors, double fraction) {
  if (fraction >= 0.92) return colors.performanceBad;
  if (fraction >= 0.80) return colors.performanceWarning;
  return colors.textPrimary;
}

Color _tempTextColor(ShellColorScheme colors, double tempC) {
  if (tempC >= 80.0) return colors.performanceBad;
  if (tempC >= 65.0) return colors.performanceWarning;
  return colors.textPrimary;
}

Color _memoryColor(Color accent, ShellColorScheme colors, double fraction) {
  if (fraction >= 0.92) return colors.performanceBad;
  if (fraction >= 0.80) return colors.performanceWarning;
  return accent;
}

Color _thermalColor(Color base, ShellColorScheme colors, double tempC) {
  if (tempC >= 80.0) return colors.performanceBad;
  if (tempC >= 65.0) return colors.performanceWarning;
  return base;
}

String? _formatFreq(int? freqHz, {required bool compact}) {
  if (freqHz == null || freqHz <= 0) return null;
  final mhz = freqHz / 1000000.0;
  if (mhz >= 1000.0) {
    final ghz = mhz / 1000.0;
    return compact
        ? '${ghz.toStringAsFixed(2)}G'
        : '${ghz.toStringAsFixed(2)} GHz';
  }
  return compact ? '${mhz.round()}M' : '${mhz.round()} MHz';
}

String? _formatRam(int? usedBytes, int? totalBytes, {required bool compact}) {
  if (usedBytes == null || totalBytes == null || totalBytes <= 0) {
    return null;
  }
  const gib = 1024.0 * 1024.0 * 1024.0;
  final usedGb = usedBytes / gib;
  final totalGb = totalBytes / gib;
  if (compact) {
    return '${usedGb.toStringAsFixed(1)}/${totalGb.toStringAsFixed(0)}G';
  }
  return '${usedGb.toStringAsFixed(1)}/${totalGb.toStringAsFixed(1)} GB';
}
