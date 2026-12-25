import 'dart:math' as math;

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:material_ui/material_ui.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/system_services.dart'
    show hapticsServiceProvider;
import 'package:denial_flutter_sdk/tokens.dart';

import '../home_drag_controller.dart';
import '../home_grid_geometry.dart';
import '../home_interactions.dart';
import 'home_frost.dart';
import 'launcher_icon.dart';

/// What a hold on an app's icon shows: the app's own shortcuts, then App
/// info and a way off home or out of its folder, in a glass island that
/// grows out of the lifted icon, above it (below its name when there is no
/// room above), over home dimmed beneath.
///
/// A row runs its shortcut or does what it says. A press anywhere else puts
/// the app back, and does nothing more. The finger moving on from the hold
/// carries the app off: the menu fades and the drag goes on as any other.
class HomeAppMenuLayer extends ConsumerStatefulWidget {
  const HomeAppMenuLayer({super.key});

  /// The shortcuts [item]'s menu lists.
  static List<DesktopAppAction> actionsOf(HomeGridItem item) =>
      item.isApp && !item.resizable
      ? item.app?.actions ?? const <DesktopAppAction>[]
      : const <DesktopAppAction>[];

  /// The rows under the shortcuts: App info for an installed app, then
  /// out of its folder, or off home while the drawer keeps it.
  static List<_Row> _rowsOf(
    HomeGridItem item, {
    required bool inFolder,
    required bool drawer,
  }) {
    if (!item.isApp || item.resizable) return const [];
    return [
      if (item.app != null) _Row.appInfo,
      if (inFolder) _Row.removeFromFolder else if (drawer) _Row.removeFromHome,
    ];
  }

  /// Whether a hold on [item] opens its menu.
  static bool hasMenu(
    HomeGridItem item, {
    required bool inFolder,
    required bool drawer,
  }) =>
      actionsOf(item).isNotEmpty ||
      _rowsOf(item, inFolder: inFolder, drawer: drawer).isNotEmpty;

  @override
  ConsumerState<HomeAppMenuLayer> createState() => _HomeAppMenuLayerState();
}

enum _Row { appInfo, removeFromFolder, removeFromHome }

