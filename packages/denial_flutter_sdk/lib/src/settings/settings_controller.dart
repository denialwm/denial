import 'dart:async';
import 'dart:convert';

import 'package:denial_flutter_sdk/backdrop_blur_level.dart';
import 'package:denial_flutter_sdk/glass_configuration.dart';
import 'package:denial_flutter_sdk/tokens.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../config/startup_environment.dart';
import '../models/display_layout.dart';
import '../models/notification_policy.dart';
import '../models/power_button_action.dart';
import '../models/shell_popup_placement.dart';
import '../models/suspend_mode.dart';
import '../platform/denial_bridge.dart';
import '../platform/denial_bridge_provider.dart';
import '../state/desktop_window_close_effect.dart';
import '../theme/cursor_themes.dart';
import '../theme/motion.dart' show Motion;
import 'settings_store.dart';
import 'shell_settings.dart';

final settingsStoreProvider = Provider<SettingsStore>((ref) {
  return NativeSettingsStore(
    DenialSettingsDocumentTransport(ref.watch(denialBridgeProvider)),
  );
});

final shellSettingsProvider =
    NotifierProvider<ShellSettingsController, ShellSettings>(
      ShellSettingsController.new,
    );

enum ShellSettingsSyncPhase { loading, ready, failed }

class ShellSettingsSyncStatus {
  const ShellSettingsSyncStatus(this.phase);

  const ShellSettingsSyncStatus.loading()
    : phase = ShellSettingsSyncPhase.loading;

  const ShellSettingsSyncStatus.ready() : phase = ShellSettingsSyncPhase.ready;

  const ShellSettingsSyncStatus.failed()
    : phase = ShellSettingsSyncPhase.failed;

  final ShellSettingsSyncPhase phase;
}

final shellSettingsSyncStatusProvider =
    NotifierProvider<
      ShellSettingsSyncStatusController,
      ShellSettingsSyncStatus
    >(ShellSettingsSyncStatusController.new);

class ShellSettingsSyncStatusController
    extends Notifier<ShellSettingsSyncStatus> {
  @override
  ShellSettingsSyncStatus build() => const ShellSettingsSyncStatus.loading();

  void markLoading() => state = const ShellSettingsSyncStatus.loading();

  void markReady() => state = const ShellSettingsSyncStatus.ready();

  void markFailed() => state = const ShellSettingsSyncStatus.failed();
}

class ShellSettingsController extends Notifier<ShellSettings> {
  static const Duration _writeDebounce = Duration(milliseconds: 180);

  late SettingsStore _store;
  Timer? _writeTimer;
  StreamSubscription<DenialSettingsDocument>? _documentSubscription;
  SettingsDocumentUpdateSource? _documentUpdateSource;
  int _mutationSerial = 0;
  int _buildSerial = 0;
  int _nativeDocumentSerial = 0;
  var _hasAuthoritativeState = false;
  late ShellSettings _initialSettings;
  late ShellSettings _latestSettings;
  late Completer<void> _initialLoad;
  final Map<String, Object?> _pendingMutationPatch = <String, Object?>{};

  @override
  ShellSettings build() {
    _store = ref.watch(settingsStoreProvider);
    _writeTimer?.cancel();
    _writeTimer = null;
    unawaited(_documentSubscription?.cancel());
    _documentSubscription = null;
    _documentUpdateSource = _store is SettingsDocumentUpdateSource
        ? _store as SettingsDocumentUpdateSource
        : null;
    _mutationSerial = 0;
    _nativeDocumentSerial = 0;
    _hasAuthoritativeState = false;
    _pendingMutationPatch.clear();
    _initialLoad = Completer<void>();
    // Every scripted animation in the shell takes the user's speed from
    // Motion.
    listenSelf(
      (_, next) => Motion.useDurationScale(next.animations.durationScale),
    );
    final buildSerial = ++_buildSerial;
    final nativeDocumentSerial = _nativeDocumentSerial;
    ref.onDispose(() {
      final hadPendingWrite = _writeTimer != null;
      final pendingSettings = hadPendingWrite && _hasAuthoritativeState
          ? _latestSettings
          : null;
      _writeTimer?.cancel();
      _writeTimer = null;
      unawaited(_documentSubscription?.cancel());
      _documentSubscription = null;
      if (pendingSettings != null) {
        unawaited(_store.write(pendingSettings).catchError((Object _) {}));
      }
    });
    _initialSettings = ShellSettings(
      animations: ShellAnimationSettings(
        windowCloseEffect: DesktopWindowCloseEffect.fromEnvironment(
          ref.watch(startupEnvironmentProvider).values,
        ),
      ),
    );
    _latestSettings = _initialSettings;
    final updateSource = _documentUpdateSource;
    if (updateSource == null) {
      scheduleMicrotask(
        () => unawaited(_restore(buildSerial, nativeDocumentSerial)),
      );
    } else {
      scheduleMicrotask(() {
        if (ref.mounted && buildSerial == _buildSerial) {
          _subscribeToNativeDocuments(updateSource, buildSerial);
        }
      });
    }
    return _initialSettings;
  }

