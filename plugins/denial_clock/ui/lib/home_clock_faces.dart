part of 'clock_face.dart';

/// Under what sits on the wallpaper itself: the shadow the names of apps have,
/// and a tight one that keeps thin strokes in sight on a white wallpaper.
const List<Shadow> _wallpaperShadows = [
  Shadow(color: ShellMediaColors.shadow, blurRadius: 8, offset: Offset(0, 1)),
  Shadow(color: ShellMediaColors.shadow, blurRadius: 1.5),
];

/// A clock on home in one of the looks people add from the widget picker;
/// [HomeClockFace.classic] is [HomeClockWidget].
///
/// None of them moves by itself: they draw again with a new [clock] or
/// [alarm] and cost nothing in between. Without weather, or without an alarm,
/// a face leaves it out and closes the gap.
class HomeClockFaceView extends StatelessWidget {
  const HomeClockFaceView({
    super.key,
    required this.face,
    required this.clock,
    this.alarm,
  });

  final HomeClockFace face;
  final HomeClockInfo clock;

  /// When the next alarm rings; null without one. Only the faces that
  /// [showsAlarm] draw it.
  final DateTime? alarm;

  static bool showsAlarm(HomeClockFace face) =>
      face == HomeClockFace.today || face == HomeClockFace.dial;

  @override
  Widget build(BuildContext context) {
    // One that rang is over, whenever its clock says so.
    final next = alarm != null && alarm!.isAfter(clock.now) ? alarm : null;
    return switch (face) {
      HomeClockFace.classic => HomeClockWidget(clock: clock),
      HomeClockFace.glance => _GlanceFace(clock: clock),
      HomeClockFace.today => _TodayFace(clock: clock, alarm: next),
      HomeClockFace.dial => _DialFace(clock: clock, alarm: next),
      HomeClockFace.stack => _StackFace(clock: clock),
      HomeClockFace.sky => _SkyFace(clock: clock),
    };
  }
}

/// Time and date at one end, the weather at the other, on the wallpaper.
/// Without weather the date takes its end.
class _GlanceFace extends StatelessWidget {
  const _GlanceFace({required this.clock});

  final HomeClockInfo clock;

  @override
  Widget build(BuildContext context) {
    final now = clock.now;
    final weather = clock.weather;
    final l10n = context.l10n;
    return LayoutBuilder(
      builder: (context, constraints) {
        final size = math
            .min(constraints.maxWidth * 0.16, constraints.maxHeight * 0.54)
            .clamp(36.0, 104.0)
            .toDouble();
        final large = TextStyle(
          color: ShellMediaColors.lightForeground,
          fontSize: size,
          height: 1,
          fontWeight: FontWeight.w300,
          shadows: _wallpaperShadows,
        );
        final small = TextStyle(
          color: ShellMediaColors.lightForeground,
          fontSize: _scaled(17, size / 80, 14, 21),
          height: 1.2,
          fontWeight: FontWeight.w500,
          shadows: _wallpaperShadows,
        );
        final gap = SizedBox(height: size * 0.08);
        final time = _FittedLine(_timeSpan(context, now, large));
        final Widget end;
        if (weather.available) {
          end = Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.end,
            children: [
              _WeatherReading(
                weather: weather,
                style: large,
                shadows: _wallpaperShadows,
              ),
              gap,
              _Line(_placeOrCondition(l10n, weather), small),
            ],
          );
        } else {
          end = Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.end,
            children: [
              _FittedLine(
                TextSpan(
                  text: localizedWeekday(l10n, now.weekday),
                  style: small.copyWith(fontSize: small.fontSize! * 1.45),
                ),
                alignment: Alignment.centerRight,
              ),
              gap,
              _FittedLine(
                TextSpan(text: _dayAndMonth(context, now), style: small),
                alignment: Alignment.centerRight,
              ),
            ],
          );
        }
        return _FitHeight(
          constraints: constraints,
          padding: EdgeInsets.symmetric(horizontal: size * 0.08),
          child: Row(
            children: [
              Expanded(
                child: weather.available
                    ? Column(
                        mainAxisSize: MainAxisSize.min,
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          time,
                          gap,
                          _FittedLine(
                            TextSpan(
                              text: localizedLongDate(context, now),
                              style: small,
                            ),
                          ),
                        ],
                      )
                    : time,
              ),
              SizedBox(width: size * 0.3),
              Expanded(child: end),
            ],
          ),
        );
      },
    );
  }
}

