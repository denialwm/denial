import 'package:denial_desktop/src/state/reference_shell_controller.dart';

import 'dart:async';
import 'dart:math' as math;

import 'package:material_ui/material_ui.dart' show Icons;
import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/dashboard.dart' show ShellQuickTilePanel;
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:denial_flutter_sdk/state.dart';

import '../../features/default_shell/panel_composition.dart';
import '../../state/mobile_quick_tile_edit.dart';
import '../../state/mobile_quick_tile_layout.dart';
import '../../state/phone_triggers.dart';
import '../../state/quick_settings.dart';
import '../../state/reference_shell_presentation.dart';
import '../../state/reference_shell_profile.dart';

import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart'
    show
        CompositedTranslation,
        WindowBackdropCache,
        WindowBackdropMotion,
        WindowBackdropSlice;
import 'package:denial_flutter_sdk/glass_configuration.dart'
    show ShellTransparencyMode;
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../../color_tuning/desktop_saturation.dart';
import '../../desktop/settings_application.dart';
import '../connectivity/bluetooth_detail_surface.dart';
import '../connectivity/wifi_detail_surface.dart';
import '../connectivity/mobile_data_tile.dart';
import '../notification_open.dart';
import '../session/mobile_power_menu.dart';

import 'package:denial_flutter_sdk/effects.dart';

import '../liquid/water_reveal.dart';
import '../mobile_ui_metrics.dart';
import 'display_detail_surface.dart';
import 'flashlight_detail_surface.dart';
import 'liquid_range_bar.dart';
import 'plugin_tile_panel_surface.dart';
import 'quick_settings_media_tile.dart';
import 'quick_settings_tiles.dart';
import 'volume_detail_surface.dart';

import 'mobile_notification_history.dart';
import 'shade_backdrop_scene.dart';
import 'shade_dialog_motion.dart';
import 'shade_dismiss_gesture.dart';
import 'shade_expansion_motion.dart';
import 'shade_live_scope.dart';
import 'shade_reference_geometry.dart';
import 'status_bar.dart';
import '../../state/phone_desk.dart';

enum ShadePage { notifications, quickSettings }

/// The scene's backdrop frosted once, when the translucent shade can show it
/// in place of live material.
WindowBackdropCache? _frostedShadeBackdrop(BuildContext context) =>
    context.shellTheme.effectivePanelOpacity < 1
    ? WindowBackdropCache.maybeOf(context)
    : null;

final _blurFraction = Animatable<double>.fromCallback(
  ColorOsShadeMotion.blurFraction,
);

/// ColorOS-style split notification and control-center shade. [progress] is
/// `0` when hidden and `1` when open. The originating half of the status bar
/// selects a page; a horizontal swipe switches pages once fully expanded.
class QuickSettingsShade extends ConsumerStatefulWidget {
  const QuickSettingsShade({
    super.key,
    required this.progress,
    this.active = true,
    this.closed = false,
    this.live,
    this.warmAllPages = false,
    this.page = ShadePage.quickSettings,
    this.onPageChanged,
    this.sheet,
  });

  final Animation<double> progress;
  final bool active;
  final bool closed;

  /// True while the shade is visible or animating. When false (completely
  /// closed and offstage), the shade drops live provider subscriptions via
  /// [ShadeLiveScope] while retaining its built subtree so reopening does not
  /// re-inflate every tile and slider. Defaults to `active || !closed`, so a
  /// non-interactive preview with `active: false, closed: false` still renders.
  final bool? live;

  /// When true during a one-frame offstage warm-up pass, inflates both shade
  /// pages into their frozen subtrees so the first pull-down is already warm.
  final bool warmAllPages;
  final ShadePage page;
  final ValueChanged<ShadePage>? onPageChanged;

  /// The sheet style's contents fraction: 1 whenever the shade shows at all.
  /// With it the glass and the contents come down as one sheet that
  /// [progress] slides over the screen, to its bottom when open; without
  /// it the glass fades in and the contents shift a little.
  final Animation<double>? sheet;

  @override
  ConsumerState<QuickSettingsShade> createState() => _QuickSettingsShadeState();
}

class _QuickSettingsShadeState extends ConsumerState<QuickSettingsShade> {
  final BackdropKey _shadeBackdropKey = BackdropKey();
  final BackdropKey _chromeBackdropKey = BackdropKey();
  Widget? _frozen;
  bool _notificationsScrolled = false;

  void _handleNotificationsScrolledChanged(bool scrolled) {
    if (_notificationsScrolled == scrolled || !mounted) return;
    setState(() => _notificationsScrolled = scrolled);
  }