  void _applyNativeDocument(DenialSettingsDocument document) {
    try {
      final decoded = jsonDecode(document.json);
      if (decoded is Map<String, dynamic>) {
        _nativeDocumentSerial += 1;
        _acceptAuthoritativeState(ShellSettings.fromJson(decoded));
      }
    } on Object {
      // The compositor validates and owns this document. Retain the last
      // known-good state, but surface an unusable initial snapshot.
      _handleNativeDocumentFailure(_buildSerial);
    }
  }

  void _subscribeToNativeDocuments(
    SettingsDocumentUpdateSource source,
    int buildSerial,
  ) {
    _documentSubscription = source.settingsDocumentUpdates.listen(
      _applyNativeDocument,
      onError: (Object _, StackTrace _) {
        _handleNativeDocumentFailure(buildSerial);
      },
      onDone: () => _handleNativeDocumentFailure(buildSerial),
    );
  }

  void _handleNativeDocumentFailure(int buildSerial) {
    if (!ref.mounted || buildSerial != _buildSerial || _hasAuthoritativeState) {
      return;
    }
    ref.read(shellSettingsSyncStatusProvider.notifier).markFailed();
    if (!_initialLoad.isCompleted) {
      _initialLoad.complete();
    }
  }

  void setLocalePreference(ShellLocalePreference value) {
    _update(
      state.copyWith(localization: state.localization.copyWith(locale: value)),
    );
  }

  void setAccentSource(ShellAccentSource source) {
    _update(
      state.copyWith(
        appearance: state.appearance.copyWith(accentSource: source),
      ),
    );
  }

  void setColorSchemePreference(DesktopColorSchemePreference preference) {
    _update(
      state.copyWith(
        appearance: state.appearance.copyWith(
          colorSchemePreference: preference,
        ),
      ),
    );
  }

  void setCustomAccentColor(Color color) {
    _update(
      state.copyWith(
        appearance: state.appearance.copyWith(
          customAccentColor: color.withAlpha(0xff),
        ),
      ),
    );
  }

  /// Icons in a row on a phone's home screen, upright and on its side; 0
  /// picks them from the screen's width.
  void setHomeColumns({int? portrait, int? landscape}) {
    int? fitting(int? columns) => columns == null || columns == 0
        ? columns
        : columns
              .clamp(
                ShellAppearanceSettings.minHomeColumns,
                ShellAppearanceSettings.maxHomeColumns,
              )
              .toInt();
    _update(
      state.copyWith(
        appearance: state.appearance.copyWith(
          homeColumns: fitting(portrait),
          homeColumnsLandscape: fitting(landscape),
        ),
      ),
    );
  }

  void setHomeIconScale(double value) {
    _update(
      state.copyWith(
        appearance: state.appearance.copyWith(
          homeIconScale: value.clamp(
            ShellAppearanceSettings.minHomeIconScale,
            1.0,
          ),
        ),
      ),
    );
  }

  void setHomeLabelSize(double value) {
    _update(
      state.copyWith(
        appearance: state.appearance.copyWith(
          homeLabelSize: value.clamp(
            ShellAppearanceSettings.minHomeLabelSize,
            ShellAppearanceSettings.maxHomeLabelSize,
          ),
        ),
      ),
    );
  }

