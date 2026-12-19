import 'package:flutter/gestures.dart'
    show LongPressGestureRecognizer, TapGestureRecognizer, VelocityTracker;
import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/rendering.dart' show CompositedTranslation;
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../../widgets/mobile_ui_metrics.dart';
import '../home_grid_geometry.dart';
import 'home_app_tile.dart';
import 'home_grid_page.dart' show HomeSlidingTile;
import 'home_tiles.dart';

/// Every app, by name: those on home, folders opened, and those taken off
/// it, in a full-screen glass sheet that rises from the bottom as
/// [openness] goes from 0 to 1. Pulled down from the top of its list, it
/// follows the finger up and down until the finger lifts, and [onDrag] and
/// [onDragEnd] report it. A hold on an app hands it to [onHold].
class HomeAppDrawer extends StatefulWidget {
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
  State<HomeAppDrawer> createState() => _HomeAppDrawerState();
}

class _HomeAppDrawerState extends State<HomeAppDrawer> {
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
  List<HomeGridItem> _sortedApps = const [];

  @override
  void initState() {
    super.initState();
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
    _translation.value = Offset(0, (1 - widget.openness.value) * _height);
  }

  void _syncOpenness() {
    _syncTranslation();
    final offstage = widget.openness.value == 0;
    if (offstage != _offstage && mounted) {
      setState(() => _offstage = offstage);
    }
  }

  List<HomeGridItem> _appsFor(BuildContext context) {
    final locale = Localizations.maybeLocaleOf(context);
    if (identical(_sortedSlots, widget.slots) &&
        identical(_sortedOffHome, widget.offHome) &&
        _sortedLocale == locale) {
      return _sortedApps;
    }
    _sortedSlots = widget.slots;
    _sortedOffHome = widget.offHome;
    _sortedLocale = locale;
    final names = {
      for (final app in [
        ...HomeGridLayout.appsIn(widget.slots),
        ...widget.offHome,
      ])
        app: HomeAppTile.nameOf(context, app).toLowerCase(),
    };
    _sortedApps = names.keys.toList()
      ..sort((a, b) => names[a]!.compareTo(names[b]!));
    return _sortedApps;
  }

  @override
  void dispose() {
    widget.openness.removeListener(_syncOpenness);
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
    if (!_pulling &&
        event.delta.dy > 0 &&
        _scroll.hasClients &&
        _scroll.position.pixels <= _scroll.position.minScrollExtent) {
      _pulling = true;
    }
    if (_pulling) widget.onDrag(event.delta.dy);
  }

  void _up(PointerEvent event) {
    if (event.pointer != _pointer) return;
    _pointer = null;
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
    widget.onHold(app, tileRect, global);
  }

  @override
  Widget build(BuildContext context) {
    final theme = ShellTheme.of(context);
    final padding = MediaQuery.viewPaddingOf(context);
    final dpr = MediaQuery.devicePixelRatioOf(context);
    final apps = _appsFor(context);
    return LayoutBuilder(
      builder: (context, constraints) {
        final height = constraints.maxHeight;
        if (_height != height) {
          _height = height;
          _syncTranslation();
        }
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
            child: Semantics(
              container: true,
              label: context.l10n.homeDrawerSemantics,
              child: ShellBackdropBlur(
                separateChild: true,
                blur: theme.effectivePanelOpacity < 1.0,
                borderRadius: BorderRadius.zero,
                // Paint the dark backing inside the scroll viewport via
                // DecoratedSliver so the entire drawer foreground (backing +
                // icons + labels) lands in RenderViewport's single full-screen
                // PictureLayer. The engine then automatically isolates it from
                // the status bar and places it on the GPU once for the whole
                // slide.
                child: Listener(
                  onPointerDown: _down,
                  onPointerMove: _move,
                  onPointerUp: _up,
                  onPointerCancel: _up,
                  child: CustomScrollView(
                    controller: _scroll,
                    physics: _physics,
                    slivers: [
                      DecoratedSliver(
                        decoration: BoxDecoration(
                          // Dark like the wallpaper under home: the labels are white.
                          color: ShellMediaColors.darkness.withValues(
                            alpha: MobileUiMetrics.sheetDarkness,
                          ),
                        ),
                        sliver: SliverMainAxisGroup(
                          slivers: [
                            SliverPadding(
                              padding: EdgeInsets.fromLTRB(
                                20,
                                padding.top + 72,
                                20,
                                padding.bottom + 72,
                              ),
                              sliver: SliverGrid(
                                gridDelegate:
                                    SliverGridDelegateWithFixedCrossAxisCount(
                                      crossAxisCount: widget.columns,
                                      mainAxisExtent:
                                          HomeGridLayout.minTileHeight,
                                      mainAxisSpacing: 18,
                                      crossAxisSpacing: HomeGridLayout.gridGap,
                                    ),
                                delegate: SliverChildBuilderDelegate(
                                  (context, index) => _DrawerTile(
                                    key: ValueKey(apps[index].id),
                                    app: apps[index],
                                    onLaunch: widget.onLaunch,
                                    onHold: _hold,
                                  ),
                                  childCount: apps.length,
                                  addRepaintBoundaries: false,
                                ),
                              ),
                            ),
                            const SliverFillRemaining(
                              hasScrollBody: false,
                              child: SizedBox.shrink(),
                            ),
                          ],
                        ),
                      ),
                    ],
                  ),
                ),
              ),
            ),
          ),
        );
      },
    );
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

class _DrawerTile extends StatelessWidget {
  const _DrawerTile({
    super.key,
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
  Widget build(BuildContext context) {
    return RawGestureDetector(
      behavior: HitTestBehavior.opaque,
      gestures: {
        TapGestureRecognizer:
            GestureRecognizerFactoryWithHandlers<TapGestureRecognizer>(
              TapGestureRecognizer.new,
              (tap) => tap.onTap = () {
                final rect = _rectOf(context);
                if (rect != null) {
                  onLaunch(app, HomeTileMetrics.iconRectIn(rect));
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
