import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/gestures.dart'
    show
        LongPressGestureRecognizer,
        TapGestureRecognizer,
        VelocityTracker,
        kTouchSlop;
import 'package:flutter/rendering.dart'
    show BoxHitTestResult, PipelineOwner, RenderProxyBox;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart'
    show
        CompositedTranslation,
        WindowBackdropCache,
        WindowBackdropMotion,
        WindowBackdropSlice;
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../../features/mobile/mobile_wallpaper_client.dart'
    show homeWallpaperClientProvider;
import '../../state/osk_shape.dart';
import '../../state/reference_shell_controller.dart';
import '../../state/reference_shell_metrics.dart';
import '../../state/status_bar_height.dart';
import '../../widgets/edge_panel_layer.dart' show KeyboardRide;
import '../../widgets/mobile_ui_metrics.dart';
import '../home_drawer_reflow.dart';
import '../home_drawer_search.dart';
import '../home_grid_geometry.dart';
import 'home_drawer_search_bar.dart';
import 'home_grid_page.dart' show HomeSlidingTile;
import 'home_tiles.dart';

/// Every app, by name: those on home, folders opened, and those taken off
/// it, in a full-screen glass sheet that rises from the bottom as
/// [openness] goes from 0 to 1. Pulled down from the top of its list, it
/// follows the finger up and down until the finger lifts, and [onDrag] and
/// [onDragEnd] report it. A hold on an app hands it to [onHold].
///
/// A search field at the bottom narrows the apps, and rides on the keyboard
/// it opens. The keyboard then belongs to the sheet: pulled down, the sheet
/// takes the field and the keyboard with it as one piece, and pushed back up
/// it brings them back.
class HomeAppDrawer extends ConsumerStatefulWidget {
  const HomeAppDrawer({
    super.key,
    required this.openness,
    required this.slots,
    required this.offHome,
    required this.columns,
    required this.onLaunch,
    required this.onHold,
    required this.onDrag,
    required this.onDragEnd,
  });

  final Animation<double> openness;
  final List<HomeGridItem?> slots;

  /// The apps taken off home.
  final List<HomeGridItem> offHome;
  final int columns;

  /// Opens an app from its icon, in global coordinates.
  final void Function(HomeGridItem app, Rect iconRect) onLaunch;

  /// The finger held [app], whose tile is at [tileRect], at [global]; from
  /// now on it carries the app, and the drawer no longer follows it.
  final void Function(HomeGridItem app, Rect tileRect, Offset global) onHold;

  /// Downward travel, in logical pixels.
  final ValueChanged<double> onDrag;

  /// The release's downward velocity, in logical pixels per second.
  final ValueChanged<double> onDragEnd;

  @override
  ConsumerState<HomeAppDrawer> createState() => _HomeAppDrawerState();
}

