import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/gestures.dart' show VelocityTracker, kTouchSlop;
import 'package:flutter/rendering.dart' show RenderProxyBox;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart'
    show
        CompositedTranslation,
        WindowBackdropCache,
        WindowBackdropMotion,
        WindowBackdropSlice;
import 'package:denial_flutter_sdk/shell_color_scheme.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../../features/mobile/mobile_wallpaper_client.dart'
    show homeWallpaperClientProvider;
import '../../state/reference_shell_metrics.dart';
import '../../state/status_bar_height.dart';
import '../../widgets/mobile_ui_metrics.dart';
import 'sheet_pull_physics.dart';

/// What home's sheet can hold.
enum HomeSheetPage {
  /// Home's own settings, under its pages.
  menu,

  /// The widgets to put on home.
  widgets,
}

/// The glass sheet home raises from the bottom edge, from side to side:
/// [page] is what it holds, and null sends it away. From one page to the
/// other the same sheet grows to the new height, while what it holds fades
/// over.
///
/// It is dark in every theme, as the app drawer is: what it holds is drawn
/// for a wallpaper. Pulled down it follows the finger; let go low or thrown
/// down, or tapped beside, it asks [onClose].
class HomeSheet extends ConsumerStatefulWidget {
  const HomeSheet({
    super.key,
    required this.page,
    required this.active,
    required this.builder,
    required this.aboveMenu,
    required this.onClose,
  });

  final HomeSheetPage? page;

  /// Home is on screen: off it, the sheet leaves without being seen to.
  final bool active;

  /// Builds a page. It scrolls with what [HomeSheetScope] gives it.
  final Widget Function(BuildContext context, HomeSheetPage page) builder;

  /// What fills the screen above the menu.
  final WidgetBuilder aboveMenu;
  final VoidCallback onClose;

  @override
  ConsumerState<HomeSheet> createState() => _HomeSheetState();
}

/// What the sheet gives the page it holds.
class HomeSheetScope extends InheritedWidget {
  const HomeSheetScope({
    super.key,
    required this.scroll,
    required this.physics,
    required super.child,
  });

  /// The room a page leaves at its end for the gesture pills.
  static const double endClearance =
      ReferenceShellMetrics.gestureHitHeight +
      ReferenceShellMetrics.gestureBottomInset +
      8;

  final ScrollController scroll;
  final ScrollPhysics physics;

