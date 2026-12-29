part of 'desktop_system_bar.dart';

/// Date caption plus the ticking clock. The caption re-tints with the
/// wallpaper accent; minute changes crossfade with a small upward slide.
class _ClockModule extends StatelessWidget {
  const _ClockModule({required this.accent, required this.now});

  final WallpaperAccent accent;
  final DateTime now;

  @override
  Widget build(BuildContext context) {
    final time = context.pluginStrings.time(now);
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        AnimatedDefaultTextStyle(
          duration: Motion.wallpaperReveal,
          curve: Motion.standard,
          style: ShellText.systemBarCaption.copyWith(
            color: accent.captionColor(context.shellTheme),
          ),
          child: Text(context.pluginStrings.shortDate(now)),
        ),
        const SizedBox(width: 8),
        AnimatedSwitcher(
          duration: Motion.cardSettle,
          switchInCurve: Motion.standard,
          switchOutCurve: Motion.standard,
          transitionBuilder: (child, animation) => FadeTransition(
            opacity: animation,
            child: SlideTransition(
              position: Tween<Offset>(
                begin: const Offset(0.0, 0.25),
                end: Offset.zero,
              ).animate(animation),
              child: child,
            ),
          ),
          child: Text(
            time,
            key: ValueKey<String>(time),
            // The dashboard button's Material resets the inherited text
            // style, so the clock names the bar's value color itself.
            style: ShellText.systemBarValue.copyWith(
              color: context.shellColors.textPrimary,
            ),
          ),
        ),
      ],
    );
  }
}

/// A compact battery gauge whose cell fills with the wallpaper accent. The
/// charging bolt is drawn inside the cell, leaving the module calm and
/// readable without spending horizontal space on a second status icon.
class _BatteryActionCard extends StatelessWidget {
  const _BatteryActionCard({
    required this.accent,
    required this.status,
    required this.onPressed,
  });

  final WallpaperAccent accent;
  final BatteryStatus status;
  final VoidCallback onPressed;

  @override
  Widget build(BuildContext context) {
    final capacity = status.capacity ?? 0;
    final state = status.charging ? 'charging' : 'discharging';
    final statusLabel = context.pluginStrings.batteryLine(state, capacity);
    return _SystemBarButton(
      key: systemBarBatteryButtonKey,
      accent: accent,
      label: '${context.pluginStrings.batteryTitle}, $statusLabel',
      onPressed: onPressed,
      child: _BatteryModule(accent: accent, status: status),
    );
  }
}

/// A bar card that acts on a tap or click, lit while hovered or focused.
class _SystemBarButton extends StatefulWidget {
  const _SystemBarButton({
    super.key,
    required this.accent,
    required this.label,
    required this.onPressed,
    required this.child,
  });

  final WallpaperAccent accent;
  final String label;
  final VoidCallback onPressed;
  final Widget child;

  @override
  State<_SystemBarButton> createState() => _SystemBarButtonState();
}

class _SystemBarButtonState extends State<_SystemBarButton> {
  var _hovered = false;
  var _focused = false;

  @override
  Widget build(BuildContext context) {
    return Semantics(
      button: true,
      label: widget.label,
      onTap: widget.onPressed,
      child: ExcludeSemantics(
        child: Material(
          type: MaterialType.transparency,
          child: InkWell(
            borderRadius: context.shellTheme.borderRadius(999),
            mouseCursor: context.presentationServices.linkCursor,
            splashFactory: NoSplash.splashFactory,
            overlayColor: WidgetStatePropertyAll(
              ShellMediaColors.transparentDark,
            ),
            onTap: widget.onPressed,
            onHover: (value) => setState(() => _hovered = value),
            onFocusChange: (value) => setState(() => _focused = value),
            child: _SystemBarCard(
              accent: widget.accent,
              highlighted: _hovered || _focused,
              focused: _focused,
              child: widget.child,
            ),
          ),
        ),
      ),
    );
  }
}

class _BatteryModule extends StatelessWidget {
  const _BatteryModule({required this.accent, required this.status});

  final WallpaperAccent accent;
  final BatteryStatus status;

