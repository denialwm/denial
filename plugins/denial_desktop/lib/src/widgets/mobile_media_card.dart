part of 'notification_banner.dart';

/// The playing media as a phone card, in the shade and on the lock screen:
/// artwork, title and artist, a position the finger can move, and previous,
/// play or pause and next. A tap anywhere else runs [onOpen].
class MobileMediaCard extends ConsumerStatefulWidget {
  const MobileMediaCard({
    required this.playback,
    super.key,
    this.showDetails = true,
    this.cachedBackdrop = false,
    this.groupedBackdrop = false,
    this.fade,
    this.onOpen,
  });

  final MprisPlaybackState playback;

  /// False shows the player's name in place of the track, without artwork:
  /// a lock screen that hides notification content.
  final bool showDetails;

  final bool cachedBackdrop;
  final bool groupedBackdrop;

  /// The card's own fade, glass included: [NotificationCard.fade].
  final Animation<double>? fade;

  /// Runs with the card's rect in global coordinates.
  final ValueChanged<Rect?>? onOpen;

  @override
  ConsumerState<MobileMediaCard> createState() => _MobileMediaCardState();
}

class _MobileMediaCardState extends ConsumerState<MobileMediaCard> {
  Timer? _tick;
  bool _visible = true;

  /// Where a finger on the position bar holds it, 0 to 1; null otherwise.
  /// Released, it stays until the player reports its new position.
  double? _held;
  Timer? _settle;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _visible = TickerMode.valuesOf(context).enabled;
    _schedule();
  }

  @override
  void didUpdateWidget(MobileMediaCard oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (_settle != null &&
        widget.playback.observedAt != oldWidget.playback.observedAt) {
      _settle!.cancel();
      _settle = null;
      _held = null;
    }
    _schedule();
  }

  @override
  void dispose() {
    _tick?.cancel();
    _settle?.cancel();
    super.dispose();
  }

  /// Rebuilds when the shown second changes, only while the track plays,
  /// has a length and the card is on screen.
  void _schedule() {
    _tick?.cancel();
    _tick = null;
    final playback = widget.playback;
    if (!_visible ||
        _held != null ||
        !playback.playing ||
        playback.length <= Duration.zero) {
      return;
    }
    final shown = playback.positionAt(DateTime.now()).inMilliseconds;
    _tick = Timer(Duration(milliseconds: 1005 - shown % 1000), () {
      if (!mounted) return;
      setState(() {});
      _schedule();
    });
  }

  void _hold(double fraction) {
    _settle?.cancel();
    _settle = null;
    setState(() => _held = fraction.clamp(0.0, 1.0));
    _tick?.cancel();
    _tick = null;
  }

  void _release() {
    final held = _held;
    if (held == null) return;
    final length = widget.playback.length;
    unawaited(ref.read(mediaPlayerServiceProvider).seek(length * held));
    // A player that never answers gives the bar back after a second.
    _settle?.cancel();
    _settle = Timer(const Duration(seconds: 1), () {
      _settle = null;
      if (!mounted) return;
      setState(() => _held = null);
      _schedule();
    });
  }

  void _seekBy(Duration offset) {
    final playback = widget.playback;
    unawaited(
      ref
          .read(mediaPlayerServiceProvider)
          .seek(playback.positionAt(DateTime.now()) + offset),
    );
  }

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    final metrics = MobileUiMetrics.of(context);
    final visual = metrics.visual;
    final l10n = context.l10n;
    final playback = widget.playback;
    final service = ref.read(mediaPlayerServiceProvider);
    final details = widget.showDetails;
    final app = playback.identity.isEmpty
        ? l10n.mediaNowPlaying
        : playback.identity;
    final title = details && playback.title.isNotEmpty ? playback.title : app;
    final subtitle = !details
        ? ''
        : playback.artistLabel.isNotEmpty
        ? playback.artistLabel
        : playback.album;
    final length = playback.length;
    final held = _held;
    final position = held != null
        ? length * held
        : playback.positionAt(DateTime.now());
    final radius = MobileUiMetrics.notificationCorners(context);

    final heading = Row(
      crossAxisAlignment: CrossAxisAlignment.center,
      children: [
        _MediaCardArtwork(
          key: ValueKey(playback.serviceName),
          artUrl: details ? playback.artUrl : '',
          size: visual(MobileMediaMetrics.artwork),
          radius: visual(MobileMediaMetrics.artworkRadius),
        ),
        SizedBox(width: visual(MobileNotificationMetrics.leadingGap)),
        Expanded(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              if (details)
                Text(
                  app,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: ShellText.base.copyWith(
                    color: colors.textSecondary,
                    fontSize: MobileMediaMetrics.appFontSize,
                    fontWeight: FontWeight.w500,
                    height: 1.2,
                  ),
                ),
              if (details)
                SizedBox(height: visual(MobileNotificationMetrics.copySpacing)),
              Text(
                title,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: ShellText.cardTitle.copyWith(
                  color: colors.textPrimary,
                  fontSize: MobileNotificationMetrics.titleFontSize,
                  fontWeight: FontWeight.w700,
                  height: 1.2,
                  letterSpacing: 0,
                ),
              ),
              if (subtitle.isNotEmpty) ...[
                SizedBox(height: visual(MobileNotificationMetrics.copySpacing)),
                Text(
                  subtitle,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: ShellText.base.copyWith(
                    color: colors.textSecondary,
                    fontSize: MobileNotificationMetrics.bodyFontSize,
                    fontWeight: FontWeight.w400,
                    height: 1.25,
                  ),
                ),
              ],
            ],
          ),
        ),
      ],
    );

    final controls = Row(
      mainAxisAlignment: MainAxisAlignment.center,
      children: [
        _MediaCardButton(
          label: l10n.mediaPrevious,
          icon: Icons.skip_previous_rounded,
          enabled: playback.canGoPrevious,
          onPressed: () => unawaited(service.previous()),
        ),
        SizedBox(width: visual(MobileMediaMetrics.controlSpacing)),
        _MediaCardButton(
          label: playback.playing ? l10n.mediaPause : l10n.mediaPlay,
          icon: playback.playing
              ? Icons.pause_rounded
              : Icons.play_arrow_rounded,
          enabled: playback.playing ? playback.canPause : playback.canPlay,
          prominent: true,
          onPressed: () => unawaited(service.playPause()),
        ),
        SizedBox(width: visual(MobileMediaMetrics.controlSpacing)),
        _MediaCardButton(
          label: l10n.mediaNext,
          icon: Icons.skip_next_rounded,
          enabled: playback.canGoNext,
          onPressed: () => unawaited(service.next()),
        ),
      ],
    );

    final surface = DecoratedBox(
      decoration: mobileCardDecoration(context, radius),
      child: Padding(
        padding: metrics.visualInsets(
          left: MobileNotificationMetrics.horizontalContentInset,
          top: MobileNotificationMetrics.verticalContentInset,
          right: MobileNotificationMetrics.horizontalContentInset,
          bottom: MobileNotificationMetrics.verticalContentInset - 6,
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            heading,
            SizedBox(height: visual(MobileNotificationMetrics.copySpacing)),
            // A new track can arrive before its duration. Keep the controls
            // below the bar and the scaled time labels while they are hidden.
            Visibility(
              visible: length > Duration.zero,
              maintainState: true,
              maintainAnimation: true,
              maintainSize: true,
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.stretch,
                children: [
                  _MediaSeekBar(
                    position: position,
                    length: length,
                    playing: playback.playing,
                    seekable: playback.seekable,
                    held: held != null,
                    onHold: _hold,
                    onRelease: _release,
                    onStep: _seekBy,
                  ),
                  Row(
                    children: [
                      Expanded(child: _MediaTime(position)),
                      _MediaTime(length),
                    ],
                  ),
                ],
              ),
            ),
            controls,
          ],
        ),
      ),
    );

    final content = mobileCardGlass(
      context,
      surface: surface,
      radius: radius,
      cachedBackdrop: widget.cachedBackdrop,
      groupedBackdrop: widget.groupedBackdrop,
      fade: widget.fade,
    );
    final open = widget.onOpen;
    return Semantics(
      container: true,
      explicitChildNodes: true,
      label: subtitle.isEmpty ? title : '$title, $subtitle',
      child: open == null
          ? content
          : _NotificationActivator(
              semanticLabel: l10n.notificationOpen(app),
              onActivate: () {
                final box = context.findRenderObject();
                open(
                  box is RenderBox && box.hasSize
                      ? box.localToGlobal(Offset.zero) & box.size
                      : null,
                );
              },
              borderRadius: radius,
              child: content,
            ),
    );
  }
}