  @override
  Widget build(BuildContext context) {
    ref.listen<bool>(
      referenceShellProvider.select(
        (state) =>
            !state.quickSettingsVisible && !state.quickSettingsDragActive,
      ),
      (_, isClosed) {
        if (isClosed) {
          ref.read(mobileQuickTileEditProvider.notifier).cancel();
        }
      },
    );
    final isLive = widget.live ?? (widget.active || !widget.closed);
    if (!isLive) {
      return ShadeLiveScope(
        live: false,
        child: _frozen ?? const SizedBox.shrink(),
      );
    }
    final editing = ref.watch(
      mobileQuickTileEditProvider.select((state) => state.editing),
    );
    final controller = ref.read(referenceShellProvider.notifier);
    final sheet = widget.sheet;
    final progress = widget.progress;
    final active = widget.active;
    final closed = widget.closed;
    final page = widget.page;
    final onPageChanged = widget.onPageChanged;
    final contents = sheet ?? progress;

    final shade = IgnorePointer(
      ignoring: !active,
      child: ShadeBackdropScene(
        progress: contents,
        dimProgress: progress,
        cached: sheet == null && _frostedShadeBackdrop(context) != null,
        child: BackdropGroup(
          backdropKey: _shadeBackdropKey,
          // A drag on the contents continues from where the shade is.
          child: ShadeDragProgress(
            progress: progress,
            child: ClipRect(
              child: Stack(
                fit: StackFit.expand,
                children: [
                  ShadeDismissGesture(
                    progress: progress,
                    enabled: !editing,
                    child: const SizedBox.expand(),
                  ),
                  _FullScreenShade(
                    progress: contents,
                    slide: sheet == null ? null : progress,
                    // Notifications scroll over the status row once scrolled
                    // past the top, so keep the header beneath them then (and
                    // on the non-sheet fade shade where rows exit over it).
                    // On quick settings and an unscrolled sheet notifications
                    // page, nothing overlaps the header, so painting it above
                    // keeps its glyphs out of the tiles' and cards' shared
                    // BackdropGroup frost chain during shade motion.
                    headerAboveChild:
                        page == ShadePage.quickSettings ||
                        (sheet != null && !_notificationsScrolled),
                    // These siblings swap paint order when a swipe settles.
                    // Keep the pager, its entrance animations and covers.
                    header: ShadeHeaderStatusLayer(
                      key: const ValueKey('shade-header'),
                      progress: contents,
                    ),
                    child: Focus(
                      key: const ValueKey('shade-pages'),
                      autofocus: active,
                      canRequestFocus: active,
                      onKeyEvent: (_, event) {
                        if (event is KeyDownEvent &&
                            event.logicalKey == LogicalKeyboardKey.escape) {
                          if (ref.read(mobileQuickTileEditProvider).editing) {
                            ref
                                .read(mobileQuickTileEditProvider.notifier)
                                .cancel();
                            return KeyEventResult.handled;
                          }
                          controller.closeQuickSettings();
                          return KeyEventResult.handled;
                        }
                        return KeyEventResult.ignored;
                      },
                      child: GestureDetector(
                        behavior: HitTestBehavior.opaque,
                        onTap: () {},
                        child: ShadeReferenceViewport(
                          child: ColorOsShadeContentTranslation(
                            progress: contents,
                            // Sibling tiles and sliders sit above the shade's
                            // glass and backing tint without overlapping each
                            // other, so they share one frosted backdrop here.
                            child: BackdropGroup(
                              backdropKey: _chromeBackdropKey,
                              child: _ShadeChrome(
                                progress: contents,
                                openProgress: progress,
                                closed: closed,
                                active: active,
                                warmAllPages: widget.warmAllPages,
                                editing: editing,
                                page: page,
                                onPageChanged: onPageChanged,
                                onNotificationsScrolledChanged:
                                    _handleNotificationsScrolledChanged,
                              ),
                            ),
                          ),
                        ),
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
    final Widget built = sheet == null
        ? shade
        // The sheet is real glass over the live scene, a moving wallpaper
        // included: nothing in it draws the frost captured once.
        : WindowBackdropCache(
            backdrop: null,
            motion: const AlwaysStoppedAnimation<double>(0),
            child: shade,
          );
    _frozen = built;
    return ShadeLiveScope(live: true, child: built);
  }
}

class _FullScreenShade extends StatefulWidget {
  const _FullScreenShade({
    required this.progress,
    required this.header,
    required this.child,
    this.headerAboveChild = false,
    this.slide,
  });

  final Animation<double> progress;

  /// Drawn over the shade's material, beneath [child] unless
  /// [headerAboveChild] is set (quick settings, where nothing overlaps it).
  final Widget header;
  final Widget child;
  final bool headerAboveChild;

  /// Moves the material and [child] down as one sheet, from above the
  /// screen at 0 to covering it at 1. The [header] stays in place.
  final Animation<double>? slide;

  @override
  State<_FullScreenShade> createState() => _FullScreenShadeState();
}

class _FullScreenShadeState extends State<_FullScreenShade> {
  final _offset = ValueNotifier(Offset.zero);
  late final _settled = ValueNotifier<bool>(
    widget.slide == null || widget.slide!.value >= 1.0,
  );
  double _height = 0;

  @override
  void initState() {
    super.initState();
    widget.slide?.addListener(_slid);
  }

  @override
  void didUpdateWidget(covariant _FullScreenShade oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.slide != widget.slide) {
      oldWidget.slide?.removeListener(_slid);
      widget.slide?.addListener(_slid);
      _slid();
    }
  }

  @override
  void dispose() {
    widget.slide?.removeListener(_slid);
    _offset.dispose();
    _settled.dispose();
    super.dispose();
  }

  void _slid() {
    final slide = widget.slide;
    final settled = slide == null || slide.value >= 1.0;
    if (_settled.value != settled) {
      _settled.value = settled;
    }
    _offset.value = slide == null
        ? Offset.zero
        : Offset(0, -(1 - unit(slide.value)) * _height);
  }

  @override
  Widget build(BuildContext context) {
    if (widget.slide == null) return _shade(context, null);
    return LayoutBuilder(
      builder: (context, constraints) {
        if (_height != constraints.maxHeight) {
          _height = constraints.maxHeight;
          _slid();
        }
        return _shade(context, _offset);
      },
    );
  }

  /// [child] carried by the sheet; slices of a frosted backdrop inside it
  /// sample where the sheet has taken them.
  Widget _slide(
    BuildContext context,
    ValueListenable<Offset>? offset,
    Widget child,
  ) => offset == null
      ? child
      : CompositedTranslation(
          translation: offset,
          devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
          child: WindowBackdropMotion(motion: offset, child: child),
        );

  Widget _shade(BuildContext context, ValueListenable<Offset>? offset) {
    final progress = widget.progress;
    final header = widget.header;
    final child = widget.child;
    final theme = ShellTheme.of(context);
    // On glass the shade is as dark as home's app drawer: its backing over
    // the dim beneath it adds up to the drawer's darkness.
    final backing = theme.transparencyMode == ShellTransparencyMode.glass
        ? theme
              .panelColor(context.shellColors.panelBackground)
              .withValues(
                alpha:
                    1 -
                    (1 - MobileUiMetrics.sheetDarkness) /
                        (1 - ShadeBackdropScene.dim.a),
              )
        : null;
    final baseGradient = backing != null
        ? null
        : theme.panelGradient(
            context.shellColors.panelBackground,
            context.shellColors.panelBackgroundBottom,
          );
    final sheetRadius = offset != null
        ? BorderRadius.vertical(bottom: Radius.circular(theme.panelRadius))
        : BorderRadius.zero;
    // Scale the fill's own alpha instead of wrapping a full-screen
    // RepaintBoundary in FadeTransition: avoids pushing a 1080x2400
    // OpacityLayer slice fallback during shade motion and lets Stagecraft fold
    // the solid glass backing directly into Glass.overlay / glass_flat.frag.
    final radiusListenable = offset != null
        ? Listenable.merge([progress, _settled])
        : progress;
    final background = AnimatedBuilder(
      animation: radiusListenable,
      builder: (context, _) {
        final opacity = ColorOsShadeMotion.blurFraction(progress.value);
        if (opacity <= 0) return const SizedBox.shrink();
        final activeRadius = _settled.value ? BorderRadius.zero : sheetRadius;
        return DecoratedBox(
          decoration: BoxDecoration(
            borderRadius: activeRadius == BorderRadius.zero
                ? null
                : activeRadius,
            color: backing == null
                ? null
                : opacity >= 1
                ? backing
                : backing.withValues(alpha: backing.a * opacity),
            gradient: baseGradient == null
                ? null
                : opacity >= 1
                ? baseGradient
                : baseGradient.scale(opacity),
          ),
        );
      },
    );
    final cache = _frostedShadeBackdrop(context);
    if (cache != null) {
      final fade = progress.drive(_blurFraction);
      return RepaintBoundary(
        child: ShadeBackdropRegion(
          occludesNotifications: false,
          borderRadius: BorderRadius.zero,
          // The frosted wallpaper fades in as the live material's strength
          // would ramp, and its overlay dims the scene beneath. Notification
          // cards draw the same dimmed frost as their glass.
          child: WindowBackdropCache(
            backdrop: cache.backdrop,
            motion: cache.motion,
            overlayColor: ShadeBackdropScene.dim,
            overlayOpacity: fade,
            child: Stack(
              fit: StackFit.expand,
              children: [
                _slide(
                  context,
                  offset,
                  Builder(
                    builder: (context) {
                      final dimmed = WindowBackdropCache.maybeOf(context);
                      return dimmed == null
                          ? const SizedBox.expand()
                          : WindowBackdropSlice(
                              cache: dimmed,
                              glass: theme.windowGlassShading,
                              opacity: fade,
                            );
                    },
                  ),
                ),
                _slide(context, offset, background),
                header,
                // Live glass would blur the panel backing and the dim
                // together. The cards' frost carries both in its overlay.
                WindowBackdropCache(
                  backdrop: cache.backdrop,
                  motion: cache.motion,
                  overlayColor: Color.alphaBlend(
                    backing ??
                        theme.panelColor(
                          Color.lerp(
                            context.shellColors.panelBackground,
                            context.shellColors.panelBackgroundBottom,
                            0.5,
                          )!,
                        ),
                    ShadeBackdropScene.dim,
                  ),
                  overlayOpacity: fade,
                  child: _slide(context, offset, child),
                ),
              ],
            ),
          ),
        ),
      );
    }
    Widget glass(Widget composedShade, BorderRadius radius) => AnimatedBuilder(
      animation: radius == BorderRadius.zero ? progress : radiusListenable,
      child: composedShade,
      builder: (context, composedShade) {
        final blur = ColorOsShadeMotion.blurFraction(progress.value);
        final activeRadius = _settled.value ? BorderRadius.zero : radius;
        return ShellBackdropBlur(
          grouped: true,
          blur:
              !ShadeBackdropScene.sharesBlur(context) &&
              theme.effectivePanelOpacity < 1.0,
          strength: blur,
          borderRadius: activeRadius,
          child: composedShade!,
        );
      },
    );
    if (offset != null) {
      // One sheet: its glass, rounded at the bottom like a panel, the
      // header and the contents move together over the status row.
      return RepaintBoundary(
        child: _slide(
          context,
          offset,
          // Its contents come down whole and are seen as the sheet brings
          // them into view; their liquid moves as they are.
          LiquidSheet(
            travel: widget.slide!,
            extent: _height,
            child: Stack(
              fit: StackFit.expand,
              children: [
                ValueListenableBuilder<bool>(
                  valueListenable: _settled,
                  child: glass(background, sheetRadius),
                  builder: (context, settled, sheetGlass) =>
                      ShadeBackdropRegion(
                        occludesNotifications: false,
                        borderRadius: settled ? BorderRadius.zero : sheetRadius,
                        child: sheetGlass!,
                      ),
                ),
                if (!widget.headerAboveChild) header,
                child,
                if (widget.headerAboveChild) header,
              ],
            ),
          ),
        ),
      );
    }
    return RepaintBoundary(
      child: ShadeBackdropRegion(
        occludesNotifications: false,
        borderRadius: BorderRadius.zero,
        child: glass(
          Stack(
            fit: StackFit.expand,
            children: [
              Positioned.fill(child: background),
              if (!widget.headerAboveChild) header,
              child,
              if (widget.headerAboveChild) header,
            ],
          ),
          BorderRadius.zero,
        ),
      ),
    );
  }
}

class _ShadeChrome extends StatelessWidget {
  const _ShadeChrome({
    required this.progress,
    required this.openProgress,
    required this.closed,
    required this.active,
    required this.warmAllPages,
    required this.editing,
    required this.page,
    required this.onPageChanged,
    this.onNotificationsScrolledChanged,
  });

  final Animation<double> progress;
  final Animation<double> openProgress;
  final bool closed;
  final bool active;
  final bool warmAllPages;
  final bool editing;
  final ShadePage page;
  final ValueChanged<ShadePage>? onPageChanged;
  final ValueChanged<bool>? onNotificationsScrolledChanged;

  @override
  Widget build(BuildContext context) {
    final padding = MediaQuery.paddingOf(context);
    final headerTop = math.max(40.0, padding.top);
    const statusHeight = 18.0;
    final contentTop = headerTop + statusHeight + ShadeHeaderClock.statusGap;
    return Stack(
      fit: StackFit.expand,
      children: [
        Positioned.fill(
          top: contentTop,
          child: _ShadePager(
            progress: progress,
            openProgress: openProgress,
            closed: closed,
            active: active,
            warmAllPages: warmAllPages,
            editing: editing,
            page: page,
            onPageChanged: onPageChanged,
            onNotificationsScrolledChanged: onNotificationsScrolledChanged,
          ),
        ),
      ],
    );
  }
}

class _ShadePager extends StatefulWidget {
  const _ShadePager({
    required this.progress,
    required this.openProgress,
    required this.closed,
    required this.active,
    required this.warmAllPages,
    required this.editing,
    required this.page,
    required this.onPageChanged,
    this.onNotificationsScrolledChanged,
  });

  final Animation<double> progress;

  /// The real 0..1 shade expansion progress (distinct from [progress], which
  /// jumps straight to 1 on Frame 0 for sheet-mode shades).
  final Animation<double> openProgress;
  final bool closed;
  final bool active;
  final bool warmAllPages;
  final bool editing;
  final ShadePage page;
  final ValueChanged<ShadePage>? onPageChanged;
  final ValueChanged<bool>? onNotificationsScrolledChanged;

  @override
  State<_ShadePager> createState() => _ShadePagerState();
}

class _ShadePagerState extends State<_ShadePager>
    with SingleTickerProviderStateMixin {
  late final AnimationController _settle;
  Animation<double>? _settleValue;
  double _dragFraction = 0;
  bool _dragging = false;

  // Each page moves as its own layer; a page swipe rebuilds nothing.
  final _pageTranslations = [
    ValueNotifier(Offset.zero),
    ValueNotifier(Offset.zero),
  ];
  late final _pageMotion = Listenable.merge(_pageTranslations);
  double _width = 0;
  int _currentIndex = 0;
  bool _neighborWarm = false;
  bool _neighborWarmScheduled = false;

  /// Warms the hidden neighbor page once the shade finishes opening so
  /// starting a horizontal page swipe never flips ShadeLiveScope on Frame 0.
  void _observeProgress() {
    if (!widget.active || widget.openProgress.value <= 0) {
      if (_neighborWarm && mounted) {
        setState(() => _neighborWarm = false);
      } else {
        _neighborWarm = false;
      }
      return;
    }
    if (_neighborWarm ||
        _neighborWarmScheduled ||
        widget.openProgress.value < 0.99) {
      return;
    }
    _neighborWarmScheduled = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _neighborWarmScheduled = false;
      if (!mounted ||
          !widget.active ||
          _neighborWarm ||
          widget.openProgress.value < 0.99) {
        return;
      }
      setState(() => _neighborWarm = true);
    });
  }

  /// Moves the pages to [fraction]. Rebuilds only when the neighbor page
  /// starts or stops being painted.
  void _setDragFraction(double fraction) {
    final wasMoving = _dragFraction != 0;
    _dragFraction = fraction;
    _syncPages();
    if (wasMoving != (fraction != 0) && mounted) setState(() {});
  }

  void _syncPages() {
    for (var index = 0; index < _pageTranslations.length; index++) {
      _pageTranslations[index].value = Offset(
        (index - _currentIndex + _dragFraction) * _width,
        0,
      );
    }
  }

  @override
  void initState() {
    super.initState();
    _settle = MotionController(vsync: this, duration: Motion.cardSettle)
      ..addListener(() {
        final animation = _settleValue;
        if (animation != null) _setDragFraction(animation.value);
      });
    widget.openProgress.addListener(_observeProgress);
    _observeProgress();
  }

  @override
  void didUpdateWidget(covariant _ShadePager oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.openProgress != widget.openProgress) {
      oldWidget.openProgress.removeListener(_observeProgress);
      widget.openProgress.addListener(_observeProgress);
    }
    if (oldWidget.active && !widget.active) {
      _settle.stop();
      _settleValue = null;
      _dragFraction = 0;
      _dragging = false;
      _neighborWarm = false;
      return;
    }
    if (oldWidget.page != widget.page && !_settle.isAnimating) {
      _dragFraction = 0;
    }
    _observeProgress();
  }

  @override
  void dispose() {
    widget.openProgress.removeListener(_observeProgress);
    _settle.dispose();
    for (final translation in _pageTranslations) {
      translation.dispose();
    }
    super.dispose();
  }

  int _index(ShadePage page, TextDirection direction) =>
      direction == TextDirection.ltr
      ? (page == ShadePage.notifications ? 0 : 1)
      : (page == ShadePage.quickSettings ? 0 : 1);

  ShadePage _pageAt(int index, TextDirection direction) =>
      direction == TextDirection.ltr
      ? (index == 0 ? ShadePage.notifications : ShadePage.quickSettings)
      : (index == 0 ? ShadePage.quickSettings : ShadePage.notifications);

  void _startHorizontalDrag(DragStartDetails _) {
    if (widget.editing || widget.openProgress.value < 0.98) return;
    // A finger that lands while the pages settle catches them where they
    // are; the page they were heading for changes only when one settles.
    _settle.stop();
    _settleValue = null;
    _dragging = true;
  }

  void _updateHorizontalDrag(
    DragUpdateDetails details,
    double width,
    TextDirection direction,
  ) {
    if (!_dragging || width <= 0) return;
    final index = _index(widget.page, direction);
    final next = _dragFraction + details.delta.dx / width;
    _setDragFraction(
      next.clamp(index == 0 ? -1.0 : 0.0, index == 0 ? 0.0 : 1.0).toDouble(),
    );
  }

  void _endHorizontalDrag(
    DragEndDetails details,
    double width,
    TextDirection direction,
  ) {
    if (!_dragging) return;
    _dragging = false;
    final index = _index(widget.page, direction);
    final velocity = details.primaryVelocity ?? 0;
    final displacement = _dragFraction.abs() * width;
    final referenceScale = colorOsShadeScaleForViewport(
      MediaQuery.sizeOf(context),
    );
    final fling =
        velocity.abs() >= 250 * referenceScale &&
        displacement >= 30 * referenceScale;
    final towardNext = fling ? velocity < 0 : _dragFraction < 0;
    final change = displacement >= 90 * referenceScale || fling;
    final targetIndex = change
        ? (index + (towardNext ? 1 : -1)).clamp(0, 1)
        : index;
    final changing = targetIndex != index;
    final target = changing ? (targetIndex > index ? -1.0 : 1.0) : 0.0;
    _settleValue = Tween<double>(
      begin: _dragFraction,
      end: target,
    ).animate(CurvedAnimation(parent: _settle, curve: Motion.standard));
    _settle.duration = MediaQuery.disableAnimationsOf(context)
        ? Duration.zero
        : Motion.cardSettle;
    _settle
      ..value = 0
      ..forward().whenComplete(() {
        if (!mounted) return;
        if (changing) {
          widget.onPageChanged?.call(_pageAt(targetIndex, direction));
        }
        _settleValue = null;
        _setDragFraction(0);
      });
  }

  /// A landscape or tablet shade shows both pages at once, notifications at
  /// the start and the controls at the end, each one and a half phones wide.
  Widget _buildSideBySide(double width) {
    final column = math.min(
      colorOsReferenceShortSide * ShadeReferenceGeometry.columnGrowth,
      width / 2,
    );
    return ShadeDismissGesture(
      progress: widget.progress,
      enabled: !widget.editing,
      child: Stack(
        fit: StackFit.expand,
        children: [
          PositionedDirectional(
            start: 0,
            top: 0,
            bottom: 0,
            width: column,
            child: _NotificationCenterPage(
              progress: widget.progress,
              closed: widget.closed,
              active: widget.active,
              live: true,
              onScrolledChanged: widget.onNotificationsScrolledChanged,
            ),
          ),
          PositionedDirectional(
            end: 0,
            top: 0,
            bottom: 0,
            width: column,
            child: _ControlCenterPage(progress: widget.progress, active: true),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final direction = Directionality.of(context);
    final columns = ShadeReferenceGeometry.columnsOf(context);
    return LayoutBuilder(
      builder: (context, constraints) {
        final width = constraints.maxWidth;
        if (columns) return _buildSideBySide(width);
        final currentIndex = _index(widget.page, direction);
        _width = width;
        _currentIndex = currentIndex;
        _syncPages();
        final pixelRatio = MediaQuery.devicePixelRatioOf(context);
        final outerLive = ShadeLiveScope.of(context);
        Widget buildPage(ShadePage page) {
          final index = _index(page, direction);
          final isCurrent = index == currentIndex;
          final offstage = !isCurrent && _dragFraction == 0;
          final pageLive =
              outerLive && (!offstage || _neighborWarm || widget.warmAllPages);
          return Positioned.fill(
            child: CompositedTranslation(
              translation: _pageTranslations[index],
              devicePixelRatio: pixelRatio,
              child: IgnorePointer(
                ignoring: !isCurrent,
                child: ExcludeSemantics(
                  excluding: !isCurrent,
                  // The other page is a full width away until a page drag or
                  // its settle moves it. Keep it laid out, but do not paint
                  // its glass and lists off screen.
                  child: Offstage(
                    offstage: offstage,
                    child: ShadeLiveScope(
                      live: pageLive,
                      child: page == ShadePage.quickSettings
                          ? _ControlCenterPage(
                              progress: widget.progress,
                              active: pageLive,
                            )
                          : _NotificationCenterPage(
                              progress: widget.progress,
                              closed: widget.closed,
                              active: widget.active && isCurrent,
                              live: pageLive,
                              onScrolledChanged:
                                  widget.onNotificationsScrolledChanged,
                            ),
                    ),
                  ),
                ),
              ),
            ),
          );
        }

        return GestureDetector(
          behavior: HitTestBehavior.opaque,
          onHorizontalDragStart: _startHorizontalDrag,
          onHorizontalDragUpdate: (details) =>
              _updateHorizontalDrag(details, width, direction),
          onHorizontalDragEnd: (details) =>
              _endHorizontalDrag(details, width, direction),
          onHorizontalDragCancel: () => _endHorizontalDrag(
            DragEndDetails(primaryVelocity: 0),
            width,
            direction,
          ),
          child: WindowBackdropMotion(
            motion: _pageMotion,
            child: Stack(
              fit: StackFit.expand,
              children: [
                // Zero-draw anchor captures the shared BackdropGroup frost before either page paints.
                // Start below the expanded header clock so it never overlaps
                // notifications' clock glyphs when headerAboveChild is false,
                // and extend down above the bottom sheet corner radius so it
                // stays on screen throughout sheet slides and live drags.
                if (context.shellTheme.effectivePanelOpacity < 1)
                  Builder(
                    builder: (context) {
                      final anchorTop =
                          ShadeHeaderClock.blockHeight *
                              ShadeReferenceGeometry.inverseScaleOf(context) +
                          16;
                      final anchorHeight = math.max(
                        1.0,
                        constraints.maxHeight - anchorTop - 48.0,
                      );
                      return Positioned(
                        left: 24,
                        top: anchorTop,
                        width: 1,
                        height: anchorHeight,
                        child: IgnorePointer(
                          child: ShellBackdropBlur(
                            grouped: true,
                            blur: true,
                            blendMode: BlendMode.dst,
                            child: const SizedBox.expand(),
                          ),
                        ),
                      );
                    },
                  ),
                buildPage(ShadePage.quickSettings),
                buildPage(ShadePage.notifications),
              ],
            ),
          ),
        );
      },
    );
  }
}

class _ControlCenterPage extends ConsumerStatefulWidget {
  const _ControlCenterPage({required this.progress, this.active = true});

  final Animation<double> progress;
  final bool active;

  @override
  ConsumerState<_ControlCenterPage> createState() => _ControlCenterPageState();
}

class _ControlCenterPageState extends ConsumerState<_ControlCenterPage> {
  final ScrollController _scrollController = ScrollController();
  List<String> _editAvailableIds = const <String>[];
  Set<String> _registeredIds = MobileQuickTileIds.all;
  Widget? _frozen;
  Object? _frozenKey;

  @override
  void dispose() {
    _scrollController.dispose();
    super.dispose();
  }

  void _handleTilesCataloged(
    List<String> editAvailableIds,
    Set<String> registeredIds,
  ) {
    _editAvailableIds = editAvailableIds;
    _registeredIds = registeredIds;
  }

  void _handleStartEdit() {
    final saved = ref.read(mobileQuickTileSavedLayoutProvider);
    final resolved = MobileQuickTileLayout.resolve(
      saved: saved,
      availableIds: _editAvailableIds,
      defaultHiddenIds: MobileQuickTileIds.defaultHidden,
    );
    ref.read(mobileQuickTileEditProvider.notifier).begin(resolved);
  }

  void _handleSaveEdit() {
    ref
        .read(mobileQuickTileEditProvider.notifier)
        .save(availableIds: _editAvailableIds, registeredIds: _registeredIds);
  }

  @override
  Widget build(BuildContext context) {
    if (!widget.active || !ShadeLiveScope.of(context)) {
      return _frozen ?? const SizedBox.shrink();
    }
    final editing = ref.watch(
      mobileQuickTileEditProvider.select((state) => state.editing),
    );
    final padding = MediaQuery.paddingOf(context);
    final inverseScale = ShadeReferenceGeometry.inverseScaleOf(context);
    final hasLiquidSheet =
        context.dependOnInheritedWidgetOfExactType<LiquidSheet>() != null;
    final key = (
      widget.progress,
      editing,
      padding,
      inverseScale,
      hasLiquidSheet,
    );
    final cached = _frozen;
    if (cached != null && _frozenKey == key) {
      return cached;
    }
    _frozenKey = key;
    return _frozen = ShadeDismissGesture(
      progress: widget.progress,
      enabled: !editing,
      child: Padding(
        padding: EdgeInsets.fromLTRB(padding.left, 0, padding.right, 0),
        child: Column(
          children: [
            // The status bar draws the grown clock and date in this block.
            SizedBox(
              height: ShadeHeaderClock.blockHeight * inverseScale,
              child: Padding(
                padding: const EdgeInsets.symmetric(horizontal: 28),
                child: Align(
                  alignment: AlignmentDirectional.centerEnd,
                  // Like the tiles: water that follows the shade and is
                  // gone before the shade is, or carried by the sheet.
                  child: liquidPanelReveal(
                    context,
                    progress: widget.progress,
                    start: 0.4,
                    span: 0.3,
                    child: _ShadeHeaderActions(
                      editing: editing,
                      onEdit: _handleStartEdit,
                      onSave: _handleSaveEdit,
                    ),
                  ),
                ),
              ),
            ),
            const SizedBox(height: 16),
            Expanded(
              child: SingleChildScrollView(
                controller: _scrollController,
                primary: false,
                child: ShadeDismissGesture(
                  progress: widget.progress,
                  enabled: !editing,
                  canDrag: (distance) =>
                      shadeDragPastList(_scrollController, distance),
                  child: Padding(
                    padding: const EdgeInsets.fromLTRB(28, 0, 28, 24),
                    child: RepaintBoundary(
                      child: _QuickSettingsTilesSection(
                        progress: widget.progress,
                        active: true,
                        scrollController: _scrollController,
                        onTilesCataloged: _handleTilesCataloged,
                      ),
                    ),
                  ),
                ),
              ),
            ),
            SizedBox(height: math.max(4, padding.bottom)),
          ],
        ),
      ),
    );
  }
}

class _NotificationCenterPage extends LiveGatedConsumerWidget {
  const _NotificationCenterPage({
    required this.progress,
    required this.closed,
    required this.active,
    this.live = true,
    this.onScrolledChanged,
  });

  final Animation<double> progress;
  final bool closed;
  final bool active;
  final bool live;
  final ValueChanged<bool>? onScrolledChanged;

  @override
  bool get isLive => live;

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final padding = MediaQuery.paddingOf(context);
    final empty =
        ref.watch(
          desktopNotificationsProvider.select((state) => state.history.isEmpty),
        ) &&
        !ref.watch(
          mediaPlaybackProvider.select(
            (playback) => playback.value?.available ?? false,
          ),
        );
    return ShadeDismissGesture(
      progress: progress,
      child: Padding(
        padding: EdgeInsets.fromLTRB(padding.left, 0, padding.right, 0),
        child: Column(
          children: [
            SizedBox(
              height:
                  ShadeHeaderClock.blockHeight *
                      ShadeReferenceGeometry.inverseScaleOf(context) +
                  16,
            ),
            Expanded(
              child: Stack(
                fit: StackFit.expand,
                children: [
                  MobileNotificationHistory(
                    progress: progress,
                    closed: closed,
                    active: active,
                    live: live,
                    onScrolledChanged: onScrolledChanged,
                  ),
                  if (empty) const _EmptyNotifications(),
                ],
              ),
            ),
            SizedBox(height: math.max(4, padding.bottom)),
          ],
        ),
      ),
    );
  }
}

class _QuickSettingsTilesSection extends LiveGatedConsumerWidget {
  const _QuickSettingsTilesSection({
    required this.progress,
    this.active = true,
    required this.scrollController,
    required this.onTilesCataloged,
  });

  final Animation<double> progress;
  final bool active;
  final ScrollController scrollController;
  final void Function(List<String> editAvailableIds, Set<String> registeredIds)
  onTilesCataloged;

  @override
  bool get isLive => active;

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final editState = ref.watch(mobileQuickTileEditProvider);
    final editing = editState.editing;
    final savedLayout = ref.watch(mobileQuickTileSavedLayoutProvider);
    final hasPowerProfile = ref.watch(
      quickSettingsProvider.select((state) => state.profile != null),
    );
    final rotationLockSupported = ref.watch(
      rotationLockProvider.select((state) => state.supported),
    );
    final screenRecordingAvailable = ref.watch(
      screenRecordingProvider.select((state) => state.available),
    );
    final flashlightAvailable = ref.watch(
      flashlightProvider.select((state) => state.available),
    );
    final singleOutput = ref.watch(
      sceneDisplayLayoutProvider(ShellPart.of(context))
          .select((layout) => (layout?.outputs.length ?? 0) <= 1),
    );
    final triggersSupported = ref.watch(phoneTriggersAvailableProvider);
    // The shoulder triggers touch in the app in front: its spots are
    // placed over it.
    final hasTriggerApp =
        triggersSupported &&
        ref.watch(
          referenceShellProvider.select(
            (state) => state.foregroundWindow?.appId != null,
          ),
        );
    final pluginTiles = ref.watch(quickTilesProvider);

    final registeredIds = <String>{
      ...MobileQuickTileIds.all,
      for (final tile in pluginTiles) tile.id,
    };

    final itemsById = <String, QuickSettingsGridItem>{};
    final defaultOrder = <String>[];
    final editDefaultOrder = <String>[];

    void addItem(
      QuickSettingsGridItem item, {
      bool normalVisible = true,
      bool editVisible = true,
    }) {
      itemsById[item.id] = item;
      if (normalVisible) defaultOrder.add(item.id);
      if (editVisible) editDefaultOrder.add(item.id);
    }

    addItem(
      const QuickSettingsGridItem(
        id: MobileQuickTileIds.wifi,
        span: QuickTileSpan.wide,
        child: _WifiQuickTile(),
      ),
    );
    addItem(
      const QuickSettingsGridItem(
        id: MobileQuickTileIds.bluetooth,
        span: QuickTileSpan.wide,
        child: _BluetoothQuickTile(),
      ),
    );
    addItem(
      const QuickSettingsGridItem(
        id: MobileQuickTileIds.brightness,
        span: QuickTileSpan.tall,
        child: _BrightnessRangeBar(active: true),
      ),
    );
    addItem(
      const QuickSettingsGridItem(
        id: MobileQuickTileIds.volume,
        span: QuickTileSpan.tall,
        child: _VolumeRangeBar(active: true),
      ),
    );
    addItem(
      const QuickSettingsGridItem(
        id: MobileQuickTileIds.saturation,
        span: QuickTileSpan.tall,
        child: _SaturationRangeBar(active: true),
      ),
    );
    addItem(
      const QuickSettingsGridItem(
        id: MobileQuickTileIds.mobileData,
        span: QuickTileSpan.wide,
        child: MobileDataTile(active: true),
      ),
    );
    if (hasPowerProfile) {
      addItem(
        const QuickSettingsGridItem(
          id: MobileQuickTileIds.powerProfile,
          span: QuickTileSpan.square,
          child: _PowerProfileQuickTile(),
        ),
      );
    }
    addItem(
      const QuickSettingsGridItem(
        id: MobileQuickTileIds.dnd,
        span: QuickTileSpan.square,
        child: _DndQuickTile(),
      ),
    );
    addItem(
      const QuickSettingsGridItem(
        id: MobileQuickTileIds.silent,
        span: QuickTileSpan.square,
        child: _SilentQuickTile(),
      ),
    );
    const triggerItem = QuickSettingsGridItem(
      id: MobileQuickTileIds.triggerPoints,
      span: QuickTileSpan.square,
      child: _TriggerPointsQuickTile(),
    );
    if (!hasPowerProfile && triggersSupported) {
      addItem(triggerItem, normalVisible: hasTriggerApp, editVisible: true);
    }
    if (rotationLockSupported) {
      addItem(
        const QuickSettingsGridItem(
          id: MobileQuickTileIds.autoRotate,
          span: QuickTileSpan.square,
          child: _AutoRotateQuickTile(),
        ),
      );
    }
    if (screenRecordingAvailable) {
      addItem(
        const QuickSettingsGridItem(
          id: MobileQuickTileIds.screenRecording,
          span: QuickTileSpan.square,
          child: _ScreenRecordingQuickTile(),
        ),
      );
    }
    if (singleOutput) {
      addItem(
        const QuickSettingsGridItem(
          id: MobileQuickTileIds.desktopMode,
          span: QuickTileSpan.wide,
          child: _DesktopModeQuickTile(),
        ),
      );
    }
    addItem(
      const QuickSettingsGridItem(
        id: MobileQuickTileIds.nightLight,
        span: QuickTileSpan.square,
        child: _NightLightQuickTile(),
      ),
    );
    addItem(
      const QuickSettingsGridItem(
        id: MobileQuickTileIds.stayAwake,
        span: QuickTileSpan.square,
        child: _StayAwakeQuickTile(),
      ),
    );
    addItem(
      const QuickSettingsGridItem(
        id: MobileQuickTileIds.airplaneMode,
        span: QuickTileSpan.square,
        child: _AirplaneModeQuickTile(),
      ),
    );
    if (flashlightAvailable) {
      addItem(
        const QuickSettingsGridItem(
          id: MobileQuickTileIds.flashlight,
          span: QuickTileSpan.square,
          child: _FlashlightQuickTile(),
        ),
      );
    }
    for (final tile in pluginTiles) {
      if (tile.watch(context, ref) case final state?) {
        addItem(
          QuickSettingsGridItem(
            id: tile.id,
            span: QuickTileSpan.square,
            // The panel comes out of the tile this context belongs to.
            child: Builder(
              key: ValueKey(tile.id),
              builder: (context) => QuickTile(
                icon: state.icon,
                title: state.title,
                subtitle: state.subtitle,
                active: state.active,
                enabled: state.enabled,
                busy: state.busy,
                onTap: () => tile.activate(ref),
                onLongPress: switch (tile) {
                  final ShellQuickTilePanel panel => () {
                    ref.read(hapticsServiceProvider).heavyClick();
                    showShadeDialog(
                      ref,
                      context,
                      keyName: 'plugin-tile-panel:${tile.id}',
                      debugLabel: 'Panel of ${tile.id}',
                      builder: (_, handle) => PluginTilePanelSurface(
                        panel: panel,
                        onClose: handle.close,
                      ),
                    );
                  },
                  _ => null,
                },
              ),
            ),
          ),
        );
      }
    }
    if (hasPowerProfile && triggersSupported) {
      addItem(triggerItem, normalVisible: hasTriggerApp, editVisible: true);
    }
    addItem(
      const QuickSettingsGridItem(
        id: MobileQuickTileIds.media,
        span: QuickTileSpan.large,
        child: QuickSettingsMediaTile(active: true),
      ),
    );

    onTilesCataloged(editDefaultOrder, registeredIds);

    final resolved = editing
        ? MobileQuickTileLayout.resolve(
            saved: MobileQuickTileLayout(
              visible: editState.visible,
              hidden: editState.hidden,
            ),
            availableIds: editDefaultOrder,
            defaultHiddenIds: MobileQuickTileIds.defaultHidden,
          )
        : MobileQuickTileLayout.resolve(
            saved: savedLayout,
            availableIds: defaultOrder,
            defaultHiddenIds: MobileQuickTileIds.defaultHidden,
          );

    final visibleItems = [for (final id in resolved.visible) ?itemsById[id]];
    final hiddenItems = [for (final id in resolved.hidden) ?itemsById[id]];

    return QuickSettingsTiles(
      expansionProgress: progress,
      // The wider columns get tiles taller in proportion.
      heightFactor: ShadeReferenceGeometry.growthOf(context),
      visibleTiles: visibleItems,
      hiddenTiles: hiddenItems,
      editing: editing,
      scrollController: scrollController,
      onMoveTile: editing
          ? (id, {required toVisible, required toIndex}) => ref
                .read(mobileQuickTileEditProvider.notifier)
                .move(
                  id,
                  toVisible: toVisible,
                  toIndex: toIndex,
                  availableIds: editDefaultOrder,
                )
          : null,
    );
  }
}

class _WifiQuickTile extends LiveGatedConsumerWidget {
  const _WifiQuickTile();

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final wifi = ref.watch(
      networkConnectivityProvider.select((state) {
        final snapshot = state.snapshot;
        return (
          initializing: state.initializing,
          radioChanging: state.radioChanging,
          serviceAvailable: snapshot.serviceAvailable,
          wifiDeviceAvailable: snapshot.wifiDeviceAvailable,
          wirelessHardwareEnabled: snapshot.wirelessHardwareEnabled,
          wirelessEnabled: snapshot.wirelessEnabled,
          radioPermission: snapshot.radioPermission,
          status: snapshot.status,
          connectedSsid: snapshot.connectedNetwork?.ssid,
        );
      }),
    );
    final networkController = ref.read(networkConnectivityProvider.notifier);
    final l10n = context.l10n;
    final wifiToggleEnabled =
        !wifi.initializing &&
        wifi.serviceAvailable &&
        wifi.wifiDeviceAvailable &&
        wifi.wirelessHardwareEnabled &&
        wifi.radioPermission != NetworkPermission.denied &&
        !wifi.radioChanging;
    return QuickTile(
      icon: Icons.wifi_rounded,
      title: l10n.commonWifi,
      subtitle: _wifiStatusLabel(wifi, l10n),
      active: wifi.wirelessEnabled && wifi.wifiDeviceAvailable,
      enabled: wifiToggleEnabled,
      busy: wifi.radioChanging,
      onTap: networkController.toggleWireless,
      onLongPress: () => ConnectionSettingsPage.wifi.open(ref),
      onDetails: () {
        showShadeDialog(
          ref,
          context,
          keyName: 'wifi-details',
          debugLabel: 'Wi-Fi details',
          builder: (_, handle) =>
              WifiDetailSurface(onClose: handle.close, quickSettings: true),
        );
      },
      wide: true,
    );
  }
}

class _BluetoothQuickTile extends LiveGatedConsumerWidget {
  const _BluetoothQuickTile();

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final bluetooth = ref.watch(
      bluetoothProvider.select((state) {
        var connectedCount = 0;
        String? connectedName;
        for (final device in state.devices) {
          if (device.connected) {
            connectedCount += 1;
            connectedName ??= device.name;
          }
        }
        return (
          initializing: state.initializing,
          serviceAvailable: state.serviceAvailable,
          available: state.available,
          powered: state.powered,
          powerChanging: state.powerChanging,
          discovering: state.discovering,
          connectedCount: connectedCount,
          connectedName: connectedName,
        );
      }),
    );
    final bluetoothController = ref.read(bluetoothProvider.notifier);
    final l10n = context.l10n;
    final bluetoothToggleEnabled =
        !bluetooth.initializing &&
        bluetooth.serviceAvailable &&
        bluetooth.available &&
        !bluetooth.powerChanging;
    return QuickTile(
      icon: Icons.bluetooth_rounded,
      title: l10n.commonBluetooth,
      subtitle: _bluetoothStatusLabel(bluetooth, l10n),
      active: bluetooth.powered && bluetooth.available,
      enabled: bluetoothToggleEnabled,
      busy: bluetooth.powerChanging,
      onTap: bluetoothController.togglePower,
      onLongPress: () => ConnectionSettingsPage.bluetooth.open(ref),
      onDetails: () {
        showShadeDialog(
          ref,
          context,
          keyName: 'bluetooth-details',
          debugLabel: 'Bluetooth details',
          builder: (_, handle) => BluetoothDetailSurface(onClose: handle.close),
        );
      },
      wide: true,
    );
  }
}

class _PowerProfileQuickTile extends LiveGatedConsumerWidget {
  const _PowerProfileQuickTile();

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final profile = ref.watch(
      quickSettingsProvider.select((state) => state.profile),
    );
    if (profile == null) {
      return const SizedBox.shrink();
    }
    final quickSettingsController = ref.read(quickSettingsProvider.notifier);
    final l10n = context.l10n;
    return QuickTile(
      icon: quickSettingsProfileIcon(profile),
      title: quickSettingsProfileLabel(profile, l10n),
      active: profile != PowerProfile.balanced,
      onTap: quickSettingsController.cycleProfile,
    );
  }
}

class _DndQuickTile extends LiveGatedConsumerWidget {
  const _DndQuickTile();

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final doNotDisturb = ref.watch(
      desktopNotificationsProvider.select((state) => state.doNotDisturb),
    );
    final loaded = ref.watch(
      shellSettingsSyncStatusProvider.select(
        (status) => status.phase == ShellSettingsSyncPhase.ready,
      ),
    );
    final notificationController = ref.read(
      desktopNotificationsProvider.notifier,
    );
    final l10n = context.l10n;
    return QuickTile(
      // Not a moon: night light has it.
      icon: Icons.do_not_disturb_on_rounded,
      title: l10n.quickSettingsDoNotDisturb,
      subtitle: loaded
          ? (doNotDisturb ? l10n.commonOn : l10n.commonOff)
          : l10n.commonLoading,
      active: doNotDisturb,
      enabled: loaded,
      onTap: notificationController.toggleDoNotDisturb,
    );
  }
}

/// Calls and notifications vibrate and make no sound. Held, it opens Settings
/// on the sound page.
class _SilentQuickTile extends LiveGatedConsumerWidget {
  const _SilentQuickTile();

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final silent = ref.watch(
      shellSettingsProvider.select((settings) => settings.sound.silent),
    );
    final loaded = ref.watch(
      shellSettingsSyncStatusProvider.select(
        (status) => status.phase == ShellSettingsSyncPhase.ready,
      ),
    );
    final l10n = context.l10n;
    return QuickTile(
      icon: Icons.notifications_off_rounded,
      title: l10n.quickSettingsSilent,
      subtitle: loaded
          ? (silent ? l10n.commonOn : l10n.commonOff)
          : l10n.commonLoading,
      active: silent,
      enabled: loaded,
      onTap: () => ref.read(shellSettingsProvider.notifier).setSilent(!silent),
      onLongPress: () => openDenialSettingsPage(ref, 'sound'),
    );
  }
}

/// Night light's switch. deniald does the tint and its schedule; the
/// subtitle says when it shows. Held, it opens Settings on the Display page.
class _NightLightQuickTile extends LiveGatedConsumerWidget {
  const _NightLightQuickTile();

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final nightLight = ref.watch(
      shellSettingsProvider.select((settings) => settings.display.nightLight),
    );
    final loaded = ref.watch(
      shellSettingsSyncStatusProvider.select(
        (status) => status.phase == ShellSettingsSyncPhase.ready,
      ),
    );
    final l10n = context.l10n;
    final subtitle = !loaded
        ? l10n.commonLoading
        : !nightLight.enabled
        ? l10n.commonOff
        : switch (nightLight.schedule) {
            ShellNightLightSchedule.always => l10n.commonOn,
            ShellNightLightSchedule.times =>
              '${nightLight.from}\u2013${nightLight.to}',
            ShellNightLightSchedule.sun => l10n.quickSettingsNightLightSun,
          };
    return QuickTile(
      icon: nightLight.enabled
          ? Icons.nightlight_rounded
          : Icons.nightlight_outlined,
      title: l10n.quickSettingsNightLight,
      subtitle: subtitle,
      active: nightLight.enabled,
      enabled: loaded,
      onTap: () => ref
          .read(shellSettingsProvider.notifier)
          .setNightLight(!nightLight.enabled),
      onLongPress: () => openDenialSettingsPage(ref, 'display'),
    );
  }
}

/// Keeps the screen on, unlocked and the system awake until tapped again or
/// the session locks. deniald holds it; the tile shows what deniald says. A
/// locked session takes no hold.
class _StayAwakeQuickTile extends LiveGatedConsumerWidget {
  const _StayAwakeQuickTile();

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final awake = ref.watch(stayAwakeProvider);
    final locked = ref.watch(
      referenceShellProvider.select((state) => state.lockLayerVisible),
    );
    final l10n = context.l10n;
    return QuickTile(
      icon: awake ? Icons.coffee_rounded : Icons.coffee_outlined,
      title: l10n.quickSettingsStayAwake,
      subtitle: awake ? l10n.quickSettingsStayAwakeOn : l10n.commonOff,
      active: awake,
      enabled: !locked,
      onTap: () => ref.read(stayAwakeProvider.notifier).toggle(),
    );
  }
}

class _TriggerPointsQuickTile extends LiveGatedConsumerWidget {
  const _TriggerPointsQuickTile();

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final triggerAppTitle = ref.watch(
      referenceShellProvider.select((state) => state.foregroundWindow?.title),
    );
    return QuickTile(
      icon: Icons.gamepad_rounded,
      title: context.l10n.triggerPointsTile,
      subtitle: triggerAppTitle,
      active: false,
      onTap: () {
        final appId = ref.read(referenceShellProvider).foregroundWindow?.appId;
        if (appId == null) return;
        ref.read(referenceShellProvider.notifier).closeQuickSettings();
        ref.read(triggerPointsEditorProvider.notifier).open(appId);
      },
    );
  }
}