/// A card with a corner for each: the date, the weather, the time and the
/// next alarm. Too narrow for two along the bottom, the alarm sits on the
/// time.
class _TodayFace extends StatelessWidget {
  const _TodayFace({required this.clock, required this.alarm});

  final HomeClockInfo clock;
  final DateTime? alarm;

  @override
  Widget build(BuildContext context) {
    final now = clock.now;
    final weather = clock.weather;
    final l10n = context.l10n;
    final colors = context.shellColors;
    return _FaceCard(
      builder: (context, constraints) {
        final width = constraints.maxWidth;
        final height = constraints.maxHeight;
        final narrow = width < 300;
        final size = math
            .min(width * (narrow ? 0.38 : 0.27), height * 0.48)
            .clamp(36.0, 160.0)
            .toDouble();
        final scale = math.min(width / (narrow ? 230 : 500), height / 260);
        final reading = TextStyle(
          color: colors.panelText,
          fontSize: _scaled(46, scale, 22, 56),
          height: 1,
          fontWeight: FontWeight.w300,
        );
        final weekday = reading.fontSize! * 0.62;
        final strong = TextStyle(
          color: colors.panelText,
          fontSize: _scaled(20, scale, 15, 26),
          height: 1.25,
          fontWeight: FontWeight.w600,
        );
        final soft = TextStyle(
          color: colors.textSecondary,
          fontSize: _scaled(18, scale, 13, 23),
          height: 1.25,
          fontWeight: FontWeight.w500,
        );
        final gap = SizedBox(height: soft.fontSize! * 0.3);
        final time = _FittedLine(
          _timeSpan(
            context,
            now,
            TextStyle(
              color: colors.panelText,
              fontSize: size,
              height: 1,
              fontWeight: FontWeight.w300,
            ),
          ),
        );
        final alarm = this.alarm == null
            ? null
            : _AlarmLine(
                alarm: this.alarm!,
                now: now,
                style: strong,
                color: _markColor(context.shellTheme, colors),
              );
        return _FitHeight(
          constraints: constraints,
          fill: true,
          child: Column(
            mainAxisAlignment: MainAxisAlignment.spaceBetween,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        _FittedLine(
                          TextSpan(
                            text: localizedWeekday(l10n, now.weekday),
                            // A line as high as the weather's beside it.
                            style: reading.copyWith(
                              fontSize: weekday,
                              height: reading.fontSize! / weekday,
                              fontWeight: FontWeight.w500,
                            ),
                          ),
                        ),
                        gap,
                        _FittedLine(
                          TextSpan(
                            text: _dayAndMonth(context, now),
                            style: soft,
                          ),
                        ),
                      ],
                    ),
                  ),
                  if (weather.available) ...[
                    SizedBox(width: strong.fontSize! * 0.6),
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.end,
                        children: [
                          _WeatherReading(weather: weather, style: reading),
                          gap,
                          _Line(_placeOrCondition(l10n, weather), soft),
                        ],
                      ),
                    ),
                  ],
                ],
              ),
              SizedBox(height: soft.fontSize! * 0.5),
              if (narrow) ...[
                if (alarm != null) ...[
                  Align(alignment: Alignment.centerLeft, child: alarm),
                  SizedBox(height: soft.fontSize! * 0.3),
                ],
                time,
              ] else
                Row(
                  crossAxisAlignment: CrossAxisAlignment.end,
                  children: [
                    Expanded(flex: 3, child: time),
                    SizedBox(width: strong.fontSize!),
                    Expanded(
                      flex: 2,
                      child: Padding(
                        // On the baseline of the time.
                        padding: EdgeInsets.only(bottom: size * 0.12),
                        child: Align(
                          alignment: Alignment.bottomRight,
                          heightFactor: 1,
                          child: alarm,
                        ),
                      ),
                    ),
                  ],
                ),
            ],
          ),
        );
      },
    );
  }
}