class _HomeAppDrawerState extends ConsumerState<HomeAppDrawer>
    with SingleTickerProviderStateMixin {
  static const double _margin = 20;
  static const double _rowGap = 18;

  /// Above the first row, below the status bar.
  static const double _headroom = 24;

  /// The search field at rest stands above the gesture pills' area.
  static const double _barClearance =
      ReferenceShellMetrics.gestureHitHeight +
      ReferenceShellMetrics.gestureBottomInset +
      8;
  static const double _barKeyboardGap = 12;

  final _scroll = ScrollController();
  final _translation = ValueNotifier(Offset.zero);
  double _height = 0;
  late bool _offstage;

  /// The finger that moves the list, or the sheet once it pulls.
  int? _pointer;

  /// The list was at its top and the finger moved down: the finger holds
  /// the sheet, and the list stays still, until it lifts.
  bool _pulling = false;
  late VelocityTracker _velocity;

  late final _physics = _SheetPullPhysics(pulling: () => _pulling);

  List<HomeGridItem?>? _sortedSlots;
  List<HomeGridItem>? _sortedOffHome;
  Locale? _sortedLocale;
  List<DrawerApp> _sortedApps = const [];

  late final ReferenceShellController _shell = ref.read(
    referenceShellProvider.notifier,
  );
  final _search = TextEditingController();
  final _searchFocus = FocusNode(debugLabel: 'app drawer search');
  String _query = '';

  /// What the search finds, and what it was found in.
  List<HomeGridItem>? _found;
  List<DrawerApp>? _foundIn;

  late final MotionController _reflowProgress;
  late final DrawerReflow<HomeGridItem> _reflow;
  DrawerGridMetrics? _metrics;

  /// The keyboard is up for the search: the sheet takes it down along.
  bool _holdsKeyboard = false;

  /// The finger came down on the search field, and where.
  Offset? _barDown;

  @override
  void initState() {
    super.initState();
    _reflowProgress = MotionController(
      vsync: this,
      value: 1,
      duration: Motion.scaled(const Duration(milliseconds: 300)),
    )..addStatusListener(_reflowStatusChanged);
    _reflow = DrawerReflow(progress: _reflowProgress, idOf: (app) => app.id);
    _search.addListener(_searchChanged);
    _searchFocus.addListener(_searchFocusChanged);
    _offstage = widget.openness.value == 0;
    widget.openness.addListener(_syncOpenness);
    _syncTranslation();
  }

  @override
  void didUpdateWidget(covariant HomeAppDrawer oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.openness != widget.openness) {
      oldWidget.openness.removeListener(_syncOpenness);
      widget.openness.addListener(_syncOpenness);
      _offstage = widget.openness.value == 0;
      _syncTranslation();
    }
  }

  void _syncTranslation() {
    final offset = (1 - widget.openness.value) * _height;
    _translation.value = Offset(0, offset);
    if (!_holdsKeyboard) return;
    if (!_searchFocus.hasFocus && _shell.edgePanelExtent.value == 0) {
      // It closed on its own.
      _holdsKeyboard = false;
      _shell.sinkEdgePanel(0);
    } else {
      _shell.sinkEdgePanel(offset);
    }
  }

  void _syncOpenness() {
    _syncTranslation();
    final offstage = widget.openness.value == 0;
    if (offstage != _offstage && mounted) {
      setState(() => _offstage = offstage);
      if (offstage) _endSearch();
    }
  }

  // Search -------------------------------------------------------------------

  void _searchFocusChanged() {
    final focused = _searchFocus.hasFocus;
    _shell.setKeyboardFieldRides(focused);
    if (focused) {
      _holdsKeyboard = true;
      _syncTranslation();
    }
  }

  void _searchChanged() {
    final query = _search.text.trim().toLowerCase();
    if (query == _query) return;
    final from = _found;
    final metrics = _metrics;
    final scroll = _scroll.hasClients ? _scroll.offset : 0.0;
    setState(() {
      _query = query;
      _found = null;
    });
    if (from == null || metrics == null || _offstage) return;
    final to = _foundFor(_sortedApps);
    _reflow.start(from: from, to: to, metrics: metrics, scroll: scroll);
    if (MediaQuery.disableAnimationsOf(context)) {
      _reflow.settle();
    } else {
      unawaited(_reflowProgress.forward(from: 0));
    }
    // The best answers are at the top.
    if (scroll != 0) _scroll.jumpTo(0);
  }

  void _reflowStatusChanged(AnimationStatus status) {
    if (status.isCompleted) setState(_reflow.settle);
  }

  /// The search key opens the first app found.
  void _openFirst() {
    final first = _found?.firstOrNull;
    final metrics = _metrics;
    final box = context.findRenderObject();
    if (_query.isEmpty || first == null || metrics == null) return;
    if (box is! RenderBox || !box.hasSize) return;
    final scroll = _scroll.hasClients ? _scroll.offset : 0.0;
    final tile = metrics
        .tileAt(0)
        .translate(0, -scroll)
        .shift(box.localToGlobal(_translation.value));
    _launch(
      first,
      HomeTileMetrics.iconRectIn(tile, ref.read(homeIconSizeProvider)),
    );
  }

  /// The drawer is gone, or an app leaves it: the next time it opens it
  /// shows every app. The keyboard has left with the sheet that took it down;
  /// one still up where the sheet vanishes at once [slides] away by itself.
  void _endSearch({bool slides = false}) {
    _holdsKeyboard = false;
    final focused = _searchFocus.hasFocus;
    // The sheet may have been put away while the tree is being built, when
    // the shell's state cannot change.
    scheduleMicrotask(() {
      if (!mounted) return;
      if (slides) _shell.sinkEdgePanel(0);
      if (focused && _searchFocus.hasFocus) {
        _shell.dismissEdgePanel();
        _searchFocus.unfocus();
      }
      if (_shell.edgePanelExtent.value == 0) _shell.sinkEdgePanel(0);
      _search.clear();
      _reflowProgress.value = 1;
    });
  }

  void _launch(HomeGridItem app, Rect iconRect) {
    _endSearch(slides: true);
    widget.onLaunch(app, iconRect);
  }

  /// A tap between the apps puts the keyboard away, as anywhere outside a
  /// field.
  void _blankTapped() {
    if (_searchFocus.hasFocus) _shell.dismissEdgePanel();
    _searchFocus.unfocus();
  }

  List<HomeGridItem> _foundFor(List<DrawerApp> apps) {
    final found = _found;
    if (found != null && identical(apps, _foundIn)) return found;
    _foundIn = apps;
    return _found = searchDrawerApps(apps, _query);
  }

  List<DrawerApp> _appsFor(BuildContext context) {
    final locale = Localizations.maybeLocaleOf(context);
    if (identical(_sortedSlots, widget.slots) &&
        identical(_sortedOffHome, widget.offHome) &&
        _sortedLocale == locale) {
      return _sortedApps;
    }
    _sortedSlots = widget.slots;
    _sortedOffHome = widget.offHome;
    _sortedLocale = locale;
    _sortedApps = [
      for (final app in {
        ...HomeGridLayout.appsIn(widget.slots),
        ...widget.offHome,
      })
        DrawerApp.of(context, app),
    ]..sort((a, b) => a.name.compareTo(b.name));
    return _sortedApps;
  }

  @override
  void dispose() {
    widget.openness.removeListener(_syncOpenness);
    if (_holdsKeyboard || _searchFocus.hasFocus) {
      final shell = _shell;
      scheduleMicrotask(() {
        shell
          ..setKeyboardFieldRides(false)
          ..sinkEdgePanel(0);
      });
    }
    _searchFocus.removeListener(_searchFocusChanged);
    _reflowProgress.dispose();
    _search.dispose();
    _searchFocus.dispose();
    _translation.dispose();
    _scroll.dispose();
    super.dispose();
  }

  void _down(PointerDownEvent event) {
    if (_pointer != null) return;
    _pointer = event.pointer;
    _velocity = VelocityTracker.withKind(event.kind)
      ..addPosition(event.timeStamp, event.position);
  }

  void _move(PointerMoveEvent event) {
    if (event.pointer != _pointer) return;
    _velocity.addPosition(event.timeStamp, event.position);
    if (!_pulling && event.delta.dy > 0) {
      final barDown = _barDown;
      _pulling = barDown != null
          // The field moves the sheet wherever the list is, once the finger
          // cannot be a tap on it.
          ? event.position.dy - barDown.dy > kTouchSlop
          : _scroll.hasClients &&
                _scroll.position.pixels <= _scroll.position.minScrollExtent;
    }
    if (_pulling) widget.onDrag(event.delta.dy);
  }

  void _up(PointerEvent event) {
    if (event.pointer != _pointer) return;
    _pointer = null;
    _barDown = null;
    if (!_pulling) return;
    _pulling = false;
    widget.onDragEnd(
      event is PointerUpEvent ? _velocity.getVelocity().pixelsPerSecond.dy : 0,
    );
  }

  void _hold(HomeGridItem app, Rect tileRect, Offset global) {
    // The finger carries the app now, neither the list nor the sheet.
    _pointer = null;
    _pulling = false;
    // The app lands on home, clear of the keyboard.
    _endSearch(slides: true);
    widget.onHold(app, tileRect, global);
  }

  @override
  Widget build(BuildContext context) {
    final theme = ShellTheme.of(context);
    final padding = MediaQuery.viewPaddingOf(context);
    final dpr = MediaQuery.devicePixelRatioOf(context);
    final apps = _foundFor(_appsFor(context));
    final keyboardUp =
        ref.watch(
          referenceShellProvider.select(
            (state) => state.keyboardFieldRides && state.edgePanelVisible,
          ),
        ) &&
        !_offstage;
    final keyboardHeight = keyboardUp
        ? ReferenceShellMetrics.edgePanelHeight(
            MediaQuery.sizeOf(context),
            shortcuts: ref.watch(
              referenceShellProvider.select((state) => state.oskShortcuts),
            ),
            shape: ref.watch(oskShapeProvider),
          )
        : 0.0;
    final barClearance = padding.bottom + _barClearance;
    final hasLiveWallpaper = ref.watch(homeWallpaperClientProvider) != null;
    final cachedBackdrop =
        theme.effectivePanelOpacity < 1.0 && !hasLiveWallpaper
        ? WindowBackdropCache.maybeOf(context)
        : null;
    final gridPadding = EdgeInsets.fromLTRB(
      _margin,
      padding.top + statusBarHeightOf(context, ref) + _headroom,
      _margin,
      // The last row scrolls clear of the field, wherever it stands.
      math.max(barClearance, keyboardHeight + _barKeyboardGap) +
          HomeDrawerSearchBar.height +
          _margin,
    );
    return LayoutBuilder(
      builder: (context, constraints) {
        final height = constraints.maxHeight;
        if (_height != height) {
          _height = height;
          _syncTranslation();
        }
        _metrics = DrawerGridMetrics(
          viewport: constraints.biggest,
          padding: gridPadding,
          columns: widget.columns,
          tileHeight: HomeGridLayout.minTileHeight,
          columnGap: HomeGridLayout.gridGap,
          rowGap: _rowGap,
          rightToLeft: Directionality.of(context) == TextDirection.rtl,
        );
        final foreground = TextFieldTapRegion(
          // The apps and the sheet belong to the search: a touch on
          // them keeps the keyboard, which the sheet may take along.
          child: Listener(
            onPointerDown: _down,
            onPointerMove: _move,
            onPointerUp: _up,
            onPointerCancel: _up,
            child: Stack(
              fit: StackFit.expand,
              children: [
                GestureDetector(
                  behavior: HitTestBehavior.translucent,
                  excludeFromSemantics: true,
                  onTap: _blankTapped,
                  child: _list(
                    apps,
                    gridPadding,
                    paintBackdrop: cachedBackdrop == null,
                  ),
                ),
                if (_reflow.leaving.isNotEmpty) _leavingTiles(),
                _NothingFound(
                  visible: apps.isEmpty && _query.isNotEmpty,
                  top: gridPadding.top,
                ),
                _searchBar(barClearance),
              ],
            ),
          ),
        );
        // No fade: glass under an opacity layer has nothing to blur.
        // Closed, it paints nothing, yet a finger that pulled it down
        // holds it. Snap vertical offset to physical pixels so placed
        // GPU blits stay 1:1 exact without bilinear softening or settle
        // re-rasterization.
        return Offstage(
          offstage: _offstage,
          child: CompositedTranslation(
            translation: _translation,
            devicePixelRatio: dpr,
            child: WindowBackdropMotion(
              motion: _translation,
              child: Semantics(
                container: true,
                label: context.l10n.homeDrawerSemantics,
                child: cachedBackdrop != null
                    ? Stack(
                        fit: StackFit.expand,
                        children: [
                          // Reuse home's pre-frosted static wallpaper with the
                          // sheet's darkness folded into the single glass pass
                          // instead of running a full-screen live blur on every
                          // frame of the drawer slide.
                          Positioned.fill(
                            child: Builder(
                              builder: (context) {
                                final moving =
                                    WindowBackdropCache.maybeOf(context) ??
                                    cachedBackdrop;
                                return WindowBackdropCache(
                                  backdrop: moving.backdrop,
                                  motion: moving.motion,
                                  frame: moving.frame,
                                  overlayColor: ShellMediaColors.darkness
                                      .withValues(
                                        alpha: MobileUiMetrics.sheetDarkness,
                                      ),
                                  child: Builder(
                                    builder: (context) => WindowBackdropSlice(
                                      cache:
                                          WindowBackdropCache.maybeOf(
                                            context,
                                          ) ??
                                          moving,
                                      glass: theme.windowGlassShading,
                                    ),
                                  ),
                                );
                              },
                            ),
                          ),
                          foreground,
                        ],
                      )
                    : ShellBackdropBlur(
                        separateChild: true,
                        blur: theme.effectivePanelOpacity < 1.0,
                        borderRadius: BorderRadius.zero,
                        // Paint the dark backing inside the scroll viewport via
                        // DecoratedSliver so the entire drawer foreground (backing +
                        // icons + labels) lands in RenderViewport's single full-screen
                        // PictureLayer. The engine then automatically isolates it from
                        // the status bar and places it on the GPU once for the whole
                        // slide.
                        child: foreground,
                      ),
              ),
            ),
          ),
        );
      },
    );
  }

  Widget _list(
    List<HomeGridItem> apps,
    EdgeInsets padding, {
    required bool paintBackdrop,
  }) {
    final group = SliverMainAxisGroup(
      slivers: [
        SliverPadding(
          padding: padding,
          sliver: SliverGrid(
            gridDelegate: SliverGridDelegateWithFixedCrossAxisCount(
              crossAxisCount: widget.columns,
              mainAxisExtent: HomeGridLayout.minTileHeight,
              mainAxisSpacing: _rowGap,
              crossAxisSpacing: HomeGridLayout.gridGap,
            ),
            delegate: SliverChildBuilderDelegate(
              (context, index) {
                final app = apps[index];
                return _ReflowTile(
                  key: ValueKey(app.id),
                  motion: _reflowProgress,
                  offset: () => _reflow.offsetOf(app.id),
                  scale: () => _reflow.scaleOf(app.id),
                  child: _DrawerTile(
                    app: app,
                    onLaunch: _launch,
                    onHold: _hold,
                  ),
                );
              },
              childCount: apps.length,
              addRepaintBoundaries: false,
              // An app that moves in the list keeps its tile and icon.
              findChildIndexCallback: (key) {
                final id = (key as ValueKey<String>).value;
                final index = apps.indexWhere((app) => app.id == id);
                return index < 0 ? null : index;
              },
            ),
          ),
        ),
        const SliverFillRemaining(
          hasScrollBody: false,
          child: SizedBox.shrink(),
        ),
      ],
    );
    return CustomScrollView(
      controller: _scroll,
      physics: _physics,
      slivers: [
        if (paintBackdrop)
          DecoratedSliver(
            decoration: BoxDecoration(
              // Dark like the wallpaper under home: the labels are white.
              color: ShellMediaColors.darkness.withValues(
                alpha: MobileUiMetrics.sheetDarkness,
              ),
            ),
            sliver: group,
          )
        else
          group,
      ],
    );
  }

  /// The apps the search no longer finds, shrinking where they were.
  Widget _leavingTiles() => IgnorePointer(
    child: ExcludeSemantics(
      child: RepaintBoundary(
        child: Stack(
          children: [
            for (final tile in _reflow.leaving)
              Positioned.fromRect(
                key: ValueKey(tile.item.id),
                rect: tile.rect,
                child: _ReflowTile(
                  motion: _reflowProgress,
                  offset: () => Offset.zero,
                  scale: () => _reflow.leavingScale(tile),
                  child: HomeGridItemCard(item: tile.item, allowMerge: false),
                ),
              ),
          ],
        ),
      ),
    ),
  );

  // The whole layer rides, so its bounds follow the field up and touches
  // reach it over the keyboard.
  Widget _searchBar(double clearance) => KeyboardRide(
    clearance: clearance,
    gap: _barKeyboardGap,
    child: Padding(
      padding: EdgeInsets.fromLTRB(_margin, 0, _margin, clearance),
      child: Align(
        alignment: Alignment.bottomCenter,
        child: ConstrainedBox(
          constraints: const BoxConstraints(
            maxWidth: HomeDrawerSearchBar.maxWidth,
          ),
          child: Listener(
            onPointerDown: (event) {
              if (_pointer == null) _barDown = event.position;
            },
            child: HomeDrawerSearchBar(
              controller: _search,
              focusNode: _searchFocus,
              onSubmit: _openFirst,
            ),
          ),
        ),
      ),
    ),
  );
}