/// The track's position as a bar, with a thumb when the player seeks.
/// The finger moves only the shown position; the player seeks once, on
/// release.
class _MediaSeekBar extends StatelessWidget {
  const _MediaSeekBar({
    required this.position,
    required this.length,
    required this.playing,
    required this.seekable,
    required this.held,
    required this.onHold,
    required this.onRelease,
    required this.onStep,
  });

  final Duration position;
  final Duration length;
  final bool playing;
  final bool seekable;
  final bool held;
  final ValueChanged<double> onHold;
  final VoidCallback onRelease;
  final ValueChanged<Duration> onStep;

  static const _step = Duration(seconds: 10);

  @override
  Widget build(BuildContext context) {
    final visual = MobileUiMetrics.of(context).visual;
    final colors = context.shellColors;
    final accent = ShellTheme.of(context).accent;
    final facts = MediaSeekBarFacts(
      position: position,
      length: length,
      playing: playing,
      seekable: seekable,
      held: held,
    );
    final fraction = facts.fraction;
    final track = visual(MobileMediaMetrics.trackHeight);
    final thumb = visual(MobileMediaMetrics.thumb);
    return Semantics(
      slider: seekable,
      label: context.l10n.mediaNowPlaying,
      value:
          '${_formatMediaCardTime(position)} / '
          '${_formatMediaCardTime(length)}',
      onIncrease: seekable ? () => onStep(_step) : null,
      onDecrease: seekable ? () => onStep(-_step) : null,
      child: LayoutBuilder(
        builder: (context, constraints) {
          final width = constraints.maxWidth;
          double at(Offset local) => width <= 0 ? 0 : local.dx / width;
          final bar = SizedBox(
            height: visual(MobileMediaMetrics.seekExtent),
            child: ShellPieceSlot(
              piece: ShellPieces.mediaSeekBar,
              facts: facts,
              original: Stack(
                alignment: Alignment.centerLeft,
                clipBehavior: Clip.none,
                children: [
                  ClipRRect(
                    borderRadius: BorderRadius.circular(track / 2),
                    child: SizedBox(
                      height: track,
                      width: width,
                      child: Stack(
                        fit: StackFit.expand,
                        children: [
                          ColoredBox(color: colors.surfaceContainerHighest),
                          FractionallySizedBox(
                            alignment: Alignment.centerLeft,
                            widthFactor: fraction,
                            child: ColoredBox(color: accent),
                          ),
                        ],
                      ),
                    ),
                  ),
                  if (seekable)
                    Positioned(
                      left: (width - thumb) * fraction,
                      child: SizedBox.square(
                        dimension: thumb,
                        child: DecoratedBox(
                          decoration: BoxDecoration(
                            color: accent,
                            shape: BoxShape.circle,
                          ),
                        ),
                      ),
                    ),
                ],
              ),
            ),
          );
          if (!seekable) return bar;
          return RawGestureDetector(
            behavior: HitTestBehavior.opaque,
            gestures: {
              HorizontalDragGestureRecognizer:
                  GestureRecognizerFactoryWithHandlers<
                    HorizontalDragGestureRecognizer
                  >(
                    HorizontalDragGestureRecognizer.new,
                    (recognizer) => recognizer
                      ..onStart = ((details) =>
                          onHold(at(details.localPosition)))
                      ..onUpdate = ((details) =>
                          onHold(at(details.localPosition)))
                      ..onEnd = ((_) => onRelease())
                      ..onCancel = onRelease,
                  ),
              _MediaLiftTapRecognizer:
                  GestureRecognizerFactoryWithHandlers<_MediaLiftTapRecognizer>(
                    _MediaLiftTapRecognizer.new,
                    (recognizer) => recognizer
                      ..onTapUp = (details) {
                        onHold(at(details.localPosition));
                        onRelease();
                      },
                  ),
            },
            child: bar,
          );
        },
      ),
    );
  }
}

