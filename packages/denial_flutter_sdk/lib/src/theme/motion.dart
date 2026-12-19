import 'package:flutter/foundation.dart';
import 'package:flutter/physics.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/widgets.dart';

/// Single source of truth for the shell's motion language.
///
/// Every animated layer pulls its durations, curves and springs from here so
/// that the whole UI shares one coherent feel. Gesture-driven transitions
/// settle with [springTo]; scripted ones use the durations + [standard].
class Motion {
  const Motion._();

  // Speed -------------------------------------------------------------------

  /// The fastest and slowest the user may make scripted motion: half and
  /// twice its tuned durations.
  static const double minDurationScale = 0.5;
  static const double maxDurationScale = 2.0;

  /// How many times its tuned length scripted motion lasts
  /// (`animations.durationScale`, Settings' animation speed). Every duration
  /// below follows it, as do [MotionController] and [springTo] from rest; a
  /// spring seeded by a gesture's velocity does not, so it carries on from
  /// the finger.
  static double get durationScale => _durationScale;
  static double _durationScale = 1.0;

  /// Sets [durationScale], brought within its bounds. Returns whether it
  /// changed.
  static bool useDurationScale(double value) {
    final scale = value.isFinite
        ? value.clamp(minDurationScale, maxDurationScale).toDouble()
        : 1.0;
    if (scale == _durationScale) return false;
    _durationScale = scale;
    return true;
  }

  /// [tuned], as long as the user's animation speed makes it.
  static Duration scaled(Duration tuned) => _durationScale == 1.0
      ? tuned
      : Duration(microseconds: (tuned.inMicroseconds * _durationScale).round());

  static Duration _ms(int milliseconds) =>
      scaled(Duration(milliseconds: milliseconds));

  /// [spring] stretched in time by [durationScale]: the same shape and
  /// damping ratio, settling in [durationScale] times as long.
  static SpringDescription scaledSpring(SpringDescription spring) {
    final scale = _durationScale;
    if (scale == 1.0) return spring;
    return SpringDescription(
      mass: spring.mass,
      stiffness: spring.stiffness / (scale * scale),
      damping: spring.damping / scale,
    );
  }

  // Scripted durations: as long as [durationScale] makes them -------------
  static Duration get overviewOpen => _ms(380);
  static Duration get overviewClose => _ms(280);
  static Duration get workspaceSwitch => _ms(500);
  static Duration get workspaceIndicatorTakeoff => _ms(72);
  static Duration get workspaceIndicatorTravel => _ms(168);
  static Duration get workspaceIndicatorSettle => _ms(80);
  static Duration get launch => _ms(430);
  static Duration get launchReveal => _ms(160);
  static Duration get focusZoom => _ms(320);
  static Duration get shade => _ms(230);
  static Duration get desktopPanelOpen => _ms(300);
  static Duration get desktopPanelClose => _ms(320);
  static Duration get desktopPanelFadeOpen => _ms(180);
  static Duration get desktopPanelFadeClose => _ms(150);
  static Duration get homeFlyAway => _ms(280);
  static Duration get showDesktopHide => _ms(220);
  static Duration get showDesktopRestore => _ms(260);
  static Duration get windowEmphasis => _ms(220);
  static Duration get tile => _ms(160);
  static Duration get layoutTileReflow => _ms(200);
  static Duration get inputMethodPopup => _ms(180);
  static Duration get pill => _ms(90);
  static Duration get cardSettle => _ms(220);
  static Duration get wallpaperSelector => _ms(360);
  static Duration get wallpaperTilesFade => _ms(300);
  static Duration get wallpaperReveal => _ms(720);

  /// A warm-up for a new window's first texture, not motion: unscaled.
  static const Duration desktopWindowRevealLeadIn = Duration(milliseconds: 64);
  static Duration get desktopWindowReveal => _ms(320);
  static Duration get desktopWindowWidget => _ms(360);
  static Duration get desktopWindowLayerHandoff => desktopWindowWidget;
  static Duration get desktopWindowWidgetEnter => _ms(240);
  static Duration get desktopWindowPlacementTransition => _ms(400);
  static Duration get desktopWindowCloseExplosion => _ms(400);
  static Duration get desktopWindowCloseImplode => _ms(280);
  static Duration get desktopWindowCloseFade => _ms(220);

  /// How long a hold takes to count as one, not motion: unscaled.
  static const Duration windowSwitcherHoldDelay = Duration(milliseconds: 190);
  static Duration get windowSwitcherQuick => _ms(280);
  static Duration get windowSwitcherExpand => _ms(320);
  static Duration get windowSwitcherCycle => _ms(240);
  static Duration get windowSwitcherCollapse => _ms(280);
  static Duration get systemLevelHud => _ms(220);
  static Duration get systemLevelHudValue => _ms(260);
  static Duration get systemLevelHudLimit => _ms(260);
  static Duration get notificationBanner => _ms(260);
  static Duration get mobileNotificationBanner => _ms(400);
  static Duration get notificationHistorySlide => _ms(350);
  static Duration get notificationHistoryStagger => _ms(16);
  static const int notificationHistoryMaxStagger = 5;
  static Duration get screenshotTake => _ms(220);
  static Duration get unlock => _ms(400);