  @override
  Widget build(BuildContext context) {
    final capacity = status.capacity ?? 0;
    final level = (capacity / 100).clamp(0.0, 1.0).toDouble();
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        TweenAnimationBuilder<double>(
          tween: Tween<double>(begin: 0.0, end: level),
          duration: Motion.pill,
          curve: Motion.standard,
          builder: (context, value, _) => RepaintBoundary(
            child: CustomPaint(
              size: const Size(24, 14),
              painter: _BatteryLevelPainter(
                level: value,
                charging: status.charging,
                accent: context.shellTheme.accent,
                outline: accent.captionColor(context.shellTheme),
                foreground: context.shellColors.textPrimary,
                cornerRadiusScale: context.shellTheme.cornerRadiusScale,
              ),
            ),
          ),
        ),
        const SizedBox(width: 7),
        SizedBox(
          width: 34,
          child: Text.rich(
            TextSpan(
              text: context.pluginStrings.numberValue(capacity),
              style: context.shellTheme.text.systemBarValue,
              children: [
                TextSpan(
                  text: context.pluginStrings.percentSign,
                  style: context.shellTheme.text.systemBarCaption.copyWith(
                    color: accent.captionColor(context.shellTheme),
                  ),
                ),
              ],
            ),
            textAlign: TextAlign.right,
            maxLines: 1,
          ),
        ),
      ],
    );
  }
}

/// One load meter: a caption tag naming the source, a sparkline of the recent
/// history, the animated percentage, and an optional direct sensor reading.
/// Identity comes from the tag, never from the line color alone.
class _MeterModule extends StatelessWidget {
  const _MeterModule({
    required this.accent,
    required this.label,
    required this.series,
  });

  final WallpaperAccent accent;
  final String label;
  final LoadSeries series;

  @override
  Widget build(BuildContext context) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        AnimatedDefaultTextStyle(
          duration: Motion.wallpaperReveal,
          curve: Motion.standard,
          style: ShellText.systemBarCaption.copyWith(
            color: accent.captionColor(context.shellTheme),
          ),
          child: Text(label),
        ),
        const SizedBox(width: 6),
        RepaintBoundary(
          child: CustomPaint(
            size: const Size(38, 14),
            painter: _SparklinePainter(
              history: series.history,
              accent: context.shellTheme.accent,
            ),
          ),
        ),
        const SizedBox(width: 7),
        SizedBox(
          width: 34,
          child: Text.rich(
            // A load needs two samples; until then there is no value, not 0 %.
            switch (series.current) {
              final current? => TextSpan(
                text: context.pluginStrings.numberValue(
                  (current * 100).round(),
                ),
                style: ShellText.systemBarValue,
                children: [
                  TextSpan(
                    text: context.pluginStrings.percentSign,
                    style: ShellText.systemBarCaption.copyWith(
                      color: accent.captionColor(context.shellTheme),
                    ),
                  ),
                ],
              ),
              null => const TextSpan(
                text: '–',
                style: ShellText.systemBarValue,
              ),
            },
            textAlign: TextAlign.right,
            maxLines: 1,
          ),
        ),
        if (series.temperatureC case final temperature?) ...[
          const SizedBox(width: 7),
          _TemperatureValue(accent: accent, temperatureC: temperature),
        ],
      ],
    );
  }
}

class _TemperatureValue extends StatelessWidget {
  const _TemperatureValue({required this.accent, required this.temperatureC});

  final WallpaperAccent accent;
  final double temperatureC;

  @override
  Widget build(BuildContext context) {
    return Text.rich(
      TextSpan(
        text: context.pluginStrings.numberValue(temperatureC.round()),
        style: ShellText.systemBarValue,
        children: [
          TextSpan(
            text: context.pluginStrings.celsiusUnit,
            style: ShellText.systemBarCaption.copyWith(
              color: accent.captionColor(context.shellTheme),
            ),
          ),
        ],
      ),
      maxLines: 1,
    );
  }
}

/// A borderless translucent pill hosting one system bar module. The softly
/// top-lit gradient animates between wallpaper accents at the wallpaper
/// reveal's pace so the bar re-themes as part of the same gesture.
class _SystemBarCard extends StatelessWidget {
  const _SystemBarCard({
    required this.accent,
    required this.child,
    this.highlighted = false,
    this.focused = false,
    this.padding = const EdgeInsets.symmetric(horizontal: 12),
  });

  final WallpaperAccent accent;
  final Widget child;
  final bool highlighted;
  final bool focused;
  final EdgeInsetsGeometry padding;

