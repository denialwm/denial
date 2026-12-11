import 'dart:async' show unawaited;

import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/glass_configuration.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:flutter/foundation.dart' show listEquals;
import 'package:flutter/material.dart' show Icons;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../state/media_tile_artwork.dart';
import '../notification_media.dart' show notificationStaticImageProvider;
import 'shade_reference_geometry.dart';

/// A square 2x2 MPRIS media control tile for the mobile quick-settings grid.
///
/// Shows full-bleed album artwork with a directional slide transition between
/// songs, track title and artist, and previous / play-pause / next controls.
/// When nothing is playing, displays "Silence..." with disabled controls.
class QuickSettingsMediaTile extends ConsumerStatefulWidget {
  const QuickSettingsMediaTile({super.key, this.active = true});

  final bool active;

  @override
  ConsumerState<QuickSettingsMediaTile> createState() =>
      _QuickSettingsMediaTileState();
}

class _QuickSettingsMediaTileState
    extends ConsumerState<QuickSettingsMediaTile> {
  static const Duration _trackTransition = Duration(milliseconds: 380);

  MediaTileTrack? _lastTrack;
  bool _reverse = false;
  bool _pendingReverse = false;

  void _previous(MediaPlayerService service) {
    _pendingReverse = true;
    unawaited(service.previous());
  }

  void _playPause(MediaPlayerService service) {
    unawaited(service.playPause());
  }

  void _next(MediaPlayerService service) {
    _pendingReverse = false;
    unawaited(service.next());
  }

  @override
  Widget build(BuildContext context) {
    if (!widget.active) {
      return const SizedBox.shrink();
    }
    final playback =
        ref.watch(mediaPlaybackProvider).value ??
        MprisPlaybackState.unavailable();
    final service = ref.read(mediaPlayerServiceProvider);
    final hasMedia = playback.available;
    final track = mediaTileTrack(playback);
    if (track != _lastTrack) {
      _reverse = _pendingReverse;
      _pendingReverse = false;
      _lastTrack = track;
    }

    final theme = ShellTheme.of(context);
    final colors = context.shellColors;
    final l10n = context.l10n;
    final glass = theme.transparencyMode == ShellTransparencyMode.glass;
    final radius = theme.scaledRadius(20);
    final visualScale = ShadeReferenceGeometry.inverseScaleOf(context);
    final duration = MediaQuery.disableAnimationsOf(context)
        ? Duration.zero
        : _trackTransition;

    final title = playback.title.isNotEmpty
        ? playback.title
        : (playback.identity.isNotEmpty
              ? playback.identity
              : l10n.mediaNowPlaying);
    final subtitle = playback.artistLabel.isNotEmpty
        ? playback.artistLabel
        : playback.album;

    final prevEnabled = hasMedia && playback.canGoPrevious;
    final playEnabled =
        hasMedia && (playback.playing ? playback.canPause : playback.canPlay);
    final nextEnabled = hasMedia && playback.canGoNext;

    return Semantics(
      container: true,
      explicitChildNodes: true,
      label: hasMedia
          ? (subtitle.isEmpty ? title : '$title, $subtitle')
          : 'Silence...',
      child: RepaintBoundary(
        child: ShellBackdropBlur(
          grouped: BackdropGroup.of(context) != null,
          blur: glass && theme.effectivePanelOpacity < 1,
          borderRadius: BorderRadius.circular(radius),
          clipUnfiltered: false,
          child: ClipRRect(
            borderRadius: BorderRadius.circular(radius),
            child: DecoratedBox(
              decoration: BoxDecoration(
                color: theme.cardColor(colors.tileOff),
                borderRadius: BorderRadius.circular(radius),
                border: glass
                    ? null
                    : Border.all(color: colors.hairlineSoft, width: 1),
              ),
              child: Stack(
                fit: StackFit.expand,
                children: [
                  if (hasMedia)
                    ClipRect(
                      child: _MediaTileBackdrop(
                        track: track,
                        reverse: _reverse,
                        image: _coverProvider(
                          ref,
                          playback.artUrl,
                          (180 * MediaQuery.devicePixelRatioOf(context)).ceil(),
                        ),
                        duration: duration,
                        visualScale: visualScale,
                      ),
                    ),
                  Padding(
                    padding: const EdgeInsets.fromLTRB(12, 11, 12, 10),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        Expanded(
                          child: AnimatedSwitcher(
                            duration: duration,
                            switchInCurve: Curves.easeOutCubic,
                            switchOutCurve: Curves.easeInCubic,
                            child: hasMedia
                                ? Align(
                                    key: ValueKey(track),
                                    alignment: Alignment.topLeft,
                                    child: Column(
                                      mainAxisSize: MainAxisSize.min,
                                      crossAxisAlignment:
                                          CrossAxisAlignment.start,
                                      children: [
                                        Text(
                                          title,
                                          maxLines: 1,
                                          overflow: TextOverflow.ellipsis,
                                          style: TextStyle(
                                            color: const Color(0xFFFFFFFF),
                                            fontSize: 13,
                                            height: 1.15,
                                            fontWeight: FontWeight.w600,
                                            letterSpacing: -0.1,
                                            decoration: TextDecoration.none,
                                            shadows: const [
                                              Shadow(
                                                color: Color(0x70000000),
                                                blurRadius: 6,
                                                offset: Offset(0, 1),
                                              ),
                                            ],
                                          ),
                                        ),
                                        if (subtitle.isNotEmpty) ...[
                                          const SizedBox(height: 2),
                                          Text(
                                            subtitle,
                                            maxLines: 1,
                                            overflow: TextOverflow.ellipsis,
                                            style: TextStyle(
                                              color: const Color(0xCCFFFFFF),
                                              fontSize: 10.5,
                                              height: 1.15,
                                              fontWeight: FontWeight.w400,
                                              decoration: TextDecoration.none,
                                              shadows: const [
                                                Shadow(
                                                  color: Color(0x66000000),
                                                  blurRadius: 4,
                                                  offset: Offset(0, 1),
                                                ),
                                              ],
                                            ),
                                          ),
                                        ],
                                      ],
                                    ),
                                  )
                                : Center(
                                    key: const ValueKey<String>('meta-silence'),
                                    child: Column(
                                      mainAxisSize: MainAxisSize.min,
                                      children: [
                                        Icon(
                                          Icons.music_note_rounded,
                                          size: 20 * visualScale,
                                          color: colors.textTertiary.withValues(
                                            alpha: 0.55,
                                          ),
                                        ),
                                        const SizedBox(height: 5),
                                        Text(
                                          'Silence...',
                                          maxLines: 1,
                                          overflow: TextOverflow.ellipsis,
                                          style: TextStyle(
                                            color: colors.textSecondary
                                                .withValues(alpha: 0.85),
                                            fontSize: 13,
                                            height: 1.1,
                                            fontWeight: FontWeight.w400,
                                            fontStyle: FontStyle.italic,
                                            letterSpacing: 0.4,
                                            decoration: TextDecoration.none,
                                          ),
                                        ),
                                      ],
                                    ),
                                  ),
                          ),
                        ),
                        Row(
                          mainAxisAlignment: MainAxisAlignment.spaceBetween,
                          children: [
                            _MediaTransportButton(
                              label: l10n.mediaPrevious,
                              icon: Icons.skip_previous_rounded,
                              enabled: prevEnabled,
                              overArtwork: hasMedia,
                              visualScale: visualScale,
                              onTap: prevEnabled
                                  ? () => _previous(service)
                                  : null,
                            ),
                            _MediaTransportButton(
                              label: playback.playing
                                  ? l10n.mediaPause
                                  : l10n.mediaPlay,
                              icon: playback.playing
                                  ? Icons.pause_rounded
                                  : Icons.play_arrow_rounded,
                              enabled: playEnabled,
                              overArtwork: hasMedia,
                              prominent: true,
                              visualScale: visualScale,
                              onTap: playEnabled
                                  ? () => _playPause(service)
                                  : null,
                            ),
                            _MediaTransportButton(
                              label: l10n.mediaNext,
                              icon: Icons.skip_next_rounded,
                              enabled: nextEnabled,
                              overArtwork: hasMedia,
                              visualScale: visualScale,
                              onTap: nextEnabled ? () => _next(service) : null,
                            ),
                          ],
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
  }
}

ResizeImage? _coverProvider(WidgetRef ref, String url, int pixels) {
  final uri = Uri.tryParse(url);
  final ImageProvider image;
  if (uri?.scheme == 'file') {
    final String path;
    try {
      path = uri!.toFilePath();
    } on UnsupportedError {
      return null;
    }
    final bytes = ref.watch(notificationStaticImageProvider(path)).value;
    if (bytes == null) return null;
    image = MemoryImage(bytes);
  } else if (uri?.scheme == 'http' || uri?.scheme == 'https') {
    image = NetworkImage(url);
  } else {
    return null;
  }
  return ResizeImage(image, width: pixels);
}

class _MediaTileBackdrop extends StatefulWidget {
  const _MediaTileBackdrop({
    required this.track,
    required this.reverse,
    required this.image,
    required this.duration,
    required this.visualScale,
  });

  final MediaTileTrack track;
  final bool reverse;
  final ResizeImage? image;
  final Duration duration;
  final double visualScale;

  @override
  State<_MediaTileBackdrop> createState() => _MediaTileBackdropState();
}

class _MediaTileBackdropState extends State<_MediaTileBackdrop>
    with SingleTickerProviderStateMixin {
  late final _artwork = MediaTileArtwork<ResizeImage>(_show);
  late final _controller = AnimationController(vsync: this, value: 1);
  late final _progress = _controller.drive(
    CurveTween(curve: Curves.easeOutCubic),
  );
  ResizeImage? _from;
  ResizeImage? _to;
  int _direction = 0;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _update();
  }

  @override
  void didUpdateWidget(_MediaTileBackdrop oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.track != widget.track || oldWidget.image != widget.image) {
      _update();
    }
  }

  void _update() {
    final image = widget.image;
    unawaited(
      _artwork.update(widget.track, widget.reverse, () async {
        if (image == null) return null;
        // The same JPEG can arrive under a new filename on every metadata
        // update. Reuse its decoded image even during the slide.
        final current = _to;
        if (current != null && current.width == image.width) {
          final old = current.imageProvider;
          final next = image.imageProvider;
          if (old is MemoryImage &&
              next is MemoryImage &&
              listEquals(old.bytes, next.bytes)) {
            return current;
          }
        }
        var failed = false;
        await precacheImage(image, context, onError: (_, _) => failed = true);
        return failed ? null : image;
      }),
    );
  }

  Future<void> _show(ResizeImage? from, ResizeImage? to, int direction) async {
    setState(() {
      _from = from;
      _to = to;
      _direction = direction;
    });
    _controller.duration = widget.duration;
    await _controller.forward(from: 0);
    setState(() => _from = null);
  }

  @override
  void dispose() {
    _artwork.dispose();
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final accent = ShellTheme.of(context).accent;
    final fallback = DecoratedBox(
      decoration: BoxDecoration(
        gradient: LinearGradient(
          begin: Alignment.topLeft,
          end: Alignment.bottomRight,
          colors: [accent.withValues(alpha: 0.38), const Color(0xFF141821)],
        ),
      ),
      child: Center(
        child: Icon(
          Icons.music_note_rounded,
          color: const Color(0x40FFFFFF),
          size: 42 * widget.visualScale,
        ),
      ),
    );

    Widget cover(ImageProvider? image) => image == null
        ? fallback
        : Image(
            image: image,
            fit: BoxFit.cover,
            filterQuality: FilterQuality.medium,
            errorBuilder: (_, _, _) => fallback,
          );

    // Drive both edges with the same curve. A refreshed image for the
    // displayed song fades in place without replaying the transport action.
    final offset = Offset(_direction.toDouble(), 0);
    return Stack(
      fit: StackFit.expand,
      children: [
        if (!_controller.isCompleted)
          SlideTransition(
            key: ValueKey(_from),
            position: Tween(
              begin: Offset.zero,
              end: -offset,
            ).animate(_progress),
            child: cover(_from),
          ),
        SlideTransition(
          key: ValueKey(_to),
          position: Tween(begin: offset, end: Offset.zero).animate(_progress),
          child: _direction == 0
              ? FadeTransition(opacity: _progress, child: cover(_to))
              : cover(_to),
        ),
        const DecoratedBox(
          decoration: BoxDecoration(
            gradient: LinearGradient(
              begin: Alignment.topCenter,
              end: Alignment.bottomCenter,
              stops: [0.0, 0.42, 1.0],
              colors: [Color(0x5A000000), Color(0x2A000000), Color(0xCC000000)],
            ),
          ),
        ),
      ],
    );
  }
}

class _MediaTransportButton extends StatefulWidget {
  const _MediaTransportButton({
    required this.label,
    required this.icon,
    required this.enabled,
    required this.overArtwork,
    required this.visualScale,
    this.prominent = false,
    this.onTap,
  });

  final String label;
  final IconData icon;
  final bool enabled;
  final bool overArtwork;
  final double visualScale;
  final bool prominent;
  final VoidCallback? onTap;

  @override
  State<_MediaTransportButton> createState() => _MediaTransportButtonState();
}

class _MediaTransportButtonState extends State<_MediaTransportButton> {
  bool _pressed = false;

  @override
  Widget build(BuildContext context) {
    final colors = context.shellColors;
    final size = widget.prominent ? 34.0 : 28.0;
    final iconSize = (widget.prominent ? 21.0 : 19.0) * widget.visualScale;

    final Color iconColor;
    if (!widget.enabled) {
      iconColor = widget.overArtwork
          ? const Color(0x52FFFFFF)
          : colors.glyphInactive.withValues(alpha: 0.45);
    } else if (widget.overArtwork) {
      iconColor = const Color(0xFFFFFFFF);
    } else {
      iconColor = colors.panelText;
    }

    final Color? fillColor;
    final Border? border;
    if (widget.prominent) {
      if (widget.enabled && widget.overArtwork) {
        fillColor = const Color(0x38FFFFFF);
        border = Border.all(color: const Color(0x4AFFFFFF), width: 1);
      } else if (widget.enabled) {
        fillColor = ShellTheme.of(context).accent;
        border = null;
      } else {
        fillColor = widget.overArtwork
            ? const Color(0x18FFFFFF)
            : colors.panelText.withValues(alpha: 0.08);
        border = Border.all(
          color: widget.overArtwork
              ? const Color(0x24FFFFFF)
              : colors.hairlineSoft.withValues(alpha: 0.5),
          width: 1,
        );
      }
    } else {
      fillColor = null;
      border = null;
    }

    return Semantics(
      button: true,
      enabled: widget.enabled,
      label: widget.label,
      child: GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTapDown: widget.enabled
            ? (_) => setState(() => _pressed = true)
            : null,
        onTapUp: widget.enabled
            ? (_) => setState(() => _pressed = false)
            : null,
        onTapCancel: widget.enabled
            ? () => setState(() => _pressed = false)
            : null,
        onTap: widget.onTap,
        child: AnimatedScale(
          scale: _pressed ? 0.88 : 1.0,
          duration: const Duration(milliseconds: 110),
          curve: Curves.easeOutCubic,
          child: SizedBox.square(
            dimension: size,
            child: DecoratedBox(
              decoration: BoxDecoration(
                color: fillColor,
                shape: BoxShape.circle,
                border: border,
              ),
              child: Center(
                child: Icon(widget.icon, color: iconColor, size: iconSize),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