  // Curves -------------------------------------------------------------------
  static const Curve standard = Curves.easeOutCubic;
  static const Curve workspaceSwitchCurve = _WorkspaceSwitchCurve();
  static const Curve wallpaperTilesFadeCurve = Curves.easeInOut;

  /// Symmetric session motion with enough travel in the terminal tenth to
  /// remain visibly continuous on high-refresh displays. The steeper
  /// [Curves.easeInOutCubic] tail used previously fell below a pixel per tick
  /// near either endpoint and looked like a late animation hitch.
  static const Curve sessionTransitionCurve = Curves.easeInOut;
  static const Curve desktopWindowRevealCurve = Curves.easeOut;
  static const Curve emphasized = Curves.easeOutQuart;
  static const Curve md3Emphasized = Cubic(0.2, 0.0, 0.0, 1.0);
  static const Curve md3EmphasizedDecelerate = Cubic(0.05, 0.7, 0.1, 1.0);
  static const Curve md3EmphasizedAccelerate = Cubic(0.3, 0.0, 0.8, 0.15);

  /// Large-distance overview motion. Unlike the panel-oriented MD3 curves,
  /// both curves have zero endpoint velocity so a live window neither jumps
  /// away from its desktop position nor snaps into its final rectangle.
  static const Curve overviewEnterCurve = Cubic(0.33, 0.0, 0.15, 1.0);
  static const Curve overviewExitCurve = Cubic(0.55, 0.0, 0.45, 1.0);

  /// Used only when the overview reverses before the preceding transition ends.
  /// A modest non-zero initial slope avoids a perceptible stop at the reversal
  /// point, while the zero terminal slope still settles cleanly.
  static const Curve overviewReversalCurve = Cubic(0.4, 0.2, 0.2, 1.0);

  /// A restrained one-shot overshoot for siblings displaced by a managed
  /// layout drop preview. It reaches the destination quickly, travels about
  /// 1.4% beyond it, and settles without the repeated oscillation of an
  /// elastic curve.
  static const Curve layoutTileReflowCurve = Cubic(0.18, 0.82, 0.24, 1.08);

  // Springs (tuned for normalised [0,1] controllers) -------------------------
  // Damping is kept at / just below critical so motion is lively but does not
  // visibly overshoot the layout. mass=1, critical damping ~= 2*sqrt(stiffness).

  /// General settle for layer-sized transitions (overview, shade).
  static const SpringDescription gentle = SpringDescription(
    mass: 1.0,
    stiffness: 360.0,
    damping: 36.0,
  );

  /// Quicker settle for smaller, more responsive elements (cards, switch).
  static const SpringDescription snappy = SpringDescription(
    mass: 1.0,
    stiffness: 520.0,
    damping: 44.0,
  );

  /// Critically damped: a window shrinking into its home icon arrives
  /// without overshooting the icon.
  static const SpringDescription iconReturn = SpringDescription(
    mass: 1.0,
    stiffness: 380.0,
    damping: 39.0,
  );

  /// Slightly springy settle that allows a touch of overshoot, for the
  /// rubber-band return of a half-dismissed card.
  static const SpringDescription bouncy = SpringDescription(
    mass: 1.0,
    stiffness: 460.0,
    damping: 34.0,
  );

  /// Rest threshold for a spring measured in logical pixels: closer than a
  /// tenth of a pixel and slower than 10 px/s is indistinguishable from rest.
  static const Tolerance pixelTolerance = Tolerance(
    distance: 0.1,
    velocity: 10.0,
  );
}

/// A smooth approach, one gentle overshoot, then a direct return to rest.
/// Velocity and acceleration are continuous and zero at the start and finish.
/// The overshoot is about 1.6% of the travel, with no rebound past the target.
///
/// Integrate t²(1-t)²(0.78-t), then normalize its integral to 1.
/// Its only internal velocity root puts the turn at 390 ms on the 500 ms
/// timeline. Integer coefficients avoid opaque rounded normalization.
/// Curve.transform supplies exact endpoints; there is no spring tolerance or
/// truncated oscillation to leave a residual displacement at completion.
class _WorkspaceSwitchCurve extends Curve {
  const _WorkspaceSwitchCurve();

  @override
  double transformInternal(double t) {
    return t * t * t * (195 + t * (-480 + t * (417 - 125 * t))) / 7;
  }
}

/// Clamps [value] to the unit interval `[0, 1]`.
double unit(double value) => value.clamp(0.0, 1.0).toDouble();

