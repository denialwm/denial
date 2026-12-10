import 'dart:math' as math;
import 'dart:ui' show lerpDouble;

import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/shell_color_scheme.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';

import 'recents_system_stats.dart';

/// Compact live hardware telemetry dock shown in the mobile recents view once
/// recents has fully settled open.
///
/// Polling runs exclusively inside a background isolate while [active] is true
/// and the display is visible. When [active] turns false, polling stops and the
/// worker isolate closes immediately.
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
  static const Duration _sampleBlendDuration = Duration(milliseconds: 280);

  late final AnimationController _entrance;
  late final AnimationController _sampleBlend;
  late final CurvedAnimation _entranceCurve;
  late final CurvedAnimation _blendCurve;
  late final RecentsStatsSession _session;
  AppLifecycleListener? _lifecycleListener;

  RecentsSystemStats _previousStats = RecentsSystemStats.empty;
  RecentsSystemStats _currentStats = RecentsSystemStats.empty;
  bool _displayVisible = true;
  bool _reduceMotion = false;

  @override
  void initState() {
    super.initState();
    _entrance = AnimationController(
      vsync: this,
      duration: _entranceDuration,
      reverseDuration: _exitDuration,
      value: 0,
    )..addStatusListener(_onEntranceStatus);
    _sampleBlend = AnimationController(
      vsync: this,
      duration: _sampleBlendDuration,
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
    if (widget.availableWidth < 220 || widget.availableHeight < 44) {
      return const SizedBox.shrink();
    }

    final compactRow =
        widget.availableHeight < 104 || widget.availableWidth >= 680;
    final maxWidth = compactRow ? 680.0 : 460.0;
    final panelWidth = math.min(
      math.max(220.0, widget.availableWidth - 32.0),
      maxWidth,
    );
    final panelHeight = compactRow
        ? widget.availableHeight.clamp(44.0, 58.0)
        : widget.availableHeight.clamp(94.0, 112.0);

    final theme = context.shellTheme;
    final colors = context.shellColors;
    final dark = colors.brightness == Brightness.dark;
    final radius = theme.outerBorderRadius(compactRow ? 16 : 20);
    final topTint = Color.lerp(
      dark ? const Color(0x9E151821) : const Color(0xC6F7F7FC),
      theme.accent,
      dark ? 0.045 : 0.035,
    )!;
    final bottomTint = Color.lerp(
      dark ? const Color(0xB410131A) : const Color(0xD8ECECF4),
      theme.accent,
      dark ? 0.02 : 0.015,
    )!;
    final borderColor = dark
        ? const Color(0x26FFFFFF)
        : const Color(0x22000000);
    final dividerColor = colors.hairlineSoft.withValues(
      alpha: dark ? 0.36 : 0.44,
    );

    return IgnorePointer(
      child: RepaintBoundary(
        child: AnimatedBuilder(
          animation: _entranceCurve,
          builder: (context, child) {
            final t = _entranceCurve.value.clamp(0.0, 1.0);
            final dy = (1.0 - t) * 8.0;
            return Opacity(
              opacity: t,
              child: Transform.translate(offset: Offset(0, dy), child: child),
            );
          },
          child: Center(
            child: Container(
              width: panelWidth,
              height: panelHeight,
              padding: EdgeInsets.symmetric(
                horizontal: compactRow ? 11 : 12,
                vertical: compactRow ? 6 : 8,
              ),
              decoration: BoxDecoration(
                borderRadius: radius,
                gradient: LinearGradient(
                  begin: Alignment.topCenter,
                  end: Alignment.bottomCenter,
                  colors: <Color>[topTint, bottomTint],
                ),
                border: Border.all(color: borderColor, width: 1),
              ),
              child: AnimatedBuilder(
                animation: _blendCurve,
                builder: (context, _) {
                  final blend = _blendCurve.value;
                  return compactRow
                      ? _CompactStatsRow(
                          previous: _previousStats,
                          current: _currentStats,
                          blend: blend,
                          dividerColor: dividerColor,
                        )
                      : _BentoStatsGrid(
                          previous: _previousStats,
                          current: _currentStats,
                          blend: blend,
                          dividerColor: dividerColor,
                        );
                },
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _BentoStatsGrid extends StatelessWidget {
  const _BentoStatsGrid({
    required this.previous,
    required this.current,
    required this.blend,
    required this.dividerColor,
  });

  final RecentsSystemStats previous;
  final RecentsSystemStats current;
  final double blend;
  final Color dividerColor;

  @override
  Widget build(BuildContext context) {
    return Column(
      children: <Widget>[
        Expanded(
          child: Row(
            children: <Widget>[
              Expanded(
                child: _CpuCell(
                  previous: previous,
                  current: current,
                  blend: blend,
                ),
              ),
              _VerticalHairline(color: dividerColor),
              Expanded(
                child: _GpuCell(
                  previous: previous,
                  current: current,
                  blend: blend,
                ),
              ),
            ],
          ),
        ),
        Container(
          height: 1,
          margin: const EdgeInsets.symmetric(vertical: 5),
          color: dividerColor,
        ),
        Expanded(
          child: Row(
            children: <Widget>[
              Expanded(
                child: _RamCell(
                  previous: previous,
                  current: current,
                  blend: blend,
                ),
              ),
              _VerticalHairline(color: dividerColor),
              Expanded(
                child: _ThermalCell(
                  previous: previous,
                  current: current,
                  blend: blend,
                ),
              ),
            ],
          ),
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
    required this.dividerColor,
  });

  final RecentsSystemStats previous;
  final RecentsSystemStats current;
  final double blend;
  final Color dividerColor;

  @override
  Widget build(BuildContext context) {
    return Row(
      children: <Widget>[
        Expanded(
          child: _CpuCell(
            previous: previous,
            current: current,
            blend: blend,
            compact: true,
          ),
        ),
        _VerticalHairline(color: dividerColor, horizontalMargin: 8),
        Expanded(
          child: _GpuCell(
            previous: previous,
            current: current,
            blend: blend,
            compact: true,
          ),
        ),
        _VerticalHairline(color: dividerColor, horizontalMargin: 8),
        Expanded(
          child: _RamCell(
            previous: previous,
            current: current,
            blend: blend,
            compact: true,
          ),
        ),
        _VerticalHairline(color: dividerColor, horizontalMargin: 8),
        Expanded(
          child: _ThermalCell(
            previous: previous,
            current: current,
            blend: blend,
            compact: true,
          ),
        ),
      ],
    );
  }
}

class _VerticalHairline extends StatelessWidget {
  const _VerticalHairline({required this.color, this.horizontalMargin = 10});

  final Color color;
  final double horizontalMargin;

  @override
  Widget build(BuildContext context) {
    return Container(
      width: 1,
      margin: EdgeInsets.symmetric(horizontal: horizontalMargin, vertical: 2),
      color: color,
    );
  }
}

class _CpuCell extends StatelessWidget {
  const _CpuCell({
    required this.previous,
    required this.current,
    required this.blend,
    this.compact = false,
  });

  final RecentsSystemStats previous;
  final RecentsSystemStats current;
  final double blend;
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
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        _CellHeader(
          label: 'CPU',
          trailing: Text(
            reading,
            maxLines: 1,
            style: _metricStyle(
              colors,
              color: usage != null
                  ? _loadTextColor(colors, usage)
                  : colors.textSecondary,
            ),
          ),
        ),
        SizedBox(height: compact ? 3 : 4),
        Expanded(
          child: CustomPaint(
            painter: _CpuCoresPainter(
              cores: cores,
              coreSlots: slots,
              accent: theme.accent,
              warning: colors.performanceWarning,
              hot: colors.performanceBad,
              track: colors.hairlineSoft.withValues(alpha: 0.28),
            ),
          ),
        ),
      ],
    );
  }
}

class _GpuCell extends StatelessWidget {
  const _GpuCell({
    required this.previous,
    required this.current,
    required this.blend,
    this.compact = false,
  });

  final RecentsSystemStats previous;
  final RecentsSystemStats current;
  final double blend;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final usage = current.gpuUsage;
    final freqText = _formatFreq(current.gpuFreqHz, compact: compact);
    final usageText = usage == null ? null : '${(usage * 100).round()}%';
    final freqFraction = lerpDouble(
      previous.gpuFreqFraction ?? current.gpuFreqFraction ?? 0.0,
      current.gpuFreqFraction ?? 0.0,
      blend,
    );

    final secondaryColor = Color.lerp(
      theme.accent,
      colors.performanceGood,
      0.55,
    )!;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        _CellHeader(
          label: 'GPU',
          trailing: Row(
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              if (freqText != null)
                Text(freqText, maxLines: 1, style: _subMetricStyle(colors)),
              if (freqText != null && usageText != null)
                const SizedBox(width: 5),
              Text(
                usageText ?? (freqText == null ? '--' : ''),
                maxLines: 1,
                style: _metricStyle(
                  colors,
                  color: usage != null
                      ? _loadTextColor(colors, usage)
                      : colors.textSecondary,
                ),
              ),
            ],
          ),
        ),
        SizedBox(height: compact ? 3 : 4),
        Expanded(
          child: CustomPaint(
            painter: _GpuChartPainter(
              usageHistory: current.gpuUsageHistory,
              freqHistory: current.gpuFreqHistory,
              freqFraction: current.gpuFreqFraction != null
                  ? freqFraction
                  : null,
              accent: theme.accent,
              freqColor: secondaryColor,
              track: colors.hairlineSoft.withValues(alpha: 0.26),
            ),
          ),
        ),
      ],
    );
  }
}

class _RamCell extends StatelessWidget {
  const _RamCell({
    required this.previous,
    required this.current,
    required this.blend,
    this.compact = false,
  });

  final RecentsSystemStats previous;
  final RecentsSystemStats current;
  final double blend;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final fraction = current.ramFraction;
    final animatedFraction = fraction == null
        ? null
        : lerpDouble(previous.ramFraction ?? fraction, fraction, blend);
    final amountText = _formatRam(
      current.ramUsedBytes,
      current.ramTotalBytes,
      compact: compact,
    );
    final pctText = fraction == null ? null : '${(fraction * 100).round()}%';
    final tint = fraction == null
        ? theme.accent
        : _memoryColor(theme.accent, colors, fraction);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        _CellHeader(
          label: 'RAM',
          trailing: Row(
            mainAxisSize: MainAxisSize.min,
            children: <Widget>[
              if (amountText != null)
                Text(amountText, maxLines: 1, style: _subMetricStyle(colors)),
              if (!compact && amountText != null && pctText != null)
                const SizedBox(width: 5),
              if (!compact || amountText == null)
                Text(
                  pctText ?? '--',
                  maxLines: 1,
                  style: _metricStyle(
                    colors,
                    color: fraction != null
                        ? _ramTextColor(colors, fraction)
                        : colors.textSecondary,
                  ),
                ),
            ],
          ),
        ),
        SizedBox(height: compact ? 3 : 4),
        Expanded(
          child: CustomPaint(
            painter: _RamChartPainter(
              history: current.ramHistory,
              fraction: animatedFraction,
              color: tint,
              track: colors.hairlineSoft.withValues(alpha: 0.26),
              guide: colors.hairlineSoft.withValues(alpha: 0.32),
            ),
          ),
        ),
      ],
    );
  }
}

