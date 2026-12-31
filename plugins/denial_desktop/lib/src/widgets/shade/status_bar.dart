import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_state.dart';
import 'package:denial_desktop/src/state/reference_shell_metrics.dart';
import 'package:denial_desktop/src/state/status_bar_height.dart';

import 'dart:math' as math;

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/rendering.dart' show RenderProxyBox;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:motor/motor.dart' as motor;

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/motion.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/shell_color_scheme.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/tokens.dart';

import '../burn_in_shift.dart';
import '../sampled_ink.dart';
import 'shade_expansion_motion.dart';
import 'shade_live_scope.dart';
import 'plugin_status_marks.dart';
import 'shade_reference_geometry.dart';
import 'status_glyphs.dart';
import 'status_row_place.dart';
import 'waiting_apps.dart';

/// The status row's geometry and its path into the shade header, shared by
/// [ShadeStatusBar] and [ShadeHeaderStatusLayer].
class _StatusGeometry {
  _StatusGeometry.of(BuildContext context, WidgetRef ref)
    : this._(
        topPadding: MediaQuery.paddingOf(context).top,
        barHeight: statusBarHeightOf(context, ref),
        size: MediaQuery.sizeOf(context),
        row: statusBarRow(context, ref),
      );

  _StatusGeometry._({
    required this.topPadding,
    required this.barHeight,
    required Size size,
    required this.row,
  }) : referenceScale = colorOsShadeScaleForViewport(size),
       headerRoom = ShadeHeaderClock.roomFor(
         size.width,
         scale: colorOsShadeScaleForViewport(size),
         columns: shadeHasColumns(size),
       );

  final double topPadding;
  final double barHeight;
  final double referenceScale;

  /// Where the closed bar's row is.
  final StatusRowPlace row;

  /// The width the grown clock and the date may take in the open shade.
  final double headerRoom;

  double get collapsedTop => collapsedTopOf(row);
  static double collapsedTopOf(StatusRowPlace row) =>
      row.centerY - collapsedHeight / 2;
  static const double collapsedHeight = 30;
  double get expandedTop => math.max(40 * referenceScale, topPadding);
  double get expandedHeight => 18 * referenceScale;

  double get expandedCenterY => expandedTop + expandedHeight / 2;
  double get expandedClusterInset => 35 * referenceScale;

  double get clockStartTop =>
      collapsedTop + (collapsedHeight - ShadeHeaderClock.fontSize) / 2;
  double get clockEndTop =>
      expandedTop +
      expandedHeight +
      ShadeHeaderClock.statusGap * referenceScale;
  double get expandedClockInset => ShadeHeaderClock.inset * referenceScale;

  double get dateStartTop =>
      clockStartTop + ShadeHeaderClock.fontSize + ShadeHeaderClock.dateGap;
  double get dateEndTop =>
      clockEndTop +
      ShadeHeaderClock.expandedFontSize +
      ShadeHeaderClock.dateGap;

  /// The closed bar's strip; the open shade's header row reaches lower.
  double get closedHitHeight => topPadding + barHeight;
  double get openHitHeight =>
      math.max(closedHitHeight, expandedTop + expandedHeight);

  /// Beside the clock and what the icons after it stay clear of.
  static final double appsGap = const StatusRowMetrics().groupGap;

  /// How wide the icons after the clock may be on a screen [width] wide: up to
  /// the marks, a camera in the middle or what a theme has [taken].
  double appsRoom(
    double width,
    TextDirection direction, {
    required StatusBarReach reach,
    required Rect? taken,
  }) {
    // From the clock's side of the screen.
    double from(double left, double right) =>
        direction == TextDirection.ltr ? left : width - right;
    var end = width - row.end(direction) - reach.marks - appsGap;
    if (row.hole case final hole?) {
      end = math.min(end, from(hole.left, hole.right));
    }
    if (taken != null &&
        taken.top < collapsedTop + collapsedHeight &&
        taken.bottom > collapsedTop) {
      end = math.min(end, from(taken.left, taken.right) - appsGap);
    }
    return math.max(0, end - row.start(direction) - reach.clock - appsGap);
  }

  Offset clusterTranslation(double fraction, TextDirection direction) {
    final sign = direction == TextDirection.ltr ? 1.0 : -1.0;
    return Offset(
      -sign * (expandedClusterInset - row.end(direction)) * fraction,
      (expandedCenterY - row.centerY) * fraction,
    );
  }

  Offset clockTranslation(double fraction, TextDirection direction) {
    final sign = direction == TextDirection.ltr ? 1.0 : -1.0;
    return Offset(
      sign * (expandedClockInset - row.start(direction)) * fraction,
      (clockEndTop - clockStartTop) * fraction,
    );
  }

  Offset dateTranslation(double fraction, TextDirection direction) {
    final sign = direction == TextDirection.ltr ? 1.0 : -1.0;
    return Offset(
      sign * (expandedClockInset - row.start(direction)) * fraction,
      (dateEndTop - dateStartTop) * fraction,
    );
  }