class _MediaTime extends StatelessWidget {
  const _MediaTime(this.time);

  final Duration time;

  @override
  Widget build(BuildContext context) {
    return Text(
      _formatMediaCardTime(time),
      maxLines: 1,
      style: ShellText.base.copyWith(
        color: context.shellColors.textSecondary,
        fontSize: MobileMediaMetrics.timeFontSize,
        fontFeatures: const [FontFeature.tabularFigures()],
        height: 1.2,
      ),
    );
  }
}

String _formatMediaCardTime(Duration time) {
  final seconds = time.inSeconds;
  final hours = seconds ~/ 3600;
  final minutes = (seconds % 3600) ~/ 60;
  final rest = (seconds % 60).toString().padLeft(2, '0');
  return hours > 0
      ? '$hours:${minutes.toString().padLeft(2, '0')}:$rest'
      : '$minutes:$rest';
}

class _MediaCardButton extends StatelessWidget {
  const _MediaCardButton({
    required this.label,
    required this.icon,
    required this.enabled,
    required this.onPressed,
    this.prominent = false,
  });

  final String label;
  final IconData icon;
  final bool enabled;
  final VoidCallback onPressed;
  final bool prominent;

  @override
  Widget build(BuildContext context) {
    final visual = MobileUiMetrics.of(context).visual;
    final colors = context.shellColors;
    final accent = ShellTheme.of(context).accentPalette;
    final extent = visual(
      prominent ? MobileMediaMetrics.playControl : MobileMediaMetrics.control,
    );
    final Color color;
    if (!enabled) {
      color = colors.glyphInactive;
    } else if (prominent) {
      color = accent.onPrimary;
    } else {
      color = colors.textPrimary;
    }
    return Semantics(
      button: true,
      enabled: enabled,
      label: label,
      child: RawGestureDetector(
        behavior: HitTestBehavior.opaque,
        gestures: {
          if (enabled)
            _MediaLiftTapRecognizer:
                GestureRecognizerFactoryWithHandlers<_MediaLiftTapRecognizer>(
                  _MediaLiftTapRecognizer.new,
                  (recognizer) => recognizer..onTap = onPressed,
                ),
        },
        child: SizedBox.square(
          dimension: extent,
          child: DecoratedBox(
            decoration: BoxDecoration(
              color: prominent
                  ? (enabled ? accent.primary : colors.surfaceContainerHighest)
                  : null,
              shape: BoxShape.circle,
            ),
            child: Icon(
              icon,
              color: color,
              size: visual(
                prominent
                    ? MobileMediaMetrics.playIcon
                    : MobileMediaMetrics.controlIcon,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Cover art from a local file, read bounded off the UI isolate, or from
/// the web; a note on the accent when there is none.
class _MediaCardArtwork extends StatelessWidget {
  const _MediaCardArtwork({
    super.key,
    required this.artUrl,
    required this.size,
    required this.radius,
  });

  final String artUrl;
  final double size;
  final double radius;

  @override
  Widget build(BuildContext context) {
    final fallback = _MediaCardArtworkFallback(size: size);
    return RepaintBoundary(
      child: SizedBox.square(
        dimension: size,
        child: ClipRRect(
          borderRadius: BorderRadius.circular(radius),
          child: MediaCoverBuilder(
            url: artUrl,
            size: size,
            builder: (image) => image == null
                ? fallback
                : Image(
                    image: image,
                    fit: BoxFit.cover,
                    filterQuality: FilterQuality.medium,
                    gaplessPlayback: true,
                    errorBuilder: (_, _, _) => fallback,
                  ),
          ),
        ),
      ),
    );
  }
}

class _MediaCardArtworkFallback extends StatelessWidget {
  const _MediaCardArtworkFallback({required this.size});

  final double size;

  @override
  Widget build(BuildContext context) {
    final accent = ShellTheme.of(context).accent;
    return ColoredBox(
      color: accent.withValues(alpha: 0.18),
      child: Center(
        child: Icon(Icons.music_note_rounded, color: accent, size: size * 0.45),
      ),
    );
  }
}

/// Takes a tap as the finger lifts, before the card's own tap and without
/// waiting out the lock screen's double tap.
class _MediaLiftTapRecognizer extends TapGestureRecognizer {
  @override
  void handlePrimaryPointer(PointerEvent event) {
    super.handlePrimaryPointer(event);
    if (event is PointerUpEvent) resolve(GestureDisposition.accepted);
  }
}
