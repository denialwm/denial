part of 'lock_screen_layer.dart';

class _LockBackdrop extends ConsumerWidget {
  const _LockBackdrop({
    this.output,
    this.clientShown = kAlwaysCompleteAnimation,
    this.stillOnly = false,
  });

  final DisplayOutput? output;

  /// 1 while a wallpaper client shows, 0 where the always-on picture keeps
  /// the still under it. At 0 nothing asks the client for frames.
  final Animation<double> clientShown;

  /// Only the shell's picture, whatever client covers it: the depth cut's.
  final bool stillOnly;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final settings = ref.watch(
      shellSettingsProvider.select((value) => value.lockScreen),
    );
    final output = this.output;
    final displayLayout = output == null
        ? ref.watch(displayLayoutProvider)
        : null;
    final wallpaperState = ref.watch(
      wallpaperControllerProvider.select(
        (state) =>
            (assignment: state.assignment, outgoing: state.outgoingAssignment),
      ),
    );
    final picture = lockWallpaper(
      settings,
      wallpaperState.assignment,
      output?.name,
    );
    final expectedImages = output != null || picture.own
        ? 1
        : math.max(1, displayLayout?.outputs.length ?? 1);
    final layoutSignature = output != null
        ? output.pixelSize
        : displayLayout?.outputs
              .map((o) => (o.name, o.logicalRect, o.pixelSize))
              .toList(growable: false);
    // A phone's wallpaper client, such as a video, shows unblurred over the
    // captured picture, under the same dim.
    final client =
        !stillOnly &&
        output == null &&
        ref.watch(lockWallpaperClientProvider) != null;
    final desktopWallpaper = output == null
        ? const ShellWallpaper()
        : ShellOutputWallpaper(output: output);
    final rawWallpaper = !picture.own
        ? desktopWallpaper
        : LayoutBuilder(
            builder: (context, constraints) => PlacedWallpaperImage(
              resource: picture.resource,
              targetPixelSize:
                  output?.pixelSize ??
                  constraints.biggest * MediaQuery.devicePixelRatioOf(context),
              alignment: picture.alignment,
              zoom: picture.zoom,
              errorBuilder: (_) => desktopWallpaper,
            ),
          );
    final blurredWallpaper = ClipRect(
      child: ImageFiltered(
        key: ValueKey<String>(
          output == null
              ? 'lock-wallpaper-blur'
              : 'lock-wallpaper-blur-${output.monitorId}',
        ),
        enabled: settings.blurRadius > 0,
        imageFilter: ImageFilter.blur(
          sigmaX: settings.blurRadius,
          sigmaY: settings.blurRadius,
          tileMode: TileMode.clamp,
        ),
        child: rawWallpaper,
      ),
    );
    final backdrop = RepaintBoundary(
      child: settings.blurRadius > 0 && wallpaperState.outgoing == null
          ? _CachedBlurredBackdrop(
              cacheKey: (
                output?.monitorId,
                picture.own,
                picture.resource,
                picture.alignment,
                picture.zoom,
                wallpaperState.assignment,
                settings.blurRadius,
                settings.dimAmount,
                context.shellColors.background,
                layoutSignature == null
                    ? null
                    : (layoutSignature is List
                          ? Object.hashAll(layoutSignature)
                          : layoutSignature),
              ),
              expectedImages: expectedImages,
              backgroundColor: context.shellColors.background,
              dimAmount: settings.dimAmount,
              liveBuilder: (onPainted) => ClipRect(
                child: ImageFiltered(
                  key: ValueKey<String>(
                    output == null
                        ? 'lock-wallpaper-blur'
                        : 'lock-wallpaper-blur-${output.monitorId}',
                  ),
                  imageFilter: ImageFilter.blur(
                    sigmaX: settings.blurRadius,
                    sigmaY: settings.blurRadius,
                    tileMode: TileMode.clamp,
                  ),
                  child: !picture.own && output == null
                      ? ShellWallpaper(onPainted: (_) => onPainted())
                      : rawWallpaper,
                ),
              ),
            )
          : Stack(
              fit: StackFit.expand,
              children: [
                CustomPaint(
                  painter: _LockFillPainter(
                    color: context.shellColors.background,
                  ),
                ),
                blurredWallpaper,
                CustomPaint(
                  painter: _LockFillPainter(
                    color: ShellMediaColors.darkness.withValues(
                      alpha: settings.dimAmount,
                    ),
                  ),
                ),
              ],
            ),
    );
    if (!client) {
      return backdrop;
    }
    return Stack(
      fit: StackFit.expand,
      children: [
        backdrop,
        FadeTransition(
          opacity: clientShown,
          child: const MobileWallpaperClient(onLock: true),
        ),
        // The client's dim goes with it: the still has its own.
        CustomPaint(
          painter: _LockFillPainter(
            color: ShellMediaColors.darkness.withValues(
              alpha: settings.dimAmount,
            ),
            opacity: clientShown,
          ),
        ),
      ],
    );
  }
}

/// Caches the blurred and dimmed static lock wallpaper as a single opaque
/// [ui.Image] so sliding the lock screen during unlock draws one opaque
/// direct-draw texture quad (occlusion-culling the hidden desktop and acting as
/// a zero-split direct frost source for lock glass) instead of re-running a
/// full-screen [ImageFiltered] blur into a new Vulkan slice on every frame.
class _CachedBlurredBackdrop extends StatefulWidget {
  const _CachedBlurredBackdrop({
    required this.cacheKey,
    required this.expectedImages,
    required this.backgroundColor,
    required this.dimAmount,
    required this.liveBuilder,
  });

  final Object cacheKey;
  final int expectedImages;
  final Color backgroundColor;
  final double dimAmount;
  final Widget Function(VoidCallback onSourcePainted) liveBuilder;

  @override
  State<_CachedBlurredBackdrop> createState() => _CachedBlurredBackdropState();
}

class _CachedBlurredBackdropState extends State<_CachedBlurredBackdrop> {
  static const int _maxCached = 2;
  static const int _maxRetries = 10;
  static const Duration _settleDelay = Duration(milliseconds: 120);
  static const Duration _retryDelay = Duration(milliseconds: 60);
  static final Map<Object, ui.Image> _cache = <Object, ui.Image>{};
  static final Set<Object> _baking = <Object>{};
  static final Set<VoidCallback> _listeners = <VoidCallback>{};

  final GlobalKey _boundaryKey = GlobalKey();
  Timer? _timer;
  Object? _activeFullKey;
  double _activeDpr = 1.0;
  bool _postFrameScheduled = false;
  bool _settling = false;
  int _retries = 0;

  static void _notify() {
    for (final listener in List<VoidCallback>.of(_listeners)) {
      listener();
    }
  }

  static void _disposeLater(ui.Image image) {
    SchedulerBinding.instance.addPostFrameCallback((_) => image.dispose());
  }

  static int _countLoadedImages(RenderObject root) {
    var count = 0;
    void visit(RenderObject node) {
      if (node is RenderImage && node.image != null) {
        count += 1;
      }
      node.visitChildren(visit);
    }

    visit(root);
    return count;
  }

  void _onCacheChanged() {
    if (mounted) setState(() {});
  }

  @override
  void initState() {
    super.initState();
    _listeners.add(_onCacheChanged);
  }

  @override
  void dispose() {
    _timer?.cancel();
    _listeners.remove(_onCacheChanged);
    super.dispose();
  }

  void _scheduleBake(Object fullKey, double dpr, {required bool immediate}) {
    if (_activeFullKey != fullKey) {
      _retries = 0;
    }
    _activeFullKey = fullKey;
    _activeDpr = dpr;
    if (_cache.containsKey(fullKey) || _baking.contains(fullKey)) return;
    _timer?.cancel();
    if (immediate) {
      _settling = false;
      if (_postFrameScheduled) return;
      _postFrameScheduled = true;
      SchedulerBinding.instance.addPostFrameCallback((_) {
        _postFrameScheduled = false;
        if (!mounted || _activeFullKey != fullKey) return;
        unawaited(_bake(fullKey, dpr));
      });
      return;
    }
    _settling = true;
    _timer = Timer(_settleDelay, () {
      _settling = false;
      unawaited(_bake(fullKey, dpr));
    });
  }

