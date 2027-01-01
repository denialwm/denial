/// Public Denial settings APIs.
library;

export 'src/settings/input_deck_settings.dart' show InputDeckSettings;
export 'src/settings/shell_scale.dart' show ShellScale;

export 'src/settings/color_format.dart'
    show formatOpaqueColorHex, opaqueColorRgb, parseOpaqueColorHex;
export 'src/settings/fingerprint/fingerprint_service.dart'
    show
        FingerprintSettingsSession,
        fingerprintDeviceProvider,
        fingerprintNames,
        fingerprintSessionProvider;
export 'src/settings/lock_pin/lock_pin_service.dart'
    show
        LockPinOutcome,
        LockPinService,
        isValidLockPin,
        lockPinLengthProvider,
        lockPinMaxLength,
        lockPinMinLength,
        lockPinServiceProvider;
export 'src/settings/permissions/app_permissions.dart'
    show
        AppPermission,
        AppPermissionAnswer,
        AppPermissionAnswers,
        AppPermissionsService,
        appPermissionsProvider,
        appPermissionsServiceProvider;
export 'src/settings/monitor_arrangement.dart'
    show
        MonitorArrangementGeometry,
        arrangeMonitorLikeNwgDisplays,
        centerMonitorCanvasPan,
        denialMaxOutputCoordinate,
        denialMinMonitorViewScale,
        denialMonitorWorkspaceSize,
        fitMonitorCanvasScale,
        nwgDisplaysMaxViewScale,
        nwgDisplaysMinViewScale,
        nwgDisplaysScaledSnapThreshold,
        nwgDisplaysSnapThreshold,
        nwgDisplaysViewScale,
        panMonitorCanvasForZoom;
export 'src/settings/settings_controller.dart'
    show
        ShellSettingsController,
        ShellSettingsSyncPhase,
        ShellSettingsSyncStatus,
        ShellSettingsSyncStatusController,
        settingsStoreProvider,
        shellSettingsProvider,
        shellSettingsSyncStatusProvider;
export 'src/settings/settings_store.dart'
    show
        DenialSettingsDocumentTransport,
        NativeSettingsStore,
        SettingsDocumentTransport,
        SettingsDocumentUpdateSource,
        SettingsStore;
export 'src/settings/shell_settings.dart'
    show
        AlwaysOnContent,
        ClipboardTrayEdge,
        DesktopColorSchemePreference,
        DesktopWindowLayout,
        LockClockStyle,
        LiveWallpaperPlaces,
        LockPadSide,
        LockWallpaperPlacement,
        LockShortcut,
        MinimizedWindowPlacement,
        MobileShadeStyle,
        ScrollingLayoutWheelUpDirection,
        ShellAccentSource,
        ShellAnimationSettings,
        ShellAppearanceSettings,
        ShellApplicationEnvironmentSettings,
        ShellBatteryIdleSettings,
        ShellDisplaySettings,
        ShellIdleTimeouts,
        ShellLayoutSettings,
        ShellLocalePreference,
        ShellLocalizationSettings,
        ShellLockScreenSettings,
        ShellNightLightSchedule,
        ShellNightLightSettings,
        ShellOskSettings,
        ShellOverlaySettings,
        ShellOverlaySurface,
        ShellPhoneTriggerSettings,
        ShellPluginSettings,
        ShellPowerSettings,
        ShellSettings,
        ShellTemperatureUnit,
        ShellTriggerPoints,
        ShellWeatherMode,
        ShellWeatherSettings,
        WorkspaceSwitchingOrientation,
        applicationEnvironmentMaximumDesktopFileIdBytes,
        applicationEnvironmentMaximumNameBytes,
        applicationEnvironmentMaximumValueBytes,
        clipboardTrayDefaultExtent,
        clipboardTrayMaximumExtent,
        clipboardTrayMinimumExtent,
        defaultWorkspaceCount,
        denialDefaultBrightness,
        isValidApplicationEnvironmentDesktopFileId,
        isValidApplicationEnvironmentVariableName,
        launcherOverlayMinimumHeight,
        maximumWorkspaceCount,
        minimumWorkspaceCount,
        scrollingLayoutWheelSpeedDefault,
        scrollingLayoutWheelSpeedMaximum,
        scrollingLayoutWheelSpeedMinimum,
        alarmVolumeDefault,
        alarmVolumeMinimum,
        notificationVolumeDefault,
        ringVolumeDefault,
        ringVolumeMaximum,
        ringVolumeMinimum,
        vibrationStrengthDefault,
        vibrationStrengthMaximum,
        vibrationStrengthMinimum;
export 'src/theme/liquid_style.dart' show LiquidStyle;
export 'src/settings/rotation_lock.dart'
    show RotationLockController, RotationLockState, rotationLockProvider;