  @override
  Widget build(BuildContext context) {
    final theme = ShellTheme.of(context);
    // The card is the bar's own outer shape.
    final radius = theme.outerBorderRadius(999);
    final cardFillTop = accent.cardFillTop(theme);
    final cardFill = accent.cardFill(theme);
    final topFill = highlighted
        ? Color.lerp(cardFillTop, theme.accent, 0.12)!
        : cardFillTop;
    final bottomFill = highlighted
        ? Color.lerp(cardFill, theme.accent, 0.08)!
        : cardFill;
    return ShellBackdropBlur(
      blur: theme.effectiveCardOpacity < 1.0,
      grouped: BackdropGroup.of(context) != null,
      borderRadius: radius,
      // The bar often lands on fractional physical pixels at scaled output
      // factors. Preserve the wallpaper beneath the rounded clip's
      // antialiasing fringe instead of replacing partial coverage with the
      // filter layer's transparent black.
      blendMode: BlendMode.srcOver,
      child: RepaintBoundary(
        child: AnimatedContainer(
          duration: Motion.wallpaperReveal,
          curve: Motion.standard,
          padding: padding,
          decoration: BoxDecoration(
            gradient: LinearGradient(
              begin: Alignment.topCenter,
              end: Alignment.bottomCenter,
              colors: [theme.cardColor(topFill), theme.cardColor(bottomFill)],
            ),
            borderRadius: radius,
            border: focused
                ? Border.all(color: theme.accent.withValues(alpha: 0.78))
                : null,
          ),
          alignment: Alignment.center,
          child: child,
        ),
      ),
    );
  }
}

/// One-shot mount transition for a pill: it springs in from the trailing
/// edge, staggered by [index], while its main-axis extent grows so the
/// neighbouring pills glide instead of jumping. Costs nothing once settled.
class _SystemBarEntrance extends StatefulWidget {
  const _SystemBarEntrance({
    required this.index,
    required this.horizontal,
    required this.child,
    super.key,
  });

  final int index;
  final bool horizontal;
  final Widget child;

  @override
  State<_SystemBarEntrance> createState() => _SystemBarEntranceState();
}

class _SystemBarEntranceState extends State<_SystemBarEntrance>
    with SingleTickerProviderStateMixin {
  static const double _slideDistance = 12.0;
  static const Duration _stagger = Duration(milliseconds: 60);

  late final AnimationController _controller = AnimationController.unbounded(
    vsync: this,
  );
  Timer? _delay;

  @override
  void initState() {
    super.initState();
    _delay = Timer(_stagger * widget.index, () {
      if (mounted) {
        springTo(_controller, 1.0, telemetryLabel: 'system_bar_entrance');
      }
    });
  }

  @override
  void dispose() {
    _delay?.cancel();
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return AnimatedBuilder(
      animation: _controller,
      builder: (context, child) {
        final t = _controller.value;
        final travel = (1.0 - t) * _slideDistance;
        return Align(
          alignment: widget.horizontal
              ? Alignment.centerRight
              : Alignment.bottomCenter,
          widthFactor: widget.horizontal ? unit(t) : null,
          heightFactor: widget.horizontal ? null : unit(t),
          child: Opacity(
            opacity: unit(t),
            child: Transform.translate(
              offset: widget.horizontal
                  ? Offset(travel, 0.0)
                  : Offset(0.0, travel),
              child: child,
            ),
          ),
        );
      },
      child: widget.child,
    );
  }
}

/// Paints the CPU load history as an accent polyline over a gradient fill.
/// The newest sample hugs the trailing edge and the line slides left as the
/// window fills. Uses only direct-draw-safe primitives (path clip with a
/// linear-gradient rect, plus a solid filled ribbon path) so telemetry updates
/// stay off Impeller's MSAA fallback path.
class _SparklinePainter extends CustomPainter {
  const _SparklinePainter({required this.history, required this.accent});

  final List<double> history;
  final Color accent;

  @override
  void paint(Canvas canvas, Size size) {
    paintSparkline(canvas, size, history: history, accent: accent);
  }

  @override
  bool shouldRepaint(covariant _SparklinePainter oldDelegate) {
    return oldDelegate.history != history || oldDelegate.accent != accent;
  }
}

/// Draws a small battery silhouette with an animated charge fill and an
/// integrated bolt. All geometry is vector-based so the gauge stays crisp at
/// fractional desktop scale factors.
class _BatteryLevelPainter extends CustomPainter {
  const _BatteryLevelPainter({
    required this.level,
    required this.charging,
    required this.accent,
    required this.outline,
    required this.foreground,
    required this.cornerRadiusScale,
  });

  final double level;
  final bool charging;
  final Color accent;
  final Color outline;
  final Color foreground;
  final double cornerRadiusScale;

