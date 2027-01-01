import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/scheduler.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/settings.dart' show alarmVolumeMinimum;
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/state.dart' show denialBridgeProvider;
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';

import '../state/quick_settings.dart';
import '../state/system_level_hud.dart';
import 'liquid/liquid.dart';
import 'system_level_hud.dart' show describeLevel;
import '../state/phone_desk.dart';

/// The phone's volume indicator: a liquid-filled capsule on the right edge,
/// centred in the top three quarters of the screen. It drops in from the
/// edge as a bead and stretches into a capsule; the level pours in on a
/// spring and its surface sloshes when it moves. A finger on it sets the
/// volume directly. Brightness changes show nothing on a phone.
class MobileVolumeHud extends ConsumerStatefulWidget {
  const MobileVolumeHud({super.key});

  @override
  ConsumerState<MobileVolumeHud> createState() => _MobileVolumeHudState();
}

class _MobileVolumeHudState extends ConsumerState<MobileVolumeHud>
    with SingleTickerProviderStateMixin {
  static const Duration _visibleFor = Duration(milliseconds: 1500);

  /// Movement under this, released quickly, is a tap that sets the level.
  static const double _tapSlop = 8;
  static const Duration _tapTime = Duration(milliseconds: 250);

  late final _VolumeMotion _motion = _VolumeMotion(this);
  Timer? _hideTimer;
  int _revision = 0;
  bool _muted = false;
  bool _limitReached = false;
  SystemLevelAudioTarget _audioTarget = SystemLevelAudioTarget.media;
  int? _callVolumeMax;
  int? _lastCallStep;
  int? _lastRingPercent;

  int? _pointer;
  double _dragStartLevel = 0;
  double _dragTravel = 0;
  Duration _pointerDownAt = Duration.zero;
  final Stopwatch _clock = Stopwatch()..start();
  bool _atLimit = false;

  @override
  void initState() {
    super.initState();
    _motion.addStatusListener(_motionStatusChanged);
  }

  @override
  void dispose() {
    _hideTimer?.cancel();
    _motion.dispose();
    super.dispose();
  }

  void _motionStatusChanged() {
    // Mount the capsule while it shows or leaves; drop it once gone.
    if (mounted) setState(() {});
  }

  void _present(SystemLevelHudState hud) {
    if (hud.kind != SystemLevelHudKind.audio || !hud.visible) return;
    if (hud.revision == _revision) return;
    _revision = hud.revision;
    final targetChanged =
        _audioTarget != hud.audioTarget || _callVolumeMax != hud.callVolumeMax;
    if (targetChanged && _pointer != null) {
      if (_audioTarget == SystemLevelAudioTarget.media) {
        ref.read(quickSettingsProvider.notifier).endVolumeInteraction();
      }
      _pointer = null;
      _motion.release();
    }
    _audioTarget = hud.audioTarget;
    _callVolumeMax = hud.callVolumeMax;
    _lastCallStep = hud.callVolumeMax == null
        ? null
        : (hud.level * hud.callVolumeMax!).round();
    _lastRingPercent = switch (hud.audioTarget) {
      SystemLevelAudioTarget.ring ||
      SystemLevelAudioTarget.alarm => (hud.level * 100).round().clamp(0, 100),
      _ => null,
    };
    _muted = hud.muted;
    _limitReached = hud.limitReached;
    _motion
      ..reduced = liquidMotionReducedOf(context)
      ..subtle = liquidMotionSubtleOf(context);
    _motion.muted = hud.muted;
    // The finger owns the level while it is down.
    if (_pointer == null) {
      final direction = hud.level > hud.previousLevel
          ? 1
          : hud.level < hud.previousLevel
          ? -1
          : hud.level >= 1
          ? 1
          : hud.level <= 0
          ? -1
          : 0;
      _motion.present(
        level: hud.level,
        from: hud.previousLevel,
        targetChanged: targetChanged,
        direction: direction,
        limit: hud.limitReached,
      );
    } else {
      _motion.present(level: _motion.level, from: _motion.level);
    }
    _armHide();
  }

  void _armHide() {
    _hideTimer?.cancel();
    _hideTimer = Timer(_visibleFor, () {
      if (mounted && _pointer == null) _motion.dismiss();
    });
  }

  /// How far down the level goes.
  double get _least =>
      _audioTarget == SystemLevelAudioTarget.alarm ? alarmVolumeMinimum : 0;

  double _trackHeight(Rect rest) => rest.height * 0.92;

  void _pointerDown(PointerDownEvent event, Rect rest) {
    if (_pointer != null || !_motion.shown) return;
    _pointer = event.pointer;
    _hideTimer?.cancel();
    _dragStartLevel = _motion.levelTarget;
    _dragTravel = 0;
    _pointerDownAt = _clock.elapsed;
    _atLimit = false;
    if (_audioTarget == SystemLevelAudioTarget.media) {
      ref.read(quickSettingsProvider.notifier).beginVolumeInteraction();
    }
    _motion.grab(true);
  }

  void _pointerMove(PointerMoveEvent event, Rect rest) {
    if (event.pointer != _pointer) return;
    _dragTravel += event.delta.dy;
    final raw = _dragStartLevel - _dragTravel / _trackHeight(rest);
    final least = _least;
    final level = raw.clamp(least, 1.0).toDouble();
    _motion.follow(raw < least || raw > 1 ? raw : _snap(level), least: least);
    final atLimit = raw <= least || raw >= 1;
    if (atLimit && !_atLimit) ref.read(hapticsServiceProvider).tick();
    _atLimit = atLimit;
    _setLevel(level, commit: false);
  }

  void _pointerUp(PointerEvent event, Rect rest, Offset localInRest) {
    if (event.pointer != _pointer) return;
    _pointer = null;
    final tapped =
        event is PointerUpEvent &&
        _dragTravel.abs() < _tapSlop &&
        _clock.elapsed - _pointerDownAt < _tapTime;
    var level = _motion.levelTarget;
    if (tapped) {
      // A tap pours the level to where the finger was.
      final track = _trackHeight(rest);
      final bottom = rest.height - (rest.height - track) / 2;
      level = ((bottom - localInRest.dy) / track).clamp(_least, 1.0).toDouble();
      _motion.pour(_snap(level));
    }
    _motion.release();
    _setLevel(level, commit: true);
    _armHide();
  }

  double _snap(double level) {
    final maximum = _callVolumeMax;
    return maximum == null ? level : (level * maximum).round() / maximum;
  }

  void _setLevel(double level, {required bool commit}) {
    if (_audioTarget == SystemLevelAudioTarget.call) {
      final maximum = _callVolumeMax;
      if (maximum != null) {
        final step = (level * maximum).round();
        if (_lastCallStep != step || commit) {
          _lastCallStep = step;
          ref.read(denialBridgeProvider).setCallVolume(step);
        }
      }
    } else if (_audioTarget != SystemLevelAudioTarget.media) {
      final percent = (level * 100).round().clamp(0, 100);
      _muted = percent == 0;
      _motion.muted = _muted;
      if (_lastRingPercent != percent || commit) {
        _lastRingPercent = percent;
        final bridge = ref.read(denialBridgeProvider);
        if (_audioTarget == SystemLevelAudioTarget.alarm) {
          bridge.setAlarmVolume(percent);
        } else {
          bridge.setRingVolume(percent);
        }
      }
    } else if (commit) {
      ref.read(quickSettingsProvider.notifier).commitDashboardVolume(level);
    } else {
      ref.read(quickSettingsProvider.notifier).setDashboardVolume(level);
    }
  }

  void _step(double delta) {
    final level = (_motion.levelTarget + delta).clamp(_least, 1.0).toDouble();
    _motion.pour(level);
    _setLevel(level, commit: true);
    _armHide();
  }

  /// The level as a theme engine draws it, moving as the capsule's does. The
  /// finger still sets it where the capsule rests.
  Widget _themed(Rect rest, Widget original) => IgnorePointer(
    child: ExcludeSemantics(
      child: ListenableBuilder(
        listenable: _motion,
        builder: (context, _) {
          final (:kind, :label, :icon) = describeLevel(
            context.l10n,
            brightness: false,
            target: _audioTarget,
            level: _motion.level,
            muted: _muted,
          );
          return ShellPieceSlot(
            piece: ShellPieces.levelOverlay,
            facts: LevelOverlayFacts(
              kind: kind,
              level: _motion.level,
              muted: _muted,
              limitReached: _limitReached,
              shown: _motion.slide,
              place: rest,
              touch: true,
              label: label,
              icon: icon,
            ),
            original: original,
          );
        },
      ),
    ),
  );

  @override
  Widget build(BuildContext context) {
    // Beside a desk, the level shows on the screen used last.
    final part = ShellPart.of(context);
    ref.listen<SystemLevelHudState?>(systemLevelHudProvider, (_, hud) {
      if (hud == null) return;
      if (part == ShellPart.whole ||
          ref.read(activeShellPartProvider) == part) {
        _present(hud);
      }
    });
    if (!_motion.onScreen) return const SizedBox.shrink();

    final view = MediaQuery.sizeOf(context);
    final padding = MediaQuery.viewPaddingOf(context);
    final rest = _VolumeMotion.restRect(view, padding);
    _motion.height = rest.height;
    final theme = ShellTheme.of(context);
    final dark = theme.brightness == Brightness.dark;
    final colors = _VolumeColors(
      smoke: dark ? const Color(0x73000000) : const Color(0x8CFFFFFF),
      rim: dark ? const Color(0x24FFFFFF) : const Color(0x1F000000),
      fill: dark ? const Color(0xFFF5F5F7) : const Color(0xFF1C1C1E),
      ink: dark ? const Color(0xFFF5F5F7) : const Color(0xFF1C1C1E),
      inkOnFill: dark ? const Color(0xFF111114) : const Color(0xFFF5F5F7),
      shadow: const Color(0x59000000),
    );
    final percent = (_motion.levelTarget * 100).round();
    final increment = _callVolumeMax == null ? 0.05 : 1 / _callVolumeMax!;
    // The touch area is the capsule at rest, a little wider: it never moves
    // with the animation, so the input layout is published once.
    final touch = Rect.fromLTRB(
      rest.left - 14,
      rest.top - 10,
      view.width,
      rest.bottom + 10,
    );

    final capsule = [
      // Shadow and capsule move together; only this layer repaints.
      IgnorePointer(
        child: RepaintBoundary(
          child: CustomPaint(
            painter: _VolumeShadowPainter(_motion, rest, colors),
          ),
        ),
      ),
      _VolumeCapsuleOuter(
        motion: _motion,
        rest: rest,
        screenRight: view.width,
        child: RepaintBoundary(
          child: CustomPaint(
            painter: _VolumeCapsulePainter(
              motion: _motion,
              colors: colors,
              audioTarget: _audioTarget,
              textDirection: Directionality.of(context),
            ),
          ),
        ),
      ),
    ];

    return Stack(
      fit: StackFit.expand,
      children: [
        if (ShellPieceSlot.drawn(ref, ShellPieces.levelOverlay))
          _themed(rest, Stack(fit: StackFit.expand, children: capsule))
        else
          ...capsule,
        Positioned.fromRect(
          rect: touch,
          child: ShellInputRegion(
            debugLabel: 'Mobile volume',
            active: _motion.shown,
            child: Semantics(
              container: true,
              slider: true,
              label: switch (_audioTarget) {
                SystemLevelAudioTarget.media =>
                  context.l10n.outputVolumeSemantics,
                SystemLevelAudioTarget.call => context.l10n.callVolumeTitle,
                SystemLevelAudioTarget.ring => context.l10n.ringVolumeTitle,
                SystemLevelAudioTarget.alarm => context.l10n.alarmVolumeTitle,
              },
              value: context.l10n.percentCompact(_muted ? 0 : percent),
              increasedValue: context.l10n.percentCompact(
                ((_motion.levelTarget + increment) * 100).round().clamp(0, 100),
              ),
              decreasedValue: context.l10n.percentCompact(
                ((_motion.levelTarget - increment) * 100).round().clamp(0, 100),
              ),
              onIncrease: () => _step(increment),
              onDecrease: () => _step(-increment),
              child: Listener(
                behavior: HitTestBehavior.opaque,
                onPointerDown: (event) => _pointerDown(event, rest),
                onPointerMove: (event) => _pointerMove(event, rest),
                onPointerUp: (event) => _pointerUp(
                  event,
                  rest,
                  event.localPosition + touch.topLeft - rest.topLeft,
                ),
                onPointerCancel: (event) =>
                    _pointerUp(event, rest, Offset.zero),
              ),
            ),
          ),
        ),
      ],
    );
  }
}