class _AutoRotateQuickTile extends LiveGatedConsumerWidget {
  const _AutoRotateQuickTile();

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final rotationLock = ref.watch(
      rotationLockProvider.select(
        (state) => (
          locked: state.locked,
          busy: state.busy,
          hasError: state.error != null,
        ),
      ),
    );
    final l10n = context.l10n;
    return QuickTile(
      icon: rotationLock.locked
          ? Icons.screen_lock_rotation_rounded
          : Icons.screen_rotation_rounded,
      title: l10n.quickSettingsAutoRotate,
      subtitle: rotationLock.hasError
          ? l10n.commonError
          : (rotationLock.locked ? l10n.commonOff : l10n.commonOn),
      active: !rotationLock.locked,
      enabled: !rotationLock.busy,
      busy: rotationLock.busy,
      onTap: () => ref.read(rotationLockProvider.notifier).toggle(),
    );
  }
}

class _ScreenRecordingQuickTile extends LiveGatedConsumerWidget {
  const _ScreenRecordingQuickTile();

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final recording = ref.watch(
      screenRecordingProvider.select(
        (state) => (recording: state.recording, busy: state.busy),
      ),
    );
    final l10n = context.l10n;
    return QuickTile(
      icon: recording.recording
          ? Icons.stop_circle_rounded
          : Icons.radio_button_checked_rounded,
      title: recording.recording
          ? l10n.quickSettingsRecording
          : l10n.quickSettingsScreenRecording,
      active: recording.recording,
      enabled: !recording.busy,
      busy: recording.busy,
      onTap: () => ref.read(screenRecordingProvider.notifier).toggle(),
    );
  }
}