class _HomeAppMenuLayerState extends ConsumerState<HomeAppMenuLayer>
    with TickerProviderStateMixin {
  static const double _width = 264;
  static const double _rowHeight = 52;
  static const double _dividerHeight = 13;
  static const double _padding = 6;
  static const double _iconGap = 12;
  static const double _margin = 12;
  static const double _radius = 26;

  /// Home dims by 28 % beneath the menu.
  static const Color _dim = Color(0x47000000);

  /// Handing the app to a drag, the menu gives way this quickly.
  static const Duration _handOff = Duration(milliseconds: 120);
  static const Duration _fold = Duration(milliseconds: 200);

  late final _open = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 320)),
  );

  /// The rows appear inside the island as it grows.
  late final _content = _open.drive(
    CurveTween(curve: const Interval(0.55, 1, curve: Curves.easeOut)),
  );
  late final _fade = MotionController(
    vsync: this,
    duration: Motion.scaled(_handOff),
    value: 1,
  );
  late final _dimming = AnimationMin<double>(_open, _fade);

  late HomeInteractions _interactions;
  bool _attached = false;
  bool _reduceMotion = false;

  /// The held app the menu shows, kept while the menu leaves.
  HomeDrag? _shown;
  bool _leaving = false;

  /// A row is running: the menu gives way at once, as when carried.
  bool _chosen = false;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _reduceMotion = MediaQuery.disableAnimationsOf(context);
    // Home hidden under an app: a menu on its way out is gone now, not
    // when home shows again. The build that follows draws nothing.
    if (_leaving && !TickerMode.valuesOf(context).enabled) {
      _shown = null;
      _leaving = false;
      _open
        ..stop()
        ..value = 0;
      _fade
        ..stop()
        ..value = 1;
    }
    final interactions = HomeInteractionScope.of(context);
    if (_attached && identical(interactions, _interactions)) return;
    if (_attached) _interactions.drag.drag.removeListener(_dragChanged);
    _interactions = interactions;
    _attached = true;
    _interactions.drag.drag.addListener(_dragChanged);
    _dragChanged();
  }

  @override
  void dispose() {
    _interactions.drag.drag.removeListener(_dragChanged);
    _open.dispose();
    _fade.dispose();
    super.dispose();
  }

  void _dragChanged() {
    final drag = _interactions.drag.drag.value;
    final shown = _shown;
    final opens =
        drag != null &&
        drag.held &&
        drag.landing == null &&
        HomeAppMenuLayer.hasMenu(
          drag.item,
          inFolder: drag.inFolder,
          drawer: _interactions.drawerEnabled,
        );
    if (opens) {
      if (shown == null || shown.item.id != drag.item.id || _leaving) {
        _leaving = false;
        _fade.value = 1;
        setState(() => _shown = drag);
        ref.read(hapticsServiceProvider).tick();
        if (_reduceMotion) {
          _open.value = 1;
        } else {
          _open.value = 0;
          springTo(
            _open,
            1,
            spring: Motion.snappy,
            telemetryLabel: 'home_app_menu_open',
          );
        }
      } else if (!identical(shown, drag)) {
        setState(() => _shown = drag);
      }
      return;
    }
    if (shown == null || _leaving) return;
    setState(() => _leaving = true);
    final carried =
        drag != null &&
        drag.item.id == shown.item.id &&
        drag.landing == null &&
        !drag.held;
    if (_reduceMotion) {
      _hide();
    } else if (carried || _chosen) {
      // The finger carries the app on, or a row runs: the menu gives way
      // at once.
      _fade
          .animateTo(
            0,
            duration: Motion.scaled(_handOff),
            curve: Curves.easeOut,
          )
          .whenComplete(_hide);
    } else {
      // Put back, or opened: the menu folds into the icon.
      _open
          .animateBack(
            0,
            duration: _fold,
            curve: Motion.md3EmphasizedAccelerate,
          )
          .whenComplete(_hide);
    }
  }

  void _hide() {
    if (!mounted || !_leaving) return;
    setState(() {
      _shown = null;
      _leaving = false;
    });
    _open.value = 0;
    _fade.value = 1;
  }

  /// A press outside the island once the hold has ended: on the lifted icon
  /// it takes the app again, anywhere else it puts the app back.
  void _pressOutside(PointerDownEvent event) {
    final drag = _interactions.drag.drag.value;
    if (drag == null || !drag.held || !drag.resting) return;
    if (HomeDragController.heldIconRect(drag).contains(event.position)) {
      return;
    }
    _interactions.dismissAppMenu(event.pointer);
  }

  void _run(DesktopAppAction action) {
    final shown = _shown;
    if (shown == null || _leaving) return;
    ref.read(hapticsServiceProvider).pulse();
    _chosen = true;
    _interactions.launchAction(shown.item, action);
    _chosen = false;
  }

  void _choose(_Row row) {
    final shown = _shown;
    if (shown == null || _leaving) return;
    ref.read(hapticsServiceProvider).pulse();
    _chosen = true;
    switch (row) {
      case _Row.appInfo:
        _interactions.openAppInfo(shown.item);
      case _Row.removeFromFolder:
        _interactions.removeFromFolder(shown.item);
      case _Row.removeFromHome:
        _interactions.removeFromHome(shown.item);
    }
    _chosen = false;
  }

  /// Where the island goes: centered on the icon and above it, or below
  /// the app's name when there is more room there. It never leaves the
  /// screen and never covers the icon; rows that do not fit scroll.
  Rect _place(Size size, Rect icon, Rect tile, double content) {
    final padding = MediaQuery.paddingOf(context);
    final width = math.min(_width, size.width - _margin * 2);
    final wanted = content + _padding * 2;
    final lifted = icon.inflate(icon.width * 0.06);
    final topLimit = padding.top + _margin;
    final bottomLimit = size.height - padding.bottom - _margin;
    final roomAbove = lifted.top - _iconGap - topLimit;
    // The cell is taller than what it draws: below means below the name's
    // two lines.
    final name =
        tile.top +
        HomeTileMetrics.iconBox +
        HomeTileMetrics.labelGap +
        HomeTileMetrics.label;
    final belowTop = math.max(lifted.bottom, name) + _iconGap;
    final roomBelow = bottomLimit - belowTop;
    final above = roomAbove >= wanted || roomAbove >= roomBelow;
    final height = math.min(
      wanted,
      math.max(_rowHeight + _padding * 2, above ? roomAbove : roomBelow),
    );
    final top = above ? lifted.top - _iconGap - height : belowTop;
    final left = (icon.center.dx - width / 2)
        .clamp(_margin, math.max(_margin, size.width - _margin - width))
        .toDouble();
    return Rect.fromLTWH(left, top, width, height);
  }

  @override
  Widget build(BuildContext context) {
    final shown = _shown;
    if (shown == null) return const SizedBox.shrink();
    final actions = HomeAppMenuLayer.actionsOf(shown.item);
    final rows = HomeAppMenuLayer._rowsOf(
      shown.item,
      inFolder: shown.inFolder,
      drawer: _interactions.drawerEnabled,
    );
    if (actions.isEmpty && rows.isEmpty) return const SizedBox.shrink();
    final divided = actions.isNotEmpty && rows.isNotEmpty;
    final content =
        (actions.length + rows.length) * _rowHeight +
        (divided ? _dividerHeight : 0);
    final l10n = context.l10n;
    final box = context.findRenderObject();
    final origin = box is RenderBox && box.attached && box.hasSize
        ? box.localToGlobal(Offset.zero)
        : Offset.zero;
    final iconGlobal = HomeDragController.visualRectFor(shown, shown.anchor);
    final icon = iconGlobal.shift(-origin);
    final tile = (shown.anchor - shown.grip - origin) & shown.size;
    final colors = context.shellColors;
    final theme = ShellTheme.of(context);
    final radius = theme.scaledRadius(_radius);
    final shape = BorderRadius.circular(radius);
    return LayoutBuilder(
      builder: (context, constraints) {
        final menu = _place(constraints.biggest, icon, tile, content);
        final scrolls = menu.height < content + _padding * 2;
        return Stack(
          fit: StackFit.expand,
          children: [
            // Home dims beneath; a press here puts the app back.
            IgnorePointer(
              ignoring: _leaving,
              child: Listener(
                behavior: HitTestBehavior.opaque,
                onPointerDown: _pressOutside,
                child: FadeTransition(
                  opacity: _dimming,
                  child: const ColoredBox(color: _dim),
                ),
              ),
            ),
            // One island: frost, shadow and rows grow out of the icon
            // together, the rows revealed inside it.
            FadeTransition(
              opacity: _fade,
              child: RetainedWindowMotion(
                progress: _open,
                begin: iconGlobal,
                beginIsGlobal: true,
                end: menu,
                beginRadius:
                    iconGlobal.width * HomeTileMetrics.iconRadiusFraction,
                endRadius: radius,
                transformChild: false,
                shadows: const [
                  BoxShadow(
                    color: Color(0x38000000),
                    blurRadius: 28,
                    offset: Offset(0, 10),
                  ),
                ],
                child: Stack(
                  fit: StackFit.expand,
                  children: [
                    HomeFrost(
                      overlay: theme.panelColor(colors.panelBackground),
                    ),
                    Positioned.fromRect(
                      rect: menu,
                      child: IgnorePointer(
                        ignoring: _leaving,
                        child: FadeTransition(
                          opacity: _content,
                          child: RepaintBoundary(
                            child: _Island(
                              shape: shape,
                              scrolls: scrolls,
                              children: [
                                for (final action in actions)
                                  _MenuRow(
                                    label: action.name,
                                    icon: action.iconPath == null
                                        ? LauncherIcon.of(shown.item)
                                        : AppIconImage(
                                            iconPath: action.iconPath,
                                          ),
                                    height: _rowHeight,
                                    onTap: () => _run(action),
                                  ),
                                if (divided)
                                  Padding(
                                    padding: const EdgeInsets.symmetric(
                                      horizontal: 14,
                                      vertical: (_dividerHeight - 1) / 2,
                                    ),
                                    child: SizedBox(
                                      height: 1,
                                      child: ColoredBox(color: colors.hairline),
                                    ),
                                  ),
                                for (final row in rows)
                                  _MenuRow(
                                    label: switch (row) {
                                      _Row.appInfo => l10n.homeAppMenuAppInfo,
                                      _Row.removeFromFolder =>
                                        l10n.homeAppMenuRemoveFromFolder,
                                      _Row.removeFromHome =>
                                        l10n.homeAppMenuRemoveFromHome,
                                    },
                                    icon: Icon(
                                      switch (row) {
                                        _Row.appInfo =>
                                          Icons.info_outline_rounded,
                                        _Row.removeFromFolder =>
                                          Icons.folder_off_rounded,
                                        _Row.removeFromHome =>
                                          Icons.remove_circle_outline_rounded,
                                      },
                                      size: 22,
                                      color: colors.panelText,
                                    ),
                                    height: _rowHeight,
                                    onTap: () => _choose(row),
                                  ),
                              ],
                            ),
                          ),
                        ),
                      ),
                    ),
                  ],
                ),
              ),
            ),
          ],
        );
      },
    );
  }
}