class _ThermalCell extends StatelessWidget {
  const _ThermalCell({
    required this.previous,
    required this.current,
    required this.blend,
    this.compact = false,
  });

  final RecentsSystemStats previous;
  final RecentsSystemStats current;
  final double blend;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final cpuColor = _thermalColor(
      theme.accent,
      colors,
      current.cpuTempC ?? 40.0,
    );
    final gpuColor = Color.lerp(theme.accent, colors.performanceGood, 0.62)!;
    final batColor = colors.textSecondary;

    final chips = <Widget>[
      if (current.cpuTempC case final temp?)
        _TempReadout(tag: 'C', tempC: temp, dotColor: cpuColor, colors: colors),
      if (current.gpuTempC case final temp?)
        _TempReadout(tag: 'G', tempC: temp, dotColor: gpuColor, colors: colors),
      if (!compact && current.batteryTempC != null)
        _TempReadout(
          tag: 'B',
          tempC: current.batteryTempC!,
          dotColor: batColor,
          colors: colors,
        ),
    ];

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: <Widget>[
        _CellHeader(
          label: 'TEMP',
          trailing: chips.isEmpty
              ? Text(
                  '--',
                  maxLines: 1,
                  style: _metricStyle(colors, color: colors.textSecondary),
                )
              : Row(
                  mainAxisSize: MainAxisSize.min,
                  children: <Widget>[
                    for (var i = 0; i < chips.length; i++) ...[
                      if (i > 0) const SizedBox(width: 5),
                      chips[i],
                    ],
                  ],
                ),
        ),
        SizedBox(height: compact ? 3 : 4),
        Expanded(
          child: CustomPaint(
            painter: _ThermalChartPainter(
              cpuHistory: current.cpuTempHistory,
              gpuHistory: current.gpuTempHistory,
              cpuColor: cpuColor,
              gpuColor: gpuColor,
              warmGuide: colors.performanceWarning.withValues(alpha: 0.34),
              track: colors.hairlineSoft.withValues(alpha: 0.24),
            ),
          ),
        ),
      ],
    );
  }
}