  @override
  void paint(Canvas canvas, Size size) {
    final body = RRect.fromRectAndRadius(
      Rect.fromLTWH(0.75, 1.25, size.width - 4.0, size.height - 2.5),
      Radius.circular(3.0 * cornerRadiusScale),
    );
    canvas.drawRRect(
      body,
      Paint()
        ..color = outline
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.35,
    );
    canvas.drawRRect(
      RRect.fromRectAndRadius(
        Rect.fromLTWH(
          size.width - 2.55,
          size.height * 0.34,
          1.8,
          size.height * 0.32,
        ),
        Radius.circular(0.8 * cornerRadiusScale),
      ),
      Paint()..color = outline,
    );

    final fillBounds = Rect.fromLTWH(
      body.left + 2.0,
      body.top + 2.0,
      math.max(0.0, (body.width - 4.0) * level.clamp(0.0, 1.0)),
      body.height - 4.0,
    );
    if (fillBounds.width > 0.0) {
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          fillBounds,
          Radius.circular(1.5 * cornerRadiusScale),
        ),
        Paint()..color = accent,
      );
    }

    if (charging) {
      final center = body.center;
      final bolt = Path()
        ..moveTo(center.dx + 0.6, body.top + 1.7)
        ..lineTo(center.dx - 3.0, center.dy + 0.4)
        ..lineTo(center.dx - 0.6, center.dy + 0.4)
        ..lineTo(center.dx - 1.5, body.bottom - 1.6)
        ..lineTo(center.dx + 3.0, center.dy - 0.8)
        ..lineTo(center.dx + 0.5, center.dy - 0.8)
        ..close();
      canvas.drawPath(bolt, Paint()..color = foreground);
    }
  }

  @override
  bool shouldRepaint(covariant _BatteryLevelPainter oldDelegate) {
    return oldDelegate.level != level ||
        oldDelegate.charging != charging ||
        oldDelegate.accent != accent ||
        oldDelegate.outline != outline ||
        oldDelegate.foreground != foreground ||
        oldDelegate.cornerRadiusScale != cornerRadiusScale;
  }
}

/// Maps [history] (oldest first, 0-1 values) onto sparkline points inside
/// [size]. The newest sample sits on the right edge; a partial history leaves
/// the left side empty so the line grows leftward as samples arrive.
@visibleForTesting
List<Offset> sparklinePoints(List<double> history, Size size) {
  final coords = sparklinePointCoords(
    history,
    size.width,
    size.height,
    capacity: LoadSeries.capacity,
  );
  return List<Offset>.generate(
    coords.length,
    (index) => Offset(coords[index].x, coords[index].y),
    growable: false,
  );
}

/// Paints a direct-draw-safe sparkline using a path-clipped linear-gradient
/// fill rect and a solid-filled stroke ribbon path.
@visibleForTesting
void paintSparkline(
  Canvas canvas,
  Size size, {
  required List<double> history,
  required Color accent,
}) {
  final coords = sparklinePointCoords(
    history,
    size.width,
    size.height,
    capacity: LoadSeries.capacity,
  );
  if (coords.length < 2) {
    return;
  }
  final fillVertices = sparklineFillPolygon(coords, size.height);
  if (fillVertices != null) {
    canvas
      ..save()
      ..clipPath(_polygonToPath(fillVertices))
      ..drawRect(
        Rect.fromLTRB(coords.first.x, 0.0, coords.last.x, size.height),
        Paint()
          ..shader = LinearGradient(
            begin: Alignment.topCenter,
            end: Alignment.bottomCenter,
            colors: [
              accent.withValues(alpha: 0.35),
              accent.withValues(alpha: 0.0),
            ],
          ).createShader(Offset.zero & size),
      )
      ..restore();
  }
  final strokeVertices = sparklineStrokePolygon(
    coords,
    strokeWidth: defaultSparklineStrokeWidth,
  );
  if (strokeVertices.length >= 3) {
    canvas.drawPath(
      _polygonToPath(strokeVertices),
      Paint()
        ..color = accent
        ..isAntiAlias = true,
    );
  }
}

Path _polygonToPath(List<SparklinePoint> vertices) {
  final path = Path()..moveTo(vertices.first.x, vertices.first.y);
  for (var i = 1; i < vertices.length; i += 1) {
    path.lineTo(vertices[i].x, vertices[i].y);
  }
  path.close();
  return path;
}