  static HomeSheetScope of(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<HomeSheetScope>()!;

  @override
  bool updateShouldNotify(HomeSheetScope oldWidget) =>
      scroll != oldWidget.scroll || physics != oldWidget.physics;
}

class _HomeSheetState extends ConsumerState<HomeSheet>
    with TickerProviderStateMixin {
  /// The glass goes on this far below the screen, for a spring that lifts the
  /// sheet a little past its place.
  static const double _overhang = 48;

  /// How dark home is around the sheet.
  static const double _dim = 0.38;

  /// Falling faster than this closes the sheet on release, and rising faster
  /// than half of it keeps it.
  static const double _flick = 700;

  /// How much of the sheet is on screen, in logical pixels.
  late final MotionController _shown;

  /// From the page the sheet held to the one it holds.
  late final MotionController _swap;

  late final Animation<double> _open = _shown.drive(_Openness(() => _wholeAt));
  late final Animation<double> _arriving = CurvedAnimation(
    parent: _swap,
    curve: const Interval(0.3, 1, curve: Curves.easeOut),
  );
  late final Animation<double> _departing = _swap.drive(
    Tween<double>(
      begin: 1,
      end: 0,
    ).chain(CurveTween(curve: const Interval(0, 0.5, curve: Curves.easeOut))),
  );

  final _translation = ValueNotifier(const Offset(0, 1e4));
  final Map<HomeSheetPage, ScrollController> _scrolls = {
    for (final page in HomeSheetPage.values) page: ScrollController(),
  };
  late final _physics = SheetPullPhysics(pulling: () => _pulling);

  HomeSheetPage? _page;
  HomeSheetPage? _leaving;

  /// The page's height; 0 before it is laid out.
  double _height = 0;

  /// The menu's, where what is above it ends.
  double _menuHeight = 0;

  /// The height the sheet had when it had fully come: home is at its darkest
  /// from there up.
  double _wholeAt = double.infinity;

  /// The finger on the sheet, and where it came down.
  int? _pointer;
  Offset _down = Offset.zero;
  late VelocityTracker _velocity;

  /// The finger holds the sheet until it lifts, and what the sheet holds
  /// stays still.
  bool _pulling = false;

  /// The finger went sideways first: it moves something on the sheet.
  bool _sideways = false;

  /// How fast the finger let the sheet fall.
  double _thrown = 0;

  bool get _closing => widget.page == null;

  @override
  void initState() {
    super.initState();
    _shown = MotionController(
      vsync: this,
      value: 0,
      lowerBound: double.negativeInfinity,
      upperBound: double.infinity,
    )..addListener(_place);
    _swap = MotionController(
      vsync: this,
      value: 1,
      duration: Motion.scaled(const Duration(milliseconds: 220)),
    )..addStatusListener(_swapStatusChanged);
    _page = widget.page;
  }

  @override
  void didUpdateWidget(covariant HomeSheet oldWidget) {
    super.didUpdateWidget(oldWidget);
    final next = widget.page;
    if (next == null) {
      if (_page == null) return;
      if (!widget.active) {
        _gone();
      } else if (oldWidget.page != null) {
        _settle(0, velocity: -_thrown);
      }
      _thrown = 0;
      return;
    }
    if (next == _page) {
      if (oldWidget.page == null) _settle(_height);
      return;
    }
    _leaving = _page;
    _page = next;
    if (_leaving != null) {
      _pointer = null;
      _pulling = false;
      if (MediaQuery.disableAnimationsOf(context)) {
        _swap.value = 1;
        _leaving = null;
      } else {
        unawaited(_swap.forward(from: 0));
      }
    }
  }

  @override
  void dispose() {
    _shown.dispose();
    _swap.dispose();
    _translation.dispose();
    for (final scroll in _scrolls.values) {
      scroll.dispose();
    }
    super.dispose();
  }

  void _swapStatusChanged(AnimationStatus status) {
    if (status.isCompleted && _leaving != null) {
      setState(() => _leaving = null);
    }
  }

  void _place() {
    if (_height > 0) {
      _translation.value = Offset(
        0,
        math.max(-_overhang, _height - _shown.value),
      );
    }
  }

  void _settle(double target, {double velocity = 0}) {
    if (_shown.value == target && !_shown.isAnimating) {
      if (target == 0) _gone();
      return;
    }
    if (MediaQuery.disableAnimationsOf(context)) {
      _shown.value = target;
      if (target == 0) _gone();
      return;
    }
    springTo(
      _shown,
      target,
      velocity: velocity,
      tolerance: Motion.pixelTolerance,
      telemetryLabel: 'home_sheet',
    ).whenCompleteOrCancel(() {
      if (mounted && _closing && _page != null && _shown.value <= 0.5) {
        setState(_gone);
      }
    });
  }

  /// The sheet has left the screen.
  void _gone() {
    _shown.stop();
    _swap.value = 1;
    _page = null;
    _leaving = null;
    _height = 0;
    _wholeAt = double.infinity;
    _pointer = null;
    _pulling = false;
    _shown.value = 0;
    _translation.value = const Offset(0, 1e4);
  }

  /// The page came out [height] high. This runs in layout, so the sheet is in
  /// its place in the frame that shows it.
  void _laidOut(double height) {
    if (height == _height) return;
    final placed =
        _height > 0 &&
        _leaving == null &&
        !_closing &&
        !_pulling &&
        !_shown.isAnimating;
    _height = height;
    _wholeAt = _leaving == null ? height : math.min(_wholeAt, height);
    if (placed) {
      _shown.value = height;
    } else {
      _place();
    }
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || _page == null) return;
      if (_page == HomeSheetPage.menu && _menuHeight != _height) {
        setState(() => _menuHeight = _height);
      }
      if (!_closing && !_pulling && _shown.value != _height) _settle(_height);
    });
  }

  // The finger ---------------------------------------------------------------

  /// Whether [global] is on what the page scrolls, and that is not at its
  /// top: the finger then scrolls it.
  bool _scrollsAt(Offset global) {
    final scroll = _scrolls[_page];
    if (scroll == null || !scroll.hasClients) return false;
    final position = scroll.position;
    if (position.pixels <= position.minScrollExtent) return false;
    final box = position.context.notificationContext?.findRenderObject();
    return box is RenderBox &&
        box.hasSize &&
        (Offset.zero & box.size).contains(box.globalToLocal(global));
  }

  void _pointerDown(PointerDownEvent event) {
    if (_pointer != null || _closing) return;
    _pointer = event.pointer;
    _down = event.position;
    _sideways = false;
    _velocity = VelocityTracker.withKind(event.kind)
      ..addPosition(event.timeStamp, event.position);
  }

  void _pointerMove(PointerMoveEvent event) {
    if (event.pointer != _pointer) return;
    _velocity.addPosition(event.timeStamp, event.position);
    if (!_pulling) {
      final travel = event.position - _down;
      if (_sideways) return;
      if (travel.dx.abs() > kTouchSlop / 2 &&
          travel.dx.abs() > travel.dy.abs()) {
        _sideways = true;
        return;
      }
      if (event.delta.dy <= 0 ||
          travel.dy < kTouchSlop / 2 ||
          _scrollsAt(_down)) {
        return;
      }
      _pulling = true;
      _shown.stop();
    }
    _shown.value = math.min(_height, _shown.value - event.delta.dy);
  }

  void _pointerUp(PointerEvent event) {
    if (event.pointer != _pointer) return;
    _pointer = null;
    if (!_pulling) return;
    _pulling = false;
    final falling = event is PointerUpEvent
        ? _velocity.getVelocity().pixelsPerSecond.dy
        : 0.0;
    if (falling > _flick ||
        (falling > -_flick / 2 && _shown.value < _height * 0.6)) {
      _thrown = math.max(0, falling);
      widget.onClose();
    } else {
      _settle(_height, velocity: -falling);
    }
  }

  // Building -----------------------------------------------------------------

  /// The theme what the sheet holds is drawn in, for the theme it is of.
  ShellThemeData? _dark;
  ShellThemeData? _darkOf;

  ShellThemeData _darkFrom(ShellThemeData theme) {
    if (theme.brightness == Brightness.dark) return theme;
    if (!identical(theme, _darkOf)) {
      _darkOf = theme;
      _dark = theme.copyWith(colors: ShellColorScheme.dark);
    }
    return _dark!;
  }

  @override
  Widget build(BuildContext context) {
    final page = _page;
    if (page == null) return const SizedBox.shrink();
    final leaving = _leaving;
    final theme = ShellTheme.of(context);
    final top =
        MediaQuery.viewPaddingOf(context).top + statusBarHeightOf(context, ref);
    return IgnorePointer(
      ignoring: _closing,
      child: Stack(
        fit: StackFit.expand,
        children: [
          GestureDetector(
            behavior: HitTestBehavior.opaque,
            excludeFromSemantics: true,
            onTap: widget.onClose,
            child: CustomPaint(painter: _DimPainter(_open, _dim)),
          ),
          if (_menuHeight > 0 &&
              (page == HomeSheetPage.menu || leaving == HomeSheetPage.menu))
            Positioned(
              key: const ValueKey('above'),
              top: top,
              left: 0,
              right: 0,
              bottom: _menuHeight,
              child: IgnorePointer(
                ignoring: page != HomeSheetPage.menu,
                child: FadeTransition(
                  opacity: _open,
                  child: FadeTransition(
                    opacity: page == HomeSheetPage.menu
                        ? kAlwaysCompleteAnimation
                        : _departing,
                    child: widget.aboveMenu(context),
                  ),
                ),
              ),
            ),
          Positioned(
            key: const ValueKey('sheet'),
            left: 0,
            right: 0,
            bottom: 0,
            child: CompositedTranslation(
              translation: _translation,
              devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
              child: WindowBackdropMotion(
                motion: _translation,
                child: Listener(
                  behavior: HitTestBehavior.opaque,
                  onPointerDown: _pointerDown,
                  onPointerMove: _pointerMove,
                  onPointerUp: _pointerUp,
                  onPointerCancel: _pointerUp,
                  child: _sheet(
                    page,
                    leaving,
                    theme,
                    // The status bar stays in sight above it.
                    MediaQuery.sizeOf(context).height - top - 12,
                  ),
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }

  Widget _sheet(
    HomeSheetPage page,
    HomeSheetPage? leaving,
    ShellThemeData theme,
    double maxHeight,
  ) {
    final radius = Radius.circular(theme.panelRadius);
    return Stack(
      clipBehavior: Clip.none,
      children: [
        Positioned(
          left: 0,
          right: 0,
          top: 0,
          bottom: -_overhang,
          child: _SheetGlass(borderRadius: BorderRadius.vertical(top: radius)),
        ),
        // A tap on the sheet stays on it.
        GestureDetector(
          behavior: HitTestBehavior.opaque,
          excludeFromSemantics: true,
          onTap: () {},
          child: ShellTheme(
            data: _darkFrom(theme),
            child: Stack(
              children: [
                if (leaving != null)
                  Positioned(
                    key: ValueKey(leaving),
                    left: 0,
                    right: 0,
                    top: 0,
                    child: IgnorePointer(
                      child: ExcludeSemantics(
                        child: _held(leaving, _departing, maxHeight),
                      ),
                    ),
                  ),
                _LaidOut(
                  key: ValueKey(page),
                  onHeight: _laidOut,
                  child: _held(
                    page,
                    leaving == null ? kAlwaysCompleteAnimation : _arriving,
                    maxHeight,
                  ),
                ),
              ],
            ),
          ),
        ),
      ],
    );
  }

  Widget _held(
    HomeSheetPage page,
    Animation<double> opacity,
    double maxHeight,
  ) => ConstrainedBox(
    constraints: BoxConstraints(maxHeight: maxHeight),
    child: FadeTransition(
      opacity: opacity,
      child: HomeSheetScope(
        scroll: _scrolls[page]!,
        physics: _physics,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            _Grip(onClose: widget.onClose),
            Flexible(child: Builder(builder: (c) => widget.builder(c, page))),
          ],
        ),
      ),
    ),
  );
}

/// The bar at the sheet's top that says it can be pulled down.
class _Grip extends StatelessWidget {
  const _Grip({required this.onClose});

  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) => Semantics(
    button: true,
    label: context.l10n.homeEditorDone,
    onTap: onClose,
    child: SizedBox(
      height: 28,
      child: Center(
        child: DecoratedBox(
          decoration: BoxDecoration(
            color: ShellMediaColors.lightForeground.withValues(alpha: 0.34),
            borderRadius: BorderRadius.circular(3),
          ),
          child: const SizedBox(width: 44, height: 5),
        ),
      ),
    ),
  );
}

/// The sheet's glass: home's wallpaper, frosted once, as in the app drawer.
/// A moving wallpaper is frosted live, and a theme without glass takes its
/// panel's colour.
class _SheetGlass extends ConsumerWidget {
  const _SheetGlass({required this.borderRadius});

  final BorderRadius borderRadius;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final theme = ShellTheme.of(context);
    final glass =
        theme.backdropBlurEnabled && theme.effectivePanelOpacity < 1.0;
    final cache = glass && ref.watch(homeWallpaperClientProvider) == null
        ? WindowBackdropCache.maybeOf(context)
        : null;
    final color = glass
        ? ShellMediaColors.darkness.withValues(
            alpha: MobileUiMetrics.sheetDarkness,
          )
        : ShellColorScheme.dark.panelBackground.withValues(alpha: 1);
    if (cache == null) {
      return ShellBackdropBlur(
        separateChild: true,
        blur: glass,
        borderRadius: borderRadius,
        child: DecoratedBox(
          decoration: BoxDecoration(color: color, borderRadius: borderRadius),
        ),
      );
    }
    return WindowBackdropCache(
      backdrop: cache.backdrop,
      motion: cache.motion,
      frame: cache.frame,
      overlayColor: color,
      child: Builder(
        builder: (context) => WindowBackdropSlice(
          cache: WindowBackdropCache.maybeOf(context) ?? cache,
          borderRadius: borderRadius,
          glass: theme.windowGlassShading,
        ),
      ),
    );
  }
}

/// How far a sheet has come, of the height at which it is whole.
class _Openness extends Animatable<double> {
  const _Openness(this.whole);

  final double Function() whole;

  @override
  double transform(double shown) =>
      (shown / whole()).clamp(0.0, 1.0).toDouble();
}

class _DimPainter extends CustomPainter {
  _DimPainter(this.open, this.strength) : super(repaint: open);

  final Animation<double> open;
  final double strength;

  @override
  void paint(Canvas canvas, Size size) => canvas.drawRect(
    Offset.zero & size,
    Paint()
      ..color = ShellMediaColors.darkness.withValues(
        alpha: strength * open.value,
      ),
  );

  @override
  bool shouldRepaint(_DimPainter oldDelegate) =>
      open != oldDelegate.open || strength != oldDelegate.strength;
}

/// Tells [onHeight] how high its child came out, while it is laid out.
class _LaidOut extends SingleChildRenderObjectWidget {
  const _LaidOut({super.key, required this.onHeight, required super.child});

  final ValueChanged<double> onHeight;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderLaidOut(onHeight);

  @override
  void updateRenderObject(BuildContext context, RenderObject renderObject) =>
      (renderObject as _RenderLaidOut).onHeight = onHeight;
}

class _RenderLaidOut extends RenderProxyBox {
  _RenderLaidOut(this.onHeight);

  ValueChanged<double> onHeight;

  @override
  void performLayout() {
    super.performLayout();
    onHeight(size.height);
  }
}