  void _scheduleRetry(Object fullKey, double dpr) {
    if (_retries >= _maxRetries ||
        _cache.containsKey(fullKey) ||
        _baking.contains(fullKey)) {
      return;
    }
    _retries += 1;
    _timer?.cancel();
    _timer = Timer(_retryDelay, () => unawaited(_bake(fullKey, dpr)));
  }

  void _onSourcePainted() {
    final fullKey = _activeFullKey;
    if (fullKey == null || _settling || _cache.containsKey(fullKey)) return;
    _retries = 0;
    _scheduleBake(fullKey, _activeDpr, immediate: true);
  }

  Future<void> _bake(Object fullKey, double dpr) async {
    _timer = null;
    if (!mounted ||
        _activeFullKey != fullKey ||
        _cache.containsKey(fullKey) ||
        _baking.contains(fullKey)) {
      return;
    }
    final renderObject = _boundaryKey.currentContext?.findRenderObject();
    if (renderObject is! RenderRepaintBoundary ||
        !renderObject.attached ||
        !renderObject.hasSize ||
        renderObject.size.isEmpty ||
        renderObject.debugNeedsPaint ||
        _countLoadedImages(renderObject) < widget.expectedImages) {
      _scheduleRetry(fullKey, dpr);
      return;
    }
    _baking.add(fullKey);
    try {
      final rawBlurred = await renderObject.toImage(pixelRatio: dpr);
      final ui.Image image;
      try {
        final recorder = ui.PictureRecorder();
        final canvas = Canvas(recorder);
        canvas.drawColor(
          widget.backgroundColor.withValues(alpha: 1.0),
          BlendMode.src,
        );
        canvas.drawImage(rawBlurred, Offset.zero, Paint());
        if (widget.dimAmount > 0.0) {
          canvas.drawColor(
            ShellMediaColors.darkness.withValues(alpha: widget.dimAmount),
            BlendMode.srcOver,
          );
        }
        final picture = recorder.endRecording();
        try {
          image = await picture.toImage(rawBlurred.width, rawBlurred.height);
        } finally {
          picture.dispose();
        }
      } finally {
        rawBlurred.dispose();
      }
      if (_cache.containsKey(fullKey)) {
        image.dispose();
        return;
      }
      if (_cache.length >= _maxCached) {
        final oldestKey = _cache.keys.first;
        final oldest = _cache.remove(oldestKey);
        if (oldest != null) _disposeLater(oldest);
      }
      _cache[fullKey] = image;
      _notify();
    } catch (_) {
      // Leave live ImageFiltered active if offscreen capture fails.
    } finally {
      _baking.remove(fullKey);
    }
  }

  @override
  Widget build(BuildContext context) {
    final dpr = MediaQuery.devicePixelRatioOf(context);
    return LayoutBuilder(
      builder: (context, constraints) {
        final size = constraints.biggest;
        if (size.isEmpty) return const SizedBox.shrink();
        final fullKey = (
          widget.cacheKey,
          size.width.round(),
          size.height.round(),
          (dpr * 100).round(),
        );
        final cached = _cache[fullKey];
        if (cached != null) {
          _activeFullKey = fullKey;
          _activeDpr = dpr;
          _settling = false;
          _timer?.cancel();
          return RawImage(
            image: cached,
            fit: BoxFit.fill,
            filterQuality: FilterQuality.low,
          );
        }
        final isFirstKey = _activeFullKey == null;
        if (_activeFullKey != fullKey ||
            (_timer == null && !_postFrameScheduled && _retries == 0)) {
          _scheduleBake(fullKey, dpr, immediate: isFirstKey);
        }
        return Stack(
          fit: StackFit.expand,
          children: [
            CustomPaint(
              painter: _LockFillPainter(color: widget.backgroundColor),
            ),
            RepaintBoundary(
              key: _boundaryKey,
              child: widget.liveBuilder(_onSourcePainted),
            ),
            CustomPaint(
              painter: _LockFillPainter(
                color: ShellMediaColors.darkness.withValues(
                  alpha: widget.dimAmount,
                ),
              ),
            ),
          ],
        );
      },
    );
  }
}

/// Uses round-rect geometry with an imperceptible radius so the backdrop obeys
/// lock-stage transforms without entering Impeller's UberSDF rect path.
class _LockFillPainter extends CustomPainter {
  const _LockFillPainter({
    required this.color,
    this.opacity = kAlwaysCompleteAnimation,
  }) : super(repaint: opacity);

  final Color color;
  final Animation<double> opacity;

  @override
  void paint(Canvas canvas, Size size) {
    final shown = opacity.value;
    if (shown <= 0.0) {
      return;
    }
    canvas.drawRRect(
      RRect.fromRectAndRadius(Offset.zero & size, const Radius.circular(0.01)),
      Paint()..color = color.withValues(alpha: color.a * shown),
    );
  }

  @override
  bool shouldRepaint(covariant _LockFillPainter oldDelegate) {
    return oldDelegate.color != color || oldDelegate.opacity != opacity;
  }
}

class _LockStatusIcons extends ConsumerWidget {
  const _LockStatusIcons({
    required this.power,
    required this.cpu,
    required this.gpus,
    required this.desktop,
  });

  final ShellPowerStatus power;
  final LoadSeries cpu;
  final List<GpuLoad> gpus;
  final bool desktop;

  static const double _rowHeight = 30;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final topPadding = MediaQuery.paddingOf(context).top;
    if (desktop) {
      return Positioned(
        top: math.max(24.0, topPadding + 18.0),
        right: 34,
        child: _DesktopLockStatusBar(cpu: cpu, gpus: gpus),
      );
    }
    // The operator sits opposite the icons, as far in from the left edge as
    // the battery is from the right, save for a camera in a corner. Apply the
    // 0.92 alpha directly to the foreground color instead of wrapping the row
    // in an Opacity layer so direct-draw never hits a saveLayer-overlap
    // fallback on the lock screen.
    final baseColor = context.shellColors.textPrimary;
    final foreground = baseColor.withValues(alpha: baseColor.a * 0.92);
    final row = StatusRowPlace.watch(
      context,
      ref,
      centerY: math.max(22.0, topPadding + 18.0) + _LockOperatorName.size / 2,
      inset: 28,
    );
    return Positioned(
      top: row.centerY - _rowHeight / 2,
      height: _rowHeight,
      left: row.left,
      right: row.right,
      child: Row(
        children: [
          Expanded(child: _LockOperatorName(color: foreground)),
          const SizedBox(width: 16),
          PluginStatusMarks(lockScreen: true, color: foreground),
          StatusIconCluster(battery: power.batteryStatus, color: foreground),
        ],
      ),
    );
  }
}

class _LockOperatorName extends ConsumerWidget {
  const _LockOperatorName({this.color});

  static const double size = 15 * ReferenceShellMetrics.statusRowScale;

  final Color? color;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final name = ref.watch(
      mobileNetworkProvider.select(
        (discovery) => discovery.isLoading || discovery.hasError
            ? ''
            : discovery.value?.operatorName ?? '',
      ),
    );
    return Text(
      name,
      maxLines: 1,
      overflow: TextOverflow.ellipsis,
      softWrap: false,
      style: ShellText.base.copyWith(
        color: color ?? context.shellColors.textPrimary,
        fontSize: size,
        height: 1,
        fontWeight: FontWeight.w600,
        letterSpacing: 0,
      ),
    );
  }
}

class _DesktopLockStatusBar extends StatelessWidget {
  const _DesktopLockStatusBar({required this.cpu, required this.gpus});

