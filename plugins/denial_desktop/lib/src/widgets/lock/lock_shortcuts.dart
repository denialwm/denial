part of 'lock_screen_layer.dart';

/// How long a finger holds a button before it starts what the button is for:
/// long enough that a pocket or a stray tap does not.
const Duration _shortcutHold = Duration(milliseconds: 400);

/// The two buttons at the bottom of the phone's lock screen
/// (`lockScreen.shortcutLeft` and `shortcutRight`): the flashlight, the
/// camera or an app. A press and hold starts one, a tap only nudges it. They
/// move with the face, and a swipe that starts on one is the face's.
///
/// The camera shows over the lock screen when Denial lets it
/// ([lockCameraProvider]). Otherwise, and for every other app, [onOpenApp]
/// asks for the PIN first.
class _LockShortcuts extends ConsumerStatefulWidget {
  const _LockShortcuts({
    required this.area,
    required this.fade,
    required this.onOpenApp,
  });

  /// The part of the screen whose bottom corners they take.
  final Rect area;

  /// Out as the always-on picture comes, back as the screen lights.
  final Animation<double> fade;

  /// Opens the app of a desktop entry once the phone is unlocked.
  final ValueChanged<String> onOpenApp;

  static const double _size = 84.0;
  static const double _sideInset = 40.0;
  static const double _bottomInset = 40.0;

  /// Between a button and what it keeps clear of.
  static const double _clearance = 12.0;

  /// What they take from the bottom of the screen.
  static const double reach = _size + _bottomInset + _clearance;

  @override
  ConsumerState<_LockShortcuts> createState() => _LockShortcutsState();
}

class _LockShortcutsState extends ConsumerState<_LockShortcuts> {
  /// The camera was asked for here and Denial has not settled it yet.
  bool _cameraAsked = false;

  void _openCamera() {
    _cameraAsked = true;
    ref.read(lockCameraProvider.notifier).open();
  }

  void _cameraChanged(DenialLockCamera camera) {
    if (camera.phase == DenialLockCameraPhase.starting || !_cameraAsked) return;
    _cameraAsked = false;
    if (camera.phase == DenialLockCameraPhase.refused) {
      widget.onOpenApp(ref.read(shellSettingsProvider).lockScreen.cameraApp);
    }
  }

  @override
  Widget build(BuildContext context) {
    ref.listen<DenialLockCamera>(
      lockCameraProvider,
      (_, camera) => _cameraChanged(camera),
    );
    final (left, right) = ref.watch(
      shellSettingsProvider.select(
        (settings) => (
          settings.lockScreen.shortcutLeft,
          settings.lockScreen.shortcutRight,
        ),
      ),
    );
    final sensor = ref.watch(
      authenticationProvider.select((state) => state.fingerprintSensor),
    );
    final rects = lockShortcutRects(
      area: widget.area,
      screen: MediaQuery.sizeOf(context),
      padding: MediaQuery.viewPaddingOf(context),
      sensor: sensor,
    );
    return Stack(
      fit: StackFit.expand,
      children: [
        if (_button(left) case final button?)
          Positioned.fromRect(rect: rects.left, child: button),
        if (_button(right) case final button?)
          Positioned.fromRect(rect: rects.right, child: button),
      ],
    );
  }

  Widget? _button(LockShortcut shortcut) {
    final l10n = context.l10n;
    if (shortcut == LockShortcut.flashlight) {
      final (available, on) = ref.watch(
        flashlightProvider.select((state) => (state.available, state.on)),
      );
      if (!available) return null;
      return _LockShortcutButton(
        fade: widget.fade,
        label: l10n.lockShortcutFlashlight,
        active: on,
        toggled: on,
        onStart: () => ref.read(flashlightProvider.notifier).toggle(),
        child: const Icon(Icons.flashlight_on_rounded),
      );
    }
    final camera = shortcut == LockShortcut.camera;
    final entry = camera
        ? ref.watch(
            shellSettingsProvider.select(
              (settings) => settings.lockScreen.cameraApp,
            ),
          )
        : shortcut.app;
    if (entry == null) return null;
    final app = ref.watch(lockShortcutAppProvider(entry)).value;
    if (app == null) return null;
    if (camera) {
      return _LockShortcutButton(
        fade: widget.fade,
        label: l10n.lockShortcutCamera,
        busy: ref.watch(
          lockCameraProvider.select(
            (state) => state.phase == DenialLockCameraPhase.starting,
          ),
        ),
        onStart: _openCamera,
        child: const Icon(Icons.photo_camera_rounded),
      );
    }
    return _LockShortcutButton(
      fade: widget.fade,
      label: app.name,
      onStart: () => widget.onOpenApp(entry),
      child: SizedBox.square(
        dimension: 48,
        child: AppIconSlot(
          app: app,
          path: app.iconPath,
          original: AppIconImage(iconPath: app.iconPath),
        ),
      ),
    );
  }
}

