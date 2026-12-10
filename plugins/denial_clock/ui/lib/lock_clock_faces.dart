part of 'clock_face.dart';

/// Foreground opacity for secondary lock clock elements (separators, weekday,
/// degree symbol and location), matching the under-display fingerprint ring.
const double lockClockSecondaryAlpha = 0.55;

const String _placeholderWeather = '- °C';
const String _placeholderLocation = 'Nowhere';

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
  });

  final HomeClockInfo clock;
  final bool showStatus;
  final String? caption;
  final Set<HomeClockPart> parts;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final now = clock.now;
    final pieces = _clockTimePieces(context, now);
    final shortWeekday = localizedShortWeekday(l10n, now.weekday);
    final dd = now.day.toString().padLeft(2, '0');
    final mm = now.month.toString().padLeft(2, '0');
    final bright = ShellMediaColors.lightForeground;
    final crisp = ShellMediaColors.lightForeground.withValues(alpha: 0.94);
    final semi = ShellMediaColors.lightForeground.withValues(
      alpha: lockClockSecondaryAlpha,
    );

    return LayoutBuilder(
      builder: (context, constraints) {
        final displaySize = math
            .min(constraints.maxWidth * 0.24, constraints.maxHeight / 3.95)
            .clamp(36.0, 220.0)
            .toDouble();
        final detailScale = (displaySize / 88.0).clamp(0.85, 1.65).toDouble();
        final smallSize = (displaySize * 0.21).clamp(12.0, 42.0).toDouble();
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
                  _SunGlyph(size: smallSize * 1.12, color: crisp),
                  SizedBox(width: smallSize * 0.50),
                  Text(_placeholderWeather, style: glanceStyle),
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
                  padding: EdgeInsets.only(top: displaySize * 0.10),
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
              Text.rich(
                TextSpan(
                  style: displayStyle,
                  children: [
                    TextSpan(
                      text: dd,
                      style: TextStyle(color: crisp),
                    ),
                    TextSpan(
                      text: '/',
                      style: TextStyle(color: semi),
                    ),
                    TextSpan(
                      text: mm,
                      style: TextStyle(color: crisp),
                    ),
                  ],
                ),
                maxLines: 1,
                softWrap: false,
              ),
              SizedBox(width: displaySize * 0.12),
              Padding(
                padding: EdgeInsets.only(top: displaySize * 0.10),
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
            crossAxisAlignment: CrossAxisAlignment.center,
            children: [
              Text(
                '-',
                maxLines: 1,
                softWrap: false,
                style: displayStyle.copyWith(color: bright, height: 0.82),
              ),
              SizedBox(width: displaySize * 0.06),
              SizedBox(
                height: displaySize * 0.80,
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisAlignment: MainAxisAlignment.spaceBetween,
                  children: [
                    Padding(
                      padding: EdgeInsets.only(top: displaySize * 0.02),
                      child: Text(
                        '°C',
                        maxLines: 1,
                        softWrap: false,
                        style: displayStyle.copyWith(
                          color: semi,
                          fontSize: displaySize * 0.36,
                          height: 1.0,
                          letterSpacing: 0,
                          fontVariations: const [
                            FontVariation.weight(420),
                            FontVariation.width(100),
                            FontVariation.opticalSize(20),
                          ],
                        ),
                      ),
                    ),
                    Padding(
                      padding: EdgeInsets.only(
                        left: displaySize * 0.10,
                        bottom: displaySize * 0.02,
                      ),
                      child: _SunGlyph(size: displaySize * 0.36, color: crisp),
                    ),
                  ],
                ),
              ),
            ],
          ),
        );

        final locationRow = _clockPart(
          parts,
          HomeClockPart.date,
          Text(
            _placeholderLocation,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            softWrap: false,
            style: locationStyle,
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

        return SizedBox.expand(
          child: Align(
            alignment: Alignment.topLeft,
            child: FittedBox(
              fit: BoxFit.scaleDown,
              alignment: Alignment.topLeft,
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
                  SizedBox(height: displaySize * 0.14),
                  locationRow,
                  if (statusRow != null) ...[
                    SizedBox(height: displaySize * 0.08),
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
                  _SunGlyph(size: subSize * 1.1, color: semi),
                  SizedBox(width: subSize * 0.45),
                  Text(
                    '$_placeholderWeather  ·  $_placeholderLocation',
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
                  _SunGlyph(size: metaSize * 1.1, color: semi),
                  SizedBox(width: metaSize * 0.4),
                  Text(
                    '$_placeholderWeather · ${_placeholderLocation.toUpperCase()}',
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

/// Crisp geometric sun icon (full center disc with eight short radial rays)
/// that scales cleanly at any size without depending on icon font baselines.
class _SunGlyph extends StatelessWidget {
  const _SunGlyph({required this.size, required this.color});

  final double size;
  final Color color;

  @override
  Widget build(BuildContext context) {
    return SizedBox.square(
      dimension: size,
      child: CustomPaint(painter: _SunGlyphPainter(color: color)),
    );
  }
}

class _SunGlyphPainter extends CustomPainter {
  const _SunGlyphPainter({required this.color});

  final Color color;

  @override
  void paint(Canvas canvas, Size size) {
    final center = Offset(size.width / 2, size.height / 2);
    final radius = math.min(size.width, size.height) / 2;
    final fill = Paint()
      ..color = color
      ..style = PaintingStyle.fill
      ..isAntiAlias = true;
    final stroke = Paint()
      ..color = color
      ..style = PaintingStyle.stroke
      ..strokeWidth = (radius * 0.19).clamp(1.3, 4.0).toDouble()
      ..strokeCap = StrokeCap.round
      ..isAntiAlias = true;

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

  @override
  bool shouldRepaint(covariant _SunGlyphPainter oldDelegate) =>
      oldDelegate.color != color;
}