class _TempReadout extends StatelessWidget {
  const _TempReadout({
    required this.tag,
    required this.tempC,
    required this.dotColor,
    required this.colors,
  });

  final String tag;
  final double tempC;
  final Color dotColor;
  final ShellColorScheme colors;

  @override
  Widget build(BuildContext context) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: <Widget>[
        Container(
          width: 4.5,
          height: 4.5,
          decoration: BoxDecoration(shape: BoxShape.circle, color: dotColor),
        ),
        const SizedBox(width: 2.5),
        Text(
          '$tag ${tempC.round()}°',
          maxLines: 1,
          style: _metricStyle(
            colors,
            fontSize: 10.0,
            color: _tempTextColor(colors, tempC),
          ),
        ),
      ],
    );
  }
}

class _CellHeader extends StatelessWidget {
  const _CellHeader({required this.label, required this.trailing});

  final String label;
  final Widget trailing;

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
              color: colors.textTertiary,
              fontSize: 9.5,
              fontWeight: FontWeight.w700,
              letterSpacing: 0.7,
              height: 1,
              decoration: TextDecoration.none,
            ),
          ),
          const SizedBox(width: 4),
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

/// Per-core CPU vertical equalizer bars.
class _CpuCoresPainter extends CustomPainter {
  const _CpuCoresPainter({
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

    final gap = coreSlots <= 8 ? 3.5 : (coreSlots <= 16 ? 2.2 : 1.4);
    final totalGap = gap * (coreSlots - 1);
    final barWidth = ((size.width - totalGap) / coreSlots).clamp(2.0, 20.0);
    final usedWidth = barWidth * coreSlots + totalGap;
    final startX = (size.width - usedWidth) * 0.5;
    final radius = Radius.circular(math.min(barWidth * 0.45, 3.0));

    final trackPaint = Paint()..color = track;
    for (var i = 0; i < coreSlots; i++) {
      final x = startX + i * (barWidth + gap);
      final trackRect = Rect.fromLTWH(x, 0, barWidth, size.height);
      canvas.drawRRect(RRect.fromRectAndRadius(trackRect, radius), trackPaint);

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
      final color = _barColor(value);
      final fillPaint = Paint()
        ..shader = LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: <Color>[color, color.withValues(alpha: 0.52)],
        ).createShader(fillRect);
      canvas.drawRRect(RRect.fromRectAndRadius(fillRect, radius), fillPaint);
    }
  }

