import 'dart:async' show unawaited;

import 'package:denial_flutter_sdk/effects.dart';
import 'package:denial_flutter_sdk/glass_configuration.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:flutter/material.dart' show Icons;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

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

  /// Slide direction for incoming track artwork: `1` slides old out left and
  /// new in from right (next / natural advance); `-1` slides the reverse.
  int _slideDirection = 1;
  String _lastTrackKey = '';
  bool _pendingReverse = false;

  void _previous(MediaPlayerService service) {
    _pendingReverse = true;
    _slideDirection = -1;
    unawaited(service.previous());
  }

  void _playPause(MediaPlayerService service) {
    unawaited(service.playPause());
  }

  void _next(MediaPlayerService service) {
    _pendingReverse = false;
    _slideDirection = 1;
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
    final trackKey = hasMedia
        ? '${playback.serviceName}|${playback.trackId}|${playback.title}|${playback.artUrl}'
        : 'silence';
    if (_lastTrackKey.isNotEmpty && trackKey != _lastTrackKey) {
      if (_pendingReverse) {
        _slideDirection = -1;
        _pendingReverse = false;
      } else {
        _slideDirection = 1;
      }
    }
    _lastTrackKey = trackKey;

    final theme = ShellTheme.of(context);
    final colors = context.shellColors;
    final l10n = context.l10n;
    final glass = theme.transparencyMode == ShellTransparencyMode.glass;
    final radius = theme.scaledRadius(20);
    final visualScale = ShadeReferenceGeometry.inverseScaleOf(context);
    final duration = MediaQuery.disableAnimationsOf(context)
        ? Duration.zero
        : _trackTransition;
    final direction = _slideDirection.toDouble();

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
                  Positioned.fill(
                    child: ClipRect(
                      child: AnimatedSwitcher(
                        duration: duration,
                        layoutBuilder: (currentChild, previousChildren) =>
                            Stack(
                              fit: StackFit.expand,
                              children: [...previousChildren, ?currentChild],
                            ),
                        transitionBuilder: (child, animation) {
                          final incoming =
                              child.key == ValueKey<String>(trackKey);
                          final curved = CurvedAnimation(
                            parent: animation,
                            curve: Curves.easeOutCubic,
                            reverseCurve: Curves.easeInOutCubic,
                          );
                          final offset = incoming
                              ? Tween<Offset>(
                                  begin: Offset(direction, 0),
                                  end: Offset.zero,
                                ).animate(curved)
                              : Tween<Offset>(
                                  begin: Offset(-direction, 0),
                                  end: Offset.zero,
                                ).animate(curved);
                          final opacity = incoming
                              ? Tween<double>(
                                  begin: 0.35,
                                  end: 1.0,
                                ).animate(curved)
                              : Tween<double>(
                                  begin: 0.25,
                                  end: 1.0,
                                ).animate(curved);
                          return SlideTransition(
                            position: offset,
                            child: FadeTransition(
                              opacity: opacity,
                              child: child,
                            ),
                          );
                        },
                        child: hasMedia
                            ? _MediaTileBackdrop(
                                key: ValueKey<String>(trackKey),
                                artUrl: playback.artUrl,
                                visualScale: visualScale,
                              )
                            : const SizedBox.expand(
                                key: ValueKey<String>('silence'),
                              ),
                      ),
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
                                    key: ValueKey<String>('meta-$trackKey'),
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

class _MediaTileBackdrop extends ConsumerWidget {
  const _MediaTileBackdrop({
    super.key,
    required this.artUrl,
    required this.visualScale,
  });

  final String artUrl;
  final double visualScale;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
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
          size: 42 * visualScale,
        ),
      ),
    );

    final pixels = (180 * MediaQuery.devicePixelRatioOf(context)).ceil();
    final uri = Uri.tryParse(artUrl);
    Widget art = fallback;
    if (uri?.scheme == 'file') {
      String? path;
      try {
        path = uri!.toFilePath();
      } on UnsupportedError {
        path = null;
      }
      final bytes = path == null
          ? null
          : ref.watch(notificationStaticImageProvider(path)).value;
      if (bytes != null) {
        art = Image.memory(
          bytes,
          fit: BoxFit.cover,
          filterQuality: FilterQuality.medium,
          cacheWidth: pixels,
          gaplessPlayback: true,
          errorBuilder: (_, _, _) => fallback,
        );
      }
    } else if (uri?.scheme == 'http' || uri?.scheme == 'https') {
      art = Image.network(
        artUrl,
        fit: BoxFit.cover,
        filterQuality: FilterQuality.medium,
        cacheWidth: pixels,
        gaplessPlayback: true,
        errorBuilder: (_, _, _) => fallback,
      );
    }

    return Stack(
      fit: StackFit.expand,
      children: [
        art,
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