class _VolumeCapsuleOuter extends StatefulWidget {
  const _VolumeCapsuleOuter({
    required this.motion,
    required this.rest,
    required this.screenRight,
    required this.child,
  });

  final _VolumeMotion motion;
  final Rect rest;
  final double screenRight;
  final Widget child;

  @override
  State<_VolumeCapsuleOuter> createState() => _VolumeCapsuleOuterState();
}

class _VolumeCapsuleOuterState extends State<_VolumeCapsuleOuter> {
  late Rect _capsule = widget.motion.capsule(widget.rest, widget.screenRight);

  @override
  void initState() {
    super.initState();
    widget.motion.addListener(_onMotion);
  }

  @override
  void didUpdateWidget(covariant _VolumeCapsuleOuter oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.motion != widget.motion) {
      oldWidget.motion.removeListener(_onMotion);
      widget.motion.addListener(_onMotion);
    }
    if (oldWidget.motion != widget.motion ||
        oldWidget.rest != widget.rest ||
        oldWidget.screenRight != widget.screenRight) {
      _capsule = widget.motion.capsule(widget.rest, widget.screenRight);
    }
  }

  @override
  void dispose() {
    widget.motion.removeListener(_onMotion);
    super.dispose();
  }

  void _onMotion() {
    final next = widget.motion.capsule(widget.rest, widget.screenRight);
    if (next != _capsule) {
      setState(() => _capsule = next);
    }
  }

  @override
  Widget build(BuildContext context) {
    return Positioned.fromRect(
      rect: _capsule,
      child: IgnorePointer(
        child: ShellBackdropBlur(
          separateChild: true,
          borderRadius: BorderRadius.circular(_capsule.shortestSide / 2),
          child: widget.child,
        ),
      ),
    );
  }
}