  Color _barColor(double load) {
    if (load >= 0.88) {
      return Color.lerp(warning, hot, ((load - 0.88) / 0.12).clamp(0.0, 1.0))!;
    }
    if (load >= 0.65) {
      return Color.lerp(
        accent,
        warning,
        ((load - 0.65) / 0.23).clamp(0.0, 1.0),
      )!;
    }
    return accent;
  }

  @override
  bool shouldRepaint(covariant _CpuCoresPainter oldDelegate) {
    return oldDelegate.coreSlots != coreSlots ||
        oldDelegate.accent != accent ||
        oldDelegate.warning != warning ||
        oldDelegate.hot != hot ||
        oldDelegate.track != track ||
        !_doubleListEquals(oldDelegate.cores, cores);
  }
}

/// GPU utilization sparkline paired with a frequency trace and live gauge bar.
class _GpuChartPainter extends CustomPainter {
  const _GpuChartPainter({
    required this.usageHistory,
    required this.freqHistory,
    required this.freqFraction,
    required this.accent,
    required this.freqColor,
    required this.track,
  });

  final List<double> usageHistory;
  final List<double> freqHistory;
  final double? freqFraction;
  final Color accent;
  final Color freqColor;
  final Color track;

  @override
  void paint(Canvas canvas, Size size) {
    if (size.isEmpty) return;

    final hasFreqBar = freqFraction != null;
    final barHeight = hasFreqBar ? 2.5 : 0.0;
    final chartHeight = math.max(4.0, size.height - (hasFreqBar ? 5.5 : 0.0));
    final chartRect = Rect.fromLTWH(0, 0, size.width, chartHeight);

    _paintSubtleBaseline(canvas, chartRect, track);

    final primary = usageHistory.isNotEmpty ? usageHistory : freqHistory;
    final secondary = usageHistory.isNotEmpty ? freqHistory : const <double>[];

    if (secondary.isNotEmpty) {
      _paintSparkline(
        canvas,
        chartRect,
        secondary,
        color: freqColor.withValues(alpha: 0.65),
        fillAlpha: 0.0,
        strokeWidth: 1.15,
      );
    }
    if (primary.isNotEmpty) {
      _paintSparkline(
        canvas,
        chartRect,
        primary,
        color: usageHistory.isNotEmpty ? accent : freqColor,
        fillAlpha: 0.26,
        strokeWidth: 1.5,
      );
    }

    if (hasFreqBar) {
      _paintGaugeBar(
        canvas,
        Rect.fromLTWH(0, size.height - barHeight, size.width, barHeight),
        freqFraction!.clamp(0.0, 1.0),
        freqColor,
        track,
      );
    }
  }