  void setFontFamily(String value) {
    final family = value.trim();
    if (family.length > maximumShellFontFamilyLength ||
        family.runes.any((rune) => rune < 0x20 || rune == 0x7f)) {
      return;
    }
    _updateAppearance(fontFamily: family);
  }

  void setPanelOpacity(double value) {
    _updateAppearance(
      panelOpacity: value.clamp(ShellOpacity.minimumPanel, 1).toDouble(),
    );
  }

  void setCardOpacity(double value) {
    _updateAppearance(
      cardOpacity: value.clamp(ShellOpacity.minimumCard, 1).toDouble(),
    );
  }

  void setTransparencyMode(ShellTransparencyMode value) {
    _updateAppearance(transparencyMode: value);
  }

  void setBackdropBlurLevel(ShellBackdropBlurLevel value) {
    _updateAppearance(backdropBlurLevel: value);
  }

  void setBackdropBlurOpacityThreshold(double value) {
    _updateAppearance(
      backdropBlurOpacityThreshold: value.clamp(0, 1).toDouble(),
    );
  }

  void setApplicationThemingEnabled(bool value) {
    _updateAppearance(applicationThemingEnabled: value);
  }

  void reapplyApplicationTheming() {
    if (state.appearance.applicationThemingEnabled) {
      // A settings commit asks the native worker to repeat application discovery.
      // The theme ID lets already-current application files remain untouched.
      unawaited(_writeSafely());
    }
  }

  void setGlassConfiguration(ShellGlassConfiguration value) {
    _updateAppearance(glass: value);
  }

  void setFocusedWindowBorderEnabled(bool value) {
    _updateAppearance(focusedWindowBorderEnabled: value);
  }

  void setFocusedWindowBorderWidth(double value) {
    _updateAppearance(
      focusedWindowBorderWidth: value.isFinite
          ? value
                .clamp(
                  ShellAppearanceSettings.minFocusedWindowBorderWidth,
                  ShellAppearanceSettings.maxFocusedWindowBorderWidth,
                )
                .toDouble()
          : ShellAppearanceSettings.defaultFocusedWindowBorderWidth,
    );
  }

  void setFocusedWindowOpacity(double value) {
    _updateAppearance(focusedWindowOpacity: value.clamp(0.35, 1).toDouble());
  }

  void setUnfocusedWindowOpacity(double value) {
    _updateAppearance(unfocusedWindowOpacity: value.clamp(0.2, 1).toDouble());
  }

  void setCursorSize(double value) {
    _updateAppearance(
      cursorSize: value
          .clamp(shellCursorMinimumSize, shellCursorMaximumSize)
          .toDouble(),
    );
  }

  void setCursorThemeId(String value) {
    final id = value.trim();
    if (id.isEmpty || id.length > 128 || id.contains('\u0000')) {
      return;
    }
    _updateAppearance(cursorThemeId: id);
  }

  void setAllowClientCursorSurfaces(bool value) {
    _updateAppearance(allowClientCursorSurfaces: value);
  }

  void setSystemBarPlacement({
    required SystemBarSide side,
    required Iterable<String> outputNames,
  }) {
    _update(
      state.copyWith(
        layout: state.layout.copyWith(
          systemBarSide: side,
          systemBarOutputNames: outputNames.toSet().toList(growable: false),
        ),
      ),
    );
  }

  void setInputDeck(InputDeckSettings value) {
    _update(
      state.copyWith(inputDeck: InputDeckSettings.fromJson(value.toJson())),
    );
  }

  void setDesktopWindowLayout(DesktopWindowLayout value) {
    _update(state.copyWith(layout: state.layout.copyWith(windowLayout: value)));
  }

  void setScrollingLayoutPreserveSwapSizes(bool value) {
    _update(
      state.copyWith(
        layout: state.layout.copyWith(scrollingLayoutPreserveSwapSizes: value),
      ),
    );
  }

  void setScrollingLayoutWheelSpeed(double value) {
    _update(
      state.copyWith(
        layout: state.layout.copyWith(
          scrollingLayoutWheelSpeed: value
              .clamp(
                scrollingLayoutWheelSpeedMinimum,
                scrollingLayoutWheelSpeedMaximum,
              )
              .toDouble(),
        ),
      ),
    );
  }