/// Re-maps [value] from the sub-range `[begin, end]` onto `[0, 1]`.
double interval(double value, double begin, double end) {
  if (value <= begin) return 0.0;
  if (value >= end) return 1.0;
  return ((value - begin) / (end - begin)).clamp(0.0, 1.0).toDouble();
}

/// Drives [controller] to [target] with a spring seeded by [velocity].
///
/// [velocity] is expressed in controller-value units per second, so a caller
/// translating a pixel fling should divide the pixel velocity by the gesture's
/// travel distance before passing it here. Use an unbounded controller when the
/// chosen [spring] is allowed to overshoot.
///
/// [tolerance] ends the spring once it is that close to rest. The default
/// suits unit progress; a controller in pixels should pass
/// [Motion.pixelTolerance], so its invisible sub-pixel tail stops producing
/// frames.
///
/// A spring from rest follows [Motion.durationScale]; one seeded by a
/// gesture's [velocity] keeps its tuned stiffness, so it carries on from the
/// finger at the finger's pace.
TickerFuture springTo(
  AnimationController controller,
  double target, {
  double velocity = 0.0,
  SpringDescription spring = Motion.gentle,
  Tolerance tolerance = Tolerance.defaultTolerance,
  String telemetryLabel = 'spring',
}) {
  final future = controller.animateWith(
    SpringSimulation(
      velocity == 0.0 ? Motion.scaledSpring(spring) : spring,
      controller.value,
      target,
      velocity,
      // Hidden layers must reach zero so their input barriers are released.
      snapToEnd: true,
      tolerance: tolerance,
    ),
  );
  return MotionTelemetry.observe(
    controller,
    future,
    telemetryLabel,
    target: target,
  );
}

/// How long [springTo] with [spring] takes from [from] to [target] on a
/// controller whose unit of travel spans [extent] logical pixels, until it is
/// within [Motion.pixelTolerance] of rest. For telling another process how
/// long a motion it follows lasts.
Duration springSettleDuration(
  double from,
  double target, {
  required double extent,
  double velocity = 0.0,
  SpringDescription spring = Motion.gentle,
}) {
  final pixels = extent > 0.0 ? extent : 1.0;
  final simulation = SpringSimulation(
    velocity == 0.0 ? Motion.scaledSpring(spring) : spring,
    from * pixels,
    target * pixels,
    velocity * pixels,
    tolerance: Motion.pixelTolerance,
  );
  const step = Duration(milliseconds: 1);
  const limit = Duration(seconds: 2);
  var elapsed = Duration.zero;
  while (elapsed < limit &&
      !simulation.isDone(
        elapsed.inMicroseconds / Duration.microsecondsPerSecond,
      )) {
    elapsed += step;
  }
  return elapsed;
}

/// An [AnimationController] that keeps up with the user's animation speed.
///
/// Give it durations as [Motion] has them when it is made: a [Motion]
/// duration, or [Motion.scaled] of a tuned one. Each time it starts, it
/// rescales them by however much [Motion.durationScale] changed since they
/// were set, so a controller that lives for the whole session follows the
/// setting without being made again.
class MotionController extends AnimationController {
  MotionController({
    super.value,
    this._duration,
    this._reverseDuration,
    super.debugLabel,
    super.lowerBound,
    super.upperBound,
    super.animationBehavior,
    required super.vsync,
  }) : _durationScale = Motion.durationScale,
       _reverseDurationScale = Motion.durationScale;

  Duration? _duration;
  double _durationScale;
  Duration? _reverseDuration;
  double _reverseDurationScale;

  @override
  Duration? get duration => _duration;

  @override
  set duration(Duration? value) {
    _duration = value;
    _durationScale = Motion.durationScale;
  }

  @override
  Duration? get reverseDuration => _reverseDuration;

  @override
  set reverseDuration(Duration? value) {
    _reverseDuration = value;
    _reverseDurationScale = Motion.durationScale;
  }

  static Duration? _rescaled(Duration? duration, double ratio) =>
      duration == null
      ? null
      : Duration(microseconds: (duration.inMicroseconds * ratio).round());

  void _followSpeed() {
    final scale = Motion.durationScale;
    if (_durationScale != scale) {
      _duration = _rescaled(_duration, scale / _durationScale);
      _durationScale = scale;
    }
    if (_reverseDurationScale != scale) {
      _reverseDuration = _rescaled(
        _reverseDuration,
        scale / _reverseDurationScale,
      );
      _reverseDurationScale = scale;
    }
  }

  @override
  TickerFuture forward({double? from}) {
    _followSpeed();
    return super.forward(from: from);
  }

  @override
  TickerFuture reverse({double? from}) {
    _followSpeed();
    return super.reverse(from: from);
  }

