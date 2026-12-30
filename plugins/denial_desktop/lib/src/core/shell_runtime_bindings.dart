import 'package:denial_desktop/src/state/notification_groups.dart';
import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/widgets/notification_artwork_preloader.dart';
import 'package:denial_desktop/src/widgets/notification_open.dart';
import 'package:denial_desktop/src/state/phone_desk.dart';
import 'package:denial_desktop/src/state/reference_shell_profile.dart';
import 'package:denial_desktop/src/widgets/session/mobile_power_menu.dart';
import 'package:denial_desktop/src/widgets/session/power_session_surface.dart';

import 'dart:async';

import 'package:flutter/foundation.dart' show listEquals;

import 'package:denial_flutter_sdk/input.dart'
    show shellClientPointerPressesProvider;
import 'package:denial_flutter_sdk/platform.dart'
    show DenialShellAction, DenialShellActionEvent;
import 'package:denial_flutter_sdk/popups.dart';
import 'package:denial_flutter_sdk/surfaces.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/wallpaper.dart';

typedef DenialPairingSurfaceBuilder = Widget Function(
  BuildContext context,
  VoidCallback close,
);
typedef DenialShellEffect = void Function(WidgetRef ref);

/// Owns process-lifetime synchronization independently of feature UI.
class ShellRuntimeBindings extends ConsumerStatefulWidget {
  const ShellRuntimeBindings({
    super.key,
    required this.child,
    this.pairingSurfaceBuilder,
    this.onLocked,
    this.workAreas = const [],
    this.mobilePresentation = false,
    this.deskBeside = false,
  });

  final Widget child;
  final DenialPairingSurfaceBuilder? pairingSurfaceBuilder;
  final DenialShellEffect? onLocked;

  /// Every plugin's reservation. The first that reserves is the system bar's
  /// slot; the others reserve beside it.
  final List<ShellWorkArea> workAreas;
  final bool mobilePresentation;

  /// A monitor runs the desktop shell beside the phone: its windows keep
  /// desktop padding and it locks after its own idle timeout.
  final bool deskBeside;

  @override
  ConsumerState<ShellRuntimeBindings> createState() =>
      _ShellRuntimeBindingsState();
}

class _ShellRuntimeBindingsState extends ConsumerState<ShellRuntimeBindings> {
  StreamSubscription<void>? _powerMenuRequests;
  StreamSubscription<DenialShellActionEvent>? _shellActions;
  StreamSubscription<bool>? _ambientDisplay;
  late final AppLifecycleListener _lifecycle;
  late final _notificationArtwork = NotificationArtworkPreloader(ref);