@immutable
class _VolumeColors {
  const _VolumeColors({
    required this.smoke,
    required this.rim,
    required this.fill,
    required this.ink,
    required this.inkOnFill,
    required this.shadow,
  });

  final Color smoke;
  final Color rim;
  final Color fill;
  final Color ink;
  final Color inkOnFill;
  final Color shadow;

  @override
  bool operator ==(Object other) =>
      other is _VolumeColors &&
      other.smoke == smoke &&
      other.rim == rim &&
      other.fill == fill &&
      other.ink == ink &&
      other.inkOnFill == inkOnFill &&
      other.shadow == shadow;

  @override
  int get hashCode => Object.hash(smoke, rim, fill, ink, inkOnFill, shadow);
}

/// Every moving part of the indicator, stepped together by one ticker and
/// painted without rebuilding widgets.
class _VolumeMotion extends ChangeNotifier {
  _VolumeMotion(TickerProvider vsync) {
    _ticker = vsync.createTicker(_tick);
  }

  static const double restWidth = 56;
  static const double rightMargin = 14;

  /// Centred in the top three quarters of the screen.
  static Rect restRect(Size view, EdgeInsets padding) {
    final height = (view.height * 0.36).clamp(200.0, 400.0).toDouble();
    final centre = view.height * 0.375;
    final right = view.width - padding.right - rightMargin;
    return Rect.fromLTRB(
      right - restWidth,
      centre - height / 2,
      right,
      centre + height / 2,
    );
  }

