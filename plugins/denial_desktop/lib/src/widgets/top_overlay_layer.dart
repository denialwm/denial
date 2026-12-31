part of 'notification_banner.dart';

/// Holds what a theme engine draws at the top of a phone's screen in place of
/// the notification banner ([ShellPieces.topOverlay]). It lies over the status
/// bar and takes touches there. Empty without one.
class TopOverlayLayer extends ConsumerWidget {
  const TopOverlayLayer({super.key, this.ignoring = false});

  final bool ignoring;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    if (!ShellPieceSlot.drawn(ref, ShellPieces.topOverlay) ||
        !showsTransientOverlay(context, ref)) {
      return const SizedBox.shrink();
    }
    // The shade comes down over it.
    final shade = ref.watch(
      referenceShellProvider.select((state) => state.quickSettingsEngaged),
    );
    return AnimatedOpacity(
      opacity: shade ? 0 : 1,
      duration: Motion.scaled(const Duration(milliseconds: 140)),
      child: TickerMode(
        enabled: !shade,
        child: ShellInputScope(
          enabled: !shade && !ignoring,
          child: IgnorePointer(
            ignoring: shade || ignoring,
            child: const BurnInShift(child: _TopOverlay()),
          ),
        ),
      ),
    );
  }
}

class _TopOverlay extends ConsumerWidget {
  const _TopOverlay();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final (:notification, :previewMode, :locked) = _watchMobileBanner(ref);
    final timeout = ref.read(_bannerTimeoutProvider)..show(notification);
    final statusBarShown = ref.watch(
      referenceShellProvider.select((state) => !state.statusBarTucked),
    );
    final playback = ref.watch(mediaPlaybackProvider).value;
    final row = statusBarRow(context, ref);
    return ValueListenableBuilder<StatusBarReach>(
      valueListenable: ref.watch(statusBarReachProvider),
      builder: (context, reach, _) => ShellPieceSlot(
        piece: ShellPieces.topOverlay,
        facts: TopOverlayFacts(
          statusBar: statusBarLine(context, row),
          room: statusBarRoom(context, row, reach),
          statusBarShown: statusBarShown,
          takeRoom: ref.watch(statusBarTakenProvider).take,
          openNotification: (id) => openNotification(ref, id),
          banner: notification == null || locked
              ? null
              : TopBanner(
                  notification: notification,
                  hide: () => ref
                      .read(desktopNotificationsProvider.notifier)
                      .hideBanner(notification.id),
                  card: BareMobileCards(
                    child: _MobileBannerCard(
                      key: ValueKey(notification.id),
                      notification: notification,
                      timeout: timeout,
                      previewMode: previewMode,
                      interactive: true,
                    ),
                  ),
                ),
          player: playback == null || !playback.available
              ? null
              : TopPlayer(
                  playback: playback,
                  card: BareMobileCards(
                    child: MobileMediaCard(
                      playback: playback,
                      onOpen: (from) => openMediaPlayer(ref, from: from),
                    ),
                  ),
                  cover: (size) => _MediaCardArtwork(
                    key: ValueKey(playback.serviceName),
                    artUrl: playback.artUrl,
                    size: size,
                    radius: 0,
                  ),
                ),
        ),
        original: const _MobileBanner(),
      ),
    );
  }
}