  @override
  bool operator ==(Object other) =>
      other is _StatusGeometry &&
      other.topPadding == topPadding &&
      other.barHeight == barHeight &&
      other.referenceScale == referenceScale &&
      other.row == row &&
      other.headerRoom == headerRoom;

  @override
  int get hashCode =>
      Object.hash(topPadding, barHeight, referenceScale, row, headerRoom);
}

/// How far the clock and the marks of the closed status bar reach in from their
/// ends of it.
typedef StatusBarReach = ({double clock, double marks});

final statusBarReachProvider = Provider<ValueNotifier<StatusBarReach>>((ref) {
  final notifier = ValueNotifier<StatusBarReach>((clock: 0, marks: 0));
  ref.onDispose(notifier.dispose);
  return notifier;
});

/// The part of the screen that what a theme draws over the status bar takes
/// there (`TopOverlayFacts.takeRoom`); null while it takes none.
final statusBarTakenProvider = Provider<StatusBarTaken>((ref) {
  final taken = StatusBarTaken();
  ref.onDispose(taken.dispose);
  return taken;
});

class StatusBarTaken extends ValueNotifier<Rect?> {
  StatusBarTaken() : super(null);

  /// It is said while building, and holds from after that frame.
  void take(Rect? part) =>
      WidgetsBinding.instance.addPostFrameCallback((_) => value = part);
}

/// Where the closed status bar's row is.
StatusRowPlace statusBarRow(BuildContext context, WidgetRef ref) =>
    StatusRowPlace.watch(
      context,
      ref,
      // A hair below the bar's middle.
      centerY:
          MediaQuery.paddingOf(context).top +
          statusBarHeightOf(context, ref) / 2 +
          1,
      inset: 20,
    );

/// The line across the screen that [row], the closed status bar's, is on.
Rect statusBarLine(BuildContext context, StatusRowPlace row) => Rect.fromLTWH(
  0,
  _StatusGeometry.collapsedTopOf(row),
  MediaQuery.sizeOf(context).width,
  _StatusGeometry.collapsedHeight,
);

/// The part of [statusBarLine] between the clock and the marks.
Rect statusBarRoom(
  BuildContext context,
  StatusRowPlace row,
  StatusBarReach reach,
) {
  final line = statusBarLine(context, row);
  final (left, right) = Directionality.of(context) == TextDirection.ltr
      ? (reach.clock, reach.marks)
      : (reach.marks, reach.clock);
  return Rect.fromLTRB(
    line.left + row.left + left,
    line.top,
    math.max(line.left + row.left + left, line.right - row.right - right),
    line.bottom,
  );
}

/// Tells [onWidth] how wide [child] is, after each frame that changes it.
class _WidthReporter extends SingleChildRenderObjectWidget {
  const _WidthReporter({required this.onWidth, required super.child});

  final ValueChanged<double> onWidth;

  @override
  RenderObject createRenderObject(BuildContext context) =>
      _RenderWidthReporter(onWidth);

  @override
  void updateRenderObject(
    BuildContext context,
    _RenderWidthReporter renderObject,
  ) => renderObject.onWidth = onWidth;
}

class _RenderWidthReporter extends RenderProxyBox {
  _RenderWidthReporter(this.onWidth);

  ValueChanged<double> onWidth;
  double? _reported;

  @override
  void performLayout() {
    super.performLayout();
    final width = size.width;
    if (width == _reported) return;
    _reported = width;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (attached) onWidth(width);
    });
  }
}

typedef _StatusSampledInks = ({Color? clock, Color? cluster});

/// Latest backdrop-sampled inks for the status bar's start (clock) and end
/// (status cluster) sections, shared with [ShadeHeaderStatusLayer] so opening
/// the shade continues from the live status bar ink without flashing.
final _statusSampledInksProvider = Provider<ValueNotifier<_StatusSampledInks>>((
  ref,
) {
  final notifier = ValueNotifier<_StatusSampledInks>((
    clock: null,
    cluster: null,
  ));
  ref.onDispose(notifier.dispose);
  return notifier;
});

/// The status foreground over the current app, or white over a dark scene,
/// used before the first backdrop sample arrives and on backends without
/// backdrop sampling.
Color _statusForeground(BuildContext context, WidgetRef ref) {
  final statusColorArgb = ref.watch(
    referenceShellProvider.select(
      (state) => state.foregroundWindow?.statusColorArgb,
    ),
  );
  final forceWhiteForeground = ref.watch(
    referenceShellProvider.select(
      (state) =>
          state.overviewVisible ||
          state.launchTransitionActive ||
          state.gesture == GestureDragPhase.up ||
          state.homeTransitionActive,
    ),
  );
  return forceWhiteForeground
      ? ShellMediaColors.contrastLight
      : _statusForegroundFor(context.shellColors, statusColorArgb);
}