/// Two hands on a round card, with a dot on the rim where they will be when
/// the next alarm rings. The date and the alarm go under it or, on a wide
/// tile, beside it; a small one is the dial alone.
class _DialFace extends StatelessWidget {
  const _DialFace({required this.clock, required this.alarm});

  final HomeClockInfo clock;
  final DateTime? alarm;

  @override
  Widget build(BuildContext context) {
    final now = clock.now;
    final alarm = this.alarm;
    final colors = context.shellColors;
    final theme = context.shellTheme;
    final dial = AspectRatio(
      aspectRatio: 1,
      child: Semantics(
        label: localizedTime(context, now),
        child: CustomPaint(
          painter: _DialPainter(
            minutes: now.hour * 60 + now.minute,
            // The rim has twelve hours: a later alarm would point at the
            // wrong time of day.
            alarmMinutes:
                alarm != null &&
                    alarm.difference(now) < const Duration(hours: 12)
                ? alarm.hour * 60 + alarm.minute
                : null,
            face: _cardColor(theme, colors),
            edge: colors.hairline,
            hands: colors.panelText,
            marks: colors.textSecondary,
            accent: _markColor(theme, colors),
          ),
        ),
      ),
    );
    return LayoutBuilder(
      builder: (context, constraints) {
        final width = constraints.maxWidth;
        final height = constraints.maxHeight;
        final style = TextStyle(
          color: ShellMediaColors.lightForeground,
          fontSize: _scaled(17, math.min(width, height) / 270, 14, 24),
          height: 1.25,
          fontWeight: FontWeight.w500,
          shadows: _wallpaperShadows,
        );
        final date = _FittedLine(
          TextSpan(text: localizedShortDate(context, now), style: style),
          alignment: Alignment.center,
        );
        final next = alarm == null
            ? null
            : _AlarmLine(
                alarm: alarm,
                now: now,
                style: style,
                color: ShellMediaColors.lightForeground,
                shadows: _wallpaperShadows,
              );
        final gap = style.fontSize! * 0.6;
        if (width >= height * 1.5) {
          return Row(
            children: [
              dial,
              SizedBox(width: gap * 1.6),
              Expanded(
                child: _FitHeight(
                  constraints: BoxConstraints(
                    maxWidth: math.max(1, width - height - gap * 1.6),
                    maxHeight: height,
                  ),
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      _Line(
                        localizedWeekday(context.l10n, now.weekday),
                        style.copyWith(
                          fontSize: style.fontSize! * 1.25,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      _Line(_dayAndMonth(context, now), style),
                      if (next != null) ...[SizedBox(height: gap), next],
                    ],
                  ),
                ),
              ),
            ],
          );
        }
        // One cell has room for the dial alone.
        if (width < 140 || height < 180) return Center(child: dial);
        return Column(
          children: [
            Expanded(child: Center(child: dial)),
            SizedBox(height: gap),
            Wrap(
              alignment: WrapAlignment.center,
              spacing: gap * 1.6,
              children: [date, ?next],
            ),
          ],
        );
      },
    );
  }
}

class _DialPainter extends CustomPainter {
  const _DialPainter({
    required this.minutes,
    required this.alarmMinutes,
    required this.face,
    required this.edge,
    required this.hands,
    required this.marks,
    required this.accent,
  });

  /// Minutes since midnight.
  final int minutes;
  final int? alarmMinutes;
  final Color face;
  final Color edge;
  final Color hands;
  final Color marks;
  final Color accent;