class _DesktopModeQuickTile extends LiveGatedConsumerWidget {
  const _DesktopModeQuickTile();

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final isDesktop = ref.watch(
      referenceShellPresentationProvider.select(
        (presentation) => presentation == ReferenceShellProfile.desktop,
      ),
    );
    final l10n = context.l10n;
    return QuickTile(
      icon: Icons.desktop_windows_rounded,
      title: l10n.shellPresentationDesktop,
      subtitle: isDesktop ? l10n.commonOn : l10n.commonOff,
      active: isDesktop,
      wide: true,
      onTap: () {
        ref.read(referenceShellProvider.notifier).closeQuickSettings();
        ref.read(referenceShellPresentationProvider.notifier).toggle();
      },
    );
  }
}

class _AirplaneModeQuickTile extends LiveGatedConsumerWidget {
  const _AirplaneModeQuickTile();

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final airplaneMode = ref.watch(
      airplaneModeProvider.select(
        (state) => (enabled: state.enabled, busy: state.busy),
      ),
    );
    final l10n = context.l10n;
    return QuickTile(
      icon: Icons.airplanemode_active_rounded,
      title: 'Airplane mode',
      subtitle: airplaneMode.enabled ? l10n.commonOn : l10n.commonOff,
      active: airplaneMode.enabled,
      enabled: !airplaneMode.busy,
      busy: airplaneMode.busy,
      onTap: () {
        ref.read(hapticsServiceProvider).pulse();
        unawaited(ref.read(airplaneModeProvider.notifier).toggle());
      },
    );
  }
}