/// The status color blends into the panel text as the shade opens.
Color _statusColorAt(Color foreground, Color panelText, double progress) {
  return Color.lerp(
    foreground,
    panelText,
    ColorOsShadeMotion.blurFraction(progress),
  )!;
}

/// The always-on top status bar. Dragging it down opens the quick-settings
/// shade. Time and battery are isolated into their own consumers so their
/// periodic updates never rebuild the drag surface.
///
/// While the shade is open, the shade draws the whole row beneath its
/// notifications through [ShadeHeaderStatusLayer]; the bar keeps only its
/// drag surface. Over a full-screen app the row slides up out of sight and
/// comes back down when the app leaves full screen, or for a while at a
/// first swipe down; the next one opens the shade.
class ShadeStatusBar extends ConsumerStatefulWidget {
  const ShadeStatusBar({
    super.key,
    this.shadeProgress,
    this.onDragStart,
    this.underSheet = false,
  });

  final Animation<double>? shadeProgress;
  final ValueChanged<Offset>? onDragStart;

  /// The shade comes down as a sheet over this bar, with its own header:
  /// the row stays as it is until the sheet's edge has passed it.
  final bool underSheet;

  @override
  ConsumerState<ShadeStatusBar> createState() => _ShadeStatusBarState();
}

class _ShadeStatusBarState extends ConsumerState<ShadeStatusBar> {
  double _screenHeight = 0;
  double _coveredHeight = 0;
  bool _covered = false;
  bool _shadeActive = false;

  /// The swipe started while the bar was tucked away for a full-screen app:
  /// it only brings the bar back.
  bool _revealing = false;

  /// How far the finger moved on the bar, down positive.
  double _travel = 0;

  bool _isShadeActive() => (widget.shadeProgress?.value ?? 0) > 0;

  bool _isCovered() {
    final progress = widget.shadeProgress?.value ?? 0;
    return widget.underSheet
        ? _coveredHeight > 0 && progress * _screenHeight >= _coveredHeight
        : progress > 0;
  }

  void _onProgress() {
    final covered = _isCovered();
    final shadeActive = _isShadeActive();
    if ((covered != _covered || shadeActive != _shadeActive) && mounted) {
      setState(() {
        _covered = covered;
        _shadeActive = shadeActive;
      });
    }
  }

  @override
  void initState() {
    super.initState();
    widget.shadeProgress?.addListener(_onProgress);
  }