  late final Ticker _ticker;
  Duration _last = Duration.zero;
  final List<VoidCallback> _statusListeners = [];

  /// 0 beyond the screen edge, 1 in place.
  final _slide = LiquidSpring(0, stiffness: 520, dampingRatio: 0.74);

  /// 0 a round bead, 1 the full capsule.
  final _grow = LiquidSpring(0, stiffness: 230, dampingRatio: 0.6, subtleAt: 1);
  final _level = LiquidSpring(0, stiffness: 300, dampingRatio: 0.8);

  /// The liquid surface's bulge, in logical pixels, upward positive.
  final _surface = LiquidTuning.surface();

  /// Squash and stretch along the capsule, in logical pixels: positive
  /// reaches up, negative down.
  final _stretch = LiquidTuning.stretch();
  final _grabbed = LiquidSpring(0, stiffness: 620, dampingRatio: 0.82);
  final _mute = LiquidSpring(0, stiffness: 420, dampingRatio: 0.9);

  /// Seconds of motion, for the ripple's phase.
  double _time = 0;
  bool _dragging = false;

  /// The capsule's length at rest, which turns level speed into pixels.
  double height = 300;
  bool _shown = false;
  bool reduced = false;
  set subtle(bool next) => _springs.makeSubtle(next);

  bool get shown => _shown;

  /// Whether anything is on screen or on its way out.
  bool get onScreen => _shown || _slide.value > 0.001 || _ticker.isActive;

  double get slide => _slide.value.clamp(0.0, 1.0).toDouble();
  double get level => _level.value.clamp(0.0, 1.0).toDouble();
  double get levelTarget => _level.target.clamp(0.0, 1.0).toDouble();
  set muted(bool value) => _mute.target = value ? 1 : 0;

  void addStatusListener(VoidCallback listener) =>
      _statusListeners.add(listener);

  void _notifyStatus() {
    for (final listener in List.of(_statusListeners)) {
      listener();
    }
  }

  void present({
    required double level,
    required double from,
    int direction = 0,
    bool limit = false,
    bool targetChanged = false,
  }) {
    if (targetChanged) _level.set(from);
    final arriving = !_shown;
    _shown = true;
    if (arriving) {
      if (_slide.value < 0.05) {
        // A fresh entrance pours from the old level.
        _level.set(from);
        _grow.set(0);
        _surface.set(0);
        _stretch.set(0);
      }
      _slide
        ..tune(520, 0.74)
        ..target = 1;
      _grow
        ..tune(230, 0.6)
        ..target = 1;
    }
    _level.target = level;
    if (direction != 0) {
      // Each step tugs the capsule toward the change; a step against the
      // end of the range tugs harder and rings.
      _stretch.velocity +=
          direction * (limit ? LiquidTuning.limitKick : LiquidTuning.stepKick);
    }
    _start();
    if (arriving) _notifyStatus();
  }