class _FlashlightQuickTile extends LiveGatedConsumerWidget {
  const _FlashlightQuickTile();

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final flashlight = ref.watch(
      flashlightProvider.select(
        (state) => (
          on: state.on,
          percent: state.on ? (state.level * 100).round().clamp(1, 100) : 0,
        ),
      ),
    );
    final l10n = context.l10n;
    return QuickTile(
      icon: Icons.flashlight_on_rounded,
      title: 'Flashlight',
      subtitle: flashlight.on ? '${flashlight.percent}%' : l10n.commonOff,
      active: flashlight.on,
      onTap: () {
        ref.read(hapticsServiceProvider).pulse();
        ref.read(flashlightProvider.notifier).toggle();
      },
      onLongPress: () {
        ref.read(hapticsServiceProvider).heavyClick();
        showShadeDialog(
          ref,
          context,
          keyName: 'flashlight-details',
          debugLabel: 'Flashlight details',
          builder: (_, _) => const FlashlightDetailSurface(),
        );
      },
    );
  }
}

typedef _QuickSettingsWifiView = ({
  bool initializing,
  bool radioChanging,
  bool serviceAvailable,
  bool wifiDeviceAvailable,
  bool wirelessHardwareEnabled,
  bool wirelessEnabled,
  NetworkPermission radioPermission,
  NetworkConnectivityStatus status,
  String? connectedSsid,
});