  @override
  bool shouldRepaint(covariant _GpuChartPainter oldDelegate) {
    return oldDelegate.freqFraction != freqFraction ||
        oldDelegate.accent != accent ||
        oldDelegate.freqColor != freqColor ||
        oldDelegate.track != track ||
        !_doubleListEquals(oldDelegate.usageHistory, usageHistory) ||
        !_doubleListEquals(oldDelegate.freqHistory, freqHistory);
  }
}

/// RAM usage area sparkline paired with an immediate fill bar.
class _RamChartPainter extends CustomPainter {
  const _RamChartPainter({
    required this.history,
    required this.fraction,
    required this.color,
    required this.track,
    required this.guide,
  });

  final List<double> history;
  final double? fraction;
  final Color color;
  final Color track;
  final Color guide;

  @override
  void paint(Canvas canvas, Size size) {
    if (size.isEmpty) return;

    const barHeight = 2.5;
    final chartHeight = math.max(4.0, size.height - 5.5);
    final chartRect = Rect.fromLTWH(0, 0, size.width, chartHeight);

    // Subtle 50% reference line.
    final midY = chartRect.top + chartRect.height * 0.5;
    canvas.drawLine(
      Offset(chartRect.left, midY),
      Offset(chartRect.right, midY),
      Paint()
        ..color = guide
        ..strokeWidth = 0.75,
    );

    if (history.isNotEmpty) {
      _paintSparkline(
        canvas,
        chartRect,
        history,
        color: color,
        fillAlpha: 0.28,
        strokeWidth: 1.5,
      );
    }

    _paintGaugeBar(
      canvas,
      Rect.fromLTWH(0, size.height - barHeight, size.width, barHeight),
      (fraction ?? 0.0).clamp(0.0, 1.0),
      color,
      track,
    );
  }