  void dismiss() {
    if (!_shown) return;
    _shown = false;
    // The capsule draws back into a bead first, then the bead leaves.
    _grow
      ..tune(420, 1)
      ..target = 0;
    _slide
      ..tune(_grow.still ? 420 : 150, 1)
      ..target = 0;
    _start();
    _notifyStatus();
  }

  void grab(bool down) {
    _grabbed.target = down ? 1 : 0;
    _dragging = down;
    _start();
  }

  /// The finger sets the level itself; past either end the capsule is
  /// pulled like rubber instead.
  void follow(double raw, {double least = 0}) {
    final level = raw.clamp(least, 1.0).toDouble();
    final dt = math.max(_frameDt, 1 / 240);
    final velocity = (level - _level.value) / dt;
    // Smooth the finger's speed so the surface leans with it, not with
    // every jitter of the touch samples.
    _level.velocity = LiquidTuning.fingerVelocity(_level.velocity, velocity);
    _level.value = level;
    _level.target = level;
    final over = raw > 1 ? raw - 1 : (raw < least ? raw - least : 0.0);
    final pull = over * height;
    final rubber = LiquidTuning.rubber(pull);
    _stretch
      ..value = rubber
      ..target = rubber
      ..velocity = 0;
    _start();
  }

  void pour(double level) {
    _level.target = level;
    _start();
  }

  void release() {
    _dragging = false;
    _grabbed.target = 0;
    _stretch.target = 0;
    _start();
  }

  double _frameDt = 1 / 120;

  void _start() {
    if (reduced) {
      for (final spring in _springs) {
        spring.settle();
      }
      _surface.set(0);
      _stretch.set(0);
      notifyListeners();
      if (!_shown) _notifyStatus();
      return;
    }
    if (!_ticker.isActive) {
      _last = Duration.zero;
      _ticker.start();
    }
  }

  List<LiquidSpring> get _springs => [
    _slide,
    _grow,
    _level,
    _surface,
    _stretch,
    _grabbed,
    _mute,
  ];

  void _tick(Duration elapsed) {
    final dt = _last == Duration.zero
        ? 1 / 120
        : ((elapsed - _last).inMicroseconds / 1e6).clamp(0.0, 1 / 30);
    _last = elapsed;
    _frameDt = dt;
    _time += dt;

    if (!_dragging) {
      _level.step(dt);
      _stretch.step(dt);
    }
    // The surface lags the level's motion: rising, the middle leads; on
    // stopping it rings and settles.
    final speed = _level.velocity * height;
    _surface.target = LiquidTuning.surfaceTarget(speed);
    _surface.step(dt);
    _slide.step(dt);
    _grow.step(dt);
    _grabbed.step(dt);
    _mute.step(dt);
    if (_dragging) _level.velocity *= LiquidTuning.fingerDecay(dt);
    notifyListeners();

    final resting =
        !_dragging &&
        _slide.resting(0.001) &&
        _grow.resting(0.001) &&
        _level.resting(0.0005) &&
        _surface.resting(0.05) &&
        _stretch.resting(0.05) &&
        _grabbed.resting(0.001) &&
        _mute.resting(0.001);
    if (resting) {
      for (final spring in _springs) {
        spring.settle();
      }
      _ticker.stop();
      notifyListeners();
      if (!_shown) _notifyStatus();
    }
  }

  /// The capsule now, in screen coordinates.
  Rect capsule(Rect rest, double screenRight) {
    final grow = _grow.value;
    final bead = grow.clamp(0.0, 1.0).toDouble();
    final stretch = _stretch.value;
    // Width swells under the finger and thins as the capsule stretches;
    // the bead starts smaller than the capsule's width.
    final width =
        restWidth *
        (1 + 0.14 * _grabbed.value) *
        (1 - 0.03 * (stretch.abs() / 10).clamp(0.0, 1.5)) *
        (0.66 + 0.34 * bead);
    final full = rest.height + stretch.abs();
    final height = math.max(width, width + (full - width) * grow);
    final centreY = rest.center.dy - stretch / 2 * grow.clamp(0.0, 1.0);
    final rightAtRest = rest.right + (restWidth - width) / 2;
    final offscreen = screenRight + 12 - (rightAtRest - width);
    final right = rightAtRest + (1 - _slide.value) * offscreen;
    return Rect.fromLTRB(
      right - width,
      centreY - height / 2,
      right,
      centreY + height / 2,
    );
  }

  /// 0 while still a bead, 1 once the capsule has formed: the contents
  /// appear as it forms and leave first.
  double get contents {
    final t = ((_grow.value - 0.55) / 0.4).clamp(0.0, 1.0);
    return t * t * (3 - 2 * t);
  }