  @override
  void didUpdateWidget(ShellRuntimeBindings oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!listEquals(oldWidget.workAreas, widget.workAreas) ||
        oldWidget.mobilePresentation != widget.mobilePresentation ||
        oldWidget.deskBeside != widget.deskBeside) {
      _scheduleLayoutSync(ref.read(shellSettingsProvider).layout);
    }
    if (oldWidget.mobilePresentation != widget.mobilePresentation ||
        oldWidget.deskBeside != widget.deskBeside) {
      _schedulePowerSync(ref.read(shellSettingsProvider).power);
    }
  }

  @override
  void initState() {
    super.initState();
    ref.listenManual(
      shellSettingsProvider.select((settings) => settings.layout),
      (_, layout) => _scheduleLayoutSync(layout),
      fireImmediately: true,
    );
    ref.listenManual(
      shellSettingsProvider.select(
        (settings) => settings.appearance.shellScales,
      ),
      (_, _) => _scheduleLayoutSync(ref.read(shellSettingsProvider).layout),
    );
    ref.listenManual(
      shellSettingsProvider.select((settings) => settings.power),
      (_, power) => _schedulePowerSync(power),
      fireImmediately: true,
    );
    // Unplugging switches to the battery timeouts at once.
    ref.listenManual(
      powerSourceProvider,
      (_, _) => _schedulePowerSync(ref.read(shellSettingsProvider).power),
    );
    ref.listenManual(
      shellAccentProvider,
      (_, accent) => _scheduleAccentSync(accent),
      fireImmediately: true,
    );
    // deniald asks for the power menu when the power button is held. The
    // lock screen keeps its own face.
    _powerMenuRequests = ref
        .read(denialBridgeProvider)
        .powerMenuRequests
        .listen((_) {
          if (!mounted || ref.read(referenceShellProvider).lockLayerVisible) {
            return;
          }
          if (ref.read(effectiveShellPresentationProvider) ==
              ReferenceShellProfile.mobile) {
            showMobilePowerMenu(ref);
          } else {
            showPowerSessionSurface(ref);
          }
        });
    _shellActions = ref.read(denialBridgeProvider).shellActions.listen((event) {
      if (!mounted) {
        return;
      }
      if (event.action == DenialShellAction.clientPointerPressed) {
        ref.read(shellClientPointerPressesProvider.notifier).notePress();
      }
    });
    _lifecycle = AppLifecycleListener(onStateChange: (_) => _syncScreen());
    _ambientDisplay = ref
        .read(denialBridgeProvider)
        .ambientDisplay
        .listen((_) => _syncScreen());
    // A phone can start locked. Not while the tree is being built.
    scheduleMicrotask(_syncScreen);
  }

  /// deniald reports Flutter's `hidden` while every output is off. The
  /// always-on picture counts as dark too: it lights the panel for a frame
  /// each minute. A lit desk beside the phone does not go dark with it.
  void _syncScreen() {
    if (!mounted) return;
    final hidden =
        WidgetsBinding.instance.lifecycleState == AppLifecycleState.hidden;
    final ambient = ref.read(denialBridgeProvider).ambientDisplayActive;
    if (hidden || ambient) {
      // Locking closes the keyboard, but the screen may have been locked
      // already, or stay unlocked.
      ref.read(referenceShellProvider.notifier).dismissEdgePanel();
    }
    final alwaysOn = ambient && !widget.deskBeside;
    final dark = widget.mobilePresentation && (hidden || alwaysOn);
    _notificationArtwork.follow(dark: dark);
    ref
        .read(desktopNotificationsProvider.notifier)
        .followScreen(
          dark: dark,
          locked:
              widget.mobilePresentation &&
              ref.read(referenceShellProvider).lockLayerVisible,
        );
  }

  @override
  void dispose() {
    unawaited(_powerMenuRequests?.cancel());
    unawaited(_shellActions?.cancel());
    unawaited(_ambientDisplay?.cancel());
    _lifecycle.dispose();
    _notificationArtwork.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    // These providers own process-lifetime integrations. Keeping the eager
    // subscriptions here makes that runtime contract explicit.
    ref.watch(referenceShellProvider.select((_) => null));
    ref.watch(desktopNotificationsProvider.select((_) => null));
    ref.listen<bool>(
      referenceShellProvider.select((state) => state.lockLayerVisible),
      (_, lockLayerVisible) {
        _syncScreen();
        if (!lockLayerVisible) {
          openLockNotification(ref);
          return;
        }
        ref.read(lockNotificationOpenProvider.notifier).clear();
        ref.read(shellPopupControllerProvider.notifier).dismissAllImmediately();
        widget.onLocked?.call(ref);
      },
    );
    ref.listen<int?>(
      bluetoothProvider.select((state) => state.pairingRequest?.id),
      (_, requestId) => _presentPairingRequest(requestId),
    );
    ref.listen<String>(
      shellSettingsProvider.select(
        (settings) => settings.appearance.cursorThemeId,
      ),
      (previous, next) {
        if (previous != next) {
          unawaited(ref.read(cursorThemeCatalogProvider.notifier).refresh());
        }
      },
    );
    return widget.child;
  }

  void _presentPairingRequest(int? requestId) {
    if (requestId == null) {
      return;
    }
    final bluetooth = ref.read(bluetoothProvider.notifier);
    if (ref.read(referenceShellProvider).lockLayerVisible) {
      bluetooth.respondToPairing(accepted: false);
      return;
    }
    final builder = widget.pairingSurfaceBuilder;
    if (builder == null) {
      // A custom shell that omits pairing UI must fail closed.
      bluetooth.respondToPairing(accepted: false);
      return;
    }
    ref
        .read(shellPopupControllerProvider.notifier)
        .show(
          keyName: 'bluetooth-details',
          debugLabel: 'Bluetooth pairing',
          builder: (context, handle) => builder(context, handle.close),
        );
  }

  void _scheduleLayoutSync(ShellLayoutSettings layout) {
    scheduleMicrotask(() {
      if (!mounted) {
        return;
      }
      final reservations = [
        for (final workArea in widget.workAreas) ?workArea.reserve(layout),
      ];
      final reservation = reservations.firstOrNull;
      ref
          .read(displayLayoutProvider.notifier)
          .applyShellConfiguration(
            side: reservation?.edge ?? PanelEdge.hidden,
            outputNames: reservation?.outputNames ?? const [],
            systemBarThickness: reservation?.thickness ?? 0,
            reservations: [
              for (final other in reservations.skip(1))
                (
                  side: other.edge,
                  thickness: other.thickness,
                  outputNames: other.outputNames,
                ),
            ],
            maximizePadding: widget.mobilePresentation && !widget.deskBeside
                ? 0
                : layout.maximizePadding,
            shellScales: ref.read(shellSettingsProvider).appearance.shellScales,
            desktopPanels: !widget.mobilePresentation,
          );
    });
  }

  void _schedulePowerSync(ShellPowerSettings power) {
    scheduleMicrotask(() {
      if (!mounted) {
        return;
      }
      final source = ref.read(powerSourceProvider);
      final idle = power.idleTimeouts(
        onBattery: source.hasBattery && source.onBattery,
      );
      ref
          .read(denialBridgeProvider)
          .setIdlePolicy(
            powerButtonAction: power.powerButtonAction,
            powerButtonLongPressAction: power.powerButtonLongPressAction,
            // A phone locks a set time after its screen goes dark, or never.
            // Beside a desk, the desk's idle timeout locks both screens.
            lockEnabled:
                power.idleLockEnabled &&
                (!widget.mobilePresentation || widget.deskBeside),
            lockTimeout: Duration(seconds: idle.lockTimeoutSeconds),
            dpmsEnabled: idle.dpmsEnabled,
            dpmsTimeout: Duration(seconds: idle.dpmsTimeoutSeconds),
            suspendEnabled: idle.suspendEnabled,
            suspendTimeout: Duration(seconds: idle.suspendTimeoutSeconds),
            suspendMode: power.suspendMode,
            idleSleep: power.idleSleep,
            lockAfterScreenOff:
                power.idleLockEnabled && widget.mobilePresentation
                ? Duration(seconds: power.screenOffLockDelaySeconds)
                : null,
          );
    });
  }

  void _scheduleAccentSync(WallpaperAccent accent) {
    // Keep the cached portal accent authoritative while wallpaper decoding is
    // still in flight; publishing the fallback would flash the wrong accent.
    if (!accent.isResolved) {
      return;
    }
    scheduleMicrotask(() {
      if (mounted) {
        ref
            .read(denialBridgeProvider)
            .publishThemeAccent(accent.color.toARGB32());
        unawaited(ref.read(wallpaperAccentStoreProvider).write(accent.choices));
      }
    });
  }
}