  @override
  TickerFuture animateTo(
    double target, {
    Duration? duration,
    Curve curve = Curves.linear,
  }) {
    _followSpeed();
    return super.animateTo(target, duration: duration, curve: curve);
  }

  @override
  TickerFuture animateBack(
    double target, {
    Duration? duration,
    Curve curve = Curves.linear,
  }) {
    _followSpeed();
    return super.animateBack(target, duration: duration, curve: curve);
  }

  @override
  TickerFuture repeat({
    double? min,
    double? max,
    bool reverse = false,
    Duration? period,
    int? count,
  }) {
    _followSpeed();
    return super.repeat(
      min: min,
      max: max,
      reverse: reverse,
      period: period,
      count: count,
    );
  }
}

/// Opt-in animation and scheduler telemetry for the embedded shell.
///
/// Enable with `DENIAL_DART_FRAME_TRACE=1`. It remains completely dormant in
/// normal operation. During a traced animation it reports controller ticks and
/// the number of transient callbacks queued for the following frame. That lets
/// the host-side vsync trace distinguish a stopped ticker from a delayed frame.
class MotionTelemetry {
  MotionTelemetry._();

  static bool _enabled = false;
  static final Stopwatch _clock = Stopwatch()..start();
  static var _installed = false;
  static var _activeAnimations = 0;
  static var _frameCount = 0;
  static Duration? _lastFrameTimestamp;

  static void install({required bool enabled}) {
    if (_installed) {
      return;
    }
    _enabled = enabled;
    if (!_enabled) {
      return;
    }
    _installed = true;
    event('telemetry_start');

    SchedulerBinding.instance.addPersistentFrameCallback((timestamp) {
      _frameCount += 1;
      final previous = _lastFrameTimestamp;
      _lastFrameTimestamp = timestamp;
      final gapUs = previous == null
          ? 0
          : (timestamp - previous).inMicroseconds;
      if (_activeAnimations > 0 || gapUs > 20000 || _frameCount <= 5) {
        event(
          'scheduler_frame',
          fields: <String, Object>{
            'frame': _frameCount,
            'gap_us': gapUs,
            'active': _activeAnimations,
            'transient': SchedulerBinding.instance.transientCallbackCount,
          },
        );
      }
    });

    SchedulerBinding.instance.addTimingsCallback((timings) {
      for (final timing in timings) {
        final totalUs = timing.totalSpan.inMicroseconds;
        if (_activeAnimations > 0 || totalUs > 12000) {
          event(
            'frame_timing',
            fields: <String, Object>{
              'build_us': timing.buildDuration.inMicroseconds,
              'raster_us': timing.rasterDuration.inMicroseconds,
              'total_us': totalUs,
            },
          );
        }
      }
    });
  }

  static TickerFuture observe(
    AnimationController controller,
    TickerFuture future,
    String label, {
    double? target,
  }) {
    if (!_enabled) {
      return future;
    }

    final startedUs = _clock.elapsedMicroseconds;
    var lastTickUs = startedUs;
    var ticks = 0;
    var finished = false;

    void listener() {
      final nowUs = _clock.elapsedMicroseconds;
      final gapUs = nowUs - lastTickUs;
      lastTickUs = nowUs;
      ticks += 1;
      if (ticks <= 3 || gapUs > 12000 || ticks % 60 == 0) {
        event(
          'animation_tick',
          fields: <String, Object>{
            'label': label,
            'tick': ticks,
            'gap_us': gapUs,
            'value': controller.value.toStringAsFixed(6),
            'animating': controller.isAnimating ? 1 : 0,
          },
        );
      }
    }

    controller.addListener(listener);
    _activeAnimations += 1;
    event(
      'animation_start',
      fields: <String, Object>{
        'label': label,
        'value': controller.value.toStringAsFixed(6),
        if (target != null) 'target': target.toStringAsFixed(6),
        'active': _activeAnimations,
      },
    );

    future.whenCompleteOrCancel(() {
      if (finished) {
        return;
      }
      finished = true;
      controller.removeListener(listener);
      _activeAnimations -= 1;
      event(
        'animation_end',
        fields: <String, Object>{
          'label': label,
          'ticks': ticks,
          'elapsed_us': _clock.elapsedMicroseconds - startedUs,
          'value': controller.value.toStringAsFixed(6),
          'active': _activeAnimations,
        },
      );
    });
    return future;
  }

  static void event(
    String name, {
    Map<String, Object> fields = const <String, Object>{},
  }) {
    if (!_enabled) {
      return;
    }
    final buffer = StringBuffer(
      'Denial dart_frame ts_us=${_clock.elapsedMicroseconds} event=$name',
    );
    for (final entry in fields.entries) {
      buffer
        ..write(' ')
        ..write(entry.key)
        ..write('=')
        ..write(entry.value);
    }
    debugPrintSynchronously(buffer.toString());
  }
}