  final LoadSeries cpu;
  final List<GpuLoad> gpus;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    return Semantics(
      container: true,
      label: l10n.lockPerformanceStatusLabel,
      child: DecoratedBox(
        decoration: BoxDecoration(
          color: context.shellTheme.panelColor(
            context.shellColors.panelBackground,
          ),
          borderRadius: context.shellTheme.borderRadius(16),
          border: Border.all(color: context.shellColors.hairlineSoft),
        ),
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              _DesktopPerformanceMetric(
                icon: Icons.memory_rounded,
                label: l10n.lockCpuLabel,
                series: cpu,
              ),
              for (final gpu in gpus) ...[
                const SizedBox(width: 8),
                _DesktopPerformanceMetric(
                  icon: Icons.developer_board_rounded,
                  label: gpu.label,
                  series: gpu.series,
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _DesktopPerformanceMetric extends StatelessWidget {
  const _DesktopPerformanceMetric({
    required this.icon,
    required this.label,
    required this.series,
  });

  final IconData icon;
  final String label;
  final LoadSeries series;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final usage = series.current;
    final value = usage == null
        ? l10n.lockMetricUnavailable
        : l10n.settingsPercent((usage * 100).round());
    final temperature = series.temperatureC;
    return DecoratedBox(
      decoration: BoxDecoration(
        color: context.shellColors.surfaceContainerHigh.withValues(alpha: 0.72),
        borderRadius: context.shellTheme.borderRadius(11),
      ),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(icon, size: 15, color: context.shellColors.textTertiary),
            const SizedBox(width: 7),
            Text(
              l10n.lockPerformanceMetric(label, value),
              style: ShellText.cardTitle.copyWith(fontSize: 11),
            ),
            if (temperature != null) ...[
              const SizedBox(width: 7),
              Text(
                l10n.lockTemperature(temperature.round()),
                style: ShellText.base.copyWith(
                  color: context.shellColors.textTertiary,
                  fontSize: 10,
                  fontWeight: FontWeight.w700,
                ),
              ),
            ],
          ],
        ),
      ),
    );
  }
}

/// Where the mobile lock face lays out its clock and notifications. A phone
/// and a portrait tablet keep the clock near the top, centred. A landscape
/// tablet keeps a third for the PIN pad on the side the user chose and puts
/// the clock where the user placed it in the rest, at the tablet's own size.
class _MobileFace {
  const _MobileFace._({
    required this.area,
    required this.pad,
    required this.clock,
    required this.scale,
    required this.scaleAlignment,
    required this.detailsAbove,
    required this.tablet,
  });

  factory _MobileFace.of(
    Size size,
    ShellLockScreenSettings settings, {
    required bool padReserved,
  }) {
    final style = settings.clockStyle;
    if (!isTablet(size)) {
      final (top, height, alignment) = switch (style) {
        LockClockStyle.classic => (
          math.max(48.0, size.height * 0.25 - 96.0),
          math.min(250.0, size.height * 0.34),
          Alignment.center,
        ),
        LockClockStyle.editorial => (
          math.max(78.0, size.height * 0.095),
          math.min(365.0, size.height * 0.27),
          Alignment.topLeft,
        ),
        LockClockStyle.stacked => (
          math.max(82.0, size.height * 0.10),
          math.min(410.0, size.height * 0.34),
          Alignment.topCenter,
        ),
        LockClockStyle.compact || LockClockStyle.mono => (
          math.max(92.0, size.height * 0.115),
          math.min(340.0, size.height * 0.25),
          Alignment.topCenter,
        ),
      };
      return _MobileFace._(
        area: Offset.zero & size,
        pad: null,
        clock: Rect.fromLTWH(0, top, size.width, height),
        scale: settings.clockScale,
        scaleAlignment: alignment,
        detailsAbove: style == LockClockStyle.classic ? _detailsAbove : 0.0,
        tablet: false,
      );
    }
    return _MobileFace.tablet(
      size,
      padSide: settings.tabletPadSide,
      padReserved: padReserved,
      clockX: settings.tabletClockX,
      clockY: settings.tabletClockY,
      scale: settings.tabletClockScale,
      clockScale: settings.clockScale,
      style: style,
    );
  }

  factory _MobileFace.tablet(
    Size size, {
    required LockPadSide padSide,
    required bool padReserved,
    required double clockX,
    required double clockY,
    required double scale,
    double clockScale = 1.0,
    LockClockStyle style = LockClockStyle.classic,
  }) {
    final third = size.width / 3;
    final pad = !padReserved
        ? null
        : padSide == LockPadSide.left
        ? Rect.fromLTWH(0, 0, third, size.height)
        : Rect.fromLTWH(size.width - third, 0, third, size.height);
    final area = pad == null
        ? Offset.zero & size
        : padSide == LockPadSide.left
        ? Rect.fromLTRB(third, 0, size.width, size.height)
        : Rect.fromLTRB(0, 0, size.width - third, size.height);
    final layoutScale = scale
        .clamp(
          ShellLockScreenSettings.minimumTabletClockScale,
          ShellLockScreenSettings.maximumTabletClockScale,
        )
        .toDouble();
    final userScale = clockScale.clamp(0.65, 1.4).toDouble();
    final s = layoutScale * userScale;
    // Classic stretches its time upward above the box (reserve = block.height);
    // the other faces fit all rows inside their box, so each gets a box sized
    // to match Classic's visual footprint.
    final block = switch (style) {
      LockClockStyle.classic => Size(
        math.min(area.width, _tabletClockWidth),
        math.min(250.0, size.height * 0.34),
      ),
      LockClockStyle.editorial => Size(
        math.min(area.width, 520.0),
        math.min(360.0, size.height * 0.42),
      ),
      LockClockStyle.stacked => Size(
        math.min(area.width, _tabletClockWidth),
        math.min(370.0, size.height * 0.44),
      ),
      LockClockStyle.compact => Size(
        math.min(area.width, 580.0),
        math.min(340.0, size.height * 0.40),
      ),
      LockClockStyle.mono => Size(
        math.min(area.width, 620.0),
        math.min(340.0, size.height * 0.40),
      ),
    };
    final detailsAbove = style == LockClockStyle.classic ? _detailsAbove : 0.0;
    final halfWidth = block.width * s / 2;
    final halfHeight = block.height * s / 2;
    final x = _within(
      area.left + clockX * area.width,
      area.left + halfWidth,
      area.right - halfWidth,
    );
    // The lock glyph keeps the top; the date and battery row sit above
    // the time on the classic clock.
    final y = _within(
      clockY * size.height,
      size.height / 16 + 30.0 + detailsAbove * s + halfHeight,
      size.height * 0.95 - halfHeight,
    );
    return _MobileFace._(
      area: area,
      pad: pad,
      clock: Rect.fromCenter(
        center: Offset(x, y),
        width: block.width,
        height: block.height,
      ),
      scale: s,
      scaleAlignment: Alignment.center,
      detailsAbove: detailsAbove,
      tablet: true,
    );
  }

  /// A landscape screen whose shorter side is a tablet's.
  static bool isTablet(Size size) =>
      size.width > size.height && size.shortestSide >= 600.0;

  /// The tablet clock block's width before scaling: wide enough for the
  /// time and date at any size.
  static const double _tabletClockWidth = 480.0;

  /// About how far the date and battery row reach above the time block.
  static const double _detailsAbove = 90.0;

  static double _within(double value, double low, double high) =>
      low > high ? (low + high) / 2 : value.clamp(low, high).toDouble();

  /// Where the clock and notifications go: the whole screen, or the part
  /// beside the PIN pad.
  final Rect area;

  /// The PIN pad's third, when the lock keeps one.
  final Rect? pad;

  /// The time block before [scale], which scales it about [scaleAlignment].
  final Rect clock;
  final double scale;
  final Alignment scaleAlignment;
  final double detailsAbove;
  final bool tablet;

  double get clockBottom {
    final anchorY = clock.top + clock.height * (scaleAlignment.y + 1.0) / 2.0;
    return anchorY + (clock.bottom - anchorY) * scale;
  }

  /// The top of the date and battery row above the time.
  double get clockReach {
    final anchorY = clock.top + clock.height * (scaleAlignment.y + 1.0) / 2.0;
    return anchorY - (anchorY - clock.top) * scale - detailsAbove * scale;
  }

  /// Where notifications go, and whether that is above the clock. A
  /// phone's go under the clock, down to the fingerprint ring. A tablet's
  /// take the area narrowed on both sides, under the clock down to near the
  /// bottom, or above it when more room is there.
  (Rect, bool) notifications(
    Size size, {
    required double gap,
    required EdgeInsets padding,
  }) {
    final sideMargin = tablet ? area.width * _tabletSideMargin : 0.0;
    var top = clockBottom + gap;
    var bottom = tablet
        ? math.min(size.height * 0.92, size.height - _LockShortcuts.reach)
        : size.height * 0.7;
    var above = false;
    if (tablet) {
      final aboveTop = size.height / 16 + 30.0;
      final aboveBottom = clockReach - gap;
      if (aboveBottom - aboveTop > bottom - top) {
        above = true;
        top = aboveTop;
        bottom = aboveBottom;
      }
    }
    return (
      Rect.fromLTRB(
        math.max(padding.left, area.left + sideMargin),
        top,
        math.min(size.width - padding.right, area.right - sideMargin),
        math.max(top, bottom),
      ),
      above,
    );
  }