  void setScrollingLayoutWheelUpDirection(
    ScrollingLayoutWheelUpDirection value,
  ) {
    _update(
      state.copyWith(
        layout: state.layout.copyWith(scrollingLayoutWheelUpDirection: value),
      ),
    );
  }

  void setWorkspacesEnabled(bool value) {
    _update(
      state.copyWith(layout: state.layout.copyWith(workspacesEnabled: value)),
    );
  }

  void setWorkspaceCount(double value) {
    _update(
      state.copyWith(
        layout: state.layout.copyWith(
          workspaceCount: value.round().clamp(
            minimumWorkspaceCount,
            maximumWorkspaceCount,
          ),
        ),
      ),
    );
  }

  void setWorkspaceSwitchingOrientation(WorkspaceSwitchingOrientation value) {
    _update(
      state.copyWith(
        layout: state.layout.copyWith(workspaceSwitchingOrientation: value),
      ),
    );
  }

  void setSystemBarThickness(double value) {
    _update(
      state.copyWith(
        layout: state.layout.copyWith(
          systemBarThickness: value.clamp(24, 112).toDouble(),
        ),
      ),
    );
  }

  void setMaximizePadding(double value) {
    _update(
      state.copyWith(
        layout: state.layout.copyWith(
          maximizePadding: value.clamp(0, 64).toDouble(),
        ),
      ),
    );
  }

  void setMinimizedWindowPlacement(MinimizedWindowPlacement value) {
    _update(
      state.copyWith(
        layout: state.layout.copyWith(minimizedWindowPlacement: value),
      ),
    );
  }

  void setClipboardTrayEdge(ClipboardTrayEdge value) {
    _update(
      state.copyWith(layout: state.layout.copyWith(clipboardTrayEdge: value)),
    );
  }

  void setClipboardTrayExtent(double value) {
    _update(
      state.copyWith(
        layout: state.layout.copyWith(
          clipboardTrayExtent: value
              .clamp(clipboardTrayMinimumExtent, clipboardTrayMaximumExtent)
              .toDouble(),
        ),
      ),
    );
  }

  void setOverlayPlacement(
    ShellOverlaySurface surface,
    ShellPopupPlacement placement,
  ) {
    _update(
      state.copyWith(
        overlays: state.overlays.withPlacement(surface, placement),
      ),
    );
  }

  void setWindowCloseEffect(DesktopWindowCloseEffect value) {
    _update(
      state.copyWith(
        animations: state.animations.copyWith(windowCloseEffect: value),
      ),
    );
  }

  void setAnimationDurationScale(double value) {
    _update(
      state.copyWith(
        animations: state.animations.copyWith(
          durationScale: value
              .clamp(Motion.minDurationScale, Motion.maxDurationScale)
              .toDouble(),
        ),
      ),
    );
  }

  void setPanelTravel(double value) {
    _update(
      state.copyWith(
        animations: state.animations.copyWith(
          panelTravel: value.clamp(0, 96).toDouble(),
        ),
      ),
    );
  }

  /// Where a wallpaper client, such as a video, shows on a phone.
  void setLiveWallpaperOn(LiveWallpaperPlaces value) {
    _update(
      state.copyWith(
        appearance: state.appearance.copyWith(liveWallpaperOn: value),
      ),
    );
  }

  void setLockScreenAnimationEnabled(bool value) {
    _update(
      state.copyWith(
        animations: state.animations.copyWith(animateLockScreen: value),
      ),
    );
  }

  void setLockScreen({
    bool? useSystemWallpaper,
    String? wallpaper,
    LockWallpaperPlacement? wallpaperPlacement,
    double? dimAmount,
    double? blurRadius,
    LockClockStyle? clockStyle,
    double? clockScale,
    bool? showSystemStatus,
    bool? showClockBattery,
  }) {
    _update(
      state.copyWith(
        lockScreen: state.lockScreen.copyWith(
          useSystemWallpaper: useSystemWallpaper,
          wallpaper: wallpaper,
          wallpaperPlacement: wallpaperPlacement,
          dimAmount: dimAmount?.clamp(0, 0.85).toDouble(),
          blurRadius: blurRadius?.clamp(0, 32).toDouble(),
          clockStyle: clockStyle,
          clockScale: clockScale?.clamp(0.65, 1.4).toDouble(),
          showSystemStatus: showSystemStatus,
          showClockBattery: showClockBattery,
        ),
      ),
    );
  }