typedef _QuickSettingsBluetoothView = ({
  bool initializing,
  bool serviceAvailable,
  bool available,
  bool powered,
  bool powerChanging,
  bool discovering,
  int connectedCount,
  String? connectedName,
});

String _wifiStatusLabel(_QuickSettingsWifiView wifi, AppLocalizations l10n) {
  if (wifi.initializing) {
    return l10n.wifiLoadingService;
  }
  if (!wifi.serviceAvailable) {
    return l10n.wifiServiceUnavailableShort;
  }
  if (!wifi.wifiDeviceAvailable) {
    return l10n.wifiNoAdapter;
  }
  if (!wifi.wirelessHardwareEnabled) {
    return l10n.wifiHardwareDisabled;
  }
  if (!wifi.wirelessEnabled) {
    return l10n.commonOff;
  }
  final connected = wifi.connectedSsid;
  return switch (wifi.status) {
    NetworkConnectivityStatus.connecting => l10n.commonConnecting,
    NetworkConnectivityStatus.online => connected ?? l10n.commonOnline,
    NetworkConnectivityStatus.captivePortal =>
      connected == null
          ? l10n.wifiSignInRequired
          : l10n.wifiNamedStatus(connected, l10n.wifiSignInRequired),
    NetworkConnectivityStatus.limited =>
      connected == null
          ? l10n.wifiLimitedConnection
          : l10n.wifiNamedStatus(connected, l10n.commonLimited),
    NetworkConnectivityStatus.local =>
      connected == null
          ? l10n.wifiLocalConnection
          : l10n.wifiNamedStatus(connected, l10n.wifiLocalOnly),
    NetworkConnectivityStatus.disconnected => l10n.commonNotConnected,
    NetworkConnectivityStatus.disabled => l10n.commonOff,
    NetworkConnectivityStatus.unavailable => l10n.commonUnavailable,
  };
}