/// The menu's rows inside its hairline, on the frost drawn beneath.
class _Island extends StatelessWidget {
  const _Island({
    required this.shape,
    required this.scrolls,
    required this.children,
  });

  final BorderRadius shape;
  final bool scrolls;
  final List<Widget> children;

  @override
  Widget build(BuildContext context) {
    final rows = Column(mainAxisSize: MainAxisSize.min, children: children);
    return Semantics(
      container: true,
      explicitChildNodes: true,
      child: DecoratedBox(
        position: DecorationPosition.foreground,
        decoration: BoxDecoration(
          borderRadius: shape,
          border: Border.all(color: context.shellColors.hairline),
        ),
        // Taps between the rows stay on the island.
        child: GestureDetector(
          behavior: HitTestBehavior.opaque,
          onTap: () {},
          child: ClipRRect(
            borderRadius: shape,
            child: Padding(
              padding: const EdgeInsets.all(_HomeAppMenuLayerState._padding),
              child: scrolls
                  ? SingleChildScrollView(
                      physics: const ClampingScrollPhysics(),
                      child: rows,
                    )
                  : rows,
            ),
          ),
        ),
      ),
    );
  }
}

/// A row of the menu: a shortcut, with its icon or the app's, or one of
/// the rows under them.
class _MenuRow extends StatefulWidget {
  const _MenuRow({
    required this.label,
    required this.icon,
    required this.height,
    required this.onTap,
  });