  /// A tablet's landscape lock screen, as its editor leaves it.
  void setTabletLockLayout({
    required LockPadSide padSide,
    required double clockX,
    required double clockY,
    required double clockScale,
  }) {
    _update(
      state.copyWith(
        lockScreen: state.lockScreen.copyWith(
          tabletPadSide: padSide,
          tabletClockX: clockX.clamp(0, 1).toDouble(),
          tabletClockY: clockY.clamp(0, 1).toDouble(),
          tabletClockScale: clockScale
              .clamp(
                ShellLockScreenSettings.minimumTabletClockScale,
                ShellLockScreenSettings.maximumTabletClockScale,
              )
              .toDouble(),
        ),
      ),
    );
  }

  /// Saves where the shoulder triggers touch in [appId], as screen fractions.
  void setPhoneTriggerPoints(String appId, ShellTriggerPoints points) {
    if (appId.isEmpty) return;
    _update(
      state.copyWith(
        phoneTriggers: state.phoneTriggers.withPoints(appId, points),
      ),
    );
  }

  /// Keeps a plugin's own option; see `plugin_settings.dart`.
  void setPluginOption(String id, Object value) {
    _update(
      state.copyWith(
        plugins: ShellPluginSettings(
          values: Map.unmodifiable({...state.plugins.values, id: value}),
        ),
      ),
    );
  }

  void setIdleDpmsEnabled(bool value) {
    _update(
      state.copyWith(power: state.power.copyWith(idleDpmsEnabled: value)),
    );
  }

  void setIdleLockEnabled(bool value) {
    _update(
      state.copyWith(power: state.power.copyWith(idleLockEnabled: value)),
    );
  }

  void setPowerButtonAction(PowerButtonAction value) {
    _update(
      state.copyWith(power: state.power.copyWith(powerButtonAction: value)),
    );
  }

  void setPowerButtonLongPressAction(PowerButtonLongPressAction value) {
    _update(
      state.copyWith(
        power: state.power.copyWith(powerButtonLongPressAction: value),
      ),
    );
  }

  void setAutomaticBrightness(bool value) {
    _update(
      state.copyWith(
        display: state.display.copyWith(automaticBrightness: value),
      ),
    );
  }

  void setNightLight(bool value) {
    _update(
      state.copyWith(
        display: state.display.copyWith(
          nightLight: state.display.nightLight.copyWith(enabled: value),
        ),
      ),
    );
  }

  void setDoNotDisturb(bool value) {
    _update(
      state.copyWith(
        notifications: state.notifications.copyWith(doNotDisturb: value),
      ),
    );
  }

  void setLockPreview(NotificationPreviewMode value) {
    _update(
      state.copyWith(
        notifications: state.notifications.copyWith(lockPreview: value),
      ),
    );
  }

  void setWakeScreen(bool value) {
    _update(
      state.copyWith(
        notifications: state.notifications.copyWith(wakeScreen: value),
      ),
    );
  }

  void setKeyboardVibration(bool value) {
    _update(
      state.copyWith(sound: state.sound.copyWith(keyboardVibration: value)),
    );
  }

  void setSwipeVibration(bool value) {
    _update(state.copyWith(sound: state.sound.copyWith(swipeVibration: value)));
  }

  void setVibration(bool value) {
    _update(state.copyWith(sound: state.sound.copyWith(vibration: value)));
  }

  void setVibrationStrength(double value) {
    _update(
      state.copyWith(
        sound: state.sound.copyWith(
          vibrationStrength: value.clamp(
            vibrationStrengthMinimum,
            vibrationStrengthMaximum,
          ),
        ),
      ),
    );
  }

  void setSilent(bool value) {
    _update(state.copyWith(sound: state.sound.copyWith(silent: value)));
  }

  void setRingVolume(double value) {
    final clamped =
        (value.clamp(ringVolumeMinimum, ringVolumeMaximum) * 100).round() /
        100.0;
    _update(state.copyWith(sound: state.sound.copyWith(ringVolume: clamped)));
  }

  void setNotificationVolume(double value) {
    final clamped = (value.clamp(0, 1) * 100).round() / 100.0;
    _update(
      state.copyWith(sound: state.sound.copyWith(notificationVolume: clamped)),
    );
  }