String _bluetoothStatusLabel(
  _QuickSettingsBluetoothView bluetooth,
  AppLocalizations l10n,
) {
  if (bluetooth.initializing) {
    return l10n.bluetoothLoadingService;
  }
  if (!bluetooth.serviceAvailable) {
    return l10n.bluetoothServiceUnavailableShort;
  }
  if (!bluetooth.available) {
    return l10n.bluetoothNoAdapterShort;
  }
  if (!bluetooth.powered) {
    return l10n.commonOff;
  }
  if (bluetooth.connectedCount > 0) {
    return bluetooth.connectedCount == 1
        ? bluetooth.connectedName!
        : l10n.bluetoothDevicesConnected(bluetooth.connectedCount);
  }
  if (bluetooth.discovering) {
    return l10n.commonScanning;
  }
  return l10n.commonOn;
}

class _BrightnessRangeBar extends LiveGatedConsumerWidget {
  const _BrightnessRangeBar({this.active = true});

  final bool active;

  @override
  bool get isLive => active;

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final part = ShellPart.of(context);
    final output = ref.watch(
      sceneDisplayLayoutProvider(part).select((layout) => layout?.mainOutput),
    );
    final brightness = ref.watch(
      displayBrightnessProvider.select(
        (state) => state.levels[output?.monitorId],
      ),
    );
    final controller = ref.read(displayBrightnessProvider.notifier);
    return LiquidRangeBar(
      onLongPress: () {
        ref.read(hapticsServiceProvider).heavyClick();
        showShadeDialog(
          ref,
          context,
          keyName: 'display-details',
          debugLabel: 'Display details',
          builder: (_, handle) =>
              DisplayDetailSurface(part: part, onClose: handle.close),
        );
      },
      iconScale: ShadeReferenceGeometry.tileIconScaleOf(context),
      icon: Icons.brightness_6_rounded,
      value: brightness,
      trackColor: context.shellColors.brightnessTrack,
      onChanged: (value) {
        if (output != null) controller.setLevel(output, value);
      },
      onChangeEnd: (value) {
        if (output != null) controller.commitLevel(output, value);
      },
    );
  }
}

