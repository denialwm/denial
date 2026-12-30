part of 'clock_face.dart';

/// Foreground opacity for primary editorial clock glyphs so the wallpaper
/// shows through while remaining clearly brighter than secondary glyphs.
const double _editorialPrimaryAlpha = 0.72;

/// Foreground opacity for secondary lock clock elements (separators, weekday,
/// degree symbol and location), matching the under-display fingerprint ring.
const double lockClockSecondaryAlpha = 0.55;

({String hours, String minutes, String? period}) _clockTimePieces(
  BuildContext context,
  DateTime now,
) {
  final minutes = now.minute.toString().padLeft(2, '0');
  if (isTwentyFourHourClock(context)) {
    return (
      hours: now.hour.toString().padLeft(2, '0'),
      minutes: minutes,
      period: null,
    );
  }
  final l10n = context.l10n;
  final hour12 = now.hour % 12 == 0 ? 12 : now.hour % 12;
  return (
    hours: hour12.toString(),
    minutes: minutes,
    period: now.hour < 12 ? l10n.timeMorning : l10n.timeAfternoon,
  );
}

Widget _clockPart(Set<HomeClockPart> parts, HomeClockPart kind, Widget child) =>
    parts.contains(kind)
    ? child
    : Visibility(
        visible: false,
        maintainState: true,
        maintainAnimation: true,
        maintainSize: true,
        child: child,
      );

/// Left-aligned editorial clock face: crisp top glance line, clean display
/// time, bright DD/MM with semi-transparent slash and top-aligned uppercase
/// weekday, weather with semi-transparent unit and bright sun glyph, and
/// semi-transparent location below.
class _EditorialClockFace extends StatelessWidget {
  const _EditorialClockFace({
    required this.clock,
    required this.showStatus,
    required this.caption,
    required this.parts,
    required this.centeredBlock,
  });

  final HomeClockInfo clock;
  final bool showStatus;
  final String? caption;
  final Set<HomeClockPart> parts;
  final bool centeredBlock;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final now = clock.now;
    final pieces = _clockTimePieces(context, now);
    final shortWeekday = localizedShortWeekday(l10n, now.weekday);
    final conditionLabel = clock.weather.available
        ? localizedWeatherCondition(l10n, clock.weather.condition)
        : '';
    final dd = now.day.toString().padLeft(2, '0');
    final mm = now.month.toString().padLeft(2, '0');
    final bright = ShellMediaColors.lightForeground.withValues(
      alpha: _editorialPrimaryAlpha,
    );
    final crisp = ShellMediaColors.lightForeground.withValues(
      alpha: _editorialPrimaryAlpha,
    );
    final semi = ShellMediaColors.lightForeground.withValues(
      alpha: lockClockSecondaryAlpha,
    );

    return LayoutBuilder(
      builder: (context, constraints) {
        final displaySize = math
            .min(constraints.maxWidth * 0.20, constraints.maxHeight / 3.85)
            .clamp(34.0, 200.0)
            .toDouble();
        final detailScale = (displaySize / 82.0).clamp(0.85, 1.55).toDouble();
        final smallSize = (displaySize * 0.225).clamp(12.0, 40.0).toDouble();
        // Keep opticalSize moderate so Roboto Flex retains clean, even strokes
        // instead of thinning into hairlines at large display sizes.
        final displayStyle = TextStyle(
          fontFamily: ShellText.variableFontFamily,
          fontSize: displaySize,
          height: 0.90,
          fontWeight: FontWeight.w400,
          letterSpacing: 0,
          fontFeatures: const [FontFeature.tabularFigures()],
          fontVariations: const [
            FontVariation.weight(400),
            FontVariation.width(104),
            FontVariation.opticalSize(24),
          ],
        );
        final glanceStyle = TextStyle(
          color: crisp,
          fontSize: smallSize,
          height: 1.12,
          fontWeight: FontWeight.w400,
          letterSpacing: 0,
        );
        final locationStyle = TextStyle(
          color: semi,
          fontSize: (displaySize * 0.195).clamp(12.0, 38.0).toDouble(),
          height: 1.12,
          fontWeight: FontWeight.w400,
          letterSpacing: 0,
        );
        final superscriptStyle = TextStyle(
          fontFamily: ShellText.variableFontFamily,
          color: semi,
          fontSize: (displaySize * 0.27).clamp(14.0, 52.0).toDouble(),
          height: 1.0,
          fontWeight: FontWeight.w400,
          letterSpacing: 0.5,
          fontVariations: const [
            FontVariation.weight(430),
            FontVariation.width(100),
            FontVariation.opticalSize(20),
          ],
        );

        final glance = _clockPart(
          parts,
          HomeClockPart.date,
          Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              if (caption != null) ...[
                Text(
                  caption!,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  softWrap: false,
                  style: locationStyle.copyWith(fontWeight: FontWeight.w500),
                ),
                SizedBox(height: displaySize * 0.06),
              ],
              Row(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.center,
                children: [
                  Text('${now.day} $shortWeekday', style: glanceStyle),
                  SizedBox(width: smallSize * 0.50),
                  if (clock.weather.available) ...[
                    _WeatherGlyph(
                      condition: clock.weather.condition,
                      isDay: clock.weather.isDay,
                      size: smallSize * 1.12,
                      color: crisp,
                    ),
                    SizedBox(width: smallSize * 0.50),
                  ],
                  Text(clock.weather.formattedTemperature, style: glanceStyle),
                  if (conditionLabel.isNotEmpty) ...[
                    SizedBox(width: smallSize * 0.45),
                    Text(
                      conditionLabel,
                      style: glanceStyle.copyWith(color: semi),
                    ),
                  ],
                ],
              ),
            ],
          ),
        );