  double get surface => _surface.value;
  double get grabbed => _grabbed.value;
  double get mute => _mute.value.clamp(0.0, 1.0).toDouble();
  double get time => _time;

  @override
  void dispose() {
    _ticker.dispose();
    super.dispose();
  }
}

class _VolumeShadowPainter extends CustomPainter {
  _VolumeShadowPainter(this.motion, this.rest, this.colors)
    : super(repaint: motion);

  final _VolumeMotion motion;
  final Rect rest;
  final _VolumeColors colors;

  @override
  void paint(Canvas canvas, Size size) {
    final capsule = motion.capsule(rest, size.width);
    if (capsule.left >= size.width) return;
    final shape = RRect.fromRectAndRadius(
      capsule,
      Radius.circular(capsule.shortestSide / 2),
    );
    final elevation = 6 + 6 * motion.grabbed;
    // Analytical blurred RRect draws directly via Stagecraft Shape::rrect_blur
    // without triggering an Impeller fallback slice for canvas.drawShadow.
    canvas.drawRRect(
      shape.shift(Offset(0, elevation * 0.35)),
      Paint()
        ..color = colors.shadow.withValues(alpha: colors.shadow.a * 0.55)
        ..maskFilter = MaskFilter.blur(BlurStyle.normal, elevation * 0.55),
    );
  }

  @override
  bool shouldRepaint(_VolumeShadowPainter oldDelegate) =>
      oldDelegate.rest != rest || oldDelegate.colors != colors;
}

/// Closed filled outline of a circular arc with round end caps, matching a
/// stroked [Canvas.drawArc] while remaining eligible for Stagecraft direct draw.
Path _filledRoundedArcPath(
  Offset center,
  double radius,
  double startAngle,
  double sweepAngle,
  double strokeWidth,
) {
  final half = strokeWidth * 0.5;
  final outerR = radius + half;
  final innerR = (radius - half).clamp(0.0, radius);
  final endAngle = startAngle + sweepAngle;
  final arcSteps = (sweepAngle.abs() * 10).ceil().clamp(6, 20);
  const capSteps = 6;
  final path = Path();

  for (var i = 0; i <= arcSteps; i += 1) {
    final a = startAngle + sweepAngle * (i / arcSteps);
    final x = center.dx + outerR * math.cos(a);
    final y = center.dy + outerR * math.sin(a);
    if (i == 0) {
      path.moveTo(x, y);
    } else {
      path.lineTo(x, y);
    }
  }

  final endCenter = Offset(
    center.dx + radius * math.cos(endAngle),
    center.dy + radius * math.sin(endAngle),
  );
  final endSign = sweepAngle >= 0 ? 1.0 : -1.0;
  for (var i = 1; i <= capSteps; i += 1) {
    final a = endAngle + endSign * math.pi * (i / capSteps);
    path.lineTo(
      endCenter.dx + half * math.cos(a),
      endCenter.dy + half * math.sin(a),
    );
  }

  for (var i = 1; i <= arcSteps; i += 1) {
    final a = endAngle - sweepAngle * (i / arcSteps);
    path.lineTo(
      center.dx + innerR * math.cos(a),
      center.dy + innerR * math.sin(a),
    );
  }

  final startCenter = Offset(
    center.dx + radius * math.cos(startAngle),
    center.dy + radius * math.sin(startAngle),
  );
  for (var i = 1; i < capSteps; i += 1) {
    final a = startAngle + math.pi + endSign * math.pi * (i / capSteps);
    path.lineTo(
      startCenter.dx + half * math.cos(a),
      startCenter.dy + half * math.sin(a),
    );
  }

  path.close();
  return path;
}

/// Closed filled capsule for a round-capped line segment.
Path _filledRoundedSegmentPath(Offset from, Offset to, double strokeWidth) {
  final half = strokeWidth * 0.5;
  final delta = to - from;
  final length = delta.distance;
  if (length <= 1e-4) {
    return Path()..addOval(Rect.fromCircle(center: from, radius: half));
  }
  final baseAngle = math.atan2(delta.dy, delta.dx);
  const capSteps = 6;
  final path = Path();
  for (var i = 0; i <= capSteps; i += 1) {
    final a = baseAngle - math.pi / 2 + math.pi * (i / capSteps);
    final x = to.dx + half * math.cos(a);
    final y = to.dy + half * math.sin(a);
    if (i == 0) {
      path.moveTo(x, y);
    } else {
      path.lineTo(x, y);
    }
  }
  for (var i = 0; i <= capSteps; i += 1) {
    final a = baseAngle + math.pi / 2 + math.pi * (i / capSteps);
    path.lineTo(from.dx + half * math.cos(a), from.dy + half * math.sin(a));
  }
  path.close();
  return path;
}