  @override
  void paint(Canvas canvas, Size size) {
    final center = size.center(Offset.zero);
    final radius = size.shortestSide / 2;
    canvas.drawCircle(center, radius, Paint()..color = face);
    canvas.drawCircle(
      center,
      radius - 0.5,
      Paint()
        ..color = edge
        ..style = PaintingStyle.stroke,
    );

    Offset at(double turn, double distance) =>
        center + Offset.fromDirection((turn - 0.25) * 2 * math.pi, distance);
    Paint line(Color color, double width) => Paint()
      ..color = color
      ..strokeWidth = radius * width
      ..strokeCap = StrokeCap.round;

    for (var hour = 0; hour < 12; hour += 1) {
      final quarter = hour % 3 == 0;
      canvas.drawLine(
        at(hour / 12, radius * 0.88),
        at(hour / 12, radius * (quarter ? 0.77 : 0.83)),
        line(quarter ? hands : marks, quarter ? 0.030 : 0.020),
      );
    }
    if (alarmMinutes case final alarm?) {
      // Between the marks and the edge, clear of both.
      canvas.drawCircle(
        at(alarm % 720 / 720, radius * 0.94),
        radius * 0.042,
        Paint()..color = accent,
      );
    }
    canvas.drawLine(
      center,
      at(minutes % 720 / 720, radius * 0.46),
      line(hands, 0.085),
    );
    canvas.drawLine(
      center,
      at(minutes % 60 / 60, radius * 0.70),
      line(hands, 0.050),
    );
    canvas.drawCircle(center, radius * 0.065, Paint()..color = accent);
  }

  @override
  bool shouldRepaint(covariant _DialPainter old) =>
      old.minutes != minutes ||
      old.alarmMinutes != alarmMinutes ||
      old.face != face ||
      old.edge != edge ||
      old.hands != hands ||
      old.marks != marks ||
      old.accent != accent;
}

/// Hours over minutes, as large as the tile takes, on the wallpaper.
class _StackFace extends StatelessWidget {
  const _StackFace({required this.clock});

  final HomeClockInfo clock;

  @override
  Widget build(BuildContext context) {
    final pieces = _clockTimePieces(context, clock.now);
    return LayoutBuilder(
      builder: (context, constraints) {
        final size = math
            .min(constraints.maxWidth * 0.72, constraints.maxHeight * 0.48)
            .clamp(40.0, 300.0)
            .toDouble();
        final digits = TextStyle(
          fontFamily: ShellText.variableFontFamily,
          color: ShellMediaColors.lightForeground,
          fontSize: size,
          height: 0.82,
          fontFeatures: const [FontFeature.tabularFigures()],
          fontVariations: const [
            FontVariation.weight(640),
            FontVariation.width(100),
            FontVariation.opticalSize(144),
          ],
          shadows: _wallpaperShadows,
        );
        final detail = TextStyle(
          color: ShellMediaColors.lightForeground,
          fontSize: _scaled(17, size / 150, 14, 24),
          height: 1.25,
          fontWeight: FontWeight.w500,
          shadows: _wallpaperShadows,
        );
        return _FitHeight(
          constraints: constraints,
          child: Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              for (final digit in [pieces.hours, pieces.minutes])
                Text(
                  digit,
                  maxLines: 1,
                  softWrap: false,
                  textScaler: TextScaler.noScaling,
                  style: digits,
                ),
              SizedBox(height: size * 0.02),
              _FittedLine(
                TextSpan(
                  text: [
                    localizedShortDate(context, clock.now),
                    ?pieces.period,
                  ].join(' · '),
                  style: detail,
                ),
                alignment: Alignment.center,
              ),
            ],
          ),
        );
      },
    );
  }
}

/// The weather first and the time under it, on the sky outside. Without
/// weather the day takes its place, on a sky of the hour.
class _SkyFace extends StatelessWidget {
  const _SkyFace({required this.clock});

  final HomeClockInfo clock;