  @override
  bool shouldRepaint(covariant _RamChartPainter oldDelegate) {
    return oldDelegate.fraction != fraction ||
        oldDelegate.color != color ||
        oldDelegate.track != track ||
        oldDelegate.guide != guide ||
        !_doubleListEquals(oldDelegate.history, history);
  }
}

/// Dual-trace thermal sparkline (CPU + GPU) on a calm fixed 20..95 C scale.
class _ThermalChartPainter extends CustomPainter {
  const _ThermalChartPainter({
    required this.cpuHistory,
    required this.gpuHistory,
    required this.cpuColor,
    required this.gpuColor,
    required this.warmGuide,
    required this.track,
  });

  static const double _minC = 20.0;
  static const double _maxC = 95.0;
  static const double _warmC = 70.0;

  final List<double> cpuHistory;
  final List<double> gpuHistory;
  final Color cpuColor;
  final Color gpuColor;
  final Color warmGuide;
  final Color track;

  static double _normalize(double tempC) =>
      ((tempC - _minC) / (_maxC - _minC)).clamp(0.0, 1.0);

  @override
  void paint(Canvas canvas, Size size) {
    if (size.isEmpty) return;
    final rect = Offset.zero & size;

    _paintSubtleBaseline(canvas, rect, track);

    final warmY = rect.bottom - rect.height * _normalize(_warmC);
    canvas.drawLine(
      Offset(rect.left, warmY),
      Offset(rect.right, warmY),
      Paint()
        ..color = warmGuide
        ..strokeWidth = 0.75,
    );

    if (gpuHistory.isNotEmpty) {
      _paintSparkline(
        canvas,
        rect,
        <double>[for (final c in gpuHistory) _normalize(c)],
        color: gpuColor,
        fillAlpha: cpuHistory.isEmpty ? 0.22 : 0.0,
        strokeWidth: 1.35,
      );
    }
    if (cpuHistory.isNotEmpty) {
      _paintSparkline(
        canvas,
        rect,
        <double>[for (final c in cpuHistory) _normalize(c)],
        color: cpuColor,
        fillAlpha: 0.24,
        strokeWidth: 1.5,
      );
    }
  }

  @override
  bool shouldRepaint(covariant _ThermalChartPainter oldDelegate) {
    return oldDelegate.cpuColor != cpuColor ||
        oldDelegate.gpuColor != gpuColor ||
        oldDelegate.warmGuide != warmGuide ||
        oldDelegate.track != track ||
        !_doubleListEquals(oldDelegate.cpuHistory, cpuHistory) ||
        !_doubleListEquals(oldDelegate.gpuHistory, gpuHistory);
  }
}

void _paintSubtleBaseline(Canvas canvas, Rect rect, Color color) {
  canvas.drawLine(
    Offset(rect.left, rect.bottom - 0.5),
    Offset(rect.right, rect.bottom - 0.5),
    Paint()
      ..color = color
      ..strokeWidth = 0.75,
  );
}