/// The app of a lock screen button; null when it is not installed.
final lockShortcutAppProvider = FutureProvider.autoDispose
    .family<DesktopApp?, String>(
      (ref, entry) =>
          ref.watch(desktopAppsRepositoryProvider).loadApplication(entry),
    );

/// Where the two buttons sit in a lock screen of [screen]: in the bottom
/// corners of [area], beside the swipe pill and inside the panel's round
/// corners. One that would touch the fingerprint reader's mark or the pill
/// goes above it.
({Rect left, Rect right}) lockShortcutRects({
  required Rect area,
  required Size screen,
  required EdgeInsets padding,
  required Rect? sensor,
}) {
  const size = _LockShortcuts._size;
  const clearance = _LockShortcuts._clearance;
  final bottom =
      screen.height - math.max(_LockShortcuts._bottomInset, padding.bottom);
  final pill = Rect.fromCenter(
    center: Offset(
      area.center.dx,
      screen.height - ReferenceShellMetrics.gesturePillCentre,
    ),
    width: 180,
    height: 5,
  );
  final marks = [
    pill,
    Rect.fromCircle(
      center: fingerprintMarkCenter(sensor, screen),
      radius: fingerprintMarkReach(sensor),
    ),
  ];
  Rect clear(double left) {
    var rect = Rect.fromLTWH(left, bottom - size, size, size);
    for (final mark in marks) {
      if (rect.overlaps(mark.inflate(clearance))) {
        rect = Rect.fromLTWH(left, mark.top - clearance - size, size, size);
      }
    }
    return rect;
  }

  return (
    left: clear(
      math.max(area.left + _LockShortcuts._sideInset, padding.left + clearance),
    ),
    right: clear(
      math.min(
            area.right - _LockShortcuts._sideInset,
            screen.width - padding.right - clearance,
          ) -
          size,
    ),
  );
}

class _LockShortcutButton extends ConsumerStatefulWidget {
  const _LockShortcutButton({
    required this.fade,
    required this.label,
    required this.onStart,
    required this.child,
    this.active = false,
    this.toggled,
    this.busy = false,
  });

  final Animation<double> fade;
  final String label;
  final VoidCallback onStart;
  final Widget child;

  /// Lit: what it starts is on.
  final bool active;

  /// For a button that switches something, whether it is on.
  final bool? toggled;

  /// What it started is on its way.
  final bool busy;

  @override
  ConsumerState<_LockShortcutButton> createState() =>
      _LockShortcutButtonState();
}