  @override
  Widget build(BuildContext context) {
    final now = clock.now;
    final weather = clock.weather;
    final l10n = context.l10n;
    final day = weather.available
        ? weather.isDay
        : now.hour >= 7 && now.hour < 19;
    const ink = ShellMediaColors.lightForeground;
    return _FaceCard(
      gradient: LinearGradient(
        begin: Alignment.topCenter,
        end: Alignment.bottomCenter,
        colors: _skyColors(
          weather.available ? weather.condition : ShellWeatherCondition.clear,
          day: day,
        ),
      ),
      builder: (context, constraints) {
        final width = constraints.maxWidth;
        final height = constraints.maxHeight;
        // One row of cells takes the time beside the weather.
        final short = height < 190;
        final size = math
            .min(width * (short ? 0.26 : 0.38), height * (short ? 0.5 : 0.32))
            .clamp(36.0, 120.0)
            .toDouble();
        final scale = math.min(width / 230, height / (short ? 130 : 290));
        final large = TextStyle(
          color: ink,
          fontSize: size,
          height: 1,
          fontWeight: FontWeight.w300,
        );
        final strong = TextStyle(
          color: ink,
          fontSize: _scaled(18, scale, 14, 24),
          height: 1.25,
          fontWeight: FontWeight.w600,
        );
        final soft = strong.copyWith(
          color: ink.withValues(alpha: 0.86),
          fontSize: _scaled(16, scale, 13, 21),
          fontWeight: FontWeight.w500,
        );
        final condition = localizedWeatherCondition(l10n, weather.condition);
        final top = weather.available
            ? [
                Row(
                  children: [
                    Expanded(
                      child: _FittedLine(
                        TextSpan(text: _degrees(weather), style: large),
                      ),
                    ),
                    SizedBox(width: size * 0.15),
                    _WeatherGlyph(
                      condition: weather.condition,
                      isDay: weather.isDay,
                      size: size * 0.8,
                      color: ink,
                    ),
                  ],
                ),
                SizedBox(height: size * 0.08),
                if (weather.location.isNotEmpty)
                  _Line(weather.location, strong),
                if (condition.isNotEmpty)
                  _Line(condition, weather.location.isEmpty ? strong : soft),
              ]
            : [
                _FittedLine(TextSpan(text: '${now.day}', style: large)),
                SizedBox(height: size * 0.08),
                _Line(localizedWeekday(l10n, now.weekday), strong),
                _Line(localizedMonth(l10n, now.month), soft),
              ];
        final time = _FittedLine(
          _timeSpan(
            context,
            now,
            strong.copyWith(fontSize: size * 0.56, height: 1.1),
          ),
        );
        if (short) {
          return _FitHeight(
            constraints: constraints,
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.end,
              children: [
                Expanded(
                  flex: 3,
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: top,
                  ),
                ),
                SizedBox(width: size * 0.3),
                Expanded(flex: 2, child: time),
              ],
            ),
          );
        }
        return _FitHeight(
          constraints: constraints,
          fill: true,
          child: Column(
            mainAxisAlignment: MainAxisAlignment.spaceBetween,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: top,
              ),
              Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  time,
                  if (weather.available)
                    _FittedLine(
                      TextSpan(
                        text: localizedShortDate(context, now),
                        style: soft,
                      ),
                    ),
                ],
              ),
            ],
          ),
        );
      },
    );
  }
}

/// The sky of [condition], from the top down. Dark enough for white text.
List<Color> _skyColors(ShellWeatherCondition condition, {required bool day}) =>
    switch (condition) {
      ShellWeatherCondition.clear || ShellWeatherCondition.partlyCloudy =>
        day
            ? const [Color(0xff174f97), Color(0xff3b7cc0)]
            : const [Color(0xff0b1230), Color(0xff27356b)],
      ShellWeatherCondition.snow || ShellWeatherCondition.fog =>
        day
            ? const [Color(0xff566679), Color(0xff6c7c92)]
            : const [Color(0xff202a3c), Color(0xff414d63)],
      ShellWeatherCondition.cloudy || ShellWeatherCondition.unknown =>
        day
            ? const [Color(0xff445468), Color(0xff66778c)]
            : const [Color(0xff1a2130), Color(0xff353f52)],
      ShellWeatherCondition.drizzle ||
      ShellWeatherCondition.rain ||
      ShellWeatherCondition.storm =>
        day
            ? const [Color(0xff2c3d52), Color(0xff50657c)]
            : const [Color(0xff131a27), Color(0xff2b3648)],
    };

/// The weather's glyph and temperature on one line.
class _WeatherReading extends StatelessWidget {
  const _WeatherReading({
    required this.weather,
    required this.style,
    this.shadows = const [],
  });

  final HomeWeatherInfo weather;
  final TextStyle style;
  final List<Shadow> shadows;