class _VolumeCapsulePainter extends CustomPainter {
  _VolumeCapsulePainter({
    required this.motion,
    required this.colors,
    required this.audioTarget,
    required this.textDirection,
  }) : super(repaint: motion);

  final _VolumeMotion motion;
  final _VolumeColors colors;
  final SystemLevelAudioTarget audioTarget;
  final TextDirection textDirection;

  /// Laid-out numbers by value and quantized ink color.
  static final Map<(int, int), TextPainter> _labels = {};

  @override
  void paint(Canvas canvas, Size size) {
    final rect = Offset.zero & size;
    final radius = Radius.circular(size.shortestSide / 2);
    final shape = RRect.fromRectAndRadius(rect, radius);
    canvas.drawRRect(shape, Paint()..color = colors.smoke);

    final contents = motion.contents;
    final level = motion.level;
    final mute = motion.mute;

    // The liquid: its top is a curve that bulges with the surface spring
    // and tilts with a small ripple while it rings.
    final bulge = motion.surface;
    final fill = liquidFillPath(
      size,
      level: level,
      bulge: bulge,
      time: motion.time,
    );
    canvas.save();
    canvas.clipRRect(shape);
    final fillColor = Color.lerp(
      colors.fill,
      colors.fill.withValues(alpha: 0.38),
      mute,
    )!;
    if (level > 0 || bulge.abs() > 0.5) {
      canvas.drawPath(
        fill,
        Paint()
          ..color = fillColor.withValues(
            alpha: fillColor.a * (0.4 + 0.6 * motion._grow.value.clamp(0, 1)),
          ),
      );
    }
    canvas.restore();

    // The rim brightens under the finger.
    canvas.drawRRect(
      shape.deflate(0.5),
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1
        ..color = colors.rim.withValues(
          alpha: (colors.rim.a * (1 + motion.grabbed)).clamp(0, 1),
        ),
    );

    if (contents <= 0) return;

    // Glyph and number are drawn twice: in ink over the smoke, and in the
    // smoke's colour where the liquid covers them.
    final iconCentre = Offset(size.width / 2, size.height - size.width / 2);
    final percent = (level * 100).round();
    final labelCentre = Offset(size.width / 2, size.width / 2 + 2);
    final quantizedContents = contents >= 1
        ? 1.0
        : (contents * 64).round() / 64.0;
    for (final onFill in [false, true]) {
      canvas.save();
      if (onFill) {
        canvas.clipPath(fill);
      } else {
        canvas.clipPath(
          Path()
            ..fillType = PathFillType.evenOdd
            ..addRect(rect)
            ..addPath(fill, Offset.zero),
        );
      }
      final baseInk = onFill ? colors.inkOnFill : colors.ink;
      final ink = contents >= 1
          ? baseInk
          : baseInk.withValues(alpha: baseInk.a * contents);
      if (audioTarget == SystemLevelAudioTarget.ring) {
        _paintBell(canvas, iconCentre, size.width * 0.42, ink, mute);
      } else if (audioTarget == SystemLevelAudioTarget.alarm) {
        _paintAlarmClock(canvas, iconCentre, size.width * 0.42, ink);
      } else {
        _paintSpeaker(canvas, iconCentre, size.width * 0.42, ink, level, mute);
      }
      final labelInk = quantizedContents >= 1
          ? baseInk
          : baseInk.withValues(alpha: baseInk.a * quantizedContents);
      final label = _label(percent, labelInk);
      final labelOffset = labelCentre - Offset(label.width, label.height) / 2;
      label.paint(canvas, labelOffset);
      canvas.restore();
    }
  }

  TextPainter _label(int percent, Color ink) {
    final key = (percent, ink.toARGB32());
    final cached = _labels[key];
    if (cached != null) return cached;
    if (_labels.length >= 128) {
      for (final label in _labels.values) {
        label.dispose();
      }
      _labels.clear();
    }
    return _labels[key] = TextPainter(
      text: TextSpan(
        text: '$percent',
        style: TextStyle(
          fontSize: 14,
          fontWeight: FontWeight.w600,
          color: ink,
          fontFeatures: const [FontFeature.tabularFigures()],
        ),
      ),
      textDirection: textDirection,
    )..layout();
  }