  @override
  void didUpdateWidget(covariant ShadeStatusBar oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.shadeProgress != widget.shadeProgress) {
      oldWidget.shadeProgress?.removeListener(_onProgress);
      widget.shadeProgress?.addListener(_onProgress);
    }
  }

  @override
  void dispose() {
    widget.shadeProgress?.removeListener(_onProgress);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final controller = ref.read(referenceShellProvider.notifier);
    final fallback = _statusForeground(context, ref);
    final sampledInks = ref.read(_statusSampledInksProvider);
    final geometry = _StatusGeometry.of(context, ref);
    final screenSize = MediaQuery.sizeOf(context);
    _screenHeight = screenSize.height;
    _coveredHeight = geometry.collapsedTop + _StatusGeometry.collapsedHeight;
    _covered = _isCovered();
    _shadeActive = _isShadeActive();
    final hidden = ref.watch(
      referenceShellProvider.select((state) => state.statusBarTucked),
    );
    final locked = ref.watch(
      referenceShellProvider.select((state) => state.lockLayerVisible),
    );
    // A closed shade's strip ends with the bar, above home's first row.
    final open = ref.watch(
      referenceShellProvider.select((state) => state.quickSettingsEngaged),
    );

    final textScale = MediaQuery.textScalerOf(context)
        .scale(1.0)
        .clamp(1.0, 1.5);
    final direction = Directionality.of(context);
    final clockSampleInset = geometry.row.start(direction) - 6.0;
    final clusterSampleInset = geometry.row.end(direction) - 6.0;
    final clockSampleWidth = math.min(
      104.0 * textScale,
      math.max(1.0, screenSize.width * 0.36 - clockSampleInset),
    );
    final clusterSampleWidth = math.min(
      192.0 * textScale,
      math.max(1.0, screenSize.width * 0.54 - clusterSampleInset),
    );
    final sampling = !hidden && !_shadeActive && !locked;

    return Positioned(
      left: 0,
      right: 0,
      top: 0,
      height: open ? geometry.openHitHeight : geometry.closedHitHeight,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onVerticalDragStart: (details) {
          _travel = 0;
          _revealing =
              !_isShadeActive() &&
              ref.read(referenceShellProvider).statusBarTucked;
          if (_revealing) {
            controller.revealStatusBar();
            return;
          }
          controller.holdStatusBar(true);
          widget.onDragStart?.call(details.localPosition);
          controller.startQuickSettingsDrag(
            progress: widget.shadeProgress?.value,
          );
        },
        onVerticalDragUpdate: (details) {
          if (_revealing) return;
          _travel += details.delta.dy;
          controller.updateQuickSettingsDrag(
            Offset(
              0.0,
              details.delta.dy *
                  ReferenceShellMetrics.quickSettingsDragScale(
                    MediaQuery.sizeOf(context),
                  ),
            ),
          );
        },
        onVerticalDragEnd: (details) {
          if (_revealing) {
            _revealing = false;
            return;
          }
          final pushedAway = _travel < 0 && !_isShadeActive();
          controller.endQuickSettingsDrag(details.primaryVelocity ?? 0.0);
          if (pushedAway) {
            controller.tuckStatusBar();
          } else {
            controller.holdStatusBar(false);
          }
        },
        onVerticalDragCancel: () {
          if (_revealing) {
            _revealing = false;
            return;
          }
          controller.endQuickSettingsDrag(0.0);
          controller.holdStatusBar(false);
        },
        // A clock or battery change repaints only the status bar; sharing a
        // picture with the rest of the chrome would damage everything down
        // to the home pill. The backdrop probes sit outside the slide and
        // burn-in layers so their sampled rectangles stay stationary.
        child: Stack(
          fit: StackFit.expand,
          clipBehavior: Clip.none,
          children: [
            _StatusBarSlide(
              hidden: hidden,
              distance: geometry.closedHitHeight,
              builder: (context, gone) => BurnInShift(
                child: RepaintBoundary(
                  child: gone || _covered
                      ? const SizedBox.expand()
                      : _SampledStatusRow(
                          geometry: geometry,
                          fallback: fallback,
                          sampledInks: sampledInks,
                          reach: ref.read(statusBarReachProvider),
                          taken: ref.read(statusBarTakenProvider),
                        ),
                ),
              ),
            ),
            if (sampling) ...[
              PositionedDirectional(
                start: clockSampleInset,
                top: geometry.topPadding,
                width: clockSampleWidth,
                height: geometry.barHeight,
                child: IgnorePointer(
                  child: _StatusInkProbe(
                    columns: 2,
                    initialInk: sampledInks.value.clock,
                    onInkChanged: (ink) {
                      final current = sampledInks.value;
                      if (current.clock != ink) {
                        sampledInks.value = (
                          clock: ink,
                          cluster: current.cluster,
                        );
                      }
                    },
                  ),
                ),
              ),
              PositionedDirectional(
                end: clusterSampleInset,
                top: geometry.topPadding,
                width: clusterSampleWidth,
                height: geometry.barHeight,
                child: IgnorePointer(
                  child: _StatusInkProbe(
                    columns: 3,
                    initialInk: sampledInks.value.cluster,
                    onInkChanged: (ink) {
                      final current = sampledInks.value;
                      if (current.cluster != ink) {
                        sampledInks.value = (
                          clock: current.clock,
                          cluster: ink,
                        );
                      }
                    },
                  ),
                ),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

/// Samples what Denial composites behind one stationary section of the status
/// bar and reports the resulting [SampledInk] (`light` or `dark`).
class _StatusInkProbe extends StatefulWidget {
  const _StatusInkProbe({
    required this.columns,
    required this.initialInk,
    required this.onInkChanged,
  });

  final int columns;
  final Color? initialInk;
  final ValueChanged<Color?> onInkChanged;

  @override
  State<_StatusInkProbe> createState() => _StatusInkProbeState();
}

class _StatusInkProbeState extends State<_StatusInkProbe> {
  late Color? _ink = widget.initialInk;
  Color? _published;
  bool _hasPublished = false;

  void _publish(Color? ink) {
    if (_hasPublished && _published == ink) return;
    _hasPublished = true;
    _published = ink;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      widget.onInkChanged(ink);
    });
  }

  @override
  Widget build(BuildContext context) {
    return BackdropSampler(
      columns: widget.columns,
      rows: 1,
      child: const SizedBox.expand(),
      builder: (context, sample, child) {
        if (sample != null) {
          final ink = sample.inkFor(
            light: SampledInk.light,
            dark: SampledInk.dark,
            current: _ink,
          );
          _ink = ink;
          _publish(ink);
        }
        return child!;
      },
    );
  }
}

/// Draws the collapsed status row, easing the clock, the icons after it and the
/// marks smoothly into the ink of whatever Denial composites behind each side.
class _SampledStatusRow extends StatelessWidget {
  const _SampledStatusRow({
    required this.geometry,
    required this.fallback,
    required this.sampledInks,
    required this.reach,
    required this.taken,
  });

  final _StatusGeometry geometry;
  final Color fallback;
  final ValueListenable<_StatusSampledInks> sampledInks;
  final ValueNotifier<StatusBarReach> reach;
  final ValueListenable<Rect?> taken;

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<_StatusSampledInks>(
      valueListenable: sampledInks,
      builder: (context, sampled, _) => CustomMultiChildLayout(
        delegate: _StatusRowLayout(
          geometry: geometry,
          direction: Directionality.of(context),
          taken: taken,
        ),
        children: [
          LayoutId(
            id: _StatusRowPart.marks,
            child: _WidthReporter(
              onWidth: (width) =>
                  reach.value = (clock: reach.value.clock, marks: width),
              child: TweenAnimationBuilder<Color?>(
                tween: ColorTween(end: sampled.cluster ?? fallback),
                duration: Motion.scaled(const Duration(milliseconds: 220)),
                curve: Curves.easeOut,
                builder: (context, ink, _) => _StatusCluster(color: ink!),
              ),
            ),
          ),
          LayoutId(
            id: _StatusRowPart.clock,
            child: _WidthReporter(
              onWidth: (width) =>
                  reach.value = (clock: width, marks: reach.value.marks),
              child: TweenAnimationBuilder<Color?>(
                tween: ColorTween(end: sampled.clock ?? fallback),
                duration: Motion.scaled(const Duration(milliseconds: 220)),
                curve: Curves.easeOut,
                builder: (context, ink, _) => _StatusClock(color: ink!),
              ),
            ),
          ),
          LayoutId(
            id: _StatusRowPart.apps,
            child: TweenAnimationBuilder<Color?>(
              tween: ColorTween(end: sampled.clock ?? fallback),
              duration: Motion.scaled(const Duration(milliseconds: 220)),
              curve: Curves.easeOut,
              builder: (context, ink, _) => WaitingAppIcons(color: ink!),
            ),
          ),
        ],
      ),
    );
  }
}

enum _StatusRowPart { marks, clock, apps }

/// Puts the clock and the marks at their ends of the row, and gives the icons
/// after the clock what is left, in the same layout: a clock or marks that get
/// wider never meet them.
class _StatusRowLayout extends MultiChildLayoutDelegate {
  _StatusRowLayout({
    required this.geometry,
    required this.direction,
    required this.taken,
  }) : super(relayout: taken);

  final _StatusGeometry geometry;
  final TextDirection direction;
  final ValueListenable<Rect?> taken;

  @override
  void performLayout(Size size) {
    // [start] is from the clock's side of the screen.
    void place(_StatusRowPart part, double start, double top, double width) =>
        positionChild(
          part,
          Offset(
            direction == TextDirection.ltr ? start : size.width - start - width,
            top,
          ),
        );

    final marks = layoutChild(
      _StatusRowPart.marks,
      const BoxConstraints(maxHeight: _StatusGeometry.collapsedHeight),
    );
    place(
      _StatusRowPart.marks,
      size.width - geometry.row.end(direction) - marks.width,
      geometry.collapsedTop +
          (_StatusGeometry.collapsedHeight - marks.height) / 2,
      marks.width,
    );
    final clock = layoutChild(_StatusRowPart.clock, const BoxConstraints());
    final start = geometry.row.start(direction);
    place(_StatusRowPart.clock, start, geometry.clockStartTop, clock.width);
    final room = geometry.appsRoom(
      size.width,
      direction,
      reach: (clock: clock.width, marks: marks.width),
      taken: taken.value,
    );
    layoutChild(
      _StatusRowPart.apps,
      BoxConstraints.tightFor(width: room, height: ShadeHeaderClock.fontSize),
    );
    place(
      _StatusRowPart.apps,
      start + clock.width + _StatusGeometry.appsGap,
      geometry.clockStartTop,
      room,
    );
  }

  @override
  bool shouldRelayout(_StatusRowLayout oldDelegate) =>
      geometry != oldDelegate.geometry ||
      direction != oldDelegate.direction ||
      taken != oldDelegate.taken;
}

/// Slides the status row up by [distance] while [hidden], and back down when
/// it shows again, on a spring that keeps its speed when the request turns
/// around midway. Only the row's layer moves; [builder] learns when the row
/// is wholly out of sight, so it stops drawing the clock there.
class _StatusBarSlide extends StatefulWidget {
  const _StatusBarSlide({
    required this.hidden,
    required this.distance,
    required this.builder,
  });

  final bool hidden;
  final double distance;
  final Widget Function(BuildContext context, bool gone) builder;

  @override
  State<_StatusBarSlide> createState() => _StatusBarSlideState();
}

class _StatusBarSlideState extends State<_StatusBarSlide>
    with SingleTickerProviderStateMixin {
  /// 0 shown, 1 out of sight above the screen.
  late final motor.SingleMotionController _slide;
  final _translation = ValueNotifier(Offset.zero);
  late bool _gone = widget.hidden;

  @override
  void initState() {
    super.initState();
    _slide = motor.SingleMotionController(
      motion: ShellSprings.statusBar,
      vsync: this,
      initialValue: widget.hidden ? 1 : 0,
    )..addListener(_moved);
    _moved();
  }

  @override
  void didUpdateWidget(covariant _StatusBarSlide oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.hidden != oldWidget.hidden) {
      _slide.animateTo(widget.hidden ? 1 : 0);
    }
    if (widget.distance != oldWidget.distance) _moved();
  }

  void _moved() {
    final value = unit(_slide.value);
    _translation.value = Offset(0, -widget.distance * value);
    final gone = value >= 1;
    if (gone != _gone && mounted) setState(() => _gone = gone);
  }

  @override
  void dispose() {
    _slide.dispose();
    _translation.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return CompositedTranslation(
      translation: _translation,
      devicePixelRatio: MediaQuery.devicePixelRatioOf(context),
      child: widget.builder(context, _gone),
    );
  }
}

/// The status row of an open shade: icons, clock and date, which the shade
/// draws beneath its notifications so they scroll over it. It continues the
/// status bar exactly, in the same screen coordinates.
class ShadeHeaderStatusLayer extends ConsumerStatefulWidget {
  const ShadeHeaderStatusLayer({super.key, required this.progress});

  final Animation<double> progress;

  @override
  ConsumerState<ShadeHeaderStatusLayer> createState() =>
      _ShadeHeaderStatusLayerState();
}

class _ShadeHeaderStatusLayerState
    extends ConsumerState<ShadeHeaderStatusLayer> {
  final _clusterOffset = ValueNotifier<Offset>(Offset.zero);
  final _clockOffset = ValueNotifier<Offset>(Offset.zero);
  final _dateOffset = ValueNotifier<Offset>(Offset.zero);
  late final _dateOpacity = ValueNotifier<double>(_dateAlpha());

  late bool _shown = widget.progress.value > 0;
  _StatusGeometry? _geometry;
  TextDirection? _direction;
  Widget? _frozen;

  double _dateAlpha() {
    final fraction = ColorOsShadeMotion.translationFraction(
      widget.progress.value,
    );
    return unit((fraction - 0.6) / 0.4);
  }

  void _syncOffsets() {
    final geometry = _geometry;
    final direction = _direction;
    if (geometry == null || direction == null) return;
    final fraction = ColorOsShadeMotion.translationFraction(
      widget.progress.value,
    );
    _clusterOffset.value = geometry.clusterTranslation(fraction, direction);
    _clockOffset.value = geometry.clockTranslation(fraction, direction);
    _dateOffset.value = geometry.dateTranslation(fraction, direction);
  }

  void _onProgress() {
    final shown = widget.progress.value > 0;
    if (shown) {
      _dateOpacity.value = _dateAlpha();
      _syncOffsets();
    }
    if (shown != _shown && mounted) {
      setState(() => _shown = shown);
    }
  }

  @override
  void initState() {
    super.initState();
    widget.progress.addListener(_onProgress);
  }

  @override
  void didUpdateWidget(covariant ShadeHeaderStatusLayer oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.progress != widget.progress) {
      oldWidget.progress.removeListener(_onProgress);
      widget.progress.addListener(_onProgress);
      _shown = widget.progress.value > 0;
      _dateOpacity.value = _dateAlpha();
      _syncOffsets();
    }
  }

  @override
  void dispose() {
    widget.progress.removeListener(_onProgress);
    _clusterOffset.dispose();
    _clockOffset.dispose();
    _dateOffset.dispose();
    _dateOpacity.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    if (!ShadeLiveScope.of(context)) {
      return _frozen ?? const SizedBox.shrink();
    }
    final fallback = _statusForeground(context, ref);
    final sampledInks = ref.read(_statusSampledInksProvider);
    final panelText = context.shellColors.panelText;
    final dateColor = context.shellColors.textSecondary;
    final geometry = _StatusGeometry.of(context, ref);
    final direction = Directionality.of(context);
    if (_geometry != geometry || _direction != direction) {
      _geometry = geometry;
      _direction = direction;
      _syncOffsets();
    }
    // The closed bar's, so the same icons go on from there.
    final appsRoom = geometry.appsRoom(
      MediaQuery.sizeOf(context).width,
      direction,
      reach: ref.read(statusBarReachProvider).value,
      taken: ref.read(statusBarTakenProvider).value,
    );
    return _frozen = IgnorePointer(
      child: RepaintBoundary(
        child: !_shown
            ? const SizedBox.expand()
            : ValueListenableBuilder<_StatusSampledInks>(
                valueListenable: sampledInks,
                builder: (context, sampled, _) {
                  final clockFrom = sampled.clock ?? fallback;
                  final clusterFrom = sampled.cluster ?? fallback;
                  return Stack(
                    fit: StackFit.expand,
                    clipBehavior: Clip.none,
                    children: [
                      Positioned(
                        top: geometry.collapsedTop,
                        left: geometry.row.left,
                        right: geometry.row.right,
                        height: _StatusGeometry.collapsedHeight,
                        child: CompositedTranslation(
                          translation: _clusterOffset,
                          child: Row(
                            children: [
                              const Spacer(),
                              _AnimatedStatusColor(
                                progress: widget.progress,
                                from: clusterFrom,
                                to: panelText,
                                builder: (_, color) =>
                                    _StatusCluster(color: color),
                              ),
                            ],
                          ),
                        ),
                      ),
                      PositionedDirectional(
                        start: geometry.row.start(direction),
                        top: geometry.clockStartTop,
                        width: geometry.headerRoom,
                        height: ShadeHeaderClock.fontSize,
                        child: CompositedTranslation(
                          translation: _clockOffset,
                          child: Flow.unwrapped(
                            clipBehavior: Clip.none,
                            delegate: _ClockGrowth(
                              progress: widget.progress,
                              direction: direction,
                            ),
                            children: [
                              _AnimatedStatusColor(
                                progress: widget.progress,
                                from: clockFrom,
                                to: panelText,
                                builder: (_, color) =>
                                    _StatusClock(color: color),
                              ),
                              SizedBox(
                                width: appsRoom,
                                height: ShadeHeaderClock.fontSize,
                                child: WaitingAppIcons(color: clockFrom),
                              ),
                            ],
                          ),
                        ),
                      ),
                      PositionedDirectional(
                        start: geometry.row.start(direction),
                        top: geometry.dateStartTop,
                        width: geometry.headerRoom,
                        height: ShadeHeaderClock.dateFontSize,
                        child: CompositedTranslation(
                          translation: _dateOffset,
                          child: ValueListenableBuilder<double>(
                            valueListenable: _dateOpacity,
                            builder: (context, alpha, _) {
                              if (alpha <= 0) return const SizedBox.shrink();
                              return FittedBox(
                                fit: BoxFit.scaleDown,
                                alignment: AlignmentDirectional.topStart,
                                child: _StatusDate(
                                  color: alpha >= 1
                                      ? dateColor
                                      : dateColor.withValues(
                                          alpha: dateColor.a * alpha,
                                        ),
                                ),
                              );
                            },
                          ),
                        ),
                      ),
                    ],
                  );
                },
              ),
      ),
    );
  }
}

/// Grows the status bar's clock into the shade's header, only as far as it
/// fits the width it is given. A clock that stops short stands on the same
/// line, right above the date. The icons after it, the second child, start out
/// with it and fade: the shade lists what they stand for.
class _ClockGrowth extends FlowDelegate {
  _ClockGrowth({required this.progress, required this.direction})
    : super(repaint: progress);

  final Animation<double> progress;
  final TextDirection direction;

  /// How far along the clock is when nothing is left of the icons.
  static const double _appsGone = 0.3;

  @override
  BoxConstraints getConstraintsForChild(int i, BoxConstraints constraints) =>
      const BoxConstraints();

  @override
  void paintChildren(FlowPaintingContext context) {
    final width = context.getChildSize(0)!.width;
    final room = context.size.width;
    final grown = width <= 0
        ? ShadeHeaderClock.expandedScale
        : math.min(ShadeHeaderClock.expandedScale, room / width);
    final fraction = ColorOsShadeMotion.translationFraction(progress.value);
    final scale = 1 + (grown - 1) * fraction;
    final drop =
        (ShadeHeaderClock.expandedScale - grown) *
        ShadeHeaderClock.fontSize *
        fraction;
    context.paintChild(
      0,
      transform: Matrix4.diagonal3Values(scale, scale, 1)
        ..setTranslationRaw(
          direction == TextDirection.ltr ? 0 : room - width * scale,
          drop,
          0,
        ),
    );
    final shown = 1 - unit(fraction / _appsGone);
    if (shown <= 0) return;
    final start = width + _StatusGeometry.appsGap;
    context.paintChild(
      1,
      transform: Matrix4.diagonal3Values(scale, scale, 1)
        ..setTranslationRaw(
          direction == TextDirection.ltr
              ? start * scale
              : room - (start + context.getChildSize(1)!.width) * scale,
          drop,
          0,
        ),
      opacity: shown,
    );
  }

  @override
  bool shouldRepaint(_ClockGrowth oldDelegate) =>
      progress != oldDelegate.progress || direction != oldDelegate.direction;
}

/// Rebuilds only when the status foreground's blended color actually changes
/// along [progress] (never when [from] equals [to], and never past the blur
/// ramp).
class _AnimatedStatusColor extends StatefulWidget {
  const _AnimatedStatusColor({
    required this.progress,
    required this.from,
    required this.to,
    required this.builder,
  });

  final Animation<double> progress;
  final Color from;
  final Color to;
  final Widget Function(BuildContext context, Color color) builder;

  @override
  State<_AnimatedStatusColor> createState() => _AnimatedStatusColorState();
}

class _AnimatedStatusColorState extends State<_AnimatedStatusColor> {
  late Color _color = _compute();

  Color _compute() =>
      _statusColorAt(widget.from, widget.to, widget.progress.value);

  @override
  void initState() {
    super.initState();
    widget.progress.addListener(_onProgress);
  }

  @override
  void didUpdateWidget(covariant _AnimatedStatusColor oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.progress != widget.progress) {
      oldWidget.progress.removeListener(_onProgress);
      widget.progress.addListener(_onProgress);
    }
    _color = _compute();
  }

  void _onProgress() {
    final next = _compute();
    if (next != _color && mounted) {
      setState(() => _color = next);
    }
  }

  @override
  void dispose() {
    widget.progress.removeListener(_onProgress);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => widget.builder(context, _color);
}

typedef _ClockFormatKey = ({
  int year,
  int month,
  int day,
  int hour,
  int minute,
  Locale? locale,
});

_ClockFormatKey _clockFormatKey(BuildContext context, DateTime now) => (
  year: now.year,
  month: now.month,
  day: now.day,
  hour: now.hour,
  minute: now.minute,
  locale: Localizations.maybeLocaleOf(context),
);

class _StatusClock extends ConsumerStatefulWidget {
  const _StatusClock({required this.color});

  final Color color;

  @override
  ConsumerState<_StatusClock> createState() => _StatusClockState();
}

class _StatusClockState extends ConsumerState<_StatusClock> {
  static final TextStyle _baseStyle = ShellText.statusClock.copyWith(
    fontSize: ShadeHeaderClock.fontSize,
    fontWeight: FontWeight.w700,
    letterSpacing: 0.2,
  );

  _ClockFormatKey? _cachedKey;
  String? _cachedTime;
  String? _cachedPrefix;
  String? _cachedSuffix;
  Widget? _frozen;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _cachedKey = null;
  }

  @override
  Widget build(BuildContext context) {
    if (!ShadeLiveScope.of(context)) {
      return _frozen ?? const SizedBox.shrink();
    }
    final now = ref.watch(clockProvider).value ?? DateTime.now();
    final key = _clockFormatKey(context, now);
    if (_cachedKey != key || _cachedTime == null) {
      final time = localizedTime(context, now);
      final separator = time.indexOf(':');
      _cachedKey = key;
      _cachedTime = time;
      if (separator <= 0 || separator == time.length - 1) {
        _cachedPrefix = null;
        _cachedSuffix = null;
      } else {
        _cachedPrefix = time.substring(0, separator + 1);
        _cachedSuffix = time.substring(separator + 1);
      }
    }
    final prefix = _cachedPrefix;
    final suffix = _cachedSuffix;
    // The line box keeps room for descenders: the figures, not the box, sit
    // on the status marks' centre line.
    return _frozen = StatusCapCentred(
      extent: ShadeHeaderClock.fontSize,
      fontSize: ShadeHeaderClock.fontSize,
      child: Text.rich(
        TextSpan(
          children: prefix == null || suffix == null
              ? <InlineSpan>[TextSpan(text: _cachedTime!)]
              : <InlineSpan>[
                  TextSpan(text: prefix),
                  TextSpan(
                    text: suffix,
                    style: TextStyle(
                      color: widget.color.withValues(alpha: 0.62),
                    ),
                  ),
                ],
        ),
        style: _baseStyle.copyWith(color: widget.color),
      ),
    );
  }
}