        final timeRow = _clockPart(
          parts,
          HomeClockPart.time,
          Row(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                '${pieces.hours}:${pieces.minutes}',
                maxLines: 1,
                softWrap: false,
                style: displayStyle.copyWith(color: bright),
              ),
              if (pieces.period != null) ...[
                SizedBox(width: displaySize * 0.10),
                Padding(
                  padding: EdgeInsets.only(top: displaySize * 0.02),
                  child: Text(
                    pieces.period!.toUpperCase(),
                    maxLines: 1,
                    softWrap: false,
                    style: superscriptStyle,
                  ),
                ),
              ],
            ],
          ),
        );

        final dateRow = _clockPart(
          parts,
          HomeClockPart.date,
          Row(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Row(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.center,
                children: [
                  Text(
                    dd,
                    maxLines: 1,
                    softWrap: false,
                    style: displayStyle.copyWith(color: crisp),
                  ),
                  Padding(
                    padding: EdgeInsets.symmetric(
                      horizontal: displaySize * 0.03,
                    ),
                    child: Transform.translate(
                      offset: Offset(0, -displaySize * 0.02),
                      child: Text(
                        '/',
                        maxLines: 1,
                        softWrap: false,
                        style: displayStyle.copyWith(
                          color: semi,
                          fontSize: displaySize * 0.68,
                          height: 0.90,
                        ),
                      ),
                    ),
                  ),
                  Text(
                    mm,
                    maxLines: 1,
                    softWrap: false,
                    style: displayStyle.copyWith(color: crisp),
                  ),
                ],
              ),
              SizedBox(width: displaySize * 0.12),
              Padding(
                padding: EdgeInsets.only(top: displaySize * 0.02),
                child: Text(
                  shortWeekday.toUpperCase(),
                  maxLines: 1,
                  softWrap: false,
                  style: superscriptStyle,
                ),
              ),
            ],
          ),
        );

        final weatherRow = _clockPart(
          parts,
          HomeClockPart.date,
          Row(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                clock.weather.temperatureDigits,
                maxLines: 1,
                softWrap: false,
                style: displayStyle.copyWith(color: bright),
              ),
              SizedBox(width: displaySize * 0.06),
              SizedBox(
                height: displaySize * 0.74,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisAlignment: MainAxisAlignment.spaceBetween,
                  children: [
                    _DegreeCircle(
                      size: displaySize * 0.21,
                      strokeWidth: (displaySize * 0.044)
                          .clamp(1.8, 10.0)
                          .toDouble(),
                      color: semi,
                    ),
                    if (clock.weather.available)
                      Padding(
                        padding: EdgeInsets.only(left: displaySize * 0.14),
                        child: _WeatherGlyph(
                          condition: clock.weather.condition,
                          isDay: clock.weather.isDay,
                          size: displaySize * 0.34,
                          color: crisp,
                        ),
                      ),
                  ],
                ),
              ),
            ],
          ),
        );

        final statusRow = showStatus
            ? _clockPart(
                parts,
                HomeClockPart.status,
                _HomeClockStatus(
                  power: clock.power,
                  thermalReadings: clock.thermalReadings,
                  scale: detailScale,
                  alignment: Alignment.centerLeft,
                  boundedWidth: false,
                ),
              )
            : null;

        final blockAlignment = centeredBlock
            ? Alignment.center
            : Alignment.topLeft;

        return SizedBox.expand(
          child: Align(
            alignment: blockAlignment,
            child: FittedBox(
              fit: BoxFit.scaleDown,
              alignment: blockAlignment,
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  glance,
                  SizedBox(height: displaySize * 0.18),
                  timeRow,
                  SizedBox(height: displaySize * 0.04),
                  dateRow,
                  SizedBox(height: displaySize * 0.04),
                  weatherRow,
                  if (statusRow != null) ...[
                    SizedBox(height: displaySize * 0.14),
                    statusRow,
                  ],
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}

/// Bold two-line vertical stacked clock face (HH over MM).
class _StackedClockFace extends StatelessWidget {
  const _StackedClockFace({
    required this.clock,
    required this.showStatus,
    required this.detailsAbove,
    required this.caption,
    required this.parts,
  });

  final HomeClockInfo clock;
  final bool showStatus;
  final bool detailsAbove;
  final String? caption;
  final Set<HomeClockPart> parts;

  @override
  Widget build(BuildContext context) {
    final pieces = _clockTimePieces(context, clock.now);
    final bright = ShellMediaColors.lightForeground;
    final semi = ShellMediaColors.lightForeground.withValues(
      alpha: lockClockSecondaryAlpha,
    );

    return LayoutBuilder(
      builder: (context, constraints) {
        final digitSize = math
            .min(constraints.maxWidth * 0.38, constraints.maxHeight * 0.35)
            .clamp(50.0, 240.0)
            .toDouble();
        final detailScale = (digitSize / 105.0).clamp(0.9, 1.9).toDouble();
        final dateGap = (digitSize * 0.08).clamp(6.0, 20.0).toDouble();
        final digitStyle = TextStyle(
          fontFamily: ShellText.variableFontFamily,
          color: bright,
          fontSize: digitSize,
          height: 0.86,
          fontWeight: FontWeight.w600,
          letterSpacing: -1.5,
          fontFeatures: const [FontFeature.tabularFigures()],
          fontVariations: const [
            FontVariation.weight(620),
            FontVariation.width(92),
            FontVariation.opticalSize(36),
          ],
        );
        final dateStyle = TextStyle(
          color: semi,
          fontSize: (digitSize * 0.16).clamp(14.0, 42.0).toDouble(),
          height: 1.15,
          fontWeight: FontWeight.w500,
          letterSpacing: 0,
        );

        final date = _clockPart(
          parts,
          HomeClockPart.date,
          Column(
            mainAxisSize: MainAxisSize.min,
            children: [
              if (caption != null) ...[
                Text(
                  caption!,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  softWrap: false,
                  textAlign: TextAlign.center,
                  style: dateStyle.copyWith(
                    fontSize: (digitSize * 0.14).clamp(12.0, 34.0).toDouble(),
                  ),
                ),
                SizedBox(height: dateGap * 0.6),
              ],
              Text(
                localizedLongDate(context, clock.now),
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                softWrap: false,
                textAlign: TextAlign.center,
                style: dateStyle,
              ),
            ],
          ),
        );

        final status = showStatus
            ? _clockPart(
                parts,
                HomeClockPart.status,
                _HomeClockStatus(
                  power: clock.power,
                  thermalReadings: clock.thermalReadings,
                  scale: detailScale,
                  boundedWidth: false,
                ),
              )
            : null;

        final time = _clockPart(
          parts,
          HomeClockPart.time,
          Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.center,
            children: [
              Row(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(
                    pieces.hours,
                    maxLines: 1,
                    softWrap: false,
                    style: digitStyle,
                  ),
                  if (pieces.period != null) ...[
                    SizedBox(width: digitSize * 0.08),
                    Padding(
                      padding: EdgeInsets.only(top: digitSize * 0.10),
                      child: Text(
                        pieces.period!.toUpperCase(),
                        maxLines: 1,
                        softWrap: false,
                        style: dateStyle.copyWith(
                          fontSize: (digitSize * 0.18)
                              .clamp(12.0, 38.0)
                              .toDouble(),
                          letterSpacing: 0.6,
                        ),
                      ),
                    ),
                  ],
                ],
              ),
              Text(
                pieces.minutes,
                maxLines: 1,
                softWrap: false,
                style: digitStyle.copyWith(
                  color: bright.withValues(alpha: 0.90),
                ),
              ),
            ],
          ),
        );

        return SizedBox.expand(
          child: Center(
            child: FittedBox(
              fit: BoxFit.scaleDown,
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.center,
                children: [
                  if (detailsAbove) ...[
                    if (status != null) ...[status, SizedBox(height: dateGap)],
                    date,
                    SizedBox(height: dateGap * 1.4),
                  ],
                  time,
                  if (!detailsAbove) ...[
                    SizedBox(height: dateGap * 1.4),
                    date,
                    if (status != null) ...[
                      SizedBox(height: dateGap * 0.6),
                      status,
                    ],
                  ],
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}

/// Clean, unstretched horizontal clock face with semi-transparent date,
/// weather and location below.
class _CompactClockFace extends StatelessWidget {
  const _CompactClockFace({
    required this.clock,
    required this.showStatus,
    required this.caption,
    required this.parts,
    required this.leftAligned,
  });

  final HomeClockInfo clock;
  final bool showStatus;
  final String? caption;
  final Set<HomeClockPart> parts;
  final bool leftAligned;

  @override
  Widget build(BuildContext context) {
    final pieces = _clockTimePieces(context, clock.now);
    final bright = ShellMediaColors.lightForeground;
    final semi = ShellMediaColors.lightForeground.withValues(
      alpha: lockClockSecondaryAlpha,
    );
    final crossAxis = leftAligned
        ? CrossAxisAlignment.start
        : CrossAxisAlignment.center;
    final alignment = leftAligned ? Alignment.centerLeft : Alignment.center;

    return LayoutBuilder(
      builder: (context, constraints) {
        final timeSize = math
            .min(constraints.maxWidth * 0.28, constraints.maxHeight * 0.44)
            .clamp(46.0, 200.0)
            .toDouble();
        final detailScale = (timeSize / 92.0).clamp(0.9, 1.9).toDouble();
        final gap = (timeSize * 0.10).clamp(6.0, 22.0).toDouble();
        final timeStyle = TextStyle(
          fontFamily: ShellText.variableFontFamily,
          fontSize: timeSize,
          height: 0.94,
          fontWeight: FontWeight.w400,
          letterSpacing: -0.5,
          fontFeatures: const [FontFeature.tabularFigures()],
          fontVariations: const [
            FontVariation.weight(380),
            FontVariation.width(100),
            FontVariation.opticalSize(24),
          ],
        );
        final dateStyle = TextStyle(
          color: semi,
          fontSize: (timeSize * 0.17).clamp(14.0, 40.0).toDouble(),
          height: 1.15,
          fontWeight: FontWeight.w400,
          letterSpacing: 0,
        );
        final subSize = (timeSize * 0.145).clamp(12.0, 34.0).toDouble();

        final time = _clockPart(
          parts,
          HomeClockPart.time,
          Row(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text.rich(
                TextSpan(
                  style: timeStyle,
                  children: [
                    TextSpan(
                      text: pieces.hours,
                      style: TextStyle(color: bright),
                    ),
                    TextSpan(
                      text: ':',
                      style: TextStyle(color: semi),
                    ),
                    TextSpan(
                      text: pieces.minutes,
                      style: TextStyle(color: bright),
                    ),
                  ],
                ),
                maxLines: 1,
                softWrap: false,
              ),
              if (pieces.period != null) ...[
                SizedBox(width: timeSize * 0.10),
                Padding(
                  padding: EdgeInsets.only(top: timeSize * 0.10),
                  child: Text(
                    pieces.period!.toUpperCase(),
                    maxLines: 1,
                    softWrap: false,
                    style: dateStyle.copyWith(
                      fontSize: (timeSize * 0.24).clamp(13.0, 42.0).toDouble(),
                    ),
                  ),
                ),
              ],
            ],
          ),
        );

        final date = _clockPart(
          parts,
          HomeClockPart.date,
          Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: crossAxis,
            children: [
              if (caption != null) ...[
                Text(
                  caption!,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  softWrap: false,
                  style: dateStyle.copyWith(fontSize: subSize),
                ),
                SizedBox(height: gap * 0.5),
              ],
              Text(
                localizedLongDate(context, clock.now),
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                softWrap: false,
                style: dateStyle,
              ),
              SizedBox(height: gap * 0.65),
              Row(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.center,
                children: [
                  if (clock.weather.available) ...[
                    _WeatherGlyph(
                      condition: clock.weather.condition,
                      isDay: clock.weather.isDay,
                      size: subSize * 1.1,
                      color: semi,
                    ),
                    SizedBox(width: subSize * 0.45),
                  ],
                  Text(
                    clock.weather.available && clock.weather.location.isNotEmpty
                        ? '${clock.weather.formattedTemperature}  ·  ${clock.weather.location}'
                        : clock.weather.formattedTemperature,
                    maxLines: 1,
                    softWrap: false,
                    style: dateStyle.copyWith(fontSize: subSize),
                  ),
                ],
              ),
            ],
          ),
        );

        final status = showStatus
            ? _clockPart(
                parts,
                HomeClockPart.status,
                _HomeClockStatus(
                  power: clock.power,
                  thermalReadings: clock.thermalReadings,
                  scale: detailScale,
                  alignment: leftAligned
                      ? Alignment.centerLeft
                      : Alignment.center,
                  boundedWidth: false,
                ),
              )
            : null;

        return SizedBox.expand(
          child: Align(
            alignment: alignment,
            child: FittedBox(
              fit: BoxFit.scaleDown,
              alignment: alignment,
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: crossAxis,
                children: [
                  time,
                  SizedBox(height: gap),
                  date,
                  if (status != null) ...[SizedBox(height: gap * 0.6), status],
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}

/// Technical monospace clock face set in JetBrains Mono.
class _MonoClockFace extends StatelessWidget {
  const _MonoClockFace({
    required this.clock,
    required this.showStatus,
    required this.caption,
    required this.parts,
    required this.leftAligned,
  });

  final HomeClockInfo clock;
  final bool showStatus;
  final String? caption;
  final Set<HomeClockPart> parts;
  final bool leftAligned;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final now = clock.now;
    final pieces = _clockTimePieces(context, now);
    final shortWeekday = localizedShortWeekday(l10n, now.weekday).toUpperCase();
    final dd = now.day.toString().padLeft(2, '0');
    final mm = now.month.toString().padLeft(2, '0');
    final bright = ShellMediaColors.lightForeground;
    final semi = ShellMediaColors.lightForeground.withValues(
      alpha: lockClockSecondaryAlpha,
    );
    final crossAxis = leftAligned
        ? CrossAxisAlignment.start
        : CrossAxisAlignment.center;
    final alignment = leftAligned ? Alignment.centerLeft : Alignment.center;

    return LayoutBuilder(
      builder: (context, constraints) {
        final timeSize = math
            .min(constraints.maxWidth * 0.24, constraints.maxHeight * 0.42)
            .clamp(42.0, 185.0)
            .toDouble();
        final detailScale = (timeSize / 88.0).clamp(0.9, 1.9).toDouble();
        final gap = (timeSize * 0.12).clamp(6.0, 24.0).toDouble();
        final monoStyle = TextStyle(
          fontFamily: ShellText.systemBarFontFamily,
          fontSize: timeSize,
          height: 0.94,
          letterSpacing: -1.5,
          fontFeatures: const [FontFeature.tabularFigures()],
        );
        final metaSize = (timeSize * 0.145).clamp(12.0, 32.0).toDouble();
        final metaStyle = TextStyle(
          fontFamily: ShellText.systemBarFontFamily,
          color: semi,
          fontSize: metaSize,
          height: 1.2,
          fontWeight: FontWeight.w500,
          letterSpacing: 1.2,
          fontFeatures: const [FontFeature.tabularFigures()],
        );

        final time = _clockPart(
          parts,
          HomeClockPart.time,
          Row(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text.rich(
                TextSpan(
                  style: monoStyle,
                  children: [
                    TextSpan(
                      text: pieces.hours,
                      style: TextStyle(
                        color: bright,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    TextSpan(
                      text: ':',
                      style: TextStyle(
                        color: semi,
                        fontWeight: FontWeight.w400,
                      ),
                    ),
                    TextSpan(
                      text: pieces.minutes,
                      style: TextStyle(
                        color: bright,
                        fontWeight: FontWeight.w400,
                      ),
                    ),
                  ],
                ),
                maxLines: 1,
                softWrap: false,
              ),
              if (pieces.period != null) ...[
                SizedBox(width: timeSize * 0.12),
                Padding(
                  padding: EdgeInsets.only(top: timeSize * 0.10),
                  child: Text(
                    pieces.period!.toUpperCase(),
                    maxLines: 1,
                    softWrap: false,
                    style: metaStyle.copyWith(
                      fontSize: (timeSize * 0.22).clamp(12.0, 36.0).toDouble(),
                    ),
                  ),
                ),
              ],
            ],
          ),
        );

        final date = _clockPart(
          parts,
          HomeClockPart.date,
          Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: crossAxis,
            children: [
              if (caption != null) ...[
                Text(
                  caption!.toUpperCase(),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  softWrap: false,
                  style: metaStyle,
                ),
                SizedBox(height: gap * 0.5),
              ],
              Row(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.center,
                children: [
                  Text(
                    '$shortWeekday $dd/$mm · ',
                    maxLines: 1,
                    softWrap: false,
                    style: metaStyle,
                  ),
                  if (clock.weather.available) ...[
                    _WeatherGlyph(
                      condition: clock.weather.condition,
                      isDay: clock.weather.isDay,
                      size: metaSize * 1.1,
                      color: semi,
                    ),
                    SizedBox(width: metaSize * 0.4),
                  ],
                  Text(
                    clock.weather.available && clock.weather.location.isNotEmpty
                        ? '${clock.weather.formattedTemperature} · ${clock.weather.location.toUpperCase()}'
                        : clock.weather.formattedTemperature,
                    maxLines: 1,
                    softWrap: false,
                    style: metaStyle,
                  ),
                ],
              ),
            ],
          ),
        );

        final status = showStatus
            ? _clockPart(
                parts,
                HomeClockPart.status,
                _HomeClockStatus(
                  power: clock.power,
                  thermalReadings: clock.thermalReadings,
                  scale: detailScale,
                  alignment: leftAligned
                      ? Alignment.centerLeft
                      : Alignment.center,
                  boundedWidth: false,
                ),
              )
            : null;

        return SizedBox.expand(
          child: Align(
            alignment: alignment,
            child: FittedBox(
              fit: BoxFit.scaleDown,
              alignment: alignment,
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: crossAxis,
                children: [
                  time,
                  SizedBox(height: gap),
                  date,
                  if (status != null) ...[SizedBox(height: gap * 0.6), status],
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}

/// Crisp geometric degree ring aligned to the top of Editorial's large
/// temperature digits.
class _DegreeCircle extends StatelessWidget {
  const _DegreeCircle({
    required this.size,
    required this.strokeWidth,
    required this.color,
  });

  final double size;
  final double strokeWidth;
  final Color color;

  @override
  Widget build(BuildContext context) {
    return SizedBox.square(
      dimension: size,
      child: CustomPaint(
        painter: _DegreeCirclePainter(strokeWidth: strokeWidth, color: color),
      ),
    );
  }
}

class _DegreeCirclePainter extends CustomPainter {
  const _DegreeCirclePainter({required this.strokeWidth, required this.color});

  final double strokeWidth;
  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    final center = Offset(size.width / 2, size.height / 2);
    final radius = (math.min(size.width, size.height) - strokeWidth) / 2;
    if (radius <= 0) return;
    final paint = Paint()
      ..color = color
      ..style = PaintingStyle.stroke
      ..strokeWidth = strokeWidth
      ..isAntiAlias = true;
    canvas.drawCircle(center, radius, paint);
  }

  @override
  bool shouldRepaint(covariant _DegreeCirclePainter oldDelegate) =>
      oldDelegate.strokeWidth != strokeWidth || oldDelegate.color != color;
}

/// Crisp geometric weather icon that scales cleanly at any size without
/// depending on icon font baselines.
class _WeatherGlyph extends StatelessWidget {
  const _WeatherGlyph({
    required this.condition,
    required this.isDay,
    required this.size,
    required this.color,
    this.shadows = const [],
  });

  final ShellWeatherCondition condition;
  final bool isDay;
  final double size;
  final Color color;
  final List<Shadow> shadows;

  @override
  Widget build(BuildContext context) {
    return SizedBox.square(
      dimension: size,
      child: CustomPaint(
        painter: _WeatherGlyphPainter(
          condition: condition,
          isDay: isDay,
          color: color,
          shadows: shadows,
        ),
      ),
    );
  }
}

class _WeatherGlyphPainter extends CustomPainter {
  const _WeatherGlyphPainter({
    required this.condition,
    required this.isDay,
    required this.color,
    this.shadows = const [],
  });

  final ShellWeatherCondition condition;
  final bool isDay;
  final Color color;
  final List<Shadow> shadows;

  @override
  void paint(Canvas canvas, Size size) => _paintShadowed(
    canvas,
    color,
    shadows,
    (color, blur) => _paintGlyph(canvas, size, color, blur),
  );

  void _paintGlyph(Canvas canvas, Size size, Color color, MaskFilter? blur) {
    final fill = Paint()
      ..color = color
      ..maskFilter = blur
      ..style = PaintingStyle.fill
      ..isAntiAlias = true;
    final strokeWidth = (math.min(size.width, size.height) * 0.095)
        .clamp(1.3, 4.0)
        .toDouble();
    final stroke = Paint()
      ..color = color
      ..maskFilter = blur
      ..style = PaintingStyle.stroke
      ..strokeWidth = strokeWidth
      ..strokeCap = StrokeCap.round
      ..strokeJoin = StrokeJoin.round
      ..isAntiAlias = true;

    switch (condition) {
      case ShellWeatherCondition.clear:
        if (isDay) {
          _drawSun(
            canvas,
            Offset(size.width / 2, size.height / 2),
            math.min(size.width, size.height) / 2,
            fill,
            stroke,
          );
        } else {
          _drawMoon(canvas, size, fill);
        }
      case ShellWeatherCondition.partlyCloudy:
        if (isDay) {
          _drawSun(
            canvas,
            Offset(size.width * 0.68, size.height * 0.34),
            size.width * 0.28,
            fill,
            stroke,
          );
        } else {
          canvas.save();
          canvas.translate(size.width * 0.36, -size.height * 0.04);
          canvas.scale(0.62);
          _drawMoon(canvas, size, fill);
          canvas.restore();
        }
        _drawCloud(canvas, size, yOffset: 0.12, scale: 0.84, fill: fill);
      case ShellWeatherCondition.cloudy:
      case ShellWeatherCondition.unknown:
        _drawCloud(canvas, size, yOffset: 0.04, scale: 0.94, fill: fill);
      case ShellWeatherCondition.fog:
        _drawFog(canvas, size, stroke);
      case ShellWeatherCondition.drizzle:
        _drawCloud(canvas, size, yOffset: -0.10, scale: 0.84, fill: fill);
        _drawRain(canvas, size, stroke, count: 2);
      case ShellWeatherCondition.rain:
        _drawCloud(canvas, size, yOffset: -0.10, scale: 0.84, fill: fill);
        _drawRain(canvas, size, stroke, count: 3);
      case ShellWeatherCondition.snow:
        _drawCloud(canvas, size, yOffset: -0.10, scale: 0.84, fill: fill);
        _drawSnow(canvas, size, fill);
      case ShellWeatherCondition.storm:
        _drawCloud(canvas, size, yOffset: -0.12, scale: 0.84, fill: fill);
        _drawBolt(canvas, size, fill);
    }
  }

  void _drawSun(
    Canvas canvas,
    Offset center,
    double radius,
    Paint fill,
    Paint stroke,
  ) {
    canvas.drawCircle(center, radius * 0.50, fill);
    const rayCount = 8;
    final inner = radius * 0.74;
    final outer = radius * 0.94;
    for (var i = 0; i < rayCount; i++) {
      final angle = i * (2 * math.pi / rayCount);
      final cos = math.cos(angle);
      final sin = math.sin(angle);
      canvas.drawLine(
        Offset(center.dx + cos * inner, center.dy + sin * inner),
        Offset(center.dx + cos * outer, center.dy + sin * outer),
        stroke,
      );
    }
  }

  void _drawMoon(Canvas canvas, Size size, Paint fill) {
    final center = Offset(size.width * 0.50, size.height * 0.50);
    final radius = math.min(size.width, size.height) * 0.38;
    final full = Path()
      ..addOval(Rect.fromCircle(center: center, radius: radius));
    final cutout = Path()
      ..addOval(
        Rect.fromCircle(
          center: Offset(center.dx + radius * 0.45, center.dy - radius * 0.25),
          radius: radius * 0.88,
        ),
      );
    final crescent = Path.combine(PathOperation.difference, full, cutout);
    canvas.drawPath(crescent, fill);
  }

  void _drawCloud(
    Canvas canvas,
    Size size, {
    required double yOffset,
    required double scale,
    required Paint fill,
  }) {
    final w = size.width * scale;
    final h = size.height * scale;
    final dx = (size.width - w) * 0.42;
    final dy = (size.height - h) * 0.5 + size.height * yOffset;
    final baseBottom = dy + h * 0.72;
    final baseHeight = h * 0.30;
    final cloud = Path()
      ..addRRect(
        RRect.fromRectAndRadius(
          Rect.fromLTWH(
            dx + w * 0.08,
            baseBottom - baseHeight,
            w * 0.84,
            baseHeight,
          ),
          Radius.circular(baseHeight * 0.5),
        ),
      )
      ..addOval(
        Rect.fromCircle(
          center: Offset(dx + w * 0.36, baseBottom - baseHeight * 0.88),
          radius: w * 0.22,
        ),
      )
      ..addOval(
        Rect.fromCircle(
          center: Offset(dx + w * 0.62, baseBottom - baseHeight * 0.78),
          radius: w * 0.17,
        ),
      );
    canvas.drawPath(cloud, fill);
  }

  void _drawFog(Canvas canvas, Size size, Paint stroke) {
    final ys = [0.28, 0.50, 0.72];
    final spans = [(0.14, 0.86), (0.08, 0.78), (0.20, 0.90)];
    for (var i = 0; i < ys.length; i++) {
      final y = size.height * ys[i];
      canvas.drawLine(
        Offset(size.width * spans[i].$1, y),
        Offset(size.width * spans[i].$2, y),
        stroke,
      );
    }
  }

  void _drawRain(Canvas canvas, Size size, Paint stroke, {required int count}) {
    final xs = count == 2 ? [0.36, 0.62] : [0.28, 0.50, 0.72];
    for (final x in xs) {
      canvas.drawLine(
        Offset(size.width * x, size.height * 0.72),
        Offset(size.width * (x - 0.07), size.height * 0.90),
        stroke,
      );
    }
  }

  void _drawSnow(Canvas canvas, Size size, Paint fill) {
    final r = (math.min(size.width, size.height) * 0.065)
        .clamp(1.2, 3.2)
        .toDouble();
    for (final point in const [(0.30, 0.80), (0.50, 0.86), (0.70, 0.80)]) {
      canvas.drawCircle(
        Offset(size.width * point.$1, size.height * point.$2),
        r,
        fill,
      );
    }
  }

  void _drawBolt(Canvas canvas, Size size, Paint fill) {
    final bolt = Path()
      ..moveTo(size.width * 0.54, size.height * 0.62)
      ..lineTo(size.width * 0.38, size.height * 0.80)
      ..lineTo(size.width * 0.51, size.height * 0.80)
      ..lineTo(size.width * 0.44, size.height * 0.96)
      ..lineTo(size.width * 0.65, size.height * 0.75)
      ..lineTo(size.width * 0.52, size.height * 0.75)
      ..close();
    canvas.drawPath(bolt, fill);
  }

  @override
  bool shouldRepaint(covariant _WeatherGlyphPainter oldDelegate) =>
      oldDelegate.condition != condition ||
      oldDelegate.isDay != isDay ||
      oldDelegate.color != color ||
      oldDelegate.shadows != shadows;
}