  void setAlarmVolume(double value) {
    final clamped = (value.clamp(alarmVolumeMinimum, 1) * 100).round() / 100.0;
    _update(state.copyWith(sound: state.sound.copyWith(alarmVolume: clamped)));
  }

  void setIdleLockTimeoutSeconds(int value) {
    _update(
      state.copyWith(
        power: state.power.copyWith(
          idleLockTimeoutSeconds: value
              .clamp(
                ShellPowerSettings.minimumIdleTimeoutSeconds,
                state.power.idleSuspendTimeoutSeconds,
              )
              .toInt(),
        ),
      ),
    );
  }

  void setIdleDpmsTimeoutSeconds(int value) {
    final timeout = value
        .clamp(
          ShellPowerSettings.minimumIdleTimeoutSeconds,
          ShellPowerSettings.maximumIdleTimeoutSeconds,
        )
        .toInt();
    _update(
      state.copyWith(
        power: state.power.copyWith(
          idleDpmsTimeoutSeconds: timeout,
          idleSuspendTimeoutSeconds:
              timeout > state.power.idleSuspendTimeoutSeconds
              ? timeout
              : state.power.idleSuspendTimeoutSeconds,
        ),
      ),
    );
  }

  void setIdleSuspendEnabled(bool value) {
    _update(
      state.copyWith(power: state.power.copyWith(idleSuspendEnabled: value)),
    );
  }

  void setSuspendMode(SuspendMode value) {
    _update(state.copyWith(power: state.power.copyWith(suspendMode: value)));
  }

  void setIdleSuspendTimeoutSeconds(int value) {
    final timeout = value
        .clamp(
          ShellPowerSettings.minimumIdleTimeoutSeconds,
          ShellPowerSettings.maximumIdleTimeoutSeconds,
        )
        .toInt();
    _update(
      state.copyWith(
        power: state.power.copyWith(
          idleLockTimeoutSeconds: state.power.idleLockTimeoutSeconds > timeout
              ? timeout
              : state.power.idleLockTimeoutSeconds,
          idleDpmsTimeoutSeconds: state.power.idleDpmsTimeoutSeconds > timeout
              ? timeout
              : state.power.idleDpmsTimeoutSeconds,
          idleSuspendTimeoutSeconds: timeout,
        ),
      ),
    );
  }

  void setApplicationEnvironmentOverride(
    String name,
    String? value, {
    String? desktopFileId,
  }) {
    replaceApplicationEnvironmentOverride(
      desktopFileId: desktopFileId,
      name: name,
      value: value,
    );
  }

  void replaceApplicationEnvironmentOverride({
    String? desktopFileId,
    String? previousName,
    required String name,
    required String? value,
  }) {
    final normalizedName = name.trim();
    var applicationEnvironment = state.applicationEnvironment;
    if (previousName != null && previousName != normalizedName) {
      applicationEnvironment = applicationEnvironment.withoutOverride(
        previousName,
        desktopFileId: desktopFileId,
      );
    }
    _update(
      state.copyWith(
        applicationEnvironment: applicationEnvironment.withOverride(
          normalizedName,
          value,
          desktopFileId: desktopFileId,
        ),
      ),
    );
  }

  void removeApplicationEnvironmentOverride(
    String name, {
    String? desktopFileId,
  }) {
    _update(
      state.copyWith(
        applicationEnvironment: state.applicationEnvironment.withoutOverride(
          name,
          desktopFileId: desktopFileId,
        ),
      ),
    );
  }

  void cycleOskPredictionLanguage() {
    _update(state.copyWith(osk: state.osk.cyclePredictionLanguage()));
  }

  void resetAppearance() {
    _update(state.copyWith(appearance: const ShellAppearanceSettings()));
  }

  void resetLocalization() {
    _update(state.copyWith(localization: const ShellLocalizationSettings()));
  }

  void resetLayout() {
    _update(state.copyWith(layout: const ShellLayoutSettings()));
  }

  void resetOverlays() {
    _update(state.copyWith(overlays: const ShellOverlaySettings()));
  }

  void resetAnimations() {
    _update(state.copyWith(animations: const ShellAnimationSettings()));
  }