class _StatusDate extends ConsumerStatefulWidget {
  const _StatusDate({required this.color});

  final Color color;

  @override
  ConsumerState<_StatusDate> createState() => _StatusDateState();
}

class _StatusDateState extends ConsumerState<_StatusDate> {
  _ClockFormatKey? _cachedKey;
  String? _cachedDate;
  Widget? _frozen;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _cachedKey = null;
  }

  @override
  Widget build(BuildContext context) {
    if (!ShadeLiveScope.of(context)) {
      return _frozen ?? const SizedBox.shrink();
    }
    final now = ref.watch(clockProvider).value ?? DateTime.now();
    final key = _clockFormatKey(context, now);
    if (_cachedKey != key || _cachedDate == null) {
      _cachedKey = key;
      _cachedDate = localizedLongDate(context, now);
    }
    return _frozen = Text(
      _cachedDate!,
      maxLines: 1,
      style: ShellText.base.copyWith(
        color: widget.color,
        fontSize: ShadeHeaderClock.dateFontSize,
        height: 1,
        fontWeight: FontWeight.w500,
      ),
    );
  }
}

class _StatusCluster extends LiveGatedConsumerWidget {
  const _StatusCluster({required this.color});

  final Color color;

  @override
  Widget buildLive(BuildContext context, WidgetRef ref) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        PluginStatusMarks(color: color),
        StatusCluster(battery: ref.watch(batteryProvider), color: color),
      ],
    );
  }
}

Color _statusForegroundFor(ShellColorScheme colors, int? statusColorArgb) {
  if (statusColorArgb == null) {
    return colors.textPrimary;
  }

  final background = Color.alphaBlend(
    Color(statusColorArgb),
    colors.background,
  );
  return background.computeLuminance() > 0.52
      ? ShellMediaColors.darkness
      : ShellMediaColors.contrastLight;
}
