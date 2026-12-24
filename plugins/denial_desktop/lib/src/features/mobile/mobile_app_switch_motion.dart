/// Pure transition policy and frame sampling for direct app-to-app switches on
/// the mobile primary stage.
enum MobileAppSwitchStyle { none, handoff, reveal, enter }

/// Decides how [MobilePrimaryWindowStage] should animate when the foreground
/// window changes from one app to another.
MobileAppSwitchStyle selectMobileAppSwitchStyle({
  required bool wasVisible,
  required bool isVisible,
  required bool animationsDisabled,
  required bool isTransientToggle,
  required bool outgoingStillOpen,
}) {
  if (!wasVisible || !isVisible || animationsDisabled || isTransientToggle) {
    return MobileAppSwitchStyle.none;
  }
  return outgoingStillOpen
      ? MobileAppSwitchStyle.handoff
      : MobileAppSwitchStyle.reveal;
}

/// Visual state of both layers at one instant of an app-to-app switch.
class MobileAppSwitchFrame {
  const MobileAppSwitchFrame({
    required this.outgoingScale,
    required this.outgoingOpacity,
    required this.outgoingRadius,
    required this.outgoingDimAlpha,
    required this.incomingScale,
    required this.incomingOffsetY,
    required this.incomingOpacity,
    required this.incomingRadius,
  });

  static const MobileAppSwitchFrame settled = MobileAppSwitchFrame(
    outgoingScale: 1.0,
    outgoingOpacity: 0.0,
    outgoingRadius: 0.0,
    outgoingDimAlpha: 0.0,
    incomingScale: 1.0,
    incomingOffsetY: 0.0,
    incomingOpacity: 1.0,
    incomingRadius: 0.0,
  );

  final double outgoingScale;
  final double outgoingOpacity;
  final double outgoingRadius;
  final double outgoingDimAlpha;
  final double incomingScale;
  final double incomingOffsetY;
  final double incomingOpacity;
  final double incomingRadius;
}

const double _outgoingEndScale = 0.94;
const double _incomingStartScale = 0.95;
const double _revealStartScale = 0.96;
const double _incomingLift = 28.0;
const double _outgoingDimAlpha = 0.22;

double _clampUnit(double value) =>
    value <= 0.0 ? 0.0 : (value >= 1.0 ? 1.0 : value);

double _subrange(double value, double begin, double end) {
  if (value <= begin) return 0.0;
  if (value >= end) return 1.0;
  return _clampUnit((value - begin) / (end - begin));
}

double _lerp(double a, double b, double t) => a + (b - a) * t;

double _easeOutCubic(double t) {
  final inv = 1.0 - _clampUnit(t);
  return 1.0 - inv * inv * inv;
}

double _smoothStep(double t) {
  final x = _clampUnit(t);
  return x * x * (3.0 - 2.0 * x);
}

/// Samples the outgoing and incoming layer parameters at normalized spring
/// [progress] in `[0, 1]`.
MobileAppSwitchFrame sampleMobileAppSwitch(
  MobileAppSwitchStyle style,
  double progress, {
  required double windowRadius,
}) {
  if (style == MobileAppSwitchStyle.none) {
    return MobileAppSwitchFrame.settled;
  }
  final p = _clampUnit(progress);
  final radius = windowRadius < 0.0 ? 0.0 : windowRadius;

  switch (style) {
    case MobileAppSwitchStyle.none:
      return MobileAppSwitchFrame.settled;
    case MobileAppSwitchStyle.handoff:
      // Outgoing dissolves smoothly before progress reaches 1.0 so translucent
      // glass apps never pop when the outgoing layer unmounts at rest.
      final outOpacity = 1.0 - _smoothStep(_subrange(p, 0.15, 0.85));
      return MobileAppSwitchFrame(
        outgoingScale: _lerp(1.0, _outgoingEndScale, p),
        outgoingOpacity: outOpacity,
        outgoingRadius: radius * _subrange(p, 0.0, 0.3),
        outgoingDimAlpha: _outgoingDimAlpha * _subrange(p, 0.0, 0.5),
        incomingScale: _lerp(_incomingStartScale, 1.0, p),
        incomingOffsetY: _lerp(_incomingLift, 0.0, p),
        incomingOpacity: _easeOutCubic(_subrange(p, 0.0, 0.55)),
        incomingRadius: radius * (1.0 - p),
      );
    case MobileAppSwitchStyle.enter:
      return MobileAppSwitchFrame(
        outgoingScale: 1.0,
        outgoingOpacity: 0.0,
        outgoingRadius: 0.0,
        outgoingDimAlpha: 0.0,
        incomingScale: _lerp(_incomingStartScale, 1.0, p),
        incomingOffsetY: _lerp(_incomingLift, 0.0, p),
        incomingOpacity: _easeOutCubic(_subrange(p, 0.0, 0.55)),
        incomingRadius: radius * (1.0 - p),
      );
    case MobileAppSwitchStyle.reveal:
      return MobileAppSwitchFrame(
        outgoingScale: 1.0,
        outgoingOpacity: 0.0,
        outgoingRadius: 0.0,
        outgoingDimAlpha: 0.0,
        incomingScale: _lerp(_revealStartScale, 1.0, p),
        incomingOffsetY: 0.0,
        incomingOpacity: _lerp(
          0.85,
          1.0,
          _easeOutCubic(_subrange(p, 0.0, 0.5)),
        ),
        incomingRadius: radius * (1.0 - p),
      );
  }
}