  void resetLockScreen() {
    _update(state.copyWith(lockScreen: const ShellLockScreenSettings()));
  }

  void resetPower() {
    _update(state.copyWith(power: const ShellPowerSettings()));
  }

  void resetApplicationEnvironment() {
    _update(
      state.copyWith(
        applicationEnvironment: const ShellApplicationEnvironmentSettings(),
      ),
    );
  }

  void resetApplicationEnvironmentScope(String? desktopFileId) {
    if (desktopFileId == null) {
      var applicationEnvironment = state.applicationEnvironment;
      for (final name in applicationEnvironment.variables.keys.toList()) {
        applicationEnvironment = applicationEnvironment.withoutOverride(name);
      }
      _update(state.copyWith(applicationEnvironment: applicationEnvironment));
      return;
    }
    _update(
      state.copyWith(
        applicationEnvironment: state.applicationEnvironment.withoutApplication(
          desktopFileId,
        ),
      ),
    );
  }

  Future<void> flush() async {
    if (!_hasAuthoritativeState) {
      await _initialLoad.future;
    }
    if (!_hasAuthoritativeState) {
      throw StateError('Denial settings are not synchronized');
    }
    _writeTimer?.cancel();
    _writeTimer = null;
    final written = state;
    final committedPatch = _copySettingsPatch(_pendingMutationPatch);
    await _store.write(written);
    _removeCommittedSettingsPatch(_pendingMutationPatch, committedPatch);
    if (_pendingMutationPatch.isEmpty) {
      _writeTimer?.cancel();
      _writeTimer = null;
    }
  }

  Future<void> retrySynchronization() async {
    ref.read(shellSettingsSyncStatusProvider.notifier).markLoading();
    if (_initialLoad.isCompleted) {
      _initialLoad = Completer<void>();
    }
    final source = _documentUpdateSource;
    if (source == null) {
      await _restore(_buildSerial, _nativeDocumentSerial);
      return;
    }
    await _documentSubscription?.cancel();
    if (!ref.mounted) {
      return;
    }
    _subscribeToNativeDocuments(source, _buildSerial);
  }

  void _updateAppearance({
    String? fontFamily,
    double? panelOpacity,
    double? cardOpacity,
    ShellTransparencyMode? transparencyMode,
    ShellBackdropBlurLevel? backdropBlurLevel,
    double? backdropBlurOpacityThreshold,
    ShellGlassConfiguration? glass,
    bool? applicationThemingEnabled,
    bool? focusedWindowBorderEnabled,
    double? focusedWindowBorderWidth,
    double? focusedWindowOpacity,
    double? unfocusedWindowOpacity,
    double? cursorSize,
    String? cursorThemeId,
    bool? allowClientCursorSurfaces,
  }) {
    _update(
      state.copyWith(
        appearance: state.appearance.copyWith(
          fontFamily: fontFamily,
          panelOpacity: panelOpacity,
          cardOpacity: cardOpacity,
          transparencyMode: transparencyMode,
          backdropBlurLevel: backdropBlurLevel,
          backdropBlurOpacityThreshold: backdropBlurOpacityThreshold,
          glass: glass,
          applicationThemingEnabled: applicationThemingEnabled,
          focusedWindowBorderEnabled: focusedWindowBorderEnabled,
          focusedWindowBorderWidth: focusedWindowBorderWidth,
          focusedWindowOpacity: focusedWindowOpacity,
          unfocusedWindowOpacity: unfocusedWindowOpacity,
          cursorSize: cursorSize,
          cursorThemeId: cursorThemeId,
          allowClientCursorSurfaces: allowClientCursorSurfaces,
        ),
      ),
    );
  }

  void _update(ShellSettings next) {
    if (next == state) {
      return;
    }
    _applySettingsPatch(_pendingMutationPatch, next.differenceFrom(state));
    _mutationSerial += 1;
    state = next;
    _latestSettings = next;
    if (!_hasAuthoritativeState) {
      return;
    }
    _writeTimer?.cancel();
    _writeTimer = Timer(_writeDebounce, () => unawaited(_writeSafely()));
  }