  final String label;
  final Widget icon;
  final double height;
  final VoidCallback onTap;

  @override
  State<_MenuRow> createState() => _MenuRowState();
}

class _MenuRowState extends State<_MenuRow> {
  static const double _icon = 26;

  bool _pressed = false;

  void _press(bool pressed) {
    if (pressed != _pressed) setState(() => _pressed = pressed);
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    return Semantics(
      button: true,
      label: widget.label,
      excludeSemantics: true,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTapDown: (_) => _press(true),
        onTapCancel: () => _press(false),
        onTap: () {
          _press(false);
          widget.onTap();
        },
        child: AnimatedContainer(
          duration: Motion.scaled(const Duration(milliseconds: 90)),
          height: widget.height,
          padding: const EdgeInsets.symmetric(horizontal: 14),
          decoration: BoxDecoration(
            // Controls inside an island take the foreground at 8 %.
            color: _pressed
                ? colors.panelText.withValues(alpha: 0.08)
                : colors.panelText.withValues(alpha: 0),
            borderRadius: BorderRadius.circular(
              ShellTheme.of(context).scaledRadius(18),
            ),
          ),
          child: Row(
            children: [
              SizedBox.square(dimension: _icon, child: widget.icon),
              const SizedBox(width: 14),
              Expanded(
                child: Text(
                  widget.label,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: ShellText.base.copyWith(
                    color: colors.panelText,
                    fontSize: 16,
                    height: 1.2,
                    fontWeight: FontWeight.w500,
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
