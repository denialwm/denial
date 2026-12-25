import 'package:denial_desktop/src/state/mobile_split_state.dart';
import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_presentation.dart';

import 'package:denial_flutter_sdk/models.dart'
    show DenialSplitDivider, DenialWindow;
import 'package:denial_flutter_sdk/rendering.dart' show FrostedBackdrop;
import 'package:denial_flutter_sdk/settings.dart' show shellSettingsProvider;
import 'package:denial_flutter_sdk/system_services.dart'
    show hapticsServiceProvider;

import '../../launcher/home_grid_geometry.dart' show homeIconSizeProvider;
import '../../widgets/overview/app_deck_layer.dart';
import '../../widgets/shade/shade_progress.dart';

import 'package:flutter/foundation.dart' show ValueListenable, listEquals;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'mobile_primary_window_stage.dart';
import 'mobile_split_window_stage.dart';
import '../../state/app_presence.dart';
import '../../state/phone_desk.dart';

/// The app (or mobile split group) in front at rest. While the deck presents,
/// it draws the cards instead.
class MobilePrimaryWindowLayer extends ConsumerStatefulWidget {
  const MobilePrimaryWindowLayer({super.key});

  @override
  ConsumerState<MobilePrimaryWindowLayer> createState() =>
      _MobilePrimaryWindowLayerState();
}

class _MobilePrimaryWindowLayerState
    extends ConsumerState<MobilePrimaryWindowLayer> {
  bool _mountedOnce = false;
  bool _suppressNextMountAnimation = false;

  DenialWindow? _lookupWindow(int objectId) =>
      ref.read(referenceShellProvider).openAppWindowsByObjectId[objectId];

  late final AppPresence _presence;

  @override
  void initState() {
    super.initState();
    _presence = ref.read(appPresenceProvider);
  }

  void _reportArrival(double arrival) => _presence.arrival = arrival;

  @override
  Widget build(BuildContext context) {
    final visual = ref.watch(
      referenceShellProvider.select(
        (state) => _PrimaryWindowVisual(
          window: state.primaryWindow,
          behind: state.windowsBehindPrimary,
          homeActive: state.homeTransitionActive,
          launchActive: state.launchTransitionActive,
          splitGroupId: state.activeSplitGroupId,
          splitWindows: state.activeSplitWindows,
          splitDividers: state.activeSplitDividers,
          splitFullscreen: state.activeSplitFullscreenWindow,
          windowsOver: state.deckWindowsByApp,
          focusedRootObjectId: state.deckAppOf(state.foregroundObjectId),
        ),
      ),
    );
    final deck = ref.read(referenceShellProvider.notifier).deck;
    final window = visual.window;
    final topInset = ref.watch(mobilePresentationTopInsetProvider);
    final resizeApps = ref.watch(
      shellSettingsProvider.select((settings) => settings.osk.resizeApps),
    );
    // The shade's frosted glass hides the app completely once established.
    // Leaving the app in the scene would composite it, and everything above
    // it, for every frame the shade moves or the app draws behind it.
    final shadeOccludes = shadeFrostOccludes(context, ref);
    final inSplit = visual.splitWindows.length >= 2;
    return ValueListenableBuilder<bool>(
      valueListenable: deck.presenting,
      builder: (context, presenting, _) {
        final shellDriven =
            visual.launchActive || visual.homeActive || presenting || inSplit;
        if (window == null) {
          _suppressNextMountAnimation = shellDriven;
          _mountedOnce = true;
          return const SizedBox.shrink();
        }
        final hidden = presenting || visual.homeActive;
        final animateInitial =
            _mountedOnce && !_suppressNextMountAnimation && !hidden && !inSplit;
        _suppressNextMountAnimation = shellDriven;
        _mountedOnce = true;
        // An in-bundle app's widget tree can live in one place at a time.
        if (hidden &&
            (window.isLocalFlutter ||
                (inSplit &&
                    visual.splitWindows.any((tile) => tile.isLocalFlutter)))) {
          return const SizedBox.shrink();
        }
        return ValueListenableBuilder<bool>(
          valueListenable: ref.watch(shadeCoversProvider),
          builder: (context, shadeCovers, stage) => Positioned.fill(
            child: Offstage(
              offstage: shadeOccludes && shadeCovers,
              child: stage,
            ),
          ),
          child: Padding(
            padding: EdgeInsets.only(top: topInset),
            child: inSplit
                ? MobileSplitWindowStage(
                    groupId: visual.splitGroupId,
                    windows: visual.splitWindows,
                    dividers: visual.splitDividers,
                    windowsOver: visual.windowsOver,
                    focusedRootObjectId: visual.focusedRootObjectId,
                    fullscreenWindow: visual.splitFullscreen,
                    opacity: hidden ? 0.0 : 1.0,
                    resizeApps: resizeApps,
                  )
                : MobilePrimaryWindowStage(
                    currentWindow: window,
                    behind: visual.behind,
                    opacity: hidden ? 0.0 : 1.0,
                    resizeApps: resizeApps,
                    lookupWindow: _lookupWindow,
                    animateInitial: animateInitial,
                    onArrival: _reportArrival,
                  ),
          ),
        );
      },
    );
  }
}