  @override
  Widget build(BuildContext context) {
    return FittedBox(
      fit: BoxFit.scaleDown,
      alignment: Alignment.centerRight,
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          Semantics(
            label: localizedWeatherCondition(context.l10n, weather.condition),
            child: _WeatherGlyph(
              condition: weather.condition,
              isDay: weather.isDay,
              // As high as the digits, large text included.
              size: MediaQuery.textScalerOf(context).scale(style.fontSize!),
              color: style.color!,
              shadows: shadows,
            ),
          ),
          SizedBox(width: style.fontSize! * 0.22),
          Text(_degrees(weather), maxLines: 1, softWrap: false, style: style),
        ],
      ),
    );
  }
}

/// When [alarm] rings, its weekday too unless that is today.
class _AlarmLine extends StatelessWidget {
  const _AlarmLine({
    required this.alarm,
    required this.now,
    required this.style,
    required this.color,
    this.shadows = const [],
  });

  final DateTime alarm;
  final DateTime now;
  final TextStyle style;

  /// The glyph's.
  final Color color;
  final List<Shadow> shadows;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final time = localizedTime(context, alarm);
    final today =
        alarm.day == now.day &&
        alarm.month == now.month &&
        alarm.year == now.year;
    final text = today
        ? time
        : '${localizedShortWeekday(l10n, alarm.weekday)} $time';
    final letters = MediaQuery.textScalerOf(context).scale(style.fontSize!);
    return Semantics(
      label: l10n.homeClockNextAlarm(text),
      excludeSemantics: true,
      child: FittedBox(
        fit: BoxFit.scaleDown,
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            SizedBox.square(
              dimension: letters * 1.1,
              child: CustomPaint(
                painter: _AlarmGlyphPainter(color: color, shadows: shadows),
              ),
            ),
            SizedBox(width: letters * 0.35),
            Text(text, maxLines: 1, softWrap: false, style: style),
          ],
        ),
      ),
    );
  }
}

class _AlarmGlyphPainter extends CustomPainter {
  const _AlarmGlyphPainter({required this.color, required this.shadows});

  final Color color;
  final List<Shadow> shadows;

  @override
  void paint(Canvas canvas, Size size) => _paintShadowed(
    canvas,
    color,
    shadows,
    (color, blur) {
      final unit = size.shortestSide;
      final stroke = Paint()
        ..color = color
        ..maskFilter = blur
        ..style = PaintingStyle.stroke
        ..strokeWidth = unit * 0.095
        ..strokeCap = StrokeCap.round
        ..strokeJoin = StrokeJoin.round;
      Offset at(double x, double y) => Offset(unit * x, unit * y);
      canvas
        ..drawCircle(at(0.5, 0.55), unit * 0.35, stroke)
        ..drawPath(
          Path()
            ..addPolygon([at(0.5, 0.36), at(0.5, 0.56), at(0.63, 0.65)], false),
          stroke,
        )
        ..drawLine(at(0.07, 0.24), at(0.24, 0.10), stroke)
        ..drawLine(at(0.93, 0.24), at(0.76, 0.10), stroke);
    },
  );

  @override
  bool shouldRepaint(covariant _AlarmGlyphPainter old) =>
      old.color != color || old.shadows != shadows;
}

/// Runs [draw] for each of [shadows], and then for [color] on them.
void _paintShadowed(
  Canvas canvas,
  Color color,
  List<Shadow> shadows,
  void Function(Color color, MaskFilter? blur) draw,
) {
  for (final shadow in shadows) {
    canvas
      ..save()
      ..translate(shadow.offset.dx, shadow.offset.dy);
    draw(shadow.color, MaskFilter.blur(BlurStyle.normal, shadow.blurSigma));
    canvas.restore();
  }
  draw(color, null);
}

/// The accent for small marks on a card: on a light one it is darker, or the
/// pale accents would not show.
Color _markColor(ShellThemeData theme, ShellColorScheme colors) =>
    colors.brightness == Brightness.dark
    ? theme.accent
    : Color.lerp(theme.accent, colors.panelText, 0.45)!;