  /// A speaker whose three waves come in as the level climbs, each one
  /// swinging open from its middle; mute strikes it through.
  void _paintSpeaker(
    Canvas canvas,
    Offset centre,
    double size,
    Color ink,
    double level,
    double mute,
  ) {
    final unit = size / 24;
    canvas.save();
    canvas.translate(centre.dx - 12 * unit, centre.dy - 12 * unit);
    canvas.scale(unit);
    final body = Path()
      ..moveTo(3, 9.5)
      ..lineTo(7, 9.5)
      ..lineTo(12, 5)
      ..lineTo(12, 19)
      ..lineTo(7, 14.5)
      ..lineTo(3, 14.5)
      ..close();
    canvas.drawPath(
      body,
      Paint()
        ..color = ink
        ..style = PaintingStyle.fill
        ..strokeJoin = StrokeJoin.round,
    );
    final wavePaint = Paint()..style = PaintingStyle.fill;
    const thresholds = [0.01, 0.34, 0.67];
    for (var index = 0; index < 3; index += 1) {
      final t = ((level - thresholds[index]) / 0.12 + 0.5).clamp(0.0, 1.0);
      final shown = t * t * (3 - 2 * t) * (1 - mute);
      if (shown <= 0.01) continue;
      final r = 3.6 + index * 3.4;
      final sweep = (0.5 + 0.5 * shown) * 1.7;
      wavePaint.color = ink.withValues(alpha: ink.a * shown);
      canvas.drawPath(
        _filledRoundedArcPath(
          const Offset(12.5, 12),
          r,
          -sweep / 2,
          sweep,
          1.9,
        ),
        wavePaint,
      );
    }
    if (mute > 0.01) {
      const from = Offset(4, 4);
      const to = Offset(20, 20);
      canvas.drawPath(
        _filledRoundedSegmentPath(from, Offset.lerp(from, to, mute)!, 2),
        Paint()
          ..style = PaintingStyle.fill
          ..color = ink,
      );
    }
    canvas.restore();
  }

  /// A bell glyph for incoming-call ring volume, struck through when silent.
  void _paintBell(
    Canvas canvas,
    Offset centre,
    double size,
    Color ink,
    double mute,
  ) {
    final unit = size / 24;
    canvas.save();
    canvas.translate(centre.dx - 12 * unit, centre.dy - 12 * unit);
    canvas.scale(unit);
    final fillPaint = Paint()
      ..color = ink
      ..style = PaintingStyle.fill;
    final body = Path()
      ..moveTo(12, 3.2)
      ..cubicTo(11.1, 3.2, 10.4, 3.9, 10.4, 4.8)
      ..lineTo(10.4, 5.4)
      ..cubicTo(7.4, 6.2, 5.8, 8.8, 5.8, 12.2)
      ..lineTo(5.8, 15.2)
      ..lineTo(4.0, 17.0)
      ..lineTo(4.0, 18.0)
      ..lineTo(20.0, 18.0)
      ..lineTo(20.0, 17.0)
      ..lineTo(18.2, 15.2)
      ..lineTo(18.2, 12.2)
      ..cubicTo(18.2, 8.8, 16.6, 6.2, 13.6, 5.4)
      ..lineTo(13.6, 4.8)
      ..cubicTo(13.6, 3.9, 12.9, 3.2, 12, 3.2)
      ..close();
    canvas.drawPath(body, fillPaint);
    canvas.drawOval(
      Rect.fromCenter(center: const Offset(12, 19.6), width: 4.0, height: 3.0),
      fillPaint,
    );
    if (mute > 0.01) {
      const from = Offset(4, 4);
      const to = Offset(20, 20);
      canvas.drawPath(
        _filledRoundedSegmentPath(from, Offset.lerp(from, to, mute)!, 2),
        fillPaint,
      );
    }
    canvas.restore();
  }

  void _paintAlarmClock(Canvas canvas, Offset centre, double size, Color ink) {
    final unit = size / 24;
    canvas.save();
    canvas.translate(centre.dx - 12 * unit, centre.dy - 12 * unit);
    canvas.scale(unit);
    final paint = Paint()
      ..color = ink
      ..style = PaintingStyle.fill;
    const face = Offset(12, 13);
    canvas.drawPath(
      Path()
        ..fillType = PathFillType.evenOdd
        ..addOval(Rect.fromCircle(center: face, radius: 8.6))
        ..addOval(Rect.fromCircle(center: face, radius: 6.6)),
      paint,
    );
    // The two bells, then the hands, which must not cross: the ink can be
    // translucent.
    for (final (from, to) in const [
      (Offset(3, 5.6), Offset(6.4, 2.8)),
      (Offset(21, 5.6), Offset(17.6, 2.8)),
      (Offset(12, 8.6), Offset(12, 13.2)),
      (Offset(13.7, 14.3), Offset(15.4, 15.5)),
    ]) {
      canvas.drawPath(_filledRoundedSegmentPath(from, to, 2), paint);
    }
    canvas.restore();
  }

  @override
  bool shouldRepaint(_VolumeCapsulePainter oldDelegate) =>
      oldDelegate.motion != motion ||
      oldDelegate.colors != colors ||
      oldDelegate.audioTarget != audioTarget ||
      oldDelegate.textDirection != textDirection;
}