  /// The share of a tablet's area notifications leave free on each side.
  static const double _tabletSideMargin = 0.08;

  /// The clock's centre as fractions of the area's width and the screen's
  /// height, as the settings keep it.
  (double, double) clockFractions(Size size) => (
    area.width > 0 ? (clock.center.dx - area.left) / area.width : 0.5,
    size.height > 0 ? clock.center.dy / size.height : 0.5,
  );
}

class _LockClockBlock extends StatelessWidget {
  const _LockClockBlock({
    required this.clock,
    required this.desktop,
    this.tablet = false,
    this.style = LockClockStyle.classic,
    required this.scale,
    this.scaleAlignment = Alignment.center,
    required this.showBattery,
    this.caption,
    this.block,
    this.parts = const {
      HomeClockPart.time,
      HomeClockPart.date,
      HomeClockPart.status,
    },
  });

  final HomeClockInfo clock;
  final bool desktop;
  final bool tablet;
  final LockClockStyle style;
  final double scale;
  final Alignment scaleAlignment;
  final bool showBattery;

  /// A line over the date.
  final String? caption;

  /// Mobile: the time block, from [_MobileFace.clock].
  final Rect? block;

  /// Mobile draws the time under the wallpaper's subject and the date and
  /// battery row over it, as two blocks with the same layout.
  final Set<HomeClockPart> parts;