void _paintGaugeBar(
  Canvas canvas,
  Rect rect,
  double fraction,
  Color color,
  Color track,
) {
  final radius = Radius.circular(rect.height * 0.5);
  canvas.drawRRect(
    RRect.fromRectAndRadius(rect, radius),
    Paint()..color = track,
  );
  if (fraction <= 0.005) return;
  final fillRect = Rect.fromLTWH(
    rect.left,
    rect.top,
    math.max(rect.height, rect.width * fraction),
    rect.height,
  );
  canvas.drawRRect(
    RRect.fromRectAndRadius(fillRect, radius),
    Paint()..color = color,
  );
}

/// Paints a right-anchored smooth sparkline (newest sample at [rect.right])
/// with an optional soft gradient fill beneath it and a crisp end dot.
void _paintSparkline(
  Canvas canvas,
  Rect rect,
  List<double> history, {
  required Color color,
  required double fillAlpha,
  required double strokeWidth,
}) {
  if (history.isEmpty || rect.isEmpty) return;

  final capacity = RecentsSystemStats.historyCapacity;
  final usableHeight = math.max(1.0, rect.height - 3.0);
  final step = rect.width / math.max(1, capacity - 1);

  final points = List<Offset>.generate(history.length, (index) {
    final fromEnd = history.length - 1 - index;
    final x = rect.right - fromEnd * step;
    final y =
        rect.top + 1.5 + (1.0 - history[index].clamp(0.0, 1.0)) * usableHeight;
    return Offset(x, y);
  }, growable: false);

  if (points.length == 1) {
    canvas.drawCircle(points.first, 2.0, Paint()..color = color);
    return;
  }

  final line = Path()..moveTo(points.first.dx, points.first.dy);
  for (var i = 0; i < points.length - 1; i++) {
    final p0 = points[i];
    final p1 = points[i + 1];
    final midX = (p0.dx + p1.dx) * 0.5;
    line.cubicTo(midX, p0.dy, midX, p1.dy, p1.dx, p1.dy);
  }

  if (fillAlpha > 0) {
    final area = Path.from(line)
      ..lineTo(points.last.dx, rect.bottom)
      ..lineTo(points.first.dx, rect.bottom)
      ..close();
    canvas.drawPath(
      area,
      Paint()
        ..shader = LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: <Color>[
            color.withValues(alpha: fillAlpha),
            color.withValues(alpha: 0.0),
          ],
        ).createShader(rect),
    );
  }

  canvas.drawPath(
    line,
    Paint()
      ..color = color
      ..style = PaintingStyle.stroke
      ..strokeWidth = strokeWidth
      ..strokeCap = StrokeCap.round
      ..strokeJoin = StrokeJoin.round,
  );

  canvas.drawCircle(points.last, 1.9, Paint()..color = color);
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

TextStyle _metricStyle(
  ShellColorScheme colors, {
  Color? color,
  double fontSize = 10.5,
}) {
  return TextStyle(
    color: color ?? colors.textPrimary,
    fontSize: fontSize,
    fontWeight: FontWeight.w600,
    height: 1,
    decoration: TextDecoration.none,
    fontFeatures: const <FontFeature>[FontFeature.tabularFigures()],
  );
}

TextStyle _subMetricStyle(ShellColorScheme colors) {
  return TextStyle(
    color: colors.textSecondary,
    fontSize: 9.5,
    fontWeight: FontWeight.w500,
    height: 1,
    decoration: TextDecoration.none,
    fontFeatures: const <FontFeature>[FontFeature.tabularFigures()],
  );
}

Color _loadTextColor(ShellColorScheme colors, double load) {
  if (load >= 0.90) return colors.performanceBad;
  if (load >= 0.72) return colors.performanceWarning;
  return colors.textPrimary;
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

Color _thermalColor(Color accent, ShellColorScheme colors, double tempC) {
  if (tempC >= 80.0) return colors.performanceBad;
  if (tempC >= 65.0) return colors.performanceWarning;
  return accent;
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