  Future<void> _restore(int buildSerial, int nativeDocumentSerial) async {
    ShellSettings? restored;
    try {
      restored = await _store.read();
    } on Object {
      if (ref.mounted &&
          buildSerial == _buildSerial &&
          nativeDocumentSerial == _nativeDocumentSerial) {
        ref.read(shellSettingsSyncStatusProvider.notifier).markFailed();
        if (!_initialLoad.isCompleted) {
          _initialLoad.complete();
        }
      }
      return;
    }
    if (!ref.mounted ||
        buildSerial != _buildSerial ||
        nativeDocumentSerial != _nativeDocumentSerial) {
      return;
    }
    _acceptAuthoritativeState(restored ?? _initialSettings);
  }

  Future<void> _writeSafely() async {
    final writeSerial = _mutationSerial;
    try {
      await flush();
    } on Object {
      if (writeSerial != _mutationSerial) {
        return;
      }
      try {
        final restored = await _store.read();
        if (writeSerial == _mutationSerial && restored != null) {
          _pendingMutationPatch.clear();
          _hasAuthoritativeState = true;
          state = restored;
          _latestSettings = restored;
        }
      } on Object {
        // The failed write remains the primary error. Retain the optimistic
        // state if the authoritative rollback cannot be read either.
      }
      if (!ref.mounted) {
        return;
      }
      ref.read(shellSettingsSyncStatusProvider.notifier).markFailed();
    }
  }

  void _acceptAuthoritativeState(ShellSettings restored) {
    final hadPendingMutations = _pendingMutationPatch.isNotEmpty;
    var resolved = restored;
    if (hadPendingMutations) {
      final document = restored.toJson();
      _applySettingsPatch(document, _pendingMutationPatch);
      resolved = ShellSettings.fromJson(document);
    }
    _hasAuthoritativeState = true;
    _mutationSerial += 1;
    state = resolved;
    _latestSettings = resolved;
    ref.read(shellSettingsSyncStatusProvider.notifier).markReady();
    if (!_initialLoad.isCompleted) {
      _initialLoad.complete();
    }
    if (hadPendingMutations) {
      _writeTimer?.cancel();
      _writeTimer = Timer(_writeDebounce, () => unawaited(_writeSafely()));
    }
  }
}

void _applySettingsPatch(
  Map<String, dynamic> document,
  Map<String, Object?> patch,
) {
  for (final entry in patch.entries) {
    final current = document[entry.key];
    final next = entry.value;
    if (entry.key != 'applicationEnvironment' &&
        current is Map<String, dynamic> &&
        next is Map<String, Object?>) {
      _applySettingsPatch(current, next);
    } else {
      document[entry.key] = next;
    }
  }
}

Map<String, Object?> _copySettingsPatch(Map<String, Object?> patch) {
  return <String, Object?>{
    for (final entry in patch.entries)
      entry.key: switch (entry.value) {
        final Map<String, Object?> nested => _copySettingsPatch(nested),
        final Object? value => value,
      },
  };
}

void _removeCommittedSettingsPatch(
  Map<String, Object?> pending,
  Map<String, Object?> committed,
) {
  for (final entry in committed.entries) {
    final pendingValue = pending[entry.key];
    final committedValue = entry.value;
    if (entry.key != 'applicationEnvironment' &&
        pendingValue is Map<String, Object?> &&
        committedValue is Map<String, Object?>) {
      _removeCommittedSettingsPatch(pendingValue, committedValue);
      if (pendingValue.isEmpty) {
        pending.remove(entry.key);
      }
    } else if (_settingsValuesEqual(pendingValue, committedValue)) {
      pending.remove(entry.key);
    }
  }
}

bool _settingsValuesEqual(Object? first, Object? second) {
  if (identical(first, second) || first == second) {
    return true;
  }
  if (first is List<Object?> && second is List<Object?>) {
    if (first.length != second.length) {
      return false;
    }
    for (var index = 0; index < first.length; index += 1) {
      if (!_settingsValuesEqual(first[index], second[index])) {
        return false;
      }
    }
    return true;
  }
  if (first is Map<String, Object?> && second is Map<String, Object?>) {
    if (first.length != second.length) {
      return false;
    }
    for (final entry in first.entries) {
      if (!second.containsKey(entry.key) ||
          !_settingsValuesEqual(entry.value, second[entry.key])) {
        return false;
      }
    }
    return true;
  }
  return false;
}