class MobileAppDeckLayer extends ConsumerWidget {
  const MobileAppDeckLayer({
    super.key,
    this.backdrop,
    required this.onPresentationChanged,
    this.onProgressChanged,
  });

  /// The scene behind recents, frosted once for its translucent cards.
  final ValueListenable<FrostedBackdrop?>? backdrop;
  final ValueChanged<bool> onPresentationChanged;
  final ValueChanged<double>? onProgressChanged;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final recents = ref.watch(
      referenceShellProvider.select((state) => state.overviewVisible),
    );
    final locked = ref.watch(
      referenceShellProvider.select((state) => state.lockLayerVisible),
    );
    final controller = ref.read(referenceShellProvider.notifier);
    final haptics = ref.read(hapticsServiceProvider);
    final phoneDesk = ref.watch(phoneDeskProvider);
    final deskBeside = phoneDesk != null;
    final sceneOrigin = phoneDesk?.phoneRect.topLeft ?? Offset.zero;
    final deckState = ref.watch(
      referenceShellProvider.select(
        (state) => _DeckCards(
          cards: state.deckCards,
          windowsOver: state.deckWindowsByApp,
        ),
      ),
    );
    return AppDeckLayer(
      deck: controller.deck,
      // The phone's cards; beside a desk the desk's stay off the deck.
      cards: deckState.cards,
      windowsOver: deckState.windowsOver,
      sceneOrigin: sceneOrigin,
      homeIconSize: ref.watch(homeIconSizeProvider),
      recents: recents,
      showSystemStats: !locked,
      statsOccluded: ref.watch(shadeCoversProvider),
      // Real glass: apps in recents filter the live scene, as in front.
      backdrop:
          ref.watch(
            shellSettingsProvider.select(
              (settings) => settings.appearance.appsRealGlass,
            ),
          )
          ? null
          : backdrop,
      onPresentationChanged: onPresentationChanged,
      onProgressChanged: onProgressChanged,
      onCloseRecents: controller.closeOverview,
      onLeaveCard: controller.leaveCardFromRecents,
      onDismissCard: controller.dismissCardFromRecents,
      onOpenCard: controller.openCardFromRecents,
      onMoveWindowToDesk: deskBeside ? controller.moveToDesk : null,
      onBeginLiftFromSplit: controller.beginLiftFromSplit,
      onJoinSplit: (dragged, target, direction) =>
          controller.joinSplitGroup(dragged, target, direction: direction),
      onLeaveSplit: (window, insertIndex) =>
          controller.leaveSplitGroup(window, insertIndex: insertIndex),
      onReorderCard: controller.reorderDeckCard,
      onHoldPrewarm: haptics.prewarm,
      onHoldActivated: haptics.pulse,
      onDropTargetTick: haptics.tick,
      onSplitCreatedHaptic: haptics.heavyClick,
    );
  }
}

class _PrimaryWindowVisual {
  const _PrimaryWindowVisual({
    required this.window,
    required this.behind,
    required this.homeActive,
    required this.launchActive,
    required this.splitGroupId,
    required this.splitWindows,
    required this.splitDividers,
    required this.splitFullscreen,
    required this.windowsOver,
    required this.focusedRootObjectId,
  });

  final DenialWindow? window;
  final List<DenialWindow> behind;
  final bool homeActive;
  final bool launchActive;
  final int splitGroupId;
  final List<DenialWindow> splitWindows;
  final List<DenialSplitDivider> splitDividers;
  final DenialWindow? splitFullscreen;
  final Map<int, List<DenialWindow>> windowsOver;
  final int? focusedRootObjectId;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is _PrimaryWindowVisual &&
          other.window == window &&
          other.homeActive == homeActive &&
          other.launchActive == launchActive &&
          other.splitGroupId == splitGroupId &&
          other.splitFullscreen == splitFullscreen &&
          other.focusedRootObjectId == focusedRootObjectId &&
          listEquals(other.behind, behind) &&
          listEquals(other.splitWindows, splitWindows) &&
          listEquals(other.splitDividers, splitDividers) &&
          _sameWindowsOver(other.windowsOver, windowsOver);

  @override
  int get hashCode => Object.hash(
    window,
    homeActive,
    launchActive,
    splitGroupId,
    splitFullscreen,
    focusedRootObjectId,
    Object.hashAll(behind),
    Object.hashAll(splitWindows),
    Object.hashAll(splitDividers),
    windowsOver.length,
  );
}

class _DeckCards {
  const _DeckCards({required this.cards, required this.windowsOver});

  final List<MobileDeckCard> cards;
  final Map<int, List<DenialWindow>> windowsOver;

  @override
  bool operator ==(Object other) =>
      identical(this, other) ||
      other is _DeckCards &&
          listEquals(other.cards, cards) &&
          _sameWindowsOver(other.windowsOver, windowsOver);

  @override
  int get hashCode => Object.hash(Object.hashAll(cards), windowsOver.length);
}

bool _sameWindowsOver(
  Map<int, List<DenialWindow>> a,
  Map<int, List<DenialWindow>> b,
) {
  if (identical(a, b)) return true;
  if (a.length != b.length) return false;
  for (final entry in a.entries) {
    final other = b[entry.key];
    if (other == null || !listEquals(entry.value, other)) return false;
  }
  return true;
}