class _LockShortcutButtonState extends ConsumerState<_LockShortcutButton>
    with TickerProviderStateMixin {
  static const double _grown = 0.24;
  static const double _nudged = 0.08;

  /// The growth under the finger, 1 when the hold takes.
  late final AnimationController _hold = MotionController(
    vsync: this,
    duration: _shortcutHold,
    reverseDuration: Motion.scaled(const Duration(milliseconds: 260)),
  );

  /// The little hop of a tap.
  late final AnimationController _nudge = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 320)),
  );

  late final Animation<double> _scale = _ShortcutScale(
    first: _hold,
    next: _nudge,
    grown: _grown,
    nudged: _nudged,
  );

  @override
  void initState() {
    super.initState();
    ref.read(hapticsServiceProvider).prewarm();
  }

  @override
  void didUpdateWidget(covariant _LockShortcutButton oldWidget) {
    super.didUpdateWidget(oldWidget);
    // It stays grown until what it started shows or fails.
    if (oldWidget.busy != widget.busy) {
      if (!widget.busy) {
        _hold.reverse();
      } else if (!MediaQuery.disableAnimationsOf(context)) {
        _hold.forward();
      }
    }
  }

  @override
  void dispose() {
    _hold.dispose();
    _nudge.dispose();
    super.dispose();
  }

  /// The always-on picture leaves the buttons out, for a finger too.
  bool get _present => widget.fade.value > 0.5;

  void _press() {
    if (!_present || MediaQuery.disableAnimationsOf(context)) return;
    _nudge.value = 0;
    _hold.forward();
  }

  void _letGo() {
    if (mounted && !widget.busy) _hold.reverse();
  }

  void _start() {
    if (!_present || widget.busy) return;
    ref.read(hapticsServiceProvider).heavyClick();
    widget.onStart();
  }

  void _tapped() {
    if (!_present) return;
    ref.read(hapticsServiceProvider).tick();
    if (!MediaQuery.disableAnimationsOf(context)) _nudge.forward(from: 0);
  }

  @override
  Widget build(BuildContext context) {
    final theme = context.shellTheme;
    final colors = context.shellColors;
    final radius = BorderRadius.circular(_LockShortcuts._size / 2);
    final glass = theme.transparencyMode == ShellTransparencyMode.glass;
    final cache = theme.effectivePanelOpacity < 1.0
        ? WindowBackdropCache.maybeOf(context)
        : null;
    final surface = DecoratedBox(
      decoration: BoxDecoration(
        borderRadius: radius,
        border: glass || widget.active
            ? null
            : Border.all(color: colors.hairline),
        color: widget.active
            ? ShellMediaColors.lightForeground
            : theme.panelColor(colors.panelBackground),
      ),
      child: IconTheme.merge(
        data: IconThemeData(
          size: 38,
          color: widget.active
              ? ShellMediaColors.darkSurface
              : colors.panelText,
        ),
        child: Center(child: widget.child),
      ),
    );
    final button = cache == null
        ? ShellBackdropBlur(
            grouped: true,
            separateChild: true,
            blur: theme.effectivePanelOpacity < 1.0,
            opacity: widget.fade,
            borderRadius: radius,
            child: surface,
          )
        : Stack(
            fit: StackFit.passthrough,
            children: [
              Positioned.fill(
                child: WindowBackdropMotion(
                  motion: _scale,
                  child: Builder(
                    builder: (context) => WindowBackdropSlice(
                      cache: WindowBackdropCache.maybeOf(context) ?? cache,
                      borderRadius: radius,
                      glass: theme.windowGlassShading,
                      opacity: widget.fade,
                      fadeOverlay: true,
                    ),
                  ),
                ),
              ),
              FadeTransition(opacity: widget.fade, child: surface),
            ],
          );
    return Semantics(
      container: true,
      excludeSemantics: true,
      button: true,
      toggled: widget.toggled,
      label: widget.label,
      onTap: _start,
      child: RawGestureDetector(
        behavior: HitTestBehavior.opaque,
        excludeFromSemantics: true,
        gestures: {
          // Winning at the hold's end takes the touch from the face's drag
          // and double tap; until then a swipe is the face's.
          LongPressGestureRecognizer:
              GestureRecognizerFactoryWithHandlers<LongPressGestureRecognizer>(
                () => LongPressGestureRecognizer(duration: _shortcutHold),
                (recognizer) => recognizer
                  ..onLongPressDown = ((_) => _press())
                  ..onLongPressCancel = _letGo
                  ..onLongPressStart = ((_) => _start())
                  ..onLongPressUp = _letGo,
              ),
          _LiftTapGestureRecognizer:
              GestureRecognizerFactoryWithHandlers<_LiftTapGestureRecognizer>(
                _LiftTapGestureRecognizer.new,
                (recognizer) => recognizer.onTap = _tapped,
              ),
        },
        child: ScaleTransition(scale: _scale, child: button),
      ),
    );
  }
}

/// The button's size: it grows with the hold, and a tap makes it hop once.
class _ShortcutScale extends CompoundAnimation<double> {
  _ShortcutScale({
    required super.first,
    required super.next,
    required this.grown,
    required this.nudged,
  });

  final double grown;
  final double nudged;

  @override
  double get value =>
      1.0 +
      grown * Curves.easeOut.transform(first.value) +
      nudged * math.sin(math.pi * next.value);
}