Color _cardColor(ShellThemeData theme, ShellColorScheme colors) => theme
    .panelColor(colors.panelBackground)
    .withValues(
      alpha: theme.transparencyMode == ShellTransparencyMode.off ? 1 : 0.72,
    );

/// The plate of a face that brings its own background: the shell's panel, or
/// [gradient].
class _FaceCard extends StatelessWidget {
  const _FaceCard({required this.builder, this.gradient});

  final LayoutWidgetBuilder builder;
  final Gradient? gradient;

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: gradient == null ? _cardColor(theme, colors) : null,
        gradient: gradient,
        borderRadius: BorderRadius.circular(theme.scaledRadius(26)),
        border: Border.all(
          color: gradient == null
              ? colors.hairline
              : ShellMediaColors.lightOutline,
        ),
      ),
      child: LayoutBuilder(
        builder: (context, constraints) => Padding(
          padding: EdgeInsets.all(
            (constraints.biggest.shortestSide * 0.075).clamp(12.0, 26.0),
          ),
          child: LayoutBuilder(builder: builder),
        ),
      ),
    );
  }
}

/// [child] in the middle of [constraints] at their width, made smaller when
/// large text takes it past their height. With [fill] it is at least that
/// high.
class _FitHeight extends StatelessWidget {
  const _FitHeight({
    required this.constraints,
    required this.child,
    this.padding = EdgeInsets.zero,
    this.fill = false,
  });

  final BoxConstraints constraints;
  final EdgeInsets padding;
  final bool fill;
  final Widget child;

  @override
  Widget build(BuildContext context) => SizedBox.expand(
    child: FittedBox(
      fit: BoxFit.scaleDown,
      child: ConstrainedBox(
        constraints: BoxConstraints(
          minWidth: constraints.maxWidth,
          maxWidth: constraints.maxWidth,
          minHeight: fill ? constraints.maxHeight : 0,
        ),
        child: Padding(padding: padding, child: child),
      ),
    ),
  );
}

/// One line that is cut short when it does not fit: a name of any length.
class _Line extends StatelessWidget {
  const _Line(this.text, this.style);

  final String text;
  final TextStyle style;

  @override
  Widget build(BuildContext context) => Text(
    text,
    maxLines: 1,
    softWrap: false,
    overflow: TextOverflow.ellipsis,
    style: style,
  );
}

/// One line that gets smaller when it does not fit: a time or a date, which
/// means nothing cut short.
class _FittedLine extends StatelessWidget {
  const _FittedLine(this.text, {this.alignment = Alignment.centerLeft});

  final InlineSpan text;
  final Alignment alignment;

  @override
  Widget build(BuildContext context) => FittedBox(
    fit: BoxFit.scaleDown,
    alignment: alignment,
    child: Text.rich(text, maxLines: 1, softWrap: false),
  );
}

/// [now] in [style], with the morning or afternoon of a 12-hour clock smaller,
/// on the side the language puts it.
TextSpan _timeSpan(BuildContext context, DateTime now, TextStyle style) {
  final time = localizedTime(context, now);
  final period = _clockTimePieces(context, now).period;
  if (period == null) return TextSpan(text: time, style: style);
  // The space beside it is smaller with it.
  final part = RegExp('\\s*${RegExp.escape(period)}\\s*').firstMatch(time)!;
  return TextSpan(
    style: style,
    children: [
      TextSpan(text: time.substring(0, part.start)),
      TextSpan(
        text: part[0],
        style: TextStyle(
          fontSize: style.fontSize! * 0.36,
          fontWeight: FontWeight.w500,
        ),
      ),
      TextSpan(text: time.substring(part.end)),
    ],
  );
}

String _degrees(HomeWeatherInfo weather) => '${weather.temperatureDigits}°';

/// Where the weather is, or what it is like when no place is known.
String _placeOrCondition(AppLocalizations l10n, HomeWeatherInfo weather) =>
    weather.location.isEmpty
    ? localizedWeatherCondition(l10n, weather.condition)
    : weather.location;

/// The long date without its weekday, in the language's own order.
String _dayAndMonth(BuildContext context, DateTime now) => context.l10n
    .longDate('', now.day, localizedMonth(context.l10n, now.month))
    .trim();