  @override
  Widget build(BuildContext context) {
    final size = MediaQuery.sizeOf(context);
    final block =
        this.block ??
        Rect.fromLTRB(
          math.max(48.0, size.width * 0.065),
          math.max(
            72.0,
            size.height * (style == LockClockStyle.classic ? 0.22 : 0.20),
          ),
          size.width * 0.52,
          math.max(
                72.0,
                size.height * (style == LockClockStyle.classic ? 0.22 : 0.20),
              ) +
              (style == LockClockStyle.classic
                  ? math.min(280.0, size.height * 0.36)
                  : math.min(340.0, size.height * 0.44)),
        );

    final effectiveAlignment = desktop
        ? switch (style) {
            LockClockStyle.editorial => Alignment.topLeft,
            LockClockStyle.compact ||
            LockClockStyle.mono => Alignment.centerLeft,
            LockClockStyle.classic ||
            LockClockStyle.stacked => Alignment.center,
          }
        : scaleAlignment;

    // Mobile stretches the classic time upward with the date on top, painted
    // above the block, which reserves room for them.
    final reserve = desktop || style != LockClockStyle.classic
        ? 0.0
        : block.height;
    final horizontalPadding = desktop
        ? EdgeInsets.zero
        : EdgeInsets.symmetric(
            horizontal: !tablet && style == LockClockStyle.editorial
                ? math.max(28.0, math.min(block.width, 640.0) * 0.065)
                : 24.0,
          );
    return Positioned(
      left: block.left,
      width: block.width,
      top: block.top - reserve,
      height: block.height + reserve,
      child: Padding(
        padding: EdgeInsets.only(top: reserve) + horizontalPadding,
        child: Transform.scale(
          alignment: effectiveAlignment,
          scale: scale,
          child: RepaintBoundary(
            child: ShellPieceSlot(
              piece: ShellPieces.lockClock,
              facts: LockClockFacts(
                clock: clock,
                parts: parts,
                showStatus: showBattery,
                place: desktop
                    ? LockClockPlace.desktop
                    : tablet
                    ? LockClockPlace.tablet
                    : LockClockPlace.phone,
                style: style,
                caption: caption,
              ),
              original: HomeClockWidget(
                clock: clock,
                style: style,
                showStatus: showBattery,
                timeStretch: desktop ? 1.0 : 2.0,
                detailsAbove: !desktop,
                leftAligned: desktop,
                centeredBlock: tablet,
                dateColor: desktop
                    ? ShellMediaColors.lightForegroundSecondary
                    : ShellMediaColors.lightForeground,
                caption: caption,
                parts: parts,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// The lock glyph centred near the top of the mobile face.
class _LockGlyph extends StatelessWidget {
  const _LockGlyph({required this.area});

  static const double _size = 26.0;

  /// The part of the screen it centres in.
  final Rect area;

  @override
  Widget build(BuildContext context) {
    return Positioned(
      left: area.left,
      width: area.width,
      top: MediaQuery.sizeOf(context).height / 16 - _size / 2,
      child: const Center(
        child: Icon(
          Icons.lock_rounded,
          size: _size,
          color: ShellMediaColors.lightForeground,
        ),
      ),
    );
  }
}

/// The swipe-up pill of the mobile face: as wide as the navigation pill and
/// centred where it sits. It stays put and fades out as the face is swiped
/// away.
class _LockSwipePill extends StatelessWidget {
  const _LockSwipePill({
    required this.face,
    required this.fadeDistance,
    required this.area,
  });

  final ValueListenable<Offset> face;
  final double fadeDistance;

  /// The part of the screen it centres in.
  final Rect area;

  @override
  Widget build(BuildContext context) {
    // BottomGestureHandle centres the navigation pill below the top 20 px of
    // its hit area.
    return Positioned(
      left: area.left,
      width: area.width,
      bottom: ReferenceShellMetrics.gestureBottomInset,
      height: ReferenceShellMetrics.gestureHitHeight,
      child: Padding(
        padding: const EdgeInsets.only(top: 20),
        child: Center(
          child: IgnorePointer(
            child: CustomPaint(
              size: const Size(180, 5),
              painter: _LockSwipePillPainter(
                face: face,
                fadeDistance: fadeDistance,
                color: context.shellColors.gesturePill,
                radius: context.shellTheme.borderRadius(3),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

class _LockSwipePillPainter extends CustomPainter {
  _LockSwipePillPainter({
    required this.face,
    required this.fadeDistance,
    required this.color,
    required this.radius,
  }) : super(repaint: face);

  final ValueListenable<Offset> face;
  final double fadeDistance;
  final Color color;
  final BorderRadius radius;

  @override
  void paint(Canvas canvas, Size size) {
    final alpha = 1.0 - _swiped(face, fadeDistance);
    if (alpha <= 0.0) {
      return;
    }
    canvas.drawRRect(
      radius.toRRect(Offset.zero & size),
      Paint()
        ..isAntiAlias = true
        ..color = color.withValues(alpha: color.a * alpha),
    );
  }

  @override
  bool shouldRepaint(covariant _LockSwipePillPainter oldDelegate) =>
      oldDelegate.face != face ||
      oldDelegate.fadeDistance != fadeDistance ||
      oldDelegate.color != color ||
      oldDelegate.radius != radius;
}

/// How far the face has been swiped toward gone for marks that stay put:
/// 0 at rest, 1 once it has moved [fadeDistance] up.
double _swiped(ValueListenable<Offset> face, double fadeDistance) =>
    fadeDistance > 0.0 ? (-face.value.dy / fadeDistance).clamp(0.0, 1.0) : 0.0;

/// Shared decoded subject mask and blurred halo masks for [_LockDepthForeground].
///
/// The standalone phone unmounts [LockScreenLayer] while unlocked, so keeping
/// the decoded mask and its baked halo blur warm across locks lets a power
/// press from home fade in the always-on picture with its depth focus already
/// painted on frame 1.
class _LockDepthMaskCache {
  static const int _maxBaked = 4;
  static const Duration _waitLimit = Duration(milliseconds: 600);

  static String? _wallpaper;
  static int? _masks;
  static int _generation = 0;
  static ui.Image? _source;
  static bool _sourceLoaded = false;
  static Future<void>? _loadFuture;
  static final Map<int, ui.Image> _baked = <int, ui.Image>{};
  static final Map<int, Future<void>> _bakeFutures = <int, Future<void>>{};
  static final Set<VoidCallback> _listeners = <VoidCallback>{};

  static void addListener(VoidCallback listener) => _listeners.add(listener);

  static void removeListener(VoidCallback listener) =>
      _listeners.remove(listener);

  static void _notify() {
    for (final listener in List<VoidCallback>.of(_listeners)) {
      listener();
    }
  }

  static void _disposeLater(Iterable<ui.Image> images) {
    final stale = images.toList(growable: false);
    if (stale.isEmpty) {
      return;
    }
    SchedulerBinding.instance.addPostFrameCallback((_) {
      for (final image in stale) {
        image.dispose();
      }
    });
  }

  static int get generation => _generation;

  static int _sigmaKey(double sigma) => (sigma * 1000).round();

  static int sigmaKey(double sigma) => _sigmaKey(sigma);

  static void _syncSource(
    String? wallpaper,
    int masks,
    RuntimePaths runtimePaths,
  ) {
    if (wallpaper == _wallpaper &&
        masks == _masks &&
        (_sourceLoaded || _loadFuture != null)) {
      return;
    }
    if (wallpaper != _wallpaper || masks != _masks) {
      _generation++;
      _CachedDepthCutoutState.invalidateAll();
      final stale = <ui.Image>[?_source, ..._baked.values];
      _source = null;
      _sourceLoaded = false;
      _loadFuture = null;
      _baked.clear();
      _bakeFutures.clear();
      _wallpaper = wallpaper;
      _masks = masks;
      _disposeLater(stale);
    }
    if (wallpaper == null) {
      _sourceLoaded = true;
      return;
    }
    final generation = _generation;
    _loadFuture = _load(wallpaper, runtimePaths, generation);
  }

  static Future<void> _load(
    String wallpaper,
    RuntimePaths runtimePaths,
    int generation,
  ) async {
    ui.Image? image;
    try {
      final directory = wallpaperDepthDirectory(runtimePaths);
      final sidecar = jsonDecode(
        await File('$directory/lock-mask.json').readAsString(),
      );
      if (sidecar is Map && sidecar['wallpaper'] == wallpaper) {
        final codec = await ui.instantiateImageCodec(
          await File('$directory/lock-mask.png').readAsBytes(),
        );
        image = (await codec.getNextFrame()).image;
        codec.dispose();
      }
    } on Object {
      image = null;
    }
    if (generation != _generation) {
      image?.dispose();
      return;
    }
    _source = image;
    _sourceLoaded = true;
    _loadFuture = null;
    _notify();
  }

  static ui.Image? sourceFor(
    String? wallpaper,
    int masks,
    RuntimePaths runtimePaths,
  ) {
    _syncSource(wallpaper, masks, runtimePaths);
    return _source;
  }

  static ui.Image? maskFor(ui.Image source, double sigma) {
    if (sigma <= 0.0) {
      return source;
    }
    final key = _sigmaKey(sigma);
    final cached = _baked[key];
    if (cached != null) {
      return cached;
    }
    if (!_bakeFutures.containsKey(key)) {
      final generation = _generation;
      _bakeFutures[key] = _bake(source, sigma, key, generation);
    }
    return null;
  }

  /// Blurs the mask once with the backdrop's blur, in mask pixels.
  static Future<void> _bake(
    ui.Image source,
    double sigma,
    int key,
    int generation,
  ) async {
    ui.Image? result;
    try {
      final recorder = ui.PictureRecorder();
      Canvas(recorder).drawImage(
        source,
        Offset.zero,
        Paint()
          ..imageFilter = ImageFilter.blur(
            sigmaX: sigma,
            sigmaY: sigma,
            tileMode: TileMode.clamp,
          ),
      );
      final picture = recorder.endRecording();
      result = await picture.toImage(source.width, source.height);
      picture.dispose();
    } on Object {
      result = null;
    }
    if (generation != _generation) {
      result?.dispose();
      return;
    }
    _bakeFutures.remove(key);
    if (result == null) {
      return;
    }
    if (_baked.length >= _maxBaked && !_baked.containsKey(key)) {
      final oldestKey = _baked.keys.first;
      final oldest = _baked.remove(oldestKey);
      if (oldest != null) {
        _disposeLater([oldest]);
      }
    }
    final previous = _baked[key];
    _baked[key] = result;
    if (previous != null) {
      _disposeLater([previous]);
    }
    _notify();
  }

  /// Waits briefly for any in-flight mask load or blur bake so the always-on
  /// picture does not latch before the depth foreground has painted.
  static Future<void> waitPending() async {
    final deadline = DateTime.now().add(_waitLimit);
    while (_loadFuture != null || _bakeFutures.isNotEmpty) {
      final remaining = deadline.difference(DateTime.now());
      if (remaining <= Duration.zero) {
        return;
      }
      final pending = <Future<void>>[?_loadFuture, ..._bakeFutures.values];
      try {
        await Future.wait(pending).timeout(remaining);
      } on Object {
        return;
      }
      await SchedulerBinding.instance.endOfFrame;
    }
  }
}

/// Depth effect: the subject cut out of the lock wallpaper, drawn over the
/// clock so the clock sits behind it. The mask comes from the optional
/// `wallpaper-depth` program ([wallpaperDepthProvider]):
/// `lock-mask.png` (alpha marks the subject, in wallpaper space) with a
/// sidecar naming the wallpaper it belongs to. This layer is the backdrop
/// again, kept where the mask is, with the mask blurred like the backdrop:
/// away from the clock it matches the backdrop under it exactly.
///
/// Over a wallpaper client there is no cut on the lit lock screen: its
/// picture is not the shell's. With `lockScreen.alwaysOnContent` at
/// `wallpaper` the always-on picture is the still under the client, and the
/// cut comes with it, by [ambient].
class _LockDepthForeground extends ConsumerStatefulWidget {
  const _LockDepthForeground({
    this.spread = 0.0,
    this.warmOnly = false,
    this.ambient = kAlwaysDismissedAnimation,
  });

  /// Blur beyond the backdrop's, in logical pixels: a spread mask lights
  /// the scene around the subject instead of cutting the subject out.
  final double spread;

  /// Only load and bake the mask into [_LockDepthMaskCache], without mounting
  /// a painted backdrop layer.
  final bool warmOnly;

  /// 1 while the always-on picture shows the still a client covers. Unused
  /// without a client.
  final Animation<double> ambient;

  @override
  ConsumerState<_LockDepthForeground> createState() =>
      _LockDepthForegroundState();
}

class _LockDepthForegroundState extends ConsumerState<_LockDepthForeground> {
  ui.Image? _shaderMask;
  (double, double, double)? _shaderKey;
  ShaderCallback? _shaderCallback;

  @override
  void initState() {
    super.initState();
    _LockDepthMaskCache.addListener(_onMaskCacheChanged);
  }

  @override
  void dispose() {
    _LockDepthMaskCache.removeListener(_onMaskCacheChanged);
    _clearShader();
    super.dispose();
  }

  void _onMaskCacheChanged() {
    if (mounted) {
      setState(() {});
    }
  }

  void _clearShader() {
    _shaderMask = null;
    _shaderKey = null;
    _shaderCallback = null;
  }

  ShaderCallback _shaderCallbackFor(
    ui.Image mask,
    double cover,
    double tx,
    double ty,
  ) {
    final key = (cover, tx, ty);
    final cached = _shaderCallback;
    if (cached != null && identical(_shaderMask, mask) && _shaderKey == key) {
      return cached;
    }
    final matrix = Matrix4.diagonal3Values(cover, cover, 1.0)
      ..setTranslationRaw(tx, ty, 0.0);
    final shader = ImageShader(
      mask,
      TileMode.clamp,
      TileMode.clamp,
      matrix.storage,
      filterQuality: FilterQuality.medium,
    );
    _shaderMask = mask;
    _shaderKey = key;
    return _shaderCallback = (_) => shader;
  }

  @override
  Widget build(BuildContext context) {
    final settings = ref.watch(
      shellSettingsProvider.select((value) => value.lockScreen),
    );
    final client = ref.watch(lockWallpaperClientProvider) != null;
    if (client && settings.alwaysOnContent != AlwaysOnContent.wallpaper) {
      return const SizedBox.shrink();
    }
    final outputName = ref.watch(
      sceneDisplayLayoutProvider(ShellPart.of(context))
          .select((layout) => layout?.mainOutput?.name),
    );
    final wallpaperState = ref.watch(
      wallpaperControllerProvider.select(
        (state) =>
            (assignment: state.assignment, outgoing: state.outgoingAssignment),
      ),
    );
    final assignment = wallpaperState.assignment;
    final picture = lockWallpaper(settings, assignment, outputName);
    final wallpaper = picture.resource.kind == WallpaperResourceKind.file
        ? picture.resource.path
        : null;
    // A new mask may be for this wallpaper: read the cache again.
    final masks = ref.watch(wallpaperDepthProvider);
    final source = _LockDepthMaskCache.sourceFor(
      wallpaper,
      masks,
      ref.read(runtimePathsProvider),
    );
    return LayoutBuilder(
      builder: (context, constraints) {
        final size = constraints.biggest;
        if (source == null || size.isEmpty) {
          return const SizedBox.shrink();
        }
        // The part of the mask the screen shows, by the picture's own rule.
        final shown = wallpaperSourceRect(
          imageSize: Size(source.width.toDouble(), source.height.toDouble()),
          screenSize: size,
          alignment: picture.alignment,
          zoom: picture.zoom,
        );
        final cover = size.width / shown.width;
        final sigma = (settings.blurRadius + widget.spread) / cover;
        final mask = _LockDepthMaskCache.maskFor(source, sigma);
        if (widget.warmOnly) {
          final normalSigma = settings.blurRadius / cover;
          final normalMask = _LockDepthMaskCache.maskFor(source, normalSigma);
          final displayLayout = ref.read(displayLayoutProvider);
          final singleDisplay = (displayLayout?.outputs.length ?? 1) <= 1;
          if (normalMask != null &&
              wallpaperState.outgoing == null &&
              singleDisplay &&
              !client) {
            final dpr = MediaQuery.devicePixelRatioOf(context);
            final bgColor = context.shellColors.background;
            final darkness = picture.own
                ? 0.0
                : (outputName == null
                      ? assignment.allDarkness
                      : assignment.darknessForOutput(outputName));
            final cacheKey = (
              wallpaper,
              picture.own,
              picture.resource,
              picture.alignment,
              picture.zoom,
              assignment,
              settings.blurRadius,
              settings.dimAmount,
              0.0,
              _LockDepthMaskCache.generation,
              _LockDepthMaskCache.sigmaKey(normalSigma),
              bgColor,
            );
            final fullKey = (
              cacheKey,
              size.width.round(),
              size.height.round(),
              (dpr * 100).round(),
            );
            _CachedDepthCutoutState.prebakeOffFrame(
              fullKey: fullKey,
              size: size,
              dpr: dpr,
              resource: picture.resource,
              alignment: picture.alignment,
              zoom: picture.zoom,
              backgroundColor: bgColor,
              wallpaperDarkness: darkness,
              blurRadius: settings.blurRadius,
              dimAmount: settings.dimAmount,
              mask: normalMask,
              cover: cover,
              maskTx: -shown.left * cover,
              maskTy: -shown.top * cover,
            );
          }
          return const SizedBox.shrink();
        }
        if (mask == null) {
          return const SizedBox.shrink();
        }
        final shaderMask = ShaderMask(
          blendMode: BlendMode.dstIn,
          shaderCallback: _shaderCallbackFor(
            mask,
            cover,
            -shown.left * cover,
            -shown.top * cover,
          ),
          child: const _LockBackdrop(stillOnly: true),
        );
        final cut = wallpaperState.outgoing == null
            ? _CachedDepthCutout(
                cacheKey: (
                  wallpaper,
                  picture.own,
                  picture.resource,
                  picture.alignment,
                  picture.zoom,
                  assignment,
                  settings.blurRadius,
                  settings.dimAmount,
                  widget.spread,
                  _LockDepthMaskCache.generation,
                  _LockDepthMaskCache.sigmaKey(sigma),
                  context.shellColors.background,
                ),
                liveChild: shaderMask,
              )
            : RepaintBoundary(child: shaderMask);
        return IgnorePointer(
          child: client
              ? FadeTransition(opacity: widget.ambient, child: cut)
              : cut,
        );
      },
    );
  }
}

/// Caches the depth-masked foreground cutout as a single [ui.Image] so unlock
/// and ambient transitions draw one direct-draw texture quad instead of
/// falling back out of direct-draw on [BlendMode.dstIn] and allocating a
/// full-screen slice texture on every animated frame.
class _CachedDepthCutout extends StatefulWidget {
  const _CachedDepthCutout({required this.cacheKey, required this.liveChild});

  final Object cacheKey;
  final Widget liveChild;

  @override
  State<_CachedDepthCutout> createState() => _CachedDepthCutoutState();
}

class _CachedDepthCutoutState extends State<_CachedDepthCutout> {
  static const int _maxCached = 2;
  static const int _maxRetries = 10;
  static const Duration _settleDelay = Duration(milliseconds: 120);
  static const Duration _retryDelay = Duration(milliseconds: 60);
  static final Map<Object, ui.Image> _cache = <Object, ui.Image>{};
  static final Set<Object> _baking = <Object>{};
  static final Set<VoidCallback> _listeners = <VoidCallback>{};
  static int _epoch = 0;

  final GlobalKey _boundaryKey = GlobalKey();
  Timer? _timer;
  Object? _activeFullKey;
  bool _postFrameScheduled = false;
  int _retries = 0;

  static void invalidateAll() {
    _epoch += 1;
    final stale = _cache.values.toList(growable: false);
    _cache.clear();
    _baking.clear();
    if (stale.isNotEmpty) {
      SchedulerBinding.instance.addPostFrameCallback((_) {
        for (final image in stale) {
          image.dispose();
        }
      });
    }
    _notify();
  }

  static void _notify() {
    for (final listener in List<VoidCallback>.of(_listeners)) {
      listener();
    }
  }

  static void _disposeLater(ui.Image image) {
    SchedulerBinding.instance.addPostFrameCallback((_) => image.dispose());
  }

  /// Pre-bakes the lock-screen depth cutout off-frame during idle unlocked
  /// startup so the very first lock draws a cached direct-draw [RawImage]
  /// instead of hitting Impeller's [BlendMode.dstIn] slice fallback.
  static void prebakeOffFrame({
    required Object fullKey,
    required Size size,
    required double dpr,
    required WallpaperResource resource,
    required Alignment alignment,
    required double zoom,
    required Color backgroundColor,
    required double wallpaperDarkness,
    required double blurRadius,
    required double dimAmount,
    required ui.Image mask,
    required double cover,
    required double maskTx,
    required double maskTy,
  }) {
    if (_cache.containsKey(fullKey) || _baking.contains(fullKey)) return;
    final pw = (size.width * dpr).round();
    final ph = (size.height * dpr).round();
    if (pw <= 0 || ph <= 0) return;
    final epoch = _epoch;
    _baking.add(fullKey);
    final provider = wallpaperImageProvider(
      resource,
      targetPixelSize: Size(pw.toDouble(), ph.toDouble()),
    );
    final stream = provider.resolve(ImageConfiguration.empty);
    late final ImageStreamListener listener;
    listener = ImageStreamListener(
      (ImageInfo info, bool _) {
        stream.removeListener(listener);
        unawaited(() async {
          try {
            if (epoch != _epoch || _cache.containsKey(fullKey)) return;
            final wp = info.image;
            final bounds = Offset.zero & size;
            final recorder = ui.PictureRecorder();
            final canvas = Canvas(recorder);
            canvas.scale(pw / size.width, ph / size.height);
            canvas.saveLayer(bounds, Paint());
            canvas.drawRect(bounds, Paint()..color = backgroundColor);
            if (blurRadius > 0.0) {
              canvas.saveLayer(
                bounds,
                Paint()
                  ..imageFilter = ImageFilter.blur(
                    sigmaX: blurRadius,
                    sigmaY: blurRadius,
                    tileMode: TileMode.clamp,
                  ),
              );
            }
            final src = wallpaperSourceRect(
              imageSize: Size(wp.width.toDouble(), wp.height.toDouble()),
              screenSize: size,
              alignment: alignment,
              zoom: zoom,
            );
            canvas.drawImageRect(
              wp,
              src,
              bounds,
              Paint()..filterQuality = FilterQuality.low,
            );
            if (wallpaperDarkness > 0.0) {
              canvas.drawRect(
                bounds,
                Paint()
                  ..color = ShellMediaColors.darkness.withValues(
                    alpha: wallpaperDarkness,
                  ),
              );
            }
            if (blurRadius > 0.0) {
              canvas.restore();
            }
            if (dimAmount > 0.0) {
              canvas.drawRect(
                bounds,
                Paint()
                  ..color = ShellMediaColors.darkness.withValues(
                    alpha: dimAmount,
                  ),
              );
            }
            final matrix = Matrix4.diagonal3Values(cover, cover, 1.0)
              ..setTranslationRaw(maskTx, maskTy, 0.0);
            canvas.drawRect(
              bounds,
              Paint()
                ..blendMode = BlendMode.dstIn
                ..shader = ImageShader(
                  mask,
                  TileMode.clamp,
                  TileMode.clamp,
                  matrix.storage,
                  filterQuality: FilterQuality.medium,
                ),
            );
            canvas.restore();
            final picture = recorder.endRecording();
            final ui.Image baked;
            try {
              baked = await picture.toImage(pw, ph);
            } finally {
              picture.dispose();
            }
            if (epoch != _epoch || _cache.containsKey(fullKey)) {
              baked.dispose();
              return;
            }
            if (_cache.length >= _maxCached) {
              final oldestKey = _cache.keys.first;
              final oldest = _cache.remove(oldestKey);
              if (oldest != null) _disposeLater(oldest);
            }
            _cache[fullKey] = baked;
            _notify();
          } on Object {
            // Fall back to live ShaderMask if off-frame bake fails.
          } finally {
            info.dispose();
            _baking.remove(fullKey);
          }
        }());
      },
      onError: (_, _) {
        stream.removeListener(listener);
        _baking.remove(fullKey);
      },
    );
    stream.addListener(listener);
  }

  void _onCacheChanged() {
    if (mounted) setState(() {});
  }

  @override
  void initState() {
    super.initState();
    _listeners.add(_onCacheChanged);
  }

  @override
  void dispose() {
    _timer?.cancel();
    _listeners.remove(_onCacheChanged);
    super.dispose();
  }

  void _scheduleBake(Object fullKey, double dpr, {required bool immediate}) {
    if (_activeFullKey != fullKey) {
      _retries = 0;
    }
    _activeFullKey = fullKey;
    if (_cache.containsKey(fullKey) || _baking.contains(fullKey)) return;
    _timer?.cancel();
    if (immediate) {
      if (_postFrameScheduled) return;
      _postFrameScheduled = true;
      SchedulerBinding.instance.addPostFrameCallback((_) {
        _postFrameScheduled = false;
        if (!mounted || _activeFullKey != fullKey) return;
        unawaited(_bake(fullKey, dpr));
      });
      return;
    }
    _timer = Timer(_settleDelay, () => unawaited(_bake(fullKey, dpr)));
  }

  void _scheduleRetry(Object fullKey, double dpr) {
    if (_retries >= _maxRetries ||
        _cache.containsKey(fullKey) ||
        _baking.contains(fullKey)) {
      return;
    }
    _retries += 1;
    _timer?.cancel();
    _timer = Timer(_retryDelay, () => unawaited(_bake(fullKey, dpr)));
  }

  Future<void> _bake(Object fullKey, double dpr) async {
    _timer = null;
    if (!mounted ||
        _activeFullKey != fullKey ||
        _cache.containsKey(fullKey) ||
        _baking.contains(fullKey)) {
      return;
    }
    final renderObject = _boundaryKey.currentContext?.findRenderObject();
    if (renderObject is! RenderRepaintBoundary ||
        !renderObject.attached ||
        !renderObject.hasSize ||
        renderObject.size.isEmpty ||
        renderObject.debugNeedsPaint ||
        _CachedBlurredBackdropState._countLoadedImages(renderObject) < 1) {
      _scheduleRetry(fullKey, dpr);
      return;
    }
    final epoch = _epoch;
    _baking.add(fullKey);
    try {
      final image = await renderObject.toImage(pixelRatio: dpr);
      if (epoch != _epoch || _cache.containsKey(fullKey)) {
        image.dispose();
        return;
      }
      if (_cache.length >= _maxCached) {
        final oldestKey = _cache.keys.first;
        final oldest = _cache.remove(oldestKey);
        if (oldest != null) _disposeLater(oldest);
      }
      _cache[fullKey] = image;
      _notify();
    } catch (_) {
      // Leave live ShaderMask active if offscreen capture fails.
    } finally {
      _baking.remove(fullKey);
    }
  }

  @override
  Widget build(BuildContext context) {
    final dpr = MediaQuery.devicePixelRatioOf(context);
    return LayoutBuilder(
      builder: (context, constraints) {
        final size = constraints.biggest;
        if (size.isEmpty) return const SizedBox.shrink();
        final fullKey = (
          widget.cacheKey,
          size.width.round(),
          size.height.round(),
          (dpr * 100).round(),
        );
        final cached = _cache[fullKey];
        if (cached != null) {
          _activeFullKey = fullKey;
          _timer?.cancel();
          return RawImage(
            image: cached,
            fit: BoxFit.fill,
            filterQuality: FilterQuality.low,
          );
        }
        final isFirstKey = _activeFullKey == null;
        if (_activeFullKey != fullKey ||
            (_timer == null && !_postFrameScheduled && _retries == 0)) {
          _scheduleBake(fullKey, dpr, immediate: isFirstKey);
        }
        return RepaintBoundary(key: _boundaryKey, child: widget.liveChild);
      },
    );
  }
}

/// The playing media and the phone's notifications under the clock, newest
/// first; those that do not fit scroll. Settings that hide notification
/// content leave the media card with its player's name and controls only. They
/// slide with the face and let other drags through to the swipe; a tap asks
/// for the PIN, then opens. The media card's controls work while locked.
class _LockNotifications extends ConsumerStatefulWidget {
  const _LockNotifications({
    required this.face,
    required this.scroll,
    required this.fade,
    required this.onOpen,
  });

  /// Where they go: [_MobileFace.notifications].
  final _MobileFace face;

  /// At rest it shows the card next to the clock.
  final ScrollController scroll;

  /// Out as the always-on picture comes, back as the screen lights.
  final Animation<double> fade;

  /// The tapped group's key, or [mediaPlayerOpenKey].
  final ValueChanged<String> onOpen;

  @override
  ConsumerState<_LockNotifications> createState() => _LockNotificationsState();
}

class _LockNotificationsState extends ConsumerState<_LockNotifications>
    with TickerProviderStateMixin {
  static const double _clockGap = 24;

  late final _gaps = NotificationGaps(
    vsync: this,
    onChanged: () => setState(() {}),
  );

  /// Another card coming or going moves them, as a swipe aside does.
  final _motion = NotificationMotion();

  @override
  void dispose() {
    _gaps.dispose();
    _motion.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final _LockNotifications(:face, :scroll, :fade, :onOpen) = widget;
    final state = ref.watch(desktopNotificationsProvider);
    final notifications = ref.read(desktopNotificationsProvider.notifier);
    final hidden = state.lockPreview == NotificationPreviewMode.hidden;
    final media = ref.watch(
      mediaPlaybackProvider.select(
        (playback) => playback.value?.available ?? false,
      ),
    );
    // The shade's history: a notification stays after its popup is gone.
    // A stacked group is one card with its app and count.
    final groups = hidden ? const <DesktopNotificationGroup>[] : state.groups;
    if (groups.isEmpty && !media) {
      return const SizedBox.shrink();
    }
    final metrics = MobileUiMetrics.of(context);
    final (rect, above) = face.notifications(
      MediaQuery.sizeOf(context),
      gap: metrics.visual(_clockGap),
      padding: MediaQuery.viewPaddingOf(context),
    );
    final margin = metrics.visual(MobileNotificationCard.horizontalMargin);
    // The media card sits next to the clock.
    final first = media ? 1 : 0;
    final items = _gaps.among(groups);
    final indices = <Object, int>{
      if (media) mediaPlayerOpenKey: 0,
      for (final (i, item) in items.indexed)
        if (item is DesktopNotificationGroup) item.key: first + i,
    };
    // The cards leave in the gap to the clock, and in as much at the far end.
    final room = metrics.visual(_clockGap);
    final area = Rect.fromLTRB(
      rect.left,
      rect.top - room,
      rect.right,
      rect.bottom + room,
    );
    // Over the whole face: a fast swipe on a card can be past the cards by
    // the time Flutter reports it.
    return RawGestureDetector(
      behavior: HitTestBehavior.translucent,
      gestures: {
        _LockCardsDragRecognizer:
            GestureRecognizerFactoryWithHandlers<_LockCardsDragRecognizer>(
              () => _LockCardsDragRecognizer(scroll),
              (recognizer) => recognizer
                ..gestureSettings = MediaQuery.maybeGestureSettingsOf(context)
                ..cards = Rect.fromLTRB(
                  area.left + margin,
                  area.top,
                  area.right - margin,
                  area.bottom,
                ),
            ),
      },
      child: Stack(
        children: [
          Positioned.fromRect(
            rect: area,
            // A scrollbar's thumb would take the swipe to the PIN.
            child: ScrollConfiguration(
              behavior: ScrollConfiguration.of(context)
                  .copyWith(scrollbars: false),
              child: WindowBackdropMotion(
                motion: _motion,
                child: LockCardList(
                  controller: scroll,
                  room: room,
                  onCardsMoved: _motion.moved,
                  // The recognizer drives it.
                  physics: const NeverScrollableScrollPhysics(
                    parent: ClampingScrollPhysics(),
                  ),
                  // Above the clock, the first card sits next to it too.
                  reverse: above,
                  delegate: SliverChildBuilderDelegate(
                    addAutomaticKeepAlives: false,
                    addRepaintBoundaries: false,
                    addSemanticIndexes: false,
                    childCount: first + items.length,
                    findChildIndexCallback: (key) =>
                        key is ValueKey ? indices[key.value] : null,
                    (context, index) {
                      if (index < first) {
                        return LockCard(
                          key: const ValueKey<Object>(mediaPlayerOpenKey),
                          builder: (context, shown) => _LockMediaCard(
                            showDetails: !hidden,
                            fade: AnimationMin(fade, shown),
                            onOpen: () => onOpen(mediaPlayerOpenKey),
                          ),
                        );
                      }
                      final item = items[index - first];
                      if (item is NotificationGap) {
                        return NotificationGapSpace(item);
                      }
                      final group = item as DesktopNotificationGroup;
                      return LockCard(
                        key: ValueKey<Object>(group.key),
                        builder: (context, shown) => Padding(
                          padding: EdgeInsets.fromLTRB(
                            margin,
                            0,
                            margin,
                            metrics.visual(
                              MobileNotificationMetrics.rowSpacing,
                            ),
                          ),
                          // Swiped aside, it leaves the history; a swipe up still
                          // opens the phone.
                          child: Dismissible(
                            key: ValueKey(group.key),
                            direction: group.clearable
                                ? MobileUiMetrics.notificationDismissDirection(
                                    context,
                                  )
                                : DismissDirection.none,
                            onUpdate: (_) => _motion.moved(),
                            confirmDismiss: (_) async {
                              // The controller drops the rows when it can.
                              final height = context.size!.height;
                              notifications.dismissGroupFromHistory(group.key);
                              if (!ref
                                  .read(desktopNotificationsProvider)
                                  .hasGroup(group.key)) {
                                _gaps.open(groups.indexOf(group), height);
                              }
                              return false;
                            },
                            child: _LockNotificationPress(
                              onTap: () {
                                ref.read(hapticsServiceProvider).pulse();
                                onOpen(group.key);
                              },
                              child: MobileNotificationCard(
                                notification: group.newest.notification,
                                group: group,
                                interactive: false,
                                previewMode: state.lockPreview,
                                groupedBackdrop: true,
                                cachedBackdrop: true,
                                fade: AnimationMin(fade, shown),
                              ),
                            ),
                          ),
                        ),
                      );
                    },
                  ),
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// Scrolls the lock screen's cards. It takes a drag only while there is more to
/// show that way: any other drag is the face's, and opens the PIN. One it took
/// stays a scroll to its end.
class _LockCardsDragRecognizer extends VerticalDragGestureRecognizer {
  _LockCardsDragRecognizer(this._scroll) {
    onDown = (_) => _hold = _scroll.position.hold(() => _hold = null);
    onStart = (details) =>
        _drag = _scroll.position.drag(details, () => _drag = null);
    onUpdate = (details) => _drag?.update(details);
    onEnd = (details) => _drag?.end(details);
    onCancel = () {
      _hold?.cancel();
      _drag?.cancel();
    };
  }

  final ScrollController _scroll;
  ScrollHoldController? _hold;
  Drag? _drag;

  /// Where the cards are: a finger that came down anywhere else is the face's.
  Rect cards = Rect.zero;

  @override
  bool isPointerAllowed(PointerEvent event) =>
      _scroll.position.maxScrollExtent > 0.0 &&
      cards.contains(TouchLanding.localPosition(event)) &&
      super.isPointerAllowed(event);

  @override
  bool hasSufficientGlobalDistanceToAccept(
    PointerDeviceKind pointerDeviceKind,
    double? deviceTouchSlop,
  ) {
    final position = _scroll.position;
    final forward = axisDirectionIsReversed(position.axisDirection)
        ? globalDistanceMoved > 0.0
        : globalDistanceMoved < 0.0;
    // Less than a pixel left is the end.
    return (forward ? position.extentAfter : position.extentBefore) >= 1.0 &&
        super.hasSufficientGlobalDistanceToAccept(
          pointerDeviceKind,
          deviceTouchSlop,
        );
  }
}

/// The playing media on the lock screen. Its own controls take their taps
/// first; a tap anywhere else asks for the PIN, then opens the player.
class _LockMediaCard extends ConsumerWidget {
  const _LockMediaCard({
    required this.showDetails,
    required this.fade,
    required this.onOpen,
  });

  final bool showDetails;
  final Animation<double> fade;
  final VoidCallback onOpen;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final playback = ref.watch(mediaPlaybackProvider).value;
    if (playback == null || !playback.available) {
      return const SizedBox.shrink();
    }
    final metrics = MobileUiMetrics.of(context);
    return Padding(
      key: const ValueKey(mediaPlayerOpenKey),
      padding: EdgeInsets.fromLTRB(
        metrics.visual(MobileNotificationCard.horizontalMargin),
        0,
        metrics.visual(MobileNotificationCard.horizontalMargin),
        metrics.visual(MobileNotificationMetrics.rowSpacing),
      ),
      child: _LockNotificationPress(
        onTap: () {
          ref.read(hapticsServiceProvider).pulse();
          onOpen();
        },
        child: MobileMediaCard(
          playback: playback,
          showDetails: showDetails,
          groupedBackdrop: true,
          cachedBackdrop: true,
          fade: fade,
        ),
      ),
    );
  }
}

/// The card gives under the finger and springs back as the face leaves for
/// the PIN.
class _LockNotificationPress extends StatefulWidget {
  const _LockNotificationPress({required this.onTap, required this.child});

  final VoidCallback onTap;
  final Widget child;

  @override
  State<_LockNotificationPress> createState() => _LockNotificationPressState();
}

class _LockNotificationPressState extends State<_LockNotificationPress>
    with SingleTickerProviderStateMixin {
  static const double _pressedScale = 0.95;

  late final AnimationController _press = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 90)),
    reverseDuration: Motion.scaled(const Duration(milliseconds: 380)),
  );

  // The release overshoots a little past full size before settling.
  late final Animation<double> _scale = CurvedAnimation(
    parent: _press,
    curve: Curves.easeOut,
    reverseCurve: Curves.easeInBack,
  ).drive(Tween<double>(begin: 1.0, end: _pressedScale));

  @override
  void dispose() {
    _press.dispose();
    super.dispose();
  }

  // A quick tap releases after the press finishes, when the card may
  // already be gone with the lock screen.
  void _release() {
    if (mounted) _press.reverse();
  }

  @override
  Widget build(BuildContext context) {
    return Semantics(
      button: true,
      onTap: widget.onTap,
      child: RawGestureDetector(
        behavior: HitTestBehavior.opaque,
        gestures: {
          _LiftTapGestureRecognizer:
              GestureRecognizerFactoryWithHandlers<_LiftTapGestureRecognizer>(
                _LiftTapGestureRecognizer.new,
                (recognizer) => recognizer
                  ..onTapDown = ((_) => _press.forward())
                  ..onTapCancel = _release
                  ..onTap = () {
                    // A quick tap still shows the press before the release.
                    _press.forward().whenCompleteOrCancel(_release);
                    widget.onTap();
                  },
              ),
        },
        child: ScaleTransition(
          scale: _scale,
          child: WindowBackdropMotion(motion: _scale, child: widget.child),
        ),
      ),
    );
  }
}

/// Takes the tap as the finger lifts instead of waiting out the face's
/// double tap, so the PIN comes up at once.
class _LiftTapGestureRecognizer extends TapGestureRecognizer {
  @override
  void handlePrimaryPointer(PointerEvent event) {
    super.handlePrimaryPointer(event);
    if (event is PointerUpEvent) resolve(GestureDisposition.accepted);
  }
}