class _VolumeRangeBar extends LiveGatedConsumerWidget {
  const _VolumeRangeBar({this.active = true});

  final bool active;

  @override
  bool get isLive => active;

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final volume = ref.watch(
      quickSettingsProvider.select((state) => state.volume),
    );
    final controller = ref.read(quickSettingsProvider.notifier);
    return LiquidRangeBar(
      onLongPress: () {
        ref.read(hapticsServiceProvider).heavyClick();
        showShadeDialog(
          ref,
          context,
          keyName: 'volume-details',
          debugLabel: 'Sound details',
          builder: (_, handle) => VolumeDetailSurface(onClose: handle.close),
        );
      },
      iconScale: ShadeReferenceGeometry.tileIconScaleOf(context),
      icon: Icons.volume_up_rounded,
      value: volume,
      trackColor: context.shellColors.volumeTrack,
      // The bar shows the level itself: no volume indicator over the shade.
      onChangeStart: controller.beginVolumeInteraction,
      onChanged: controller.setDashboardVolume,
      onChangeEnd: controller.commitDashboardVolume,
    );
  }
}

/// The desktop grade's saturation: grey at the bottom, unchanged in the
/// middle, double at the top. It changes the grade Settings edits.
class _SaturationRangeBar extends LiveGatedConsumerWidget {
  const _SaturationRangeBar({this.active = true});

  final bool active;

  @override
  bool get isLive => active;

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    final grade = ref.watch(desktopSaturationProvider);
    final controller = ref.read(desktopSaturationProvider.notifier);
    return LiquidRangeBar(
      iconScale: ShadeReferenceGeometry.tileIconScaleOf(context),
      icon: Icons.invert_colors_rounded,
      value: grade == null ? null : saturationBarValue(grade),
      trackColor: context.shellColors.brightnessTrack,
      valueText: (value) =>
          '${((saturationFromBar(value) + 1) * 100).round()}%',
      onChanged: (value) => controller.set(value, save: false),
      onChangeEnd: (value) => controller.set(value, save: true),
    );
  }
}

class _ShadeHeaderActions extends ConsumerWidget {
  const _ShadeHeaderActions({
    required this.editing,
    required this.onEdit,
    required this.onSave,
  });

  final bool editing;
  final VoidCallback onEdit;
  final VoidCallback onSave;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    return ShadeActions(
      editing: editing,
      onEdit: onEdit,
      onSave: onSave,
      onOpenSettings: () {
        ref.read(referenceShellProvider.notifier).closeQuickSettings();
        openApplication(ref, denialSettingsApplication);
      },
      onOpenPower: () => showMobilePowerMenu(ref),
    );
  }
}

class _EmptyNotifications extends StatelessWidget {
  const _EmptyNotifications();

  @override
  Widget build(BuildContext context) {
    return IgnorePointer(
      child: Center(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(
              Icons.notifications_none_rounded,
              size: 32 * ShadeReferenceGeometry.inverseScaleOf(context),
              color: context.shellColors.textTertiary,
            ),
            const SizedBox(height: 10),
            Text(
              context.l10n.notificationsNone,
              style: ShellText.base.copyWith(
                color: context.shellColors.textSecondary,
                fontSize: 14,
                fontWeight: FontWeight.w500,
              ),
            ),
          ],
        ),
      ),
    );
  }
}