/// Said under the status bar, clear of the keyboard, when no app answers.
class _NothingFound extends StatelessWidget {
  const _NothingFound({required this.visible, required this.top});

  final bool visible;
  final double top;

  @override
  Widget build(BuildContext context) {
    return IgnorePointer(
      child: Padding(
        padding: EdgeInsets.fromLTRB(32, top + 32, 32, 0),
        child: Align(
          alignment: Alignment.topCenter,
          child: AnimatedOpacity(
            opacity: visible ? 1 : 0,
            duration: MediaQuery.disableAnimationsOf(context)
                ? Duration.zero
                : Motion.scaled(const Duration(milliseconds: 200)),
            child: ExcludeSemantics(
              excluding: !visible,
              child: Text(
                context.l10n.desktopNoApplicationsFound,
                textAlign: TextAlign.center,
                style: ShellText.base.copyWith(
                  color: ShellMediaColors.lightForegroundSecondary,
                  fontSize: 20,
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Paints [child] away from its place by [offset] and [scale]d about its
/// centre, both read again whenever [motion] ticks, into the picture around
/// it: no layer of its own, nor any build or layout.
class _ReflowTile extends SingleChildRenderObjectWidget {
  const _ReflowTile({
    super.key,
    required this.motion,
    required this.offset,
    required this.scale,
    required super.child,
  });

  final Listenable motion;
  final ValueGetter<Offset> offset;
  final ValueGetter<double> scale;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderReflowTile(motion, offset, scale);

  @override
  void updateRenderObject(BuildContext context, RenderObject renderObject) {
    (renderObject as _RenderReflowTile)
      ..motion = motion
      ..offsetOf = offset
      ..scaleOf = scale
      ..markNeedsPaint();
  }
}

class _RenderReflowTile extends RenderProxyBox {
  _RenderReflowTile(this._motion, this.offsetOf, this.scaleOf);

  Listenable _motion;
  ValueGetter<Offset> offsetOf;
  ValueGetter<double> scaleOf;

  set motion(Listenable value) {
    if (identical(value, _motion)) return;
    if (attached) _motion.removeListener(markNeedsPaint);
    _motion = value;
    if (attached) _motion.addListener(markNeedsPaint);
  }

  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    _motion.addListener(markNeedsPaint);
  }

  @override
  void detach() {
    _motion.removeListener(markNeedsPaint);
    super.detach();
  }

  /// Null in its place at its size.
  Matrix4? get _transform {
    final offset = offsetOf();
    final scale = scaleOf();
    if (offset == Offset.zero && scale == 1) return null;
    final centre = size.center(Offset.zero);
    return Matrix4.translationValues(
      offset.dx + centre.dx * (1 - scale),
      offset.dy + centre.dy * (1 - scale),
      0,
    )..scaleByDouble(scale, scale, 1, 1);
  }

  @override
  void paint(PaintingContext context, Offset offset) {
    if (scaleOf() <= 0) return;
    final transform = _transform;
    if (transform == null) {
      super.paint(context, offset);
    } else {
      context.pushTransform(needsCompositing, offset, transform, super.paint);
    }
  }

  @override
  bool hitTestChildren(BoxHitTestResult result, {required Offset position}) {
    final transform = _transform;
    if (transform == null) {
      return super.hitTestChildren(result, position: position);
    }
    return result.addWithPaintTransform(
      transform: transform,
      position: position,
      hitTest: (result, position) =>
          super.hitTestChildren(result, position: position),
    );
  }

  @override
  void applyPaintTransform(RenderBox child, Matrix4 transform) {
    if (_transform case final own?) transform.multiply(own);
  }
}

/// The list's scrolling, held still while the finger pulls the sheet. A
/// list shorter than the screen still takes the drag.
class _SheetPullPhysics extends ClampingScrollPhysics {
  const _SheetPullPhysics({required this.pulling, super.parent});

  final bool Function() pulling;

  @override
  _SheetPullPhysics applyTo(ScrollPhysics? ancestor) =>
      _SheetPullPhysics(pulling: pulling, parent: buildParent(ancestor));

  @override
  bool shouldAcceptUserOffset(ScrollMetrics position) => true;

  @override
  double applyPhysicsToUserOffset(ScrollMetrics position, double offset) =>
      pulling() ? 0 : super.applyPhysicsToUserOffset(position, offset);

  @override
  Simulation? createBallisticSimulation(
    ScrollMetrics position,
    double velocity,
  ) => pulling() ? null : super.createBallisticSimulation(position, velocity);
}

class _DrawerTile extends ConsumerWidget {
  const _DrawerTile({
    required this.app,
    required this.onLaunch,
    required this.onHold,
  });

  final HomeGridItem app;
  final void Function(HomeGridItem app, Rect iconRect) onLaunch;
  final void Function(HomeGridItem app, Rect tileRect, Offset global) onHold;

  /// The tile, in global coordinates.
  static Rect? _rectOf(BuildContext context) {
    final box = context.findRenderObject();
    if (box is! RenderBox || !box.hasSize) return null;
    return MatrixUtils.transformRect(
      box.getTransformTo(null),
      Offset.zero & box.size,
    );
  }

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    return RawGestureDetector(
      behavior: HitTestBehavior.opaque,
      gestures: {
        TapGestureRecognizer:
            GestureRecognizerFactoryWithHandlers<TapGestureRecognizer>(
              TapGestureRecognizer.new,
              (tap) => tap.onTap = () {
                final rect = _rectOf(context);
                if (rect != null) {
                  onLaunch(
                    app,
                    HomeTileMetrics.iconRectIn(
                      rect,
                      ref.read(homeIconSizeProvider),
                    ),
                  );
                }
              },
            ),
        LongPressGestureRecognizer:
            GestureRecognizerFactoryWithHandlers<LongPressGestureRecognizer>(
              () => LongPressGestureRecognizer(
                duration: HomeSlidingTile.holdDuration,
              ),
              (hold) => hold.onLongPressStart = (details) {
                final rect = _rectOf(context);
                if (rect != null) onHold(app, rect, details.globalPosition);
              },
            ),
      },
      child: HomeGridItemCard(item: app, allowMerge: false),
    );
  }
}
