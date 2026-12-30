// ignore: unused_import
import 'package:intl/intl.dart' as intl;

import 'app_localizations.dart';

// ignore_for_file: type=lint

/// The translations for English (`en`).
class AppLocalizationsEn extends AppLocalizations {
  AppLocalizationsEn([String locale = 'en']) : super(locale);

  @override
  String get settingsApplicationThemingEnabled =>
      'Theme supported application using Denial styling';

  @override
  String get settingsApplicationThemingDescription =>
      'Apply Denial styling to supported application. Currently supported applications: Kitty.';

  @override
  String get settingsApplicationThemingReapply => 'Re-apply';

  @override
  String get settingsScrollingLayoutSwapTitle => 'Scrolling swaps';

  @override
  String get settingsScrollingLayoutPreserveSwapSizes =>
      'Keep window sizes when swapping';

  @override
  String get settingsScrollingLayoutPreserveSwapSizesDescription =>
      'Keep each window’s width when swapping single-window columns on the same workspace and display. On vertical strips, keep height instead. Split columns keep their existing sizes.';

  @override
  String get shellMotionApps => 'Apps opening and closing';

  @override
  String get shellMotionHomeArrival => 'Home after unlocking';

  @override
  String get shellMotionUnlock => 'Lock screen leaving';

  @override
  String get shellPieceAppIcons => 'App icons';

  @override
  String get shellPieceLevelOverlay => 'Volume and brightness';

  @override
  String get shellPieceLockClock => 'Lock screen clock';

  @override
  String get shellPieceMediaSeekBar => 'Media seek bar';

  @override
  String get shellPieceTopOverlay => 'Top of the screen';

  @override
  String get shellPresentationDesktop => 'Desktop view';

  @override
  String get shellPresentationMobile => 'Mobile view';

  @override
  String get homeResizeWidget => 'Resize widget';

  @override
  String get homeFolderDefaultName => 'Folder';

  @override
  String get homeFolderGames => 'Games';

  @override
  String get homeFolderInternet => 'Internet';

  @override
  String get homeFolderOffice => 'Office';

  @override
  String get homeFolderGraphics => 'Graphics';

  @override
  String get homeFolderMedia => 'Media';

  @override
  String get homeFolderDevelopment => 'Development';

  @override
  String get homeFolderEducation => 'Education';

  @override
  String get homeFolderScience => 'Science';

  @override
  String get homeFolderSystem => 'System';

  @override
  String get homeFolderUtilities => 'Utilities';

  @override
  String get homeFolderSettings => 'Settings';

  @override
  String get homeFolderRename => 'Rename folder';

  @override
  String homeFolderApps(String name, int count) {
    String _temp0 = intl.Intl.pluralLogic(
      count,
      locale: localeName,
      other: '$count apps',
      one: '1 app',
    );
    return '$name, $_temp0';
  }

  @override
  String get actionCancel => 'Cancel';

  @override
  String get actionDismiss => 'Dismiss';

  @override
  String get screenshotSelectionHint =>
      'Drag to select an area · Esc to cancel';

  @override
  String get anchorBottomCenter => 'Bottom center';

  @override
  String get anchorBottomLeft => 'Bottom left';

  @override
  String get anchorBottomRight => 'Bottom right';

  @override
  String get anchorCenter => 'Center';

  @override
  String get anchorCenterLeft => 'Center left';

  @override
  String get anchorCenterRight => 'Center right';

  @override
  String get anchorTopCenter => 'Top center';

  @override
  String get anchorTopLeft => 'Top left';

  @override
  String get anchorTopRight => 'Top right';

  @override
  String get batteryCapacityUnavailable => '--';

  @override
  String get batteryCharging => 'Charging';

  @override
  String get batteryDischarging => 'Discharging';

  @override
  String batteryGraphMarker(String label, String value) {
    return '$label $value';
  }

  @override
  String get batteryIdle => 'Idle';

  @override
  String get batteryNotCharging => 'Not charging';

  @override
  String batteryLowNotificationBody(int percent) {
    return 'Battery is at $percent%. Connect a charger.';
  }

  @override
  String get batteryLowNotificationTitle => 'Low battery';

  @override
  String get batteryCriticalNotificationTitle => 'Critical battery';

  @override
  String batteryStateAndPercent(String state, int percent) {
    return '$state $percent%';
  }

  @override
  String get batteryTitle => 'Battery';

  @override
  String get bluetoothAllow => 'Allow';

  @override
  String bluetoothAllowPairing(String deviceName) {
    return 'Allow $deviceName to pair?';
  }

  @override
  String get bluetoothAllowService => 'Allow a Bluetooth service?';

  @override
  String bluetoothAvailableSignal(int signal) {
    return 'Available · $signal dBm';
  }

  @override
  String get bluetoothBlocked => 'Blocked';

  @override
  String get bluetoothCloseDetails => 'Close Bluetooth details';

  @override
  String get bluetoothCodeDisplayed => 'Code displayed';

  @override
  String bluetoothConfirmCode(String code) {
    return 'Confirm that both devices display $code.';
  }

  @override
  String bluetoothConfirmDevice(String deviceName) {
    return 'Confirm $deviceName';
  }

  @override
  String bluetoothConnectDeviceStatus(String deviceName, String status) {
    return 'Connect $deviceName, $status';
  }

  @override
  String get bluetoothConnectedConfiguring =>
      'Connected · configuring services';

  @override
  String bluetoothDevicesConnected(int count) {
    return 'Connected devices: $count';
  }

  @override
  String get bluetoothDismissError => 'Dismiss Bluetooth error';

  @override
  String bluetoothEnterPasskey(String deviceName) {
    return 'Enter the passkey for $deviceName';
  }

  @override
  String bluetoothEnterPasskeyOnDevice(String deviceName) {
    return 'Enter this passkey on $deviceName';
  }

  @override
  String bluetoothEnterPin(String deviceName) {
    return 'Enter the PIN for $deviceName';
  }

  @override
  String bluetoothEnterPinOnDevice(String deviceName) {
    return 'Enter this PIN on $deviceName';
  }

  @override
  String get bluetoothLoadingService => 'Loading Bluetooth service…';

  @override
  String get bluetoothNoAdapter => 'No Bluetooth adapter';

  @override
  String get bluetoothNoAdapterDescription =>
      'Denial will enable these controls when an adapter appears.';

  @override
  String get bluetoothNoAdapterShort => 'No adapter';

  @override
  String get bluetoothNoDevices => 'No devices found';

  @override
  String get bluetoothNoDevicesDescription =>
      'Start a scan and make the other device discoverable.';

  @override
  String get bluetoothShowUnnamedDevices => 'Show unnamed devices';

  @override
  String get bluetoothOff => 'Bluetooth is off';

  @override
  String get bluetoothOffDescription =>
      'Turn it on to see paired and nearby devices.';

  @override
  String get bluetoothOperationFailed =>
      'Bluetooth could not complete the request.';

  @override
  String bluetoothPairDevice(String deviceName) {
    return 'Pair $deviceName';
  }

  @override
  String get bluetoothPairedTrusted => 'Paired · trusted';

  @override
  String get bluetoothPasskey => 'Bluetooth passkey';

  @override
  String get bluetoothPasskeyPrivacy =>
      'The passkey is sent once to BlueZ and is not retained by Denial.';

  @override
  String bluetoothPasskeyProgress(String code, int enteredDigits) {
    return '$code · $enteredDigits of 6 digits entered.';
  }

  @override
  String get bluetoothPasskeyRequirements =>
      'Enter a numeric passkey up to 6 digits.';

  @override
  String get bluetoothPinCode => 'Bluetooth PIN code';

  @override
  String get bluetoothPinPrivacy =>
      'The PIN is sent once to BlueZ and is not retained by Denial.';

  @override
  String get bluetoothPinRequirements =>
      'Enter a PIN containing 1–16 characters.';

  @override
  String get bluetoothRecognizeDevice =>
      'Only continue if you recognize this device.';

  @override
  String get bluetoothReject => 'Reject';

  @override
  String bluetoothRemoveDevice(String deviceName) {
    return 'Remove $deviceName';
  }

  @override
  String get bluetoothSameCode => 'the same code';

  @override
  String get bluetoothScanningDescription =>
      'Nearby devices will appear automatically.';

  @override
  String get bluetoothServiceUnavailable => 'BlueZ is unavailable';

  @override
  String get bluetoothServiceUnavailableDescription =>
      'Bluetooth controls will return when the service starts.';

  @override
  String get bluetoothServiceUnavailableShort => 'Bluetooth unavailable';

  @override
  String get bluetoothStopScanning => 'Stop scanning for Bluetooth devices';

  @override
  String bluetoothStopTrustingDevice(String deviceName) {
    return 'Stop trusting $deviceName';
  }

  @override
  String get bluetoothSubmit => 'Submit';

  @override
  String bluetoothTrustDevice(String deviceName) {
    return 'Trust $deviceName';
  }

  @override
  String bluetoothTrustServiceDevice(String deviceName) {
    return 'Only continue if you trust $deviceName.';
  }

  @override
  String bluetoothWaitingForDevice(String code) {
    return '$code · waiting for the other device.';
  }

  @override
  String get brightnessTitle => 'Brightness';

  @override
  String get celsiusUnit => '°C';

  @override
  String get chargeProtocolFast => 'FAST';

  @override
  String get chargeProtocolPowerDelivery => 'PD';

  @override
  String get chargeProtocolPps => 'PPS';

  @override
  String get chargeProtocolVooc => 'VOOC';

  @override
  String get clipboardCloseHistory => 'Close clipboard history';

  @override
  String get clipboardClearAll => 'Clear all';

  @override
  String get clipboardDelete => 'Delete';

  @override
  String get clipboardDeleteItem => 'Delete clipboard item';

  @override
  String get clipboardDragToClose =>
      'Drag clipboard tray toward its edge to close';

  @override
  String get clipboardEmptyDescription =>
      'Copy text, an image, or files and they will appear here.';

  @override
  String get clipboardEmptyTitle => 'Nothing captured yet';

  @override
  String get clipboardFileSelection => 'File selection';

  @override
  String get clipboardHistoryLockedDescription =>
      'Clipboard contents stay hidden while the session is locked.';

  @override
  String get clipboardHistoryLockedTitle => 'History is sealed';

  @override
  String get clipboardImageFileThumbnail => 'Image file thumbnail';

  @override
  String get clipboardImagePreview => 'Clipboard image preview';

  @override
  String get clipboardItemHint =>
      'Activate to paste it into the focused app. Drag it to drop it.';

  @override
  String clipboardItemSemantics(String type, String preview) {
    return '$type clipboard item. $preview';
  }

  @override
  String get clipboardPin => 'Pin';

  @override
  String get clipboardPinItem => 'Pin clipboard item';

  @override
  String get clipboardNoSearchResultsDescription =>
      'Try a different word, file type, or application.';

  @override
  String get clipboardNoSearchResultsTitle => 'No echoes found';

  @override
  String get clipboardPreviewUnavailable => 'Preview unavailable';

  @override
  String get clipboardTypeFiles => 'FILES';

  @override
  String get clipboardTypeImage => 'IMAGE';

  @override
  String get clipboardTypeText => 'TEXT';

  @override
  String get clipboardUnpin => 'Unpin';

  @override
  String get clipboardUnpinItem => 'Unpin clipboard item';

  @override
  String get clipboardUnavailableDescription =>
      'The native history service did not answer.';

  @override
  String get clipboardUnavailableTitle => 'Clipboard bridge unavailable';

  @override
  String get commonBluetooth => 'Bluetooth';

  @override
  String get commonCancel => 'Cancel';

  @override
  String get commonChecking => 'Checking…';

  @override
  String get commonConnecting => 'Connecting…';

  @override
  String get commonError => 'Error';

  @override
  String get commonLimited => 'Limited';

  @override
  String get commonLoading => 'Loading…';

  @override
  String get commonNotConnected => 'Not connected';

  @override
  String get commonOff => 'Off';

  @override
  String get commonOn => 'On';

  @override
  String get commonOnline => 'Online';

  @override
  String get commonOpening => 'Opening…';

  @override
  String get commonRetry => 'Retry';

  @override
  String get commonScanning => 'Scanning…';

  @override
  String commonTitleAndBody(String title, String body) {
    return '$title. $body';
  }

  @override
  String commonTitleAndSubtitle(String title, String subtitle) {
    return '$title, $subtitle';
  }

  @override
  String get commonUnavailable => 'Unavailable';

  @override
  String get commonVolume => 'Volume';

  @override
  String get commonWifi => 'Wi-Fi';

  @override
  String currentMilliamps(int value) {
    return '$value mA';
  }

  @override
  String get currentMilliampsUnavailable => '-- mA';

  @override
  String desktopActivateWindow(String windowTitle) {
    return 'Activate $windowTitle';
  }

  @override
  String get desktopAudioOutputDevicesDescription =>
      'Choose where desktop audio plays.';

  @override
  String get desktopAudioOutputDevicesTitle => 'Output devices';

  @override
  String get desktopAudioOutputDevicesUnavailable =>
      'Audio output devices are unavailable.';

  @override
  String get desktopAudioOutputDeviceNotConnected => 'Not connected';

  @override
  String get desktopApplicationAudioUnavailable =>
      'Application audio is unavailable.';

  @override
  String desktopApplicationSearchResults(int visible, int total) {
    return '$visible of $total applications';
  }

  @override
  String get desktopApplicationSuggestionsTitle => 'Suggested';

  @override
  String get desktopApplicationVolumeDescription =>
      'Adjust audio for individual applications.';

  @override
  String get settingsNavigationYou => 'You';

  @override
  String get settingsYouDescription => 'Make this space yours.';

  @override
  String get settingsYouPreview => 'Your profile on the dashboard';

  @override
  String get settingsYouChoosePhoto => 'Choose photo';

  @override
  String get settingsYouDefaultPhoto => 'Use default avatar';

  @override
  String get settingsYouDisplayName => 'Display name';

  @override
  String get settingsYouNameHint =>
      'Leave this empty to use your account name.';

  @override
  String get settingsYouAccountName => 'Use account name';

  @override
  String get settingsYouSave => 'Save name';

  @override
  String get settingsYouSaved => 'Name saved.';

  @override
  String get settingsYouImageError =>
      'Could not use that photo. Choose a PNG, JPEG, WebP, GIF or BMP image under 16 MB.';

  @override
  String get settingsYouSaveError =>
      'Could not save your profile. Please try again.';

  @override
  String get settingsYouLoadError => 'Could not load your profile.';

  @override
  String get desktopCurrentUser => 'User';

  @override
  String get desktopMixerTitle => 'Mixer';

  @override
  String get desktopApplicationVolumeTitle => 'Application volume';

  @override
  String get desktopApplicationsTitle => 'Applications';

  @override
  String get desktopChooseWallpaper => 'Choose wallpaper';

  @override
  String get desktopClearApplicationSearch => 'Clear application search';

  @override
  String get desktopCloseApplicationAudio => 'Close application volume';

  @override
  String get desktopCloseAudioOutputDevices => 'Close output devices';

  @override
  String desktopConnectDevice(String deviceName) {
    return 'Connect $deviceName';
  }

  @override
  String get desktopDashboardTitle => 'Dashboard';

  @override
  String desktopDisconnectDevice(String deviceName) {
    return 'Disconnect $deviceName';
  }

  @override
  String get desktopLoadingAudioOutputDevices => 'Loading output devices…';

  @override
  String get desktopEnableBluetoothForDevices =>
      'Turn on Bluetooth to see devices.';

  @override
  String desktopFeatureAvailability(String feature, String availability) {
    return '$feature: $availability';
  }

  @override
  String get desktopGpuLabel => 'GPU';

  @override
  String get desktopGpuPresetAutomatic => 'Automatic';

  @override
  String get desktopGpuPresetHigh => 'High';

  @override
  String get desktopGpuPresetLow => 'Low';

  @override
  String desktopInstalledApplications(int count) {
    return 'Installed applications: $count';
  }

  @override
  String desktopLaunchApplication(String applicationName) {
    return 'Launch $applicationName';
  }

  @override
  String get desktopLoadingApplications => 'Loading applications…';

  @override
  String get desktopNoApplicationAudio => 'No applications are playing audio.';

  @override
  String get desktopNoAudioOutputDevices => 'No audio output devices found.';

  @override
  String get desktopNoApplicationsFound => 'No applications found';

  @override
  String get desktopOpenApplicationAudio => 'Open application volume';

  @override
  String get desktopOpenNotificationCenter => 'Open notification center';

  @override
  String desktopOpenNotificationCenterUnread(int count) {
    return 'Open notification center · $count unread';
  }

  @override
  String get desktopOpenPowerControls => 'Open power controls';

  @override
  String get desktopPboBalanced => 'Balanced';

  @override
  String get desktopPboLabel => 'PBO';

  @override
  String get desktopPboPerformance => 'Performance';

  @override
  String get desktopPboSilent => 'Silent';

  @override
  String get desktopPowerModesTitle => 'Power modes';

  @override
  String get desktopPowerModesUnavailable => 'Power modes are unavailable.';

  @override
  String get desktopRefreshApplicationAudio => 'Refresh application audio';

  @override
  String get desktopRefreshAudioOutputDevices => 'Refresh output devices';

  @override
  String get desktopRefreshBluetooth => 'Refresh Bluetooth devices';

  @override
  String get desktopRefreshPowerModes => 'Refresh power modes';

  @override
  String desktopRestoreWindow(String windowTitle) {
    return 'Restore $windowTitle';
  }

  @override
  String get desktopScanBluetooth => 'Scan for Bluetooth devices';

  @override
  String get desktopSelectAudioOutputDevice => 'Select audio output device';

  @override
  String get desktopScanningBluetoothDevices =>
      'Scanning for Bluetooth devices…';

  @override
  String get desktopSearchApplications => 'Search applications';

  @override
  String get desktopSystemProfile => 'System profile';

  @override
  String get desktopSystemProfileBalanced => 'Balanced';

  @override
  String get desktopSystemProfilePerformance => 'Performance';

  @override
  String get desktopSystemProfilePowerSaver => 'Power saver';

  @override
  String get desktopTurnBluetoothOff => 'Turn Bluetooth off';

  @override
  String get desktopTurnBluetoothOn => 'Turn Bluetooth on';

  @override
  String desktopVolumeForApplication(String applicationName) {
    return 'Volume for $applicationName';
  }

  @override
  String frameMilliseconds(String value) {
    return '~$value ms';
  }

  @override
  String get frameMillisecondsUnavailable => '--.- ms';

  @override
  String frameShellPhases(String build, String raster, String gap) {
    return 'UI $build  R $raster  GAP $gap';
  }

  @override
  String frameShellRendering(int refreshRate) {
    return 'SHELL · $refreshRate HZ · RENDER';
  }

  @override
  String frameShellStats(String average, String maximum, int overBudget) {
    return 'AVG $average  MAX $maximum  OVER $overBudget';
  }

  @override
  String get frameShellWaiting => 'SHELL · WAIT';

  @override
  String launchOpeningApplication(String applicationName) {
    return 'Opening $applicationName';
  }

  @override
  String localApplicationNotRegistered(String appId) {
    return 'Local application “$appId” is not registered.';
  }

  @override
  String get lockAuthenticating => 'Authenticating…';

  @override
  String get lockAuthenticationResponse => 'Authentication response';

  @override
  String get lockAuthenticationUnavailable => 'Authentication is unavailable.';

  @override
  String get lockCpuLabel => 'CPU';

  @override
  String get lockDesktopModeEnabled => 'Desktop mode enabled';

  @override
  String get lockDesktopPromptDescription =>
      'Enter your password to unlock this desktop session.';

  @override
  String get lockHideOnScreenKeyboard => 'Hide on-screen keyboard';

  @override
  String get lockKeyboardBackspace => 'Backspace';

  @override
  String get lockKeyboardLetters => 'Letters';

  @override
  String get lockKeyboardShift => 'Shift';

  @override
  String get lockKeyboardSpace => 'Space';

  @override
  String get lockKeyboardSymbols => 'Symbols';

  @override
  String get lockMetricUnavailable => '--';

  @override
  String get lockOnScreenKeyboard => 'On-screen keyboard';

  @override
  String get lockPamVerified => 'Identity verified';

  @override
  String get lockPasswordObscured => 'Password, obscured';

  @override
  String lockPerformanceMetric(String label, String value) {
    return '$label: $value';
  }

  @override
  String get lockPerformanceStatusLabel => 'Desktop performance status';

  @override
  String get lockPleaseWait => 'Please wait…';

  @override
  String get lockPressEnter => 'Press Enter to unlock';

  @override
  String lockRetryInSeconds(int seconds) {
    return 'Try again in $seconds s';
  }

  @override
  String get lockScreenSemanticsLabel => 'Desktop lock screen';

  @override
  String get lockShowOnScreenKeyboard => 'Show on-screen keyboard';

  @override
  String get lockSignInSemantics => 'Sign in to Denial';

  @override
  String lockTemperature(int temperature) {
    return '$temperature°C';
  }

  @override
  String get lockTryAgain => 'Try again';

  @override
  String get lockUnlock => 'Unlock';

  @override
  String get lockUnlockDenial => 'Unlock Denial';

  @override
  String get lockWaitingForAuthentication => 'Waiting for authentication…';

  @override
  String get lockWelcomeBack => 'Welcome back';

  @override
  String longDate(String weekday, int day, String month) {
    return '$weekday $day $month';
  }

  @override
  String get mediaControls => 'Media controls';

  @override
  String get mediaNext => 'Next track';

  @override
  String get mediaNowPlaying => 'Now playing';

  @override
  String get mediaPause => 'Pause';

  @override
  String get mediaPlay => 'Play';

  @override
  String get mediaPrevious => 'Previous track';

  @override
  String get metricAverage => 'AVG';

  @override
  String get metricCpu => 'CPU';

  @override
  String get metricMaximum => 'MAX';

  @override
  String get metricMinimum => 'MIN';

  @override
  String get metricNow => 'NOW';

  @override
  String get monthApril => 'April';

  @override
  String get monthAugust => 'August';

  @override
  String get monthDecember => 'December';

  @override
  String get monthFebruary => 'February';

  @override
  String get monthJanuary => 'January';

  @override
  String get monthJuly => 'July';

  @override
  String get monthJune => 'June';

  @override
  String get monthMarch => 'March';

  @override
  String get monthMay => 'May';

  @override
  String get monthNovember => 'November';

  @override
  String get monthOctober => 'October';

  @override
  String get monthSeptember => 'September';

  @override
  String get notificationDismiss => 'Dismiss notification';

  @override
  String get notificationGeneric => 'Notification';

  @override
  String notificationGroupCollapse(String applicationName) {
    return 'Collapse notifications from $applicationName';
  }

  @override
  String notificationGroupExpand(int count, String applicationName) {
    return 'Show $count notifications from $applicationName';
  }

  @override
  String notificationGroupHeader(String applicationName, int count) {
    return '$applicationName · $count';
  }

  @override
  String notificationMessage(String sender, String text) {
    return '$sender: $text';
  }

  @override
  String get notificationNew => 'New notification';

  @override
  String notificationOpen(String summary) {
    return 'Open $summary';
  }

  @override
  String notificationProgress(int percent) {
    return 'Progress: $percent%';
  }

  @override
  String notificationSemantics(String applicationName, String summary) {
    return '$applicationName: $summary';
  }

  @override
  String notificationSemanticsWithBody(
    String applicationName,
    String summary,
    String body,
  ) {
    return '$applicationName: $summary. $body';
  }

  @override
  String get notificationsAllQuiet => 'All quiet';

  @override
  String get notificationsClearAll => 'Clear all notifications';

  @override
  String get notificationsCloseCenter => 'Close notification center';

  @override
  String get notificationsDisableDoNotDisturb => 'Disable do not disturb';

  @override
  String get notificationsDoNotDisturbSemantics =>
      'Do not disturb is on. Ordinary banners are silent. Critical notifications can still appear.';

  @override
  String get notificationsEmptyDescription =>
      'New notifications will appear here.';

  @override
  String get notificationsEnableDoNotDisturb => 'Enable do not disturb';

  @override
  String get notificationsLoadingPolicy => 'Loading do not disturb policy';

  @override
  String get notificationsLockPrivacy => 'Lock screen notification privacy';

  @override
  String get notificationsNone => 'No notifications';

  @override
  String get notificationsOnLockScreen => 'On lock screen';

  @override
  String get notificationsPreviewApplicationOnly => 'App only';

  @override
  String get notificationsPreviewFull => 'Full';

  @override
  String get notificationsPreviewHidden => 'Hidden';

  @override
  String notificationsPreviewModeSemantics(String mode) {
    return '$mode lock screen previews';
  }

  @override
  String get notificationsQuietMode =>
      'Quiet mode · critical alerts can bypass';

  @override
  String get notificationsTitle => 'Notifications';

  @override
  String notificationsUnread(int count) {
    return 'Unread notifications: $count';
  }

  @override
  String numberValue(int value) {
    return '$value';
  }

  @override
  String get oskAlt => 'Alt';

  @override
  String get oskAltKey => 'ALT';

  @override
  String get oskArrowDown => 'Down';

  @override
  String get oskArrowLeft => 'Left';

  @override
  String get oskArrowRight => 'Right';

  @override
  String get oskArrowUp => 'Up';

  @override
  String get oskBackspace => 'Backspace';

  @override
  String get oskCapsLock => 'Caps lock';

  @override
  String get oskControl => 'Control';

  @override
  String get oskControlKey => 'CTRL';

  @override
  String get oskEnter => 'Enter';

  @override
  String get oskEscape => 'Escape';

  @override
  String get oskEscapeKey => 'ESC';

  @override
  String get oskLetters => 'Letters';

  @override
  String get oskLettersKey => 'ABC';

  @override
  String get oskMoreSymbols => 'More symbols';

  @override
  String get oskMoreSymbolsKey => '=<';

  @override
  String get oskNumbersAndSymbols => 'Numbers and symbols';

  @override
  String get oskNumbersAndSymbolsKey => '?123';

  @override
  String get oskShift => 'Shift';

  @override
  String get oskShortcutKeys => 'Shortcut keys';

  @override
  String get oskSpace => 'Space';

  @override
  String get oskTab => 'Tab';

  @override
  String get oskTabKey => 'TAB';

  @override
  String outputBrightnessSemantics(String outputName) {
    return '$outputName brightness';
  }

  @override
  String outputSoftwareDimmingSemantics(String outputName) {
    return '$outputName software dimming';
  }

  @override
  String outputSoftwareDimmingUnavailable(String outputName) {
    return '$outputName software dimming (unavailable)';
  }

  @override
  String get outputVolumeSemantics => 'Output volume';

  @override
  String get overviewNoWindows => 'No windows';

  @override
  String percentCompact(int percent) {
    return '$percent%';
  }

  @override
  String get percentSign => '%';

  @override
  String percentValue(int percent) {
    return '$percent percent';
  }

  @override
  String get powerActionHibernate => 'Hibernate';

  @override
  String get powerActionHibernateDescription => 'Save the session to disk';

  @override
  String get powerActionLock => 'Lock';

  @override
  String get powerActionLockDescription => 'Secure the session immediately';

  @override
  String get powerActionLogOut => 'Log out';

  @override
  String get powerActionLogOutDescription => 'Close the Denial session';

  @override
  String get powerActionPowerOff => 'Power off';

  @override
  String get powerActionPowerOffDescription => 'Shut down the computer';

  @override
  String get powerActionRestart => 'Restart';

  @override
  String get powerActionRestartDescription => 'Restart the computer';

  @override
  String get powerActionSuspend => 'Suspend';

  @override
  String get powerActionSuspendDescription => 'Keep the session in memory';

  @override
  String powerAuthenticationRequired(String description) {
    return 'Authentication required · $description';
  }

  @override
  String powerBlockedBy(String blocker) {
    return 'An application is preventing this action: $blocker';
  }

  @override
  String get powerConfirmLogOutBody =>
      'Your graphical session will end. Save work in open applications before continuing.';

  @override
  String get powerConfirmLogOutTitle => 'Log out of Denial?';

  @override
  String get powerConfirmPowerOffBody =>
      'All applications will be closed and the computer will shut down.';

  @override
  String get powerConfirmPowerOffTitle => 'Power off the computer?';

  @override
  String get powerConfirmRestartBody =>
      'All applications will be closed and the operating system will restart.';

  @override
  String get powerConfirmRestartTitle => 'Restart the computer?';

  @override
  String powerDelayNotice(String details) {
    return 'An application may briefly delay sleep or shutdown: $details';
  }

  @override
  String get powerPermissionDenied => 'Not authorized for this session';

  @override
  String get powerPermissionUnavailable => 'Session service unavailable';

  @override
  String get powerPermissionUnsupported => 'Not supported by this system';

  @override
  String get powerSessionBusy => 'Completing system request…';

  @override
  String get powerSessionClose => 'Close power and session controls';

  @override
  String get powerSessionDescription => 'Choose what Denial does';

  @override
  String get powerSessionLoading =>
      'Reading system capabilities and inhibitors…';

  @override
  String get powerSessionRefresh => 'Refresh power capabilities';

  @override
  String get powerSessionRequestError =>
      'The system could not complete the request.';

  @override
  String get powerSessionSemantics => 'Power and session controls';

  @override
  String get powerSessionTitle => 'Power & session';

  @override
  String get powerSessionUnavailable =>
      'System power controls are unavailable. Lock and log out remain local to Denial.';

  @override
  String powerWatts(int watts) {
    return '$watts W';
  }

  @override
  String powerWattsDecimal(String watts) {
    return '$watts W';
  }

  @override
  String get rotateScreen => 'Rotate the screen';

  @override
  String get quickSettingsAutoRotate => 'Auto-rotate';

  @override
  String get quickSettingsScreenRecording => 'Screen recording';

  @override
  String get quickSettingsRecording => 'Recording';

  @override
  String get quickSettingsBalanced => 'Balanced';

  @override
  String get quickSettingsBatterySaver => 'Battery saver';

  @override
  String get quickSettingsClose => 'Close quick settings';

  @override
  String get quickSettingsControls => 'Controls';

  @override
  String get quickSettingsHighPerformance => 'High performance';

  @override
  String get quickSettingsKeyboard => 'Keyboard';

  @override
  String get quickSettingsMoreSettings => 'More settings';

  @override
  String get quickSettingsDisplay => 'Display';

  @override
  String get quickSettingsColor => 'Color';

  @override
  String get quickSettingsExtraDim => 'Extra dim';

  @override
  String get quickSettingsAutomaticBrightness => 'Automatic brightness';

  @override
  String get quickSettingsSavedDevices => 'Saved Bluetooth devices';

  @override
  String get quickSettingsNearbyDevices => 'Nearby devices';

  @override
  String get quickSettingsSavedNetworks => 'Saved networks';

  @override
  String quickSettingsNotificationsCount(int count) {
    return 'Notifications · $count';
  }

  @override
  String get quickSettingsOneAppActive => 'One application active';

  @override
  String quickSettingsOpenDetails(String title) {
    return 'Open $title details';
  }

  @override
  String get quickSettingsOpenOnScreen => 'Open on-screen keyboard';

  @override
  String get quickSettingsPerformance => 'Performance';

  @override
  String get quickSettingsSettingsUnavailable => 'Settings are unavailable.';

  @override
  String get quickSettingsNightLight => 'Night light';

  @override
  String get quickSettingsNightLightSun => 'Sunset to sunrise';

  @override
  String get quickSettingsStayAwake => 'Stay awake';

  @override
  String get quickSettingsStayAwakeOn => 'Until locked';

  @override
  String get quickSettingsDoNotDisturb => 'Do not disturb';

  @override
  String get quickSettingsSilent => 'Silent';

  @override
  String get settingsAboutArchitecture =>
      'Flutter is not an overlay placed on top of another compositor. It is part of the compositor’s foundation.';

  @override
  String get settingsAboutCollaboration =>
      'Built in continuous collaboration with AI models, mostly Sol 6.1 and Opus 5.5.';

  @override
  String get settingsAboutCreditLabel => 'CONCEIVED, DIRECTED & TESTED BY';

  @override
  String get settingsAboutCreditName => 'Doctor Logix';

  @override
  String get settingsAboutDescription =>
      'Denial gives Flutter a different life. It owns the desktop scene itself: the shell, its motion, and the composition of Wayland applications.';

  @override
  String get settingsAboutLogoSemanticsLabel => 'Denial wordmark';

  @override
  String get settingsAboutPageSemanticsLabel => 'About Denial';

  @override
  String get settingsAboutTagline => 'A Flutter-native Wayland compositor.';

  @override
  String get settingsAccentPickerRouteLabel => 'Shell accent color picker';

  @override
  String get settingsAccentPickerWheelLabel => 'Shell accent color';

  @override
  String get settingsAnimateLockScreen => 'Animate lock screen';

  @override
  String get settingsAnimateLockScreenDescription =>
      'Use a short desktop entrance animation while security input remains active immediately.';

  @override
  String get settingsAnimationSpeed => 'Animation speed';

  @override
  String settingsAnimationSpeedValue(int percent) {
    return '$percent% speed';
  }

  @override
  String get settingsAnimationsDescription =>
      'Choose close effects and tune how quickly shell surfaces move.';

  @override
  String get settingsAnimationsSection => 'Animations';

  @override
  String get settingsAnimationsTitle => 'Motion that matches your desktop.';

  @override
  String get settingsAppearanceDescription =>
      'Changes made here are reflected across the desktop in real time.';

  @override
  String get settingsAppearanceSection => 'Appearance';

  @override
  String get settingsAppearanceTitle => 'Make the desktop feel like yours.';

  @override
  String get settingsApplicationAudioDescription =>
      'Adjust active audio streams independently.';

  @override
  String get settingsApplicationAudioTitle => 'Application audio';

  @override
  String get settingsApplicationCategoryAppearance => 'Appearance';

  @override
  String get settingsApplicationCategoryPreferences => 'Preferences';

  @override
  String get settingsApplicationCategorySystem => 'System';

  @override
  String get settingsApplicationSemanticsLabel => 'Denial Settings';

  @override
  String get settingsApplicationTitle => 'Settings';

  @override
  String get settingsAudioDescription =>
      'Control the master output and individual application streams.';

  @override
  String get settingsAudioSection => 'Audio';

  @override
  String get settingsAudioTitle => 'Audio for the whole desktop.';

  @override
  String get settingsAudioUnavailable => 'Application audio is unavailable.';

  @override
  String get settingsAutomaticDisplayPowerDescription =>
      'Turn displays off after a period of inactivity.';

  @override
  String get settingsAutomaticDisplayPowerTitle => 'Automatic display power';

  @override
  String get settingsAutomaticDisplayPowerToggle =>
      'Turn displays off automatically';

  @override
  String get settingsAutomaticDisplayPowerToggleDescription =>
      'Power down connected displays after inactivity.';

  @override
  String get settingsAutomaticIdleTitle => 'Automatic idle actions';

  @override
  String get settingsPowerButtonTitle => 'Power button';

  @override
  String get settingsPowerButtonAction => 'Action';

  @override
  String get settingsPowerButtonDescription =>
      'Choose what happens when you press the physical power button.';

  @override
  String get settingsPowerButtonSuspend => 'Suspend';

  @override
  String get settingsPowerButtonHibernate => 'Hibernate';

  @override
  String get settingsPowerButtonHibernateUnavailable =>
      'Hibernate (unavailable)';

  @override
  String get settingsPowerButtonDpms => 'Turn off displays (DPMS)';

  @override
  String get settingsPowerButtonPowerOff => 'Power off';

  @override
  String get settingsPowerButtonLongPress => 'Long press';

  @override
  String get settingsPowerButtonLongPressDescription =>
      'Choose what happens when you hold the power button. Phones always show the power menu.';

  @override
  String get settingsPowerButtonLongPressNothing => 'Do nothing';

  @override
  String get settingsPowerButtonLongPressMenu => 'Show the power menu';

  @override
  String get settingsAutomaticLockToggle => 'Lock automatically';

  @override
  String get settingsAutomaticLockToggleDescription =>
      'Show the lock screen and require authentication after inactivity.';

  @override
  String get settingsAutomaticSuspendToggle => 'Suspend automatically';

  @override
  String get settingsAutomaticSuspendToggleDescription =>
      'Keep the session in memory and enter low power after extended inactivity.';

  @override
  String get settingsSuspendMode => 'Suspend mode';

  @override
  String get settingsSuspendModeDescription =>
      'Choose how Linux keeps memory powered. This applies to every suspend while Denial is active.';

  @override
  String get settingsSuspendModeS2idle => 'Suspend to idle (s2idle)';

  @override
  String get settingsSuspendModeShallow => 'Standby (shallow)';

  @override
  String get settingsSuspendModeDeep => 'Suspend to RAM (deep)';

  @override
  String get settingsSuspendModeUnavailable => 'Unavailable';

  @override
  String get settingsAvailable => 'Available';

  @override
  String get settingsAvailableNetworksDescription =>
      'Nearby and saved Wi-Fi networks.';

  @override
  String get settingsAvailableNetworksTitle => 'Available networks';

  @override
  String get settingsBatteryChargeCycles => 'Charge cycles';

  @override
  String get settingsBatteryChargeEnd => 'Stop';

  @override
  String get settingsBatteryChargeLevel => 'Charge level';

  @override
  String get settingsBatteryChargeLimit => 'Charge limit';

  @override
  String get settingsBatteryChargeLimitDescription =>
      'Limit the full charge level to reduce battery wear.';

  @override
  String settingsBatteryChargeLimitEndDescription(int percent) {
    return 'Stop charging at $percent% to reduce battery wear.';
  }

  @override
  String get settingsBatteryChargeLimitLevelsReadOnly =>
      'Threshold levels are supplied by the system and are read-only in UPower.';

  @override
  String get settingsBatteryChargeLimitOptimizedDescription =>
      'Let the firmware choose a battery-preserving charging pattern.';

  @override
  String settingsBatteryChargeLimitStartEndDescription(int start, int end) {
    return 'Resume charging below $start% and stop at $end% to reduce battery wear.';
  }

  @override
  String get settingsBatteryChargeStart => 'Start';

  @override
  String get settingsBatteryCritical => 'Critical battery';

  @override
  String get settingsBatteryDevice => 'Device';

  @override
  String settingsBatteryDuration(int hours, int minutes) {
    return '$hours h $minutes min';
  }

  @override
  String get settingsBatteryEmpty => 'Empty';

  @override
  String get settingsBatteryFirmwareOptimized => 'Firmware optimized';

  @override
  String get settingsBatteryFullCapacity => 'Full capacity';

  @override
  String settingsBatteryFullCapacityValue(String full, String design) {
    return '$full / $design Wh';
  }

  @override
  String get settingsBatteryFullyCharged => 'Fully charged';

  @override
  String get settingsBatteryHealth => 'Health';

  @override
  String get settingsBatteryInformationTitle => 'Battery information';

  @override
  String get settingsBatteryLeadAcid => 'Lead acid';

  @override
  String get settingsBatteryLithiumIon => 'Lithium ion';

  @override
  String get settingsBatteryLithiumIronPhosphate => 'Lithium iron phosphate';

  @override
  String get settingsBatteryLithiumPolymer => 'Lithium polymer';

  @override
  String get settingsBatteryLoading => 'Reading battery information…';

  @override
  String get settingsBatteryLow => 'Low battery';

  @override
  String get settingsBatteryNickelCadmium => 'Nickel cadmium';

  @override
  String get settingsBatteryNickelMetalHydride => 'Nickel metal hydride';

  @override
  String get settingsBatteryNoSystemBattery =>
      'No system battery was detected.';

  @override
  String get settingsBatteryOnBatteryPower => 'On battery';

  @override
  String get settingsBatteryPendingCharge => 'Waiting to charge';

  @override
  String get settingsBatteryPendingDischarge => 'Waiting to discharge';

  @override
  String get settingsBatteryPluggedIn => 'Plugged in';

  @override
  String get settingsBatteryPowerRate => 'Power rate';

  @override
  String get settingsBatteryRefreshing => 'Refreshing…';

  @override
  String get settingsBatterySerial => 'Serial';

  @override
  String get settingsBatteryServiceUnavailable =>
      'UPower battery information is unavailable.';

  @override
  String get settingsBatteryStoredEnergy => 'Stored energy';

  @override
  String get settingsBatteryTechnology => 'Technology';

  @override
  String get settingsBatteryTemperature => 'Temperature';

  @override
  String get settingsBatteryTimeRemaining => 'Time remaining';

  @override
  String get settingsBatteryTimeToFull => 'Time to full';

  @override
  String get settingsBatteryUnknownDevice => 'System battery';

  @override
  String get settingsBatteryUpdateFailed =>
      'UPower could not refresh or change the battery settings.';

  @override
  String get settingsBatteryVoltage => 'Voltage';

  @override
  String settingsBatteryWattHours(String value) {
    return '$value Wh';
  }

  @override
  String get settingsBackdropBlur => 'Backdrop blur';

  @override
  String get settingsBackdropBlurDescription =>
      'Soften content behind translucent windows and panels. Higher quality uses more GPU.';

  @override
  String get settingsBackdropBlurEnabled => 'Enable backdrop blur';

  @override
  String get settingsBackdropBlurEnabledDescription =>
      'Blur only where transparent content can reveal the desktop beneath it.';

  @override
  String get settingsBackdropBlurIntensity => 'Blur quality';

  @override
  String get settingsBackdropBlurLevelShitty => 'Shitty';

  @override
  String get settingsBackdropBlurLevelFast => 'Fast';

  @override
  String get settingsBackdropBlurLevelGood => 'Good';

  @override
  String get settingsBackdropBlurLevelBest => 'Best';

  @override
  String get settingsBackdropBlurOpacityThreshold =>
      'Minimum pixel opacity for blur';

  @override
  String get settingsGlassAppearance => 'Glass appearance';

  @override
  String get settingsGlassShellOpacity => 'Shell glass opacity';

  @override
  String get settingsGlassWindowOpacity => 'Window glass opacity';

  @override
  String get settingsGlassAppPanelOpacity => 'App panels opacity';

  @override
  String get settingsTransparencyTitle => 'Transparency material';

  @override
  String get settingsTypographyTitle => 'Typography';

  @override
  String get settingsTransparencyOff => 'Off';

  @override
  String get settingsTransparencyBlur => 'Blur';

  @override
  String get settingsTransparencyGlass => 'Glass';

  @override
  String get settingsTransparencyOffDescription =>
      'Leave translucent surfaces clear without processing the desktop behind them.';

  @override
  String get settingsTransparencyBlurDescription =>
      'Use Denial’s current fast Gaussian backdrop blur.';

  @override
  String get settingsTransparencyGlassDescription =>
      'Refract the sharp desktop through a frosted, accent-tinted lens with directional edge lighting.';

  @override
  String get settingsGlassFrost => 'Frost';

  @override
  String get settingsGlassQuality => 'Render quality';

  @override
  String get settingsGlassThickness => 'Optical thickness';

  @override
  String get settingsGlassRefraction => 'Refraction';

  @override
  String get settingsGlassDispersion => 'Color dispersion';

  @override
  String get settingsGlassSaturation => 'Saturation';

  @override
  String get settingsGlassAccentTint => 'Accent tint';

  @override
  String get settingsGlassBrightness => 'Luminosity';

  @override
  String get settingsGlassLightAngle => 'Light direction';

  @override
  String get settingsGlassLightIntensity => 'Light intensity';

  @override
  String get settingsGlassEdgeStrength => 'Edge shine';

  @override
  String get settingsBackdropDimming => 'Backdrop dimming';

  @override
  String get settingsBarGeometryDescription =>
      'Adjust the space reserved for the desktop system bar.';

  @override
  String get settingsBarGeometryTitle => 'System bar geometry';

  @override
  String get settingsBarThickness => 'Bar thickness';

  @override
  String get settingsBluetoothAdapterDescription => 'Current adapter';

  @override
  String get settingsBluetoothDescription =>
      'Manage the radio and connect paired or nearby devices.';

  @override
  String get settingsBluetoothDevicesDescription =>
      'Paired and nearby Bluetooth devices.';

  @override
  String get settingsBluetoothDevicesTitle => 'Devices';

  @override
  String get settingsBluetoothEnabled => 'Bluetooth enabled';

  @override
  String get settingsBluetoothEnabledDescription =>
      'Allow Denial to discover and connect Bluetooth devices.';

  @override
  String get settingsBluetoothRadioTitle => 'Bluetooth radio';

  @override
  String get settingsBluetoothSection => 'Bluetooth';

  @override
  String get settingsBluetoothTitle => 'Bluetooth devices.';

  @override
  String get settingsBluetoothUnavailable =>
      'Bluetooth controls are unavailable.';

  @override
  String get settingsBrightness => 'Brightness';

  @override
  String get settingsCardOpacity => 'Card opacity';

  @override
  String get settingsClockScale => 'Clock scale';

  @override
  String get settingsCloseEffectExplosion => 'Explosion';

  @override
  String get settingsCloseEffectFade => 'Fade';

  @override
  String get settingsCloseEffectImplode => 'Implode';

  @override
  String get settingsCloseEffectNone => 'None';

  @override
  String get settingsColorPickerCloseSemanticsLabel => 'Close color picker';

  @override
  String get settingsColorPickerDone => 'Done';

  @override
  String get settingsColorPickerInstructions =>
      'Choose visually or enter exact color values.';

  @override
  String get settingsColorInputTitle => 'Color values';

  @override
  String get settingsColorInputRgb => 'RGB';

  @override
  String get settingsColorInputHsl => 'HSL';

  @override
  String get settingsColorInputHex => 'HEX';

  @override
  String get settingsColorInputRed => 'Red';

  @override
  String get settingsColorInputGreen => 'Green';

  @override
  String get settingsColorInputBlue => 'Blue';

  @override
  String get settingsColorInputHue => 'Hue';

  @override
  String get settingsColorInputSaturation => 'Saturation';

  @override
  String get settingsColorInputLightness => 'Lightness';

  @override
  String get settingsColorInputHexValue => 'Hex color';

  @override
  String get settingsColorInputNudgeHint =>
      'Use ↑↓ to nudge · Hold Shift for 10';

  @override
  String get settingsColorInputRgbError => 'Use RGB values from 0 to 255.';

  @override
  String get settingsColorInputHslError => 'Use H 0–360 and S/L 0–100.';

  @override
  String get settingsColorInputHexError => 'Use 3 or 6 hex digits.';

  @override
  String get settingsColorPickerReset => 'Reset';

  @override
  String get settingsColorPickerRouteLabel => 'Shell accent color picker';

  @override
  String get settingsColorPickerTitle => 'Accent color';

  @override
  String get settingsColorWheelNextHue => 'Next hue';

  @override
  String get settingsColorWheelPreviousHue => 'Previous hue';

  @override
  String get settingsColorWheelSemanticsLabel => 'Shell accent color';

  @override
  String get settingsConnect => 'Connect';

  @override
  String get settingsConnected => 'Connected';

  @override
  String get settingsConnectedDisplaysDescription =>
      'Resolution, refresh rate, and scale for every output.';

  @override
  String get settingsConnectedDisplaysTitle => 'Connected displays';

  @override
  String get settingsCursorSize => 'Cursor size';

  @override
  String get settingsCursorTitle => 'Cursor';

  @override
  String get settingsCursorTheme => 'Cursor theme';

  @override
  String get settingsCursorImport => 'Import cursor ZIP';

  @override
  String get settingsCursorImporting => 'Importing…';

  @override
  String get settingsCursorImportFailed =>
      'The cursor theme could not be imported.';

  @override
  String get settingsCursorRemove => 'Remove imported cursor theme';

  @override
  String get settingsCursorRemoveFailed =>
      'The imported cursor theme could not be removed.';

  @override
  String get settingsCursorAllowApplications =>
      'Allow applications to show their own cursor';

  @override
  String get settingsCursorAllowApplicationsDescription =>
      'Wayland and X11 applications can provide cursor artwork. Turn this off to always use the selected Denial theme.';

  @override
  String get settingsDashboardOverlayDescription =>
      'Position the desktop dashboard.';

  @override
  String get settingsDashboardOverlayTitle => 'Dashboard';

  @override
  String get settingsDisconnect => 'Disconnect';

  @override
  String get settingsApplying => 'Applying…';

  @override
  String get settingsApplyDisplayConfiguration => 'Apply changes';

  @override
  String get settingsDisplayApplyPersistentHint =>
      'Keep changes to update this session and outputs.conf.';

  @override
  String get settingsDisplayApplySessionHint =>
      'Keep changes to use them for this session.';

  @override
  String get settingsDisplayConfirmationTitle => 'Keep these display settings?';

  @override
  String settingsDisplayConfirmationMessage(int seconds) {
    return 'The previous display settings will be restored automatically in $seconds s.';
  }

  @override
  String get settingsDisplayKeepChanges => 'Keep changes';

  @override
  String get settingsDisplayRevertNow => 'Revert now';

  @override
  String get settingsDisplayArrangementSemantics =>
      'Monitor arrangement editor';

  @override
  String get settingsDisplayCanvasPanHint =>
      'Drag empty space to move the canvas. Use the mouse wheel to zoom.';

  @override
  String get settingsDisplayCanvasPanSemantics => 'Pannable monitor canvas';

  @override
  String get settingsDisplayArrangementTitle => 'Monitor configuration';

  @override
  String get settingsDisplayEnabled => 'Use this display';

  @override
  String get settingsDisplayEnabledDescription =>
      'Include this monitor in the desktop. At least one display must remain enabled.';

  @override
  String get settingsDisplayBrightnessDescription =>
      'Adjust the main display brightness.';

  @override
  String get settingsDisplayBrightnessTitle => 'Brightness';

  @override
  String settingsDisplayDetails(
    int width,
    int height,
    String refreshRate,
    String scale,
  ) {
    return '$width × $height · $refreshRate Hz · $scale×';
  }

  @override
  String get settingsDisplayInformationUnavailable =>
      'Display information is unavailable.';

  @override
  String get settingsDisplaysDescription =>
      'Review connected outputs and control screen brightness.';

  @override
  String get settingsDisplaysSection => 'Displays & video';

  @override
  String get settingsDisplaysTitle => 'Displays and video.';

  @override
  String settingsDisplayPosition(int x, int y) {
    return 'Position $x, $y';
  }

  @override
  String get settingsDisplayPrimary => 'Primary display';

  @override
  String get settingsDisplayPrimaryAutomatic =>
      'Automatic (highest refresh rate)';

  @override
  String get settingsDisplayPrimaryHint =>
      'Shell surfaces open on the primary display. Automatic uses the enabled display with the highest refresh rate.';

  @override
  String get settingsDisplayRefreshRate => 'Refresh rate';

  @override
  String get settingsDisplayResolution => 'Resolution';

  @override
  String get settingsDisplayRotation => 'Rotation';

  @override
  String get settingsDisplayRotationNormal => 'Landscape';

  @override
  String get settingsDisplayRotation90 => '90° counterclockwise';

  @override
  String get settingsDisplayRotation180 => 'Upside down';

  @override
  String get settingsDisplayRotation270 => '90° clockwise';

  @override
  String get settingsDisplayScrollingLayoutAxis => 'Scrolling layout axis';

  @override
  String get settingsDisplayScrollingLayoutAxisDescription =>
      'Choose how scrolling windows are arranged on this display.';

  @override
  String get settingsDisplayScrollingLayoutAxisAuto =>
      'Automatic (follows rotation)';

  @override
  String get settingsDisplayScrollingLayoutAxisHorizontal => 'Horizontal';

  @override
  String get settingsDisplayScrollingLayoutAxisVertical => 'Vertical';

  @override
  String get settingsDisplayScale => 'Scale';

  @override
  String get settingsDisplayScaleInvalid => 'Enter a value from 50 to 600.';

  @override
  String get settingsDisplayScalePreset => 'Presets';

  @override
  String get settingsDisplayScaleRange =>
      'Enter 50–600%. Values are rounded to the nearest supported scale. Below 100% may look softer.';

  @override
  String get settingsDisplayVariableRefreshRate =>
      'Variable refresh rate (VRR)';

  @override
  String get settingsDisplayVariableRefreshRateDescription =>
      'Match the monitor refresh rate to rendered content.';

  @override
  String get settingsDisplayZoomFit => 'Fit all monitors';

  @override
  String get settingsDisplayZoomIn => 'Zoom in';

  @override
  String settingsDisplayZoomLevel(int percent) {
    return 'Canvas zoom $percent%';
  }

  @override
  String get settingsDisplayZoomOut => 'Zoom out';

  @override
  String get settingsLoadingDisplays => 'Loading monitor configuration…';

  @override
  String get settingsMonitorDragHint =>
      'Drag to arrange, or use the arrow keys to move.';

  @override
  String settingsMonitorSemantics(String name) {
    return 'Monitor $name';
  }

  @override
  String get settingsEdgeDistance => 'Edge distance';

  @override
  String get settingsFocusedWindows => 'Focused windows';

  @override
  String get settingsFontCatalogLoading => 'Finding installed fonts…';

  @override
  String get settingsFontDescription =>
      'Use the system default or an installed font across the Denial shell.';

  @override
  String get settingsFontFamily => 'Font family';

  @override
  String get settingsFontSystemDefault => 'System default';

  @override
  String get settingsFocusedWindowBorder =>
      'Highlight the focused window border';

  @override
  String get settingsFocusedWindowBorderDescription =>
      'Turn this off to keep focused and unfocused window borders the same colour.';

  @override
  String get settingsHeaderContext => 'DENIAL / SYSTEM';

  @override
  String get settingsHeaderLogoSemanticsLabel => 'Denial';

  @override
  String get settingsHeight => 'Height';

  @override
  String get settingsHoverTrigger => 'Open on edge hover';

  @override
  String get settingsHoverTriggerDescription =>
      'Reveal this panel when the pointer reaches its screen edge.';

  @override
  String get settingsHudOverlayDescription =>
      'Position volume and brightness feedback.';

  @override
  String get settingsHudOverlayTitle => 'System level display';

  @override
  String get settingsDisplayOffTimeout => 'Turn displays off after';

  @override
  String get settingsIdleInhibitDescription =>
      'Application activity such as video playback can temporarily pause these timers.';

  @override
  String get settingsIdleInhibitSemantics =>
      'Applications may pause automatic idle actions';

  @override
  String get settingsInactivityTimeout => 'Inactivity timeout';

  @override
  String get settingsLockTimeout => 'Lock after';

  @override
  String get settingsLauncherOverlayDescription =>
      'Position the application launcher.';

  @override
  String get settingsLauncherOverlayTitle => 'Applications';

  @override
  String get settingsLanguageDescription =>
      'System default follows your desktop language. Changes apply immediately.';

  @override
  String get settingsLanguageEnglish => 'English';

  @override
  String get settingsLanguageInterfaceTitle => 'Interface language';

  @override
  String get settingsLanguageSection => 'Language';

  @override
  String get settingsLanguageSelectorSemantics => 'Denial interface language';

  @override
  String get settingsLanguageSimplifiedChinese => '简体中文';

  @override
  String get settingsLanguageSystemDefault => 'System default';

  @override
  String get settingsLanguageTitle => 'Choose the language Denial uses.';

  @override
  String get settingsKeyboardSection => 'Input';

  @override
  String get settingsKeyboardTitle =>
      'Configure the physical keyboard used by Flutter, Wayland, and Xwayland.';

  @override
  String get settingsKeyboardLayoutsTitle => 'Layouts and variants';

  @override
  String get settingsKeyboardLayoutsDescription =>
      'Enter layouts in switching order. Add a variant after a colon, for example us, de:nodeadkeys.';

  @override
  String get settingsKeyboardLayoutsLabel => 'Layouts';

  @override
  String get settingsKeyboardLayoutsHint => 'us, de:nodeadkeys';

  @override
  String get settingsKeyboardOptionsLabel => 'XKB options';

  @override
  String get settingsKeyboardOptionsHint => 'compose:menu, caps:escape';

  @override
  String get settingsKeyboardOptionsDescription =>
      'Comma-separated options enable Compose, alternate group shortcuts, Caps remapping, and other XKB behavior.';

  @override
  String get settingsKeyboardRepeatTitle => 'Key repeat';

  @override
  String get settingsKeyboardRepeatDelay => 'Delay';

  @override
  String get settingsKeyboardRepeatRate => 'Rate';

  @override
  String get settingsKeyboardSwitchingTitle => 'Layout switching';

  @override
  String get settingsKeyboardActiveLayout => 'Active layout';

  @override
  String get settingsKeyboardSwitchingShortcut =>
      'Super+Space selects the next layout. Add Shift to select the previous one.';

  @override
  String get settingsKeyboardApply => 'Apply keyboard settings';

  @override
  String get settingsKeyboardApplying => 'Applying…';

  @override
  String get settingsKeyboardLoading =>
      'Reading the compositor keyboard configuration…';

  @override
  String get settingsKeyboardInvalidLayouts =>
      'Enter at least one valid XKB layout.';

  @override
  String get settingsTouchpadSection => 'Input';

  @override
  String get settingsTouchpadTitle => 'Tune mouse and touchpad behavior.';

  @override
  String get settingsTouchpadTapToClick => 'Tap to click';

  @override
  String get settingsTouchpadTapToClickDescription =>
      'Tap the touchpad to press the primary mouse button.';

  @override
  String get settingsTouchpadNaturalScroll => 'Reverse two-finger scrolling';

  @override
  String get settingsTouchpadNaturalScrollDescription =>
      'Move content in the same direction as your fingers.';

  @override
  String get settingsTouchpadScrollSpeed => 'Finger scroll speed';

  @override
  String get settingsTouchpadScrollingLayoutSwipeSpeed =>
      'Scrolling layout swipe speed';

  @override
  String get settingsMousePointerSpeed => 'Mouse pointer speed';

  @override
  String get settingsMouseAcceleration => 'Mouse acceleration';

  @override
  String get settingsMouseAccelerationDescription =>
      'Faster movements carry the pointer farther. Off keeps the pointer in step with your hand.';

  @override
  String get settingsShortcutsSection => 'Shortcuts';

  @override
  String get settingsShortcutsTitle =>
      'Choose what Denial does when a shortcut is pressed.';

  @override
  String settingsShortcutsConfigured(int count) {
    String _temp0 = intl.Intl.pluralLogic(
      count,
      locale: localeName,
      other: '$count shortcuts',
      one: '1 shortcut',
      zero: 'No shortcuts',
    );
    return '$_temp0';
  }

  @override
  String get settingsShortcutsAdd => 'Add shortcut';

  @override
  String get settingsShortcutsLoading =>
      'Reading shortcuts from the compositor…';

  @override
  String get settingsShortcutsUnavailable =>
      'The compositor shortcut configuration is unavailable.';

  @override
  String get settingsShortcutsRetry => 'Retry';

  @override
  String get settingsShortcutsEmpty =>
      'No shortcuts are configured. Add one to make an action easier to reach.';

  @override
  String settingsShortcutsRowSemantics(String shortcut, String action) {
    return '$shortcut, $action';
  }

  @override
  String settingsShortcutsDeleteTooltip(String shortcut) {
    return 'Delete $shortcut';
  }

  @override
  String get settingsShortcutEditorAddTitle => 'Add shortcut';

  @override
  String get settingsShortcutEditorEditTitle => 'Edit shortcut';

  @override
  String get settingsShortcutEditorDescription =>
      'Write a shortcut, choose what it runs, and let the compositor check it before saving.';

  @override
  String get settingsShortcutEditorShortcutLabel => 'Shortcut';

  @override
  String get settingsShortcutEditorShortcutHint => 'Super+K';

  @override
  String get settingsShortcutEditorShortcutExample =>
      'Examples: Super+K · Ctrl+Alt+Backspace · ThreeFingerSwipeLeft';

  @override
  String get settingsShortcutEditorSupportedInputs => 'Supported inputs';

  @override
  String get settingsShortcutEditorTargetLabel => 'Runs';

  @override
  String get settingsShortcutEditorTargetAction => 'Denial action';

  @override
  String get settingsShortcutEditorTargetApplication => 'Application';

  @override
  String get settingsShortcutEditorTargetProgram => 'Program';

  @override
  String get settingsShortcutEditorTargetShell => 'Shell command';

  @override
  String get settingsShortcutEditorProgramDescription =>
      'Run a program directly, without a shell. Every argument is passed exactly as written.';

  @override
  String get settingsShortcutEditorProgramLabel => 'Program';

  @override
  String get settingsShortcutEditorProgramHint => 'foot';

  @override
  String get settingsShortcutEditorArgumentsLabel => 'Arguments';

  @override
  String get settingsShortcutEditorAddArgument => 'Add argument';

  @override
  String get settingsShortcutEditorNoArguments => 'No arguments';

  @override
  String settingsShortcutEditorArgumentLabel(int index) {
    return 'Argument $index';
  }

  @override
  String get settingsShortcutEditorArgumentHint => '--option';

  @override
  String settingsShortcutEditorRemoveArgument(int index) {
    return 'Remove argument $index';
  }

  @override
  String get settingsShortcutEditorShellDescription =>
      'Run one command through sh -c. Shell variables, pipelines, redirects, and command chaining are supported.';

  @override
  String get settingsShortcutEditorShellCommandLabel => 'Shell command';

  @override
  String get settingsShortcutEditorShellCommandHint =>
      'grim -g \"\$(slurp)\" ~/Pictures/capture.png';

  @override
  String get settingsShortcutEditorChooseAction => 'Choose an action';

  @override
  String get settingsShortcutEditorChooseApplication => 'Choose an application';

  @override
  String settingsShortcutApplicationTarget(String desktopFileId) {
    return 'Application · $desktopFileId';
  }

  @override
  String get settingsShortcutEditorValidating =>
      'Checking with the compositor…';

  @override
  String settingsShortcutEditorValid(String shortcut) {
    return 'Recognized as $shortcut';
  }

  @override
  String settingsShortcutEditorConflict(String shortcut, String action) {
    return '$shortcut is already assigned to $action.';
  }

  @override
  String get settingsShortcutEditorSearch => 'Search';

  @override
  String get settingsShortcutEditorNoResults => 'No matching entries.';

  @override
  String get settingsShortcutEditorBack => 'Back to shortcut editor';

  @override
  String get settingsShortcutEditorDone => 'Done';

  @override
  String get settingsShortcutEditorCancel => 'Cancel';

  @override
  String get settingsShortcutEditorSave => 'Save';

  @override
  String get settingsShortcutEditorSaving => 'Saving…';

  @override
  String get settingsShortcutEditorDelete => 'Delete';

  @override
  String get settingsShortcutGestureThreeFingerSwipeUp =>
      'Three-finger swipe up';

  @override
  String get settingsShortcutGestureThreeFingerSwipeLeft =>
      'Three-finger swipe left';

  @override
  String get settingsShortcutGestureThreeFingerSwipeRight =>
      'Three-finger swipe right';

  @override
  String get settingsShortcutGestureFourFingerSwipeLeft =>
      'Four-finger swipe left';

  @override
  String get settingsShortcutGestureFourFingerSwipeRight =>
      'Four-finger swipe right';

  @override
  String get settingsShortcutGestureFourFingerSwipeUp => 'Four-finger swipe up';

  @override
  String get settingsShortcutGestureFourFingerSwipeDown =>
      'Four-finger swipe down';

  @override
  String get settingsShortcutInputCategoryModifier => 'Modifier';

  @override
  String get settingsShortcutInputCategoryNavigation => 'Navigation';

  @override
  String get settingsShortcutInputCategoryEditing => 'Editing';

  @override
  String get settingsShortcutInputCategoryPunctuation => 'Punctuation';

  @override
  String get settingsShortcutInputCategoryFunction => 'Function';

  @override
  String get settingsShortcutInputCategoryMedia => 'Media';

  @override
  String get settingsShortcutInputCategoryHardware => 'Hardware';

  @override
  String get settingsShortcutInputCategorySpecial => 'Special';

  @override
  String get settingsShortcutInputCategoryGesture => 'Gesture';

  @override
  String get settingsShortcutActionShutdown => 'Shut down';

  @override
  String get settingsShortcutActionOpenApplications => 'Open applications';

  @override
  String get settingsShortcutActionOpenDashboard => 'Open dashboard';

  @override
  String get settingsShortcutActionOpenSettings => 'Open Settings';

  @override
  String get settingsShortcutActionOpenOverview => 'Open overview';

  @override
  String get settingsShortcutActionToggleVerticalMaximize =>
      'Maximize vertically';

  @override
  String get settingsShortcutActionWindowSwitcher => 'Switch windows';

  @override
  String get settingsShortcutActionOpenClipboard => 'Open clipboard';

  @override
  String get settingsShortcutActionCaptureRegion => 'Capture region';

  @override
  String get settingsShortcutActionCloseWindow => 'Close window';

  @override
  String get settingsShortcutActionMinimizeWindow => 'Minimize window';

  @override
  String get settingsShortcutActionMinimizeAllWindows => 'Minimize all windows';

  @override
  String get settingsShortcutActionToggleMaximize => 'Maximize or restore';

  @override
  String get settingsShortcutActionToggleFullscreen =>
      'Enter or leave fullscreen';

  @override
  String get settingsShortcutActionToggleWindowAlwaysOnTop =>
      'Toggle always on top';

  @override
  String get settingsShortcutActionReleasePointer => 'Release pointer';

  @override
  String get settingsShortcutActionLockScreen => 'Lock screen';

  @override
  String get settingsShortcutActionVolumeUp => 'Increase volume';

  @override
  String get settingsShortcutActionVolumeDown => 'Decrease volume';

  @override
  String get settingsShortcutActionVolumeMute => 'Mute or unmute';

  @override
  String get settingsShortcutActionBrightnessUp => 'Increase brightness';

  @override
  String get settingsShortcutActionBrightnessDown => 'Decrease brightness';

  @override
  String get settingsShortcutActionNextKeyboardLayout => 'Next keyboard layout';

  @override
  String get settingsShortcutActionPreviousKeyboardLayout =>
      'Previous keyboard layout';

  @override
  String get settingsShortcutActionFocusLeft => 'Focus window left';

  @override
  String get settingsShortcutActionFocusRight => 'Focus window right';

  @override
  String get settingsShortcutActionFocusUp => 'Focus window above';

  @override
  String get settingsShortcutActionFocusDown => 'Focus window below';

  @override
  String get settingsShortcutActionSwapLeft => 'Swap window left';

  @override
  String get settingsShortcutActionSwapRight => 'Swap window right';

  @override
  String get settingsShortcutActionSwapUp => 'Swap window upward';

  @override
  String get settingsShortcutActionSwapDown => 'Swap window downward';

  @override
  String get settingsShortcutActionPreviousWorkspace => 'Previous workspace';

  @override
  String get settingsShortcutActionNextWorkspace => 'Next workspace';

  @override
  String get settingsShortcutActionMoveToPreviousWorkspace =>
      'Move window to previous workspace';

  @override
  String get settingsShortcutActionMoveToNextWorkspace =>
      'Move window to next workspace';

  @override
  String settingsShortcutActionSwitchWorkspace(int workspace) {
    return 'Switch to workspace $workspace';
  }

  @override
  String settingsShortcutActionMoveToWorkspace(int workspace) {
    return 'Move window to workspace $workspace';
  }

  @override
  String get settingsLayoutDescription =>
      'Control the spacing reserved around ordinary and maximized windows.';

  @override
  String get settingsLayoutSection => 'Desktop layout';

  @override
  String get settingsLayoutTitle => 'Give every window room to breathe.';

  @override
  String get settingsWindowLayoutDescription =>
      'Stacking lets windows overlap. Tiling divides the desktop dynamically. Scrolling follows focus along a strip; its axis is configured per display and follows rotation by default.';

  @override
  String get settingsWindowLayoutDwindle => 'Tiling';

  @override
  String get settingsWindowLayoutStacking => 'Stacking';

  @override
  String get settingsWindowLayoutScrolling => 'Scrolling';

  @override
  String get settingsWindowLayoutTitle => 'Window layout';

  @override
  String get settingsScrollingLayoutWheelTitle => 'Super + mouse wheel';

  @override
  String get settingsScrollingLayoutWheelDescription =>
      'Hold Super and turn the mouse wheel to scroll the window strip.';

  @override
  String get settingsScrollingLayoutWheelSpeed => 'Wheel speed';

  @override
  String get settingsScrollingLayoutWheelUpDirection => 'Wheel up moves';

  @override
  String get settingsScrollingLayoutWheelUpLeft => 'Left';

  @override
  String get settingsScrollingLayoutWheelUpRight => 'Right';

  @override
  String get settingsWorkspacesTitle => 'Workspaces';

  @override
  String get settingsWorkspacesEnable => 'Enable workspaces';

  @override
  String get settingsWorkspacesDescription =>
      'Each monitor switches workspaces independently. Minimized windows remain available across every workspace on their monitor.';

  @override
  String get settingsWorkspaceCount => 'Workspace count';

  @override
  String get settingsWorkspaceSwitchingOrientation => 'Switching direction';

  @override
  String get settingsWorkspaceSwitchingHorizontal => 'Horizontal';

  @override
  String get settingsWorkspaceSwitchingVertical => 'Vertical';

  @override
  String get themeAppIconColors => 'App icon colors';

  @override
  String get themeAppIconHighlight => 'Highlight color';

  @override
  String get themeAppIconHighlightDescription => 'For app icons only.';

  @override
  String get themeAppIconPack => 'App icon pack';

  @override
  String get themeColorsGlass => 'Glass';

  @override
  String get themeColorsGray => 'Gray';

  @override
  String get themeColorsHighlight => 'Highlight';

  @override
  String get themeColorsOriginal => 'Original';

  @override
  String get themeColorsTinted => 'Tinted';

  @override
  String get themeDenialIcons => 'Denial\'s app icons';

  @override
  String get themeDenialIconsDark => 'Dark';

  @override
  String get themeDenialIconsHighlight => 'Highlight Denial\'s apps';

  @override
  String get themeDenialIconsHighlightDescription =>
      'While app icon colors are original.';

  @override
  String get themeDenialIconsLight => 'Light';

  @override
  String get themeHighlightAccent => 'Accent color';

  @override
  String get themeIsland => 'Island';

  @override
  String get themeIslandDown => 'Position';

  @override
  String get themeIslandDownDescription =>
      'Move it until the ring sits around the camera. Upright only.';

  @override
  String get themeIslandGlass => 'Glass when small too';

  @override
  String get themeIslandGlassDescription =>
      'For a camera hidden under the screen. Only when the transparent material is glass.';

  @override
  String get themeIslandMusic => 'Music';

  @override
  String get themeIslandNotifications => 'Notifications';

  @override
  String get themeIslandOngoing => 'Calls, recording and flashlight';

  @override
  String get themeIslandPower => 'Charging and unlocking';

  @override
  String get themeIslandSize => 'Size';

  @override
  String get themeIslandStopRecording => 'Stop';

  @override
  String get themeIslandTurnOff => 'Turn off';

  @override
  String get themeIslandUnlocked => 'Unlocked';

  @override
  String get themeMotionArc => 'Arc';

  @override
  String get themeMotionBouncy => 'Bouncy';

  @override
  String get themeMotionBurst => 'Burst';

  @override
  String get themeMotionCalm => 'Calm';

  @override
  String get themeMotionCurtain => 'Curtain';

  @override
  String get themeMotionDeal => 'Deal';

  @override
  String get themeMotionDown => 'Down';

  @override
  String get themeMotionFall => 'Fall';

  @override
  String get themeMotionFlip => 'Flip';

  @override
  String get themeMotionFromBelow => 'From below';

  @override
  String get themeMotionFromMiddle => 'From the middle';

  @override
  String get themeMotionGather => 'Gather';

  @override
  String get themeMotionGrow => 'Grow';

  @override
  String get themeMotionLeft => 'Left';

  @override
  String get themeMotionPop => 'Pop';

  @override
  String get themeMotionQuick => 'Quick';

  @override
  String get themeMotionRain => 'Rain';

  @override
  String get themeMotionRight => 'Right';

  @override
  String get themeMotionRise => 'Rise';

  @override
  String get themeMotionShrink => 'Shrink';

  @override
  String get themeMotionSides => 'From the sides';

  @override
  String get themeMotionWhirl => 'Whirl';

  @override
  String get themeOnHandhelds => 'On phones and tablets.';

  @override
  String get themeOriginal => 'Denial';

  @override
  String get themeShapeCircle => 'Circle';

  @override
  String get themeShapeCookie => 'Cookie';

  @override
  String get themeShapeFlower => 'Flower';

  @override
  String get themeShapeHexagon => 'Hexagon';

  @override
  String get themeShapeRounded => 'Rounded square';

  @override
  String get themeShapeSquare => 'Square';

  @override
  String get themeShapeSquircle => 'Squircle';

  @override
  String get themeShapeTeardrop => 'Teardrop';

  @override
  String get themeStyleDial => 'Dial';

  @override
  String get themeStyleGlow => 'Glow';

  @override
  String get themeStyleRing => 'Ring';

  @override
  String get themeStyleSlim => 'Slim';

  @override
  String get themeStyleWave => 'Wave';

  @override
  String workspaceLabel(int workspace) {
    return 'Workspace $workspace';
  }

  @override
  String get workspaceActive => 'active';

  @override
  String get workspaceOccupied => 'occupied';

  @override
  String get workspaceEmpty => 'empty';

  @override
  String get settingsLiveBadge => 'LIVE';

  @override
  String get settingsLiveChangesSemanticsLabel =>
      'Changes are applied in real time';

  @override
  String get settingsLoadingAudio => 'Loading application audio…';

  @override
  String get settingsLockBackdropDescription =>
      'Control wallpaper darkness and blur while locked.';

  @override
  String get settingsLockBackdropTitle => 'Backdrop';

  @override
  String get settingsLockInformationDescription =>
      'Choose which useful details remain visible before sign-in.';

  @override
  String get settingsLockInformationTitle => 'Desktop status';

  @override
  String get settingsLockMotionDescription =>
      'Animate the desktop lock screen when it appears.';

  @override
  String get settingsLockMotionTitle => 'Lock screen motion';

  @override
  String get settingsLockPreviewDate => 'Thursday 23 July';

  @override
  String get settingsLockPreviewSemantics => 'Lock screen preview';

  @override
  String get settingsLockPreviewStatus => 'CPU 18% · GPU 12% · 52°C';

  @override
  String get settingsLockPreviewTime => '22:41';

  @override
  String get settingsLockScreenDescription =>
      'The main display presents an intentional sign-in stage while secondary displays remain calm and informative.';

  @override
  String get settingsLockScreenSection => 'Lock screen';

  @override
  String get settingsLockScreenTitle =>
      'A desktop lock screen, not a stretched phone.';

  @override
  String get settingsMasterOutputDescription =>
      'Set the current desktop output volume.';

  @override
  String get settingsMasterOutputTitle => 'Master output';

  @override
  String get settingsMaximizedSpacingDescription =>
      'Keep a small margin around maximized windows.';

  @override
  String get settingsMaximizedSpacingTitle => 'Maximized spacing';

  @override
  String get settingsDeveloperAutoReloadDescription =>
      'Let Denial watch the workspace and reload successful source changes. Available when the native tooling bridge is installed.';

  @override
  String get settingsDeveloperAutoReloadTitle => 'Reload when files change';

  @override
  String get settingsDeveloperBuildOptimized => 'Build & activate optimized';

  @override
  String get settingsDeveloperBuildRecoveryDescription =>
      'Promote the current workspace to an optimized shell, or return to a known working UI without restarting the Wayland session.';

  @override
  String get settingsDeveloperBuildRecoveryTitle => 'Build & recovery';

  @override
  String get settingsDeveloperDescription =>
      'Edit the complete Flutter desktop, reload it live, then promote it to an optimized build.';

  @override
  String get settingsDeveloperDiagnosticsTitle => 'Connection & diagnostics';

  @override
  String get settingsDeveloperEditorAttachDescription =>
      'Open the Flutter shell workspace in VSCodium, choose “Attach to Denial live UI” in Run and Debug, then save changed Dart files to reload the desktop. Native compositor changes require a normal rebuild.';

  @override
  String get settingsDeveloperEnableDescription =>
      'Run the selected workspace with the Dart VM service available for VSCodium and Flutter tooling.';

  @override
  String get settingsDeveloperEnableTitle => 'Enable live UI development';

  @override
  String get settingsDeveloperGeneration => 'Generation';

  @override
  String get settingsDeveloperHotReload => 'Hot reload';

  @override
  String get settingsDeveloperHotRestart => 'Hot restart';

  @override
  String get settingsDeveloperLiveControlsTitle => 'Live session';

  @override
  String get settingsDeveloperModeCustom => 'Custom optimized';

  @override
  String get settingsDeveloperModeLive => 'Live development';

  @override
  String get settingsDeveloperModeOfficial => 'Official optimized';

  @override
  String get settingsDeveloperModeUnavailable => 'Connecting';

  @override
  String get settingsDeveloperNoDiagnostics => 'No diagnostics reported.';

  @override
  String get settingsDeveloperPerformanceWarning =>
      'Live development uses a JIT Flutter engine and debug checks. Frame pacing and game performance will be lower until you return to an optimized build.';

  @override
  String get settingsDeveloperRefreshStatus => 'Refresh status';

  @override
  String get settingsDeveloperRestoreOfficial => 'Restore official UI';

  @override
  String get settingsDeveloperRevertLastWorking => 'Revert last working';

  @override
  String get settingsDeveloperRuntimeTitle => 'Flutter shell runtime';

  @override
  String get settingsDeveloperSection => 'Developer';

  @override
  String get settingsDeveloperSetupAction => 'Create and start editable UI';

  @override
  String get settingsDeveloperSetupDescription =>
      'Clone the version-matched Denial source from GitHub into ~/DenialUI, prepare it with the pinned toolchain, and enter live development.';

  @override
  String get settingsDeveloperSetupRunning =>
      'Preparing the editable UI. The shell will switch automatically when it is ready…';

  @override
  String get settingsDeveloperSetupUnavailable =>
      'Install denial-ui-development to enable automatic setup.';

  @override
  String get settingsDeveloperUseWorkspace => 'Use this workspace';

  @override
  String get settingsDeveloperVmServiceTitle => 'Dart VM service';

  @override
  String get settingsDeveloperWaitingForStatus =>
      'Waiting for native runtime status…';

  @override
  String get settingsDeveloperWorkspaceDescription =>
      'Select a Flutter project containing pubspec.yaml and lib/main.dart. Source changes can replace any shell UI that does not require a new native protocol.';

  @override
  String get settingsDeveloperWorkspaceFieldLabel => 'Flutter source workspace';

  @override
  String get settingsDeveloperWorkspaceHint => '/home/you/DenialUI/dart_shell';

  @override
  String get settingsDeveloperWorkspaceNotReady => 'Needs setup';

  @override
  String get settingsDeveloperWorkspaceReady => 'Ready';

  @override
  String get settingsDeveloperWorkspaceTitle => 'Source workspace';

  @override
  String get settingsEnvironmentAdd => 'Add';

  @override
  String get settingsEnvironmentAddedStatus => 'Added to launched applications';

  @override
  String get settingsEnvironmentAddModeDescription =>
      'Inject a literal value when Denial executes an application. An empty value is preserved as an empty string.';

  @override
  String get settingsEnvironmentAllApplications => 'All applications';

  @override
  String get settingsEnvironmentAllApplicationsDescription =>
      'Default launch environment';

  @override
  String settingsEnvironmentApplicationInherited(int count) {
    return 'Inherits $count all-app rules';
  }

  @override
  String get settingsEnvironmentApplicationSearchHint =>
      'Search applications or desktop IDs';

  @override
  String get settingsEnvironmentApplicationsTitle => 'Applications';

  @override
  String get settingsEnvironmentApplicationsUnavailable =>
      'Installed applications could not be loaded.';

  @override
  String get settingsEnvironmentBackToApplications => 'Back to applications';

  @override
  String get settingsEnvironmentCancel => 'Cancel';

  @override
  String get settingsEnvironmentClearScope => 'Clear';

  @override
  String settingsEnvironmentDeleteVariable(String variable) {
    return 'Delete $variable';
  }

  @override
  String settingsEnvironmentEditVariable(String variable) {
    return 'Edit $variable';
  }

  @override
  String get settingsEnvironmentEditorDescription =>
      'Set a value, leave it empty to pass an empty string, or choose Remove to keep the variable out of the child process.';

  @override
  String settingsEnvironmentEditorEditTitle(String variable) {
    return 'Edit $variable';
  }

  @override
  String get settingsEnvironmentEditorTitle => 'Add an override';

  @override
  String get settingsEnvironmentEmptyDescription =>
      'Add a variable above to change the environment of subsequently launched applications.';

  @override
  String get settingsEnvironmentEmptyTitle => 'No overrides';

  @override
  String get settingsEnvironmentEmptyValue => 'Empty string';

  @override
  String get settingsEnvironmentHiddenStatus =>
      'Hidden from launched applications';

  @override
  String get settingsEnvironmentHide => 'Hide';

  @override
  String get settingsEnvironmentHideModeDescription =>
      'Strip an inherited variable immediately before exec. The application behaves as if that name was never exported.';

  @override
  String get settingsEnvironmentNameDuplicate =>
      'That variable already has an override.';

  @override
  String get settingsEnvironmentNameHint => 'e.g. MOZ_ENABLE_WAYLAND';

  @override
  String get settingsEnvironmentNameInvalid =>
      'Use letters, numbers, and underscores, beginning with a letter or underscore.';

  @override
  String get settingsEnvironmentNameLabel => 'Variable name';

  @override
  String get settingsEnvironmentNameRequired => 'Enter a variable name.';

  @override
  String get settingsEnvironmentOverridesDefault =>
      'Overrides the all-applications rule';

  @override
  String get settingsEnvironmentModeAdd => 'Add Variable';

  @override
  String get settingsEnvironmentModeHide => 'Hide Variable';

  @override
  String get settingsEnvironmentRemoveDescription =>
      'Denial will remove this inherited variable before starting the application.';

  @override
  String get settingsEnvironmentRemoveLabel =>
      'Remove from launched applications';

  @override
  String get settingsEnvironmentRemovedValue =>
      'Removed from child environment';

  @override
  String get settingsEnvironmentScopeDescription =>
      'These overrides apply only to applications and shortcut commands started by Denial. They affect subsequent launches, not XDG autostart entries, systemd services, D-Bus services, or Denial itself.';

  @override
  String get settingsEnvironmentScopeTitle => 'Launch scope';

  @override
  String get settingsEnvironmentSection => 'Applications';

  @override
  String get settingsEnvironmentTitle =>
      'Customize the environment of applications launched by Denial.';

  @override
  String get settingsEnvironmentUpdate => 'Update variable';

  @override
  String get settingsEnvironmentUnavailableApplication =>
      'Unavailable application';

  @override
  String get settingsEnvironmentValueHint => 'e.g. 1';

  @override
  String get settingsEnvironmentValueLabel => 'Value';

  @override
  String get settingsEnvironmentValueNul =>
      'Values cannot contain a NUL character.';

  @override
  String get settingsEnvironmentValueTooLong => 'The value is too long.';

  @override
  String settingsEnvironmentVariablesStatus(int count) {
    return '$count configured';
  }

  @override
  String get settingsEnvironmentVariablesTitle => 'Configured overrides';

  @override
  String settingsMinutes(int minutes) {
    return '$minutes min';
  }

  @override
  String get settingsNavigationAbout => 'About';

  @override
  String get settingsNavigationAnimations => 'Animations';

  @override
  String get settingsNavigationAppearance => 'Appearance';

  @override
  String get settingsNavigationAudio => 'Audio';

  @override
  String get settingsNavigationBluetooth => 'Bluetooth';

  @override
  String get settingsNavigationDesktopLayout => 'Desktop layout';

  @override
  String get settingsNavigationDeveloper => 'Developer';

  @override
  String get settingsNavigationEnvironment => 'App environment';

  @override
  String get settingsNavigationDisplays => 'Displays & video';

  @override
  String get settingsNavigationLanguage => 'Language';

  @override
  String get settingsNavigationKeyboard => 'Keyboard';

  @override
  String get settingsNavigationTouchpad => 'Mouse & touchpad';

  @override
  String get settingsNavigationShortcuts => 'Shortcuts';

  @override
  String get settingsNavigationLockScreen => 'Lock screen';

  @override
  String get settingsNavigationNetwork => 'Network';

  @override
  String get settingsNavigationOverlays => 'Overlays';

  @override
  String get settingsNavigationPower => 'Power';

  @override
  String get settingsNavigationSection => 'Settings';

  @override
  String get settingsNetworkDescription =>
      'Manage Wi-Fi and connect to nearby networks.';

  @override
  String get settingsNetworkSection => 'Network';

  @override
  String get settingsNetworkStatusCaptivePortal => 'Sign-in required';

  @override
  String get settingsNetworkStatusConnecting => 'Connecting…';

  @override
  String get settingsNetworkStatusDisabled => 'Wi-Fi is off';

  @override
  String get settingsNetworkStatusDisconnected => 'Disconnected';

  @override
  String get settingsNetworkStatusLimited => 'Limited connection';

  @override
  String get settingsNetworkStatusLocal => 'Local network only';

  @override
  String get settingsNetworkStatusOnline => 'Online';

  @override
  String get settingsNetworkStatusUnavailable => 'Network unavailable';

  @override
  String get settingsNetworkTitle => 'Network connections.';

  @override
  String get settingsNetworkUnavailable => 'Network controls are unavailable.';

  @override
  String get settingsNoApplicationAudio => 'No applications are playing audio.';

  @override
  String get settingsNoBluetoothDevices => 'No Bluetooth devices found.';

  @override
  String get settingsNoNetworks => 'No networks found.';

  @override
  String get settingsNotificationOverlayDescription =>
      'Position notification banners.';

  @override
  String get settingsNotificationOverlayTitle => 'Notifications';

  @override
  String get settingsOneHour => '1 hour';

  @override
  String get settingsOuterPadding => 'Outer padding';

  @override
  String get settingsOutputVolume => 'Output volume';

  @override
  String get settingsOverlaysDescription =>
      'Choose the position and size of launchers, notifications, and system feedback.';

  @override
  String get settingsOverlaysSection => 'Overlays';

  @override
  String get settingsOverlaysTitle => 'Put shell controls where they belong.';

  @override
  String get settingsPaired => 'Paired';

  @override
  String get settingsPanelMotionDescription =>
      'Tune the speed and travel of launcher and dashboard transitions.';

  @override
  String get settingsPanelMotionTitle => 'Panel motion';

  @override
  String get settingsPanelOpacity => 'Panel opacity';

  @override
  String get settingsPanelTravel => 'Panel travel';

  @override
  String get settingsPasswordRequired => 'Password required';

  @override
  String settingsPercent(int percent) {
    return '$percent%';
  }

  @override
  String settingsPixels(int pixels) {
    return '$pixels px';
  }

  @override
  String get settingsPowerDescription =>
      'Control display timeout behavior and idle inhibition.';

  @override
  String get settingsPowerSection => 'Power';

  @override
  String get settingsPowerTitle => 'Power that respects your workflow.';

  @override
  String get settingsRefresh => 'Refresh';

  @override
  String get settingsResetPage => 'Reset page';

  @override
  String get settingsScan => 'Scan';

  @override
  String get settingsScanning => 'Scanning…';

  @override
  String get settingsScreenAnchor => 'Screen anchor';

  @override
  String get settingsShapeDescription =>
      'Scale every shell corner while preserving the hierarchy between windows, panels, cards, and controls.';

  @override
  String get settingsShapeTitle => 'Shape';

  @override
  String get settingsCornerRoundness => 'Corner roundness';

  @override
  String get settingsColorSchemeTitle => 'Colour scheme';

  @override
  String get settingsColorSchemeDark => 'Dark';

  @override
  String get settingsColorSchemeLight => 'Light';

  @override
  String get settingsColorSchemeNoPreference => 'No preference';

  @override
  String get settingsColorSchemeDescription =>
      'Use the same colour scheme across Denial and supported applications.';

  @override
  String get settingsColorSchemeNoPreferenceDescription =>
      'Denial keeps its default dark appearance while applications choose their own.';

  @override
  String get settingsShellAccentChoose => 'Choose accent color';

  @override
  String get settingsShellAccentCustom => 'Custom color';

  @override
  String get settingsShellAccentDescription =>
      'The accent colors focused windows, controls, and active shell surfaces.';

  @override
  String get settingsShellAccentTitle => 'Shell accent';

  @override
  String get settingsShellAccentWallpaper => 'From wallpaper';

  @override
  String get settingsShowSystemStatus => 'Show performance and power status';

  @override
  String get settingsShowSystemStatusDescription =>
      'Show CPU, GPU, battery, and temperature information on the desktop lock screen.';

  @override
  String settingsSignalStrength(int strength) {
    return 'Signal: $strength%';
  }

  @override
  String get settingsStorageLocation =>
      'Settings are stored in\n~/.config/denial/settings.json';

  @override
  String get settingsSystemBarCloneHint =>
      'Each selected display gets its own bar. The bar never spans displays.';

  @override
  String get settingsSystemBarDescription =>
      'Place the bar on any edge and show an independent copy on every selected display.';

  @override
  String settingsSystemBarDisplayDetails(int width, int height, String scale) {
    return '$width × $height · $scale×';
  }

  @override
  String settingsSystemBarDisplayNotSelectedSemantics(String displayName) {
    return 'System bar not shown on $displayName';
  }

  @override
  String settingsSystemBarDisplaySelectedSemantics(String displayName) {
    return 'System bar shown on $displayName';
  }

  @override
  String get settingsSystemBarDisplaysLabel => 'DISPLAYS';

  @override
  String settingsSystemBarDisplaysSelected(int count) {
    String _temp0 = intl.Intl.pluralLogic(
      count,
      locale: localeName,
      other: '$count displays selected',
      one: '1 display selected',
    );
    return '$_temp0';
  }

  @override
  String get settingsSystemBarEdgeBottom => 'Bottom';

  @override
  String get settingsSystemBarEdgeLabel => 'EDGE';

  @override
  String get settingsSystemBarEdgeLeft => 'Left';

  @override
  String get settingsSystemBarEdgeRight => 'Right';

  @override
  String get settingsSystemBarEdgeTop => 'Top';

  @override
  String get settingsSystemBarLastDisplayHint =>
      'Select another display before removing this one.';

  @override
  String get settingsSystemBarMainDisplay => 'MAIN';

  @override
  String get settingsSystemBarTitle => 'Desktop system bar';

  @override
  String get settingsSystemBarUnavailable =>
      'Display information is not available yet.';

  @override
  String get settingsTwoHours => '2 hours';

  @override
  String get settingsSuspendTimeout => 'Suspend after';

  @override
  String get settingsUnfocusedWindows => 'Unfocused windows';

  @override
  String get settingsUseSystemWallpaper => 'Use system wallpaper';

  @override
  String get settingsUseSystemWallpaperDescription =>
      'The lock screen follows wallpaper changes and per-output assignments.';

  @override
  String get settingsWallpaperChoose => 'Change';

  @override
  String get settingsWallpaperDescription =>
      'Choose the image shown behind the shell and on the lock screen.';

  @override
  String get settingsWallpaperPreviewSemantics => 'Current wallpaper preview';

  @override
  String get settingsWallpaperTitle => 'Wallpaper';

  @override
  String get settingsWidth => 'Width';

  @override
  String get settingsWifiEnabled => 'Wi-Fi enabled';

  @override
  String get settingsWifiEnabledDescription =>
      'Allow Denial to scan for and connect to wireless networks.';

  @override
  String get settingsWifiTitle => 'Wi-Fi';

  @override
  String get settingsWindowCloseEffectDescription =>
      'Choose the animation used when a desktop window closes.';

  @override
  String get settingsWindowCloseEffectTitle => 'Window closing effect';

  @override
  String get settingsWindowMinimizationDescription =>
      'Keep minimized windows as live previews on the desktop, or glide them beyond the screen edge until restored.';

  @override
  String get settingsWindowMinimizationDesktop => 'On desktop';

  @override
  String get settingsWindowMinimizationOffscreen => 'Off-screen';

  @override
  String get settingsWindowMinimizationTitle => 'Window minimization';

  @override
  String get settingsWindowOpacityDescription =>
      'Control the opacity of focused and unfocused windows.';

  @override
  String get settingsWindowOpacityTitle => 'Window opacity';

  @override
  String shortDate(String weekday, int day, String month) {
    return '$weekday $day $month';
  }

  @override
  String statusBarLiveTime(String time) {
    return '$time · LIVE';
  }

  @override
  String get statusUnknown => 'Unknown';

  @override
  String get statusWaiting => 'Waiting';

  @override
  String temperatureCelsius(int temperature) {
    return '$temperature°C';
  }

  @override
  String get thermalSensorCpu => 'CPU';

  @override
  String get thermalSensorExp2 => 'EXP2';

  @override
  String get thermalSensorPmic => 'PMIC';

  @override
  String get thermalSensorSvooc => 'SVOOC';

  @override
  String timeHoursMinutes(String hour, String minute) {
    return '$hour:$minute';
  }

  @override
  String get valueUnavailable => '--.-';

  @override
  String voltageVolts(String voltage) {
    return '$voltage V';
  }

  @override
  String get callVolumeTitle => 'In-call volume';

  @override
  String get alarmVolumeTitle => 'Alarm volume';

  @override
  String get ringVolumeTitle => 'Ring volume';

  @override
  String get quickSettingsSound => 'Sound';

  @override
  String get quickSettingsCall => 'Call';

  @override
  String get quickSettingsMedia => 'Media';

  @override
  String get quickSettingsNotificationVolume => 'Alerts';

  @override
  String get quickSettingsAlarm => 'Alarm';

  @override
  String get quickSettingsRing => 'Ringtone';

  @override
  String get volumeTitle => 'Volume';

  @override
  String get wallpaperAlignBottom => 'Bottom';

  @override
  String get wallpaperAlignHorizontalCenter => 'Horizontal center';

  @override
  String get wallpaperAlignLeft => 'Left';

  @override
  String get wallpaperAlignRight => 'Right';

  @override
  String get wallpaperAlignTop => 'Top';

  @override
  String get wallpaperAlignVerticalCenter => 'Vertical center';

  @override
  String get wallpaperAllDisplays => 'All displays';

  @override
  String get wallpaperApplyAllDisplays => 'Apply to all displays';

  @override
  String wallpaperApplyCandidate(String wallpaperName) {
    return 'Apply $wallpaperName';
  }

  @override
  String wallpaperApplyDisplay(String displayName) {
    return 'Apply to $displayName';
  }

  @override
  String get wallpaperCloseSelector => 'Close wallpaper selector';

  @override
  String get wallpaperDarkness => 'Wallpaper darkness';

  @override
  String get wallpaperDarknessShort => 'Darkness';

  @override
  String get wallpaperDecodeError => 'This wallpaper could not be decoded.';

  @override
  String get wallpaperDefault => 'Default';

  @override
  String wallpaperDimensions(int width, int height) {
    return '$width × $height';
  }

  @override
  String get wallpaperFinding => 'Finding wallpapers…';

  @override
  String wallpaperFolderHint(String directory) {
    return 'Add your own wallpapers to $directory.';
  }

  @override
  String get wallpaperImageServerUnavailable =>
      'Online wallpapers are unavailable. Local wallpapers still work.';

  @override
  String get wallpaperPreviousPage => 'Previous wallpaper page';

  @override
  String get wallpaperNextPage => 'Next wallpaper page';

  @override
  String wallpaperPageNumber(int page) {
    return 'Page $page';
  }

  @override
  String wallpaperPageOfTotal(int page, int total) {
    return 'Page $page of $total';
  }

  @override
  String get wallpaperLayout => 'Preview layout';

  @override
  String get wallpaperLayoutGallery => 'Gallery';

  @override
  String get wallpaperLayoutGalleryDescription =>
      'Show full wallpaper previews';

  @override
  String get wallpaperLayoutStrips => 'Strips';

  @override
  String get wallpaperLayoutStripsDescription =>
      'Show cropped wallpaper strips';

  @override
  String get wallpaperMobileBackToSelection => 'Back to wallpaper selection';

  @override
  String get wallpaperMobileCenterPosition => 'Center';

  @override
  String get wallpaperMobileChoose => 'Choose a wallpaper';

  @override
  String get wallpaperMobileDone => 'Done';

  @override
  String get wallpaperMobileHideControls => 'Hide controls';

  @override
  String get wallpaperMobileHorizontalPosition => 'Horizontal';

  @override
  String get wallpaperMobilePlace => 'Set on';

  @override
  String get wallpaperMobilePlaceBoth => 'Both';

  @override
  String get wallpaperMobilePlaceHome => 'Home';

  @override
  String get wallpaperMobilePlaceLock => 'Lock screen';

  @override
  String get wallpaperMobilePosition => 'Position';

  @override
  String get wallpaperMobilePositionHint =>
      'Drag the wallpaper, then fine-tune its position';

  @override
  String get wallpaperMobileShowControls => 'Show controls';

  @override
  String get wallpaperMobileTitle => 'Wallpaper';

  @override
  String get wallpaperMobileVerticalPosition => 'Vertical';

  @override
  String get wallpaperNoneFound => 'No wallpapers found';

  @override
  String get wallpaperSearchHint => 'Search wallpapers';

  @override
  String get wallpaperSearchSemantics => 'Search wallpapers';

  @override
  String get wallpaperServiceUnavailable => 'Wallpaper service unavailable';

  @override
  String get wallpaperSpanAlignment => 'Image position';

  @override
  String get wallpaperTarget => 'Target';

  @override
  String get weekdayFriday => 'Friday';

  @override
  String get weekdayMonday => 'Monday';

  @override
  String get weekdaySaturday => 'Saturday';

  @override
  String get weekdaySunday => 'Sunday';

  @override
  String get weekdayThursday => 'Thursday';

  @override
  String get weekdayTuesday => 'Tuesday';

  @override
  String get weekdayWednesday => 'Wednesday';

  @override
  String get wifiAuthorizationMayBeRequired => 'Authorization may be required.';

  @override
  String get wifiCloseDetails => 'Close Wi-Fi details';

  @override
  String wifiConnectNetwork(String networkName, String status, int strength) {
    return 'Connect to $networkName, $status, signal $strength%';
  }

  @override
  String wifiDisconnectNetwork(String networkName) {
    return 'Disconnect from $networkName';
  }

  @override
  String get wifiDismissError => 'Dismiss Wi-Fi error';

  @override
  String wifiForgetNetwork(String networkName) {
    return 'Forget $networkName';
  }

  @override
  String get wifiHardwareBlocked => 'Wi-Fi is hardware blocked';

  @override
  String get wifiHardwareBlockedDescription =>
      'Enable the wireless hardware switch to continue.';

  @override
  String get wifiHardwareDisabled => 'Wi-Fi hardware disabled';

  @override
  String get wifiLimitedConnection => 'Limited connection';

  @override
  String get wifiLoadingService => 'Loading network service…';

  @override
  String get wifiLocalConnection => 'Local network';

  @override
  String get wifiLocalOnly => 'Local only';

  @override
  String wifiNamedStatus(String networkName, String status) {
    return '$networkName · $status';
  }

  @override
  String get wifiNoAdapter => 'No Wi-Fi adapter';

  @override
  String get wifiNoAdapterDescription =>
      'Wi-Fi controls will appear when an adapter is available.';

  @override
  String get wifiNoNetworks => 'No networks found';

  @override
  String get wifiNoNetworksDescription =>
      'Start a scan to find nearby networks.';

  @override
  String get wifiOff => 'Wi-Fi is off';

  @override
  String get wifiOffDescription => 'Turn it on to see nearby networks.';

  @override
  String get wifiOperationFailed => 'Wi-Fi could not complete the request.';

  @override
  String wifiPasswordField(String networkName) {
    return 'Password for $networkName';
  }

  @override
  String wifiPasswordFor(String networkName) {
    return 'Enter the password for $networkName';
  }

  @override
  String get wifiPasswordRequirements =>
      'Enter a password containing at least 8 characters.';

  @override
  String get wifiPermissionLimited => 'Network permissions are limited.';

  @override
  String get wifiSavedOutOfRange => 'Saved · out of range';

  @override
  String wifiSavedWithSecurity(String security) {
    return 'Saved · $security';
  }

  @override
  String get wifiScanNetworks => 'Scan for Wi-Fi networks';

  @override
  String get wifiScanningDescription =>
      'Nearby networks will appear automatically.';

  @override
  String get wifiScanningNetworks => 'Scanning for Wi-Fi networks…';

  @override
  String get wifiSecurityEnhancedOpen => 'Enhanced Open';

  @override
  String get wifiSecurityEnterprise => 'Enterprise';

  @override
  String get wifiSecurityOpen => 'Open';

  @override
  String get wifiSecurityUnsupported => 'Unsupported security';

  @override
  String get wifiSecurityWep => 'WEP';

  @override
  String get wifiSecurityWpa3Personal => 'WPA3 Personal';

  @override
  String get wifiSecurityWpaPersonal => 'WPA/WPA2 Personal';

  @override
  String get wifiServiceUnavailable => 'Network service is unavailable';

  @override
  String get wifiServiceUnavailableDescription =>
      'Wi-Fi controls will return when the network service starts.';

  @override
  String get wifiServiceUnavailableShort => 'Network unavailable';

  @override
  String get wifiSignInRequired => 'Sign-in required';

  @override
  String get wifiSignIn => 'Sign in';

  @override
  String get wifiSignInNotificationTitle => 'Sign in to the network';

  @override
  String wifiSignInNotificationBody(String network) {
    return '$network asks you to sign in before it gives internet access.';
  }

  @override
  String get wifiSignInNotificationBodyUnnamed =>
      'This network asks you to sign in before it gives internet access.';

  @override
  String get wifiTurnOff => 'Turn Wi-Fi off';

  @override
  String get wifiTurnOn => 'Turn Wi-Fi on';

  @override
  String get wifiWepRequirements =>
      'WEP keys must contain between 5 and 64 characters.';

  @override
  String windowSwitcherPosition(int position, int total) {
    return '$position / $total';
  }

  @override
  String windowSwitcherSelected(String windowTitle) {
    return 'Selected $windowTitle';
  }

  @override
  String windowUntitled(int windowId) {
    return 'Window $windowId';
  }

  @override
  String get settingsGlassAdvanced => 'Glass tuning';

  @override
  String get settingsGlassReset => 'Reset glass';

  @override
  String get settingsGlassTuningDescription =>
      'Changes apply immediately. The defaults preserve the original glass effect.';

  @override
  String get settingsGlassBevelWidth => 'Bevel width';

  @override
  String get settingsGlassRefractionDepth => 'Refraction depth';

  @override
  String get settingsGlassRimWidth => 'Highlight width';

  @override
  String get settingsGlassRimFalloff => 'Highlight falloff';

  @override
  String get settingsGlassOppositeLight => 'Opposite-edge light';

  @override
  String settingsGlassRimPixels(String width) {
    return '$width px';
  }

  @override
  String get lockFingerprintNotRecognized => 'Fingerprint not recognized';

  @override
  String get fingerprintSection => 'Fingerprint';

  @override
  String get fingerprintPinPrompt =>
      'Enter your lock PIN to manage fingerprints.';

  @override
  String get fingerprintPin => 'PIN';

  @override
  String get fingerprintContinue => 'Continue';

  @override
  String get fingerprintDescription =>
      'Use your enrolled fingers to unlock Denial.';

  @override
  String get fingerprintEmptyTitle => 'No fingerprints enrolled';

  @override
  String get fingerprintEmptyDescription =>
      'Choose a finger below to enroll your first fingerprint.';

  @override
  String get fingerprintChooseFinger => 'Finger to enroll';

  @override
  String get fingerprintEnroll => 'Enroll fingerprint';

  @override
  String get fingerprintAdd => 'Add fingerprint';

  @override
  String get fingerprintPinNotSet => 'Set a lock PIN first.';

  @override
  String get fingerprintExpired => 'Enter your PIN again to continue.';

  @override
  String get fingerprintPreparing => 'Preparing the fingerprint reader…';

  @override
  String get fingerprintTouchSensor =>
      'Touch and lift your selected finger on the sensor.';

  @override
  String get fingerprintEnrolled =>
      'Fingerprint enrolled. You can now use it to unlock Denial.';

  @override
  String get fingerprintCancelled => 'Enrollment cancelled.';

  @override
  String get fingerprintDuplicate =>
      'This fingerprint is already enrolled. Choose another finger.';

  @override
  String get fingerprintRetry =>
      'Lift your finger and touch the sensor again, adjusting its position.';

  @override
  String get fingerprintUnavailable =>
      'Fingerprint management could not complete. Check the reader and try again.';

  @override
  String fingerprintProgress(int completed, int total) {
    return '$completed of $total scans';
  }

  @override
  String get fingerprintLeftThumb => 'Left thumb';

  @override
  String get fingerprintLeftIndex => 'Left index finger';

  @override
  String get fingerprintLeftMiddle => 'Left middle finger';

  @override
  String get fingerprintLeftRing => 'Left ring finger';

  @override
  String get fingerprintLeftLittle => 'Left little finger';

  @override
  String get fingerprintRightThumb => 'Right thumb';

  @override
  String get fingerprintRightIndex => 'Right index finger';

  @override
  String get fingerprintRightMiddle => 'Right middle finger';

  @override
  String get fingerprintRightRing => 'Right ring finger';

  @override
  String get fingerprintRightLittle => 'Right little finger';

  @override
  String get mobileData => 'Mobile data';

  @override
  String get mobileConnected => 'Connected';

  @override
  String get mobileDisconnected => 'Not connected';

  @override
  String get mobileUnavailable => 'Mobile network unavailable';

  @override
  String get mobileChangeFailed => 'Unable to change mobile data';

  @override
  String get simPinTitle => 'Unlock SIM';

  @override
  String simPinTitleSlot(int slot) {
    return 'Unlock SIM $slot';
  }

  @override
  String get simPinUnlock => 'Unlock SIM';

  @override
  String get simPinLater => 'Later';

  @override
  String get simPukRequired => 'SIM requires a PUK. Contact your carrier.';

  @override
  String get simLocked => 'SIM locked';

  @override
  String simPinRetries(int count) {
    return '$count attempts remaining';
  }

  @override
  String get settingsShortcutActionResizeGrowWidth => 'Grow window width';

  @override
  String get settingsShortcutActionResizeShrinkWidth => 'Shrink window width';

  @override
  String get settingsShortcutActionResizeGrowHeight => 'Grow window height';

  @override
  String get settingsShortcutActionResizeShrinkHeight => 'Shrink window height';

  @override
  String get settingsShortcutActionResetWindowHeight => 'Reset window height';

  @override
  String get settingsShortcutActionResetWindowWidth => 'Reset window width';

  @override
  String get settingsAppearanceTheme => 'Theme';

  @override
  String get settingsAppearanceWindows => 'Windows';

  @override
  String get settingsAppearanceTransparency => 'Transparency';

  @override
  String get settingsAppearanceAdvancedEffects => 'Advanced effects';

  @override
  String get settingsAppearanceAdvancedEffectsDescription =>
      'Color, optics, lighting and rendering.';

  @override
  String get settingsAppearanceCompositingDescription =>
      'Fine-tune where the effect is applied.';

  @override
  String get settingsAppearanceColorEffects => 'Color';

  @override
  String get settingsAppearanceOptics => 'Optics';

  @override
  String get settingsAppearanceLighting => 'Lighting';

  @override
  String get settingsAppearanceRendering => 'Rendering';

  @override
  String get settingsAppearanceCursorAdvanced => 'Application cursors';

  @override
  String get settingsAppearanceActions => 'Appearance actions';

  @override
  String get settingsResetAppearance => 'Reset appearance';

  @override
  String get settingsResetGlassEffects => 'Reset glass effects';

  @override
  String get settingsWallpaperDefault => 'Denial default';

  @override
  String get settingsWallpaperLive => 'Live / app-managed wallpaper';

  @override
  String get settingsWallpaperStatic => 'Static wallpaper';

  @override
  String get settingsWallpaperLiveDescription =>
      'A wallpaper app is drawing this desktop. Choosing a fallback image will not stop it.';

  @override
  String get settingsWallpaperChooseFallback => 'Choose fallback image';

  @override
  String get settingsWallpaperPreviewUnavailable => 'Preview unavailable';

  @override
  String get settingsWallpaperFallback => 'Fallback image';

  @override
  String settingsWallpaperDisplay(String name) {
    return 'Display · $name';
  }

  @override
  String get settingsWallpaperApplied => 'Applied wallpaper';

  @override
  String get settingsShortcutProviderUnavailable => 'Provider unavailable';

  @override
  String get welcomeStart => 'Welcome';

  @override
  String get welcomeGetStarted => 'Get started';

  @override
  String get welcomeStartDescription =>
      'Make yourself at home. We will walk through the essential shortcuts, help you choose a window layout, and make the desktop feel like yours. You can change these preferences later in Settings.';

  @override
  String get welcomeTitle => 'Welcome to Denial';

  @override
  String get welcomeShortcuts => 'Shortcuts';

  @override
  String get welcomeLayout => 'Layout';

  @override
  String get welcomeAppearance => 'Appearance';

  @override
  String get welcomeSupport => 'Support';

  @override
  String get welcomeNext => 'Next';

  @override
  String get welcomePrevious => 'Previous';

  @override
  String get welcomeFinish => 'Start using Denial';

  @override
  String get welcomeExitSetup => 'Exit setup';

  @override
  String get welcomeExit => 'Exit';

  @override
  String get welcomeCancel => 'Cancel';

  @override
  String get welcomeExitMessage =>
      'The setup won\'t appear again, you can open it from your launcher.';

  @override
  String get welcomeIntro =>
      'A different desktop. A few keys to make it yours.';

  @override
  String get welcomeShortcutsDescription =>
      'These are your current bindings. You can change them later in Settings → Shortcuts.';

  @override
  String get welcomeKill => 'Kill / close the focused window';

  @override
  String get welcomeMove => 'Move a window';

  @override
  String get welcomeResize => 'Resize a window';

  @override
  String get welcomeMoveGesture => 'Super + left-button drag';

  @override
  String get welcomeResizeGesture => 'Super + right-button drag';

  @override
  String get welcomePointerHint =>
      'Hold Super (the Windows key) and drag anywhere on a window. These pointer gestures are built in.';

  @override
  String get welcomeUnbound => 'Not assigned';

  @override
  String get welcomeRetry => 'Retry';

  @override
  String get welcomeShortcutsError => 'Your shortcuts could not be loaded.';

  @override
  String get welcomeLayoutTitle => 'Make room for the way you work.';

  @override
  String get welcomeInstant =>
      'Try a choice. Your desktop changes immediately.';

  @override
  String get welcomeStackingDescription => 'Place and overlap windows freely.';

  @override
  String get welcomeDwindleDescription =>
      'Windows tile into a balanced, branching layout.';

  @override
  String get welcomeScrollingDescription =>
      'A flowing strip of windows with room to keep going.';

  @override
  String get welcomeAppearanceTitle => 'A desktop that feels like you.';

  @override
  String get welcomeMaterial => 'Window material';

  @override
  String get welcomeGlass => 'Glass';

  @override
  String get welcomeBlur => 'Blur';

  @override
  String get welcomeNothing => 'None';

  @override
  String get welcomeTheme => 'Theme';

  @override
  String get welcomeLight => 'Light';

  @override
  String get welcomeDark => 'Dark';

  @override
  String get welcomeSupportTitle => 'Help Denial become what comes next.';

  @override
  String get welcomeSupportDescription =>
      'Denial is built with care, curiosity, and the belief that a desktop can be different. If it feels like home, your support helps keep it growing.';

  @override
  String get welcomeSupportOptional =>
      'Always optional. Thank you for giving Denial a place on your desktop.';

  @override
  String get welcomeDonate => 'Donate';

  @override
  String get welcomeSponsors => 'GitHub Sponsors';

  @override
  String get welcomeRepository => 'Explore Denial on GitHub';

  @override
  String get welcomeLinksPending => 'Donation links will be available soon.';

  @override
  String get welcomeLinkError =>
      'Could not open your browser. Please try again.';

  @override
  String get welcomeSaveError =>
      'Could not save setup completion. Please try again.';

  @override
  String get welcomeWorkspaceDisabled =>
      'Workspaces are currently disabled. Enable them in Settings → Layout to use these bindings.';

  @override
  String get welcomeDesktopUsage => 'Desktop essentials';

  @override
  String get welcomeWorkspaces => 'Workspaces';

  @override
  String get welcomeTiling => 'Tiling and keyboard control';

  @override
  String get polkitRunCommandAsAdministrator =>
      'Administrator authentication required.';

  @override
  String polkitRunCommandAsUser(String user) {
    return 'Authentication is required to run this command as $user.';
  }

  @override
  String get polkitAuthenticationRequired => 'Authentication is required.';

  @override
  String get polkitAuthenticationUnavailable =>
      'Authentication is unavailable.';

  @override
  String get polkitPassword => 'Password';

  @override
  String get polkitVerifying => 'Verifying…';

  @override
  String get polkitPreparing => 'Preparing…';

  @override
  String get polkitCapsLock => 'Caps Lock';

  @override
  String get polkitConfirm => 'Confirm';

  @override
  String get polkitContinue => 'Continue';

  @override
  String get polkitClose => 'Close';

  @override
  String get polkitLocked => 'Temporarily locked';

  @override
  String get accessAllow => 'Allow';

  @override
  String get accessAllowOnce => 'Allow once';

  @override
  String get accessAlwaysAllow => 'Always allow';

  @override
  String get accessDecline => 'Decline';

  @override
  String get accessNeverAllow => 'Never allow';

  @override
  String get accessDeclineOnce => 'Decline once';

  @override
  String get accessUnknownApp => 'An app';

  @override
  String get pluginsAppTitle => 'Denial Plugins';

  @override
  String get pluginsTitle => 'Plugins';

  @override
  String get pluginsInstalled => 'Installed';

  @override
  String get pluginsDiscover => 'Discover';

  @override
  String get pluginsActivity => 'Activity';

  @override
  String get pluginsLibrary => 'Library';

  @override
  String get pluginsPreferences => 'Preferences';

  @override
  String get pluginsSearchInstalled => 'Search installed';

  @override
  String get pluginsSearch => 'Search plugins';

  @override
  String get pluginsClearSearch => 'Clear search';

  @override
  String get pluginsAddTooltip => 'Add a plugin from a repository link';

  @override
  String get pluginsAddToolbar => 'Add Plugin';

  @override
  String get pluginsMoreActions => 'More actions';

  @override
  String get pluginsRefresh => 'Refresh';

  @override
  String get pluginsInstalledTitle => 'Installed plugins';

  @override
  String get pluginsInstalledDescription =>
      'Choose the plugins that make up your desktop.';

  @override
  String get pluginsNoneInstalled => 'No plugins installed';

  @override
  String get pluginsNoneInstalledDescription =>
      'Discover plugins for your desktop, or add one using a repository link.';

  @override
  String get pluginsDiscoverAction => 'Discover Plugins';

  @override
  String get pluginsUseDefaults => 'Use Denial defaults';

  @override
  String get pluginsNoMatches => 'No matching plugins';

  @override
  String get pluginsNoMatchesDescription =>
      'Try another name or clear your search.';

  @override
  String get pluginsAutomaticTitle => 'Included automatically';

  @override
  String get pluginsAutomaticDescription =>
      'These keep your selected plugins working.';

  @override
  String get pluginsDiscoverMore => 'Discover more plugins';

  @override
  String get pluginsPreparingDesktop => 'Preparing your desktop';

  @override
  String get pluginsPreparingDescription =>
      'Denial is getting everything ready. You can leave this window open or come back later.';

  @override
  String get pluginsTryAgain => 'Try again';

  @override
  String get pluginsFallbackDescription =>
      'Customize your desktop with this plugin.';

  @override
  String get pluginsSelected => 'Selected';

  @override
  String get pluginsNotSelected => 'Not selected';

  @override
  String get pluginsDesktopOptions => 'Desktop options';

  @override
  String get pluginsDesktopOptionsDescription =>
      'Updates, compatibility and recovery';

  @override
  String get pluginsCheckUpdates => 'Check for plugin updates';

  @override
  String get pluginsCheckCompatibility => 'Check compatibility';

  @override
  String get pluginsUndo => 'Undo last change';

  @override
  String get pluginsRestore => 'Restore default desktop';

  @override
  String get pluginsCheckSelection => 'Check your selection';

  @override
  String get pluginsStartupFailed => 'Saved plugins could not start';

  @override
  String get pluginsChangeFailed => 'Change couldn’t be completed';

  @override
  String get pluginsSelectionChanged => 'Your selection has changed';

  @override
  String get pluginsPaused => 'Your plugins are paused';

  @override
  String get pluginsPendingReady => 'Pending actions are ready';

  @override
  String get pluginsPreparingSupport => 'Preparing plugin support';

  @override
  String get pluginsViewDetails => 'View details';

  @override
  String get pluginsDiscard => 'Discard';

  @override
  String get pluginsSwitchNow => 'Switch now';

  @override
  String get pluginsDismissError => 'Dismiss error';

  @override
  String get pluginsInProgress => 'In progress';

  @override
  String get pluginsDiscoverTitle => 'Discover plugins';

  @override
  String get pluginsDiscoverDescription =>
      'Add new features and make your desktop your own.';

  @override
  String get pluginsNothingFound => 'Nothing found yet';

  @override
  String get pluginsNothingFoundDescription =>
      'Try another search, or add a plugin using its repository link.';

  @override
  String get pluginsOfficial => 'Made for Denial';

  @override
  String get pluginsCommunity => 'From the community';

  @override
  String get pluginsRefreshDiscoveries => 'Refresh discoveries';

  @override
  String get pluginsNoCommunity =>
      'No community plugins are listed yet. Add a plugin using its repository link.';

  @override
  String get pluginsAddRepository => 'Add from a repository';

  @override
  String get pluginsAddRepositoryDescription =>
      'Use a Git link to install a plugin from its developer.';

  @override
  String get pluginsAddLink => 'Add from a link';

  @override
  String get pluginsDiscoveryFailed =>
      'Some discoveries couldn’t be loaded. Try refreshing again.';

  @override
  String get pluginsByDenial => 'By Denial';

  @override
  String get pluginsCommunityPlugin => 'Community plugin';

  @override
  String get pluginsSelectedDesktop => 'Selected for your desktop';

  @override
  String get pluginsSelect => 'Select plugin';

  @override
  String get pluginsRecentActivity => 'Recent activity';

  @override
  String get pluginsActivityDescription =>
      'Installation progress and changes to your desktop.';

  @override
  String get pluginsNoActivity => 'No activity yet';

  @override
  String get pluginsNoActivityDescription =>
      'Plugin installations and desktop changes will appear here.';

  @override
  String get pluginsCompleted => 'Completed';

  @override
  String get pluginsNeedsAttention => 'Needs attention';

  @override
  String get pluginsNoCandidates =>
      'No plugin package candidates were found in this repository.';

  @override
  String get pluginsBringNew => 'Bring something new.';

  @override
  String get pluginsTrustDescription =>
      'Paste a repository link to find its plugins. Plugins become part of your desktop, so choose code you trust.';

  @override
  String get pluginsLocalDirectory => 'Local package or repository directory';

  @override
  String get pluginsRepositoryLink => 'Repository link';

  @override
  String get pluginsAdvancedOptions => 'Advanced options';

  @override
  String get pluginsGitRef => 'Branch, tag, or commit (optional)';

  @override
  String get pluginsLocalDevelopment => 'Local development';

  @override
  String get pluginsUseLocal => 'Use a local development checkout';

  @override
  String get pluginsChoose => 'Choose a plugin';

  @override
  String get pluginsIncludeDependencies =>
      'We’ll include anything this plugin needs automatically.';

  @override
  String get pluginsFinding => 'Finding plugins…';

  @override
  String get pluginsFind => 'Find plugins';

  @override
  String get pluginsAdd => 'Add plugin';

  @override
  String get pluginsYourPlugins => 'Your plugins';

  @override
  String get pluginsLogLoadFailed => 'The build log could not be loaded.';

  @override
  String get pluginsTechnicalDetails => 'Technical details';

  @override
  String get pluginsBuildLog => 'Build log';

  @override
  String get pluginsNoBuildOutput => 'No build output was recorded.';

  @override
  String get pluginsClose => 'Close';

  @override
  String get pluginsDone => 'Done';

  @override
  String get pluginsApply => 'Apply plugins';

  @override
  String get pluginsBuild => 'Build plugins';

  @override
  String get pluginsCheckChanges => 'Check your changes';

  @override
  String get pluginsEnable => 'Enable plugin';

  @override
  String get pluginsDisable => 'Disable plugin';

  @override
  String get pluginsUpdate => 'Update plugins';

  @override
  String get pluginsRebuild => 'Rebuild plugins';

  @override
  String get pluginsSetup => 'Set up plugins';

  @override
  String get pluginsChooseDefaults => 'Choose default plugins';

  @override
  String get pluginsActivityFallback => 'Plugin activity';

  @override
  String get pluginsWorking => 'Working on your changes';

  @override
  String get pluginsApplyChanges => 'Apply changes';

  @override
  String get pluginsApplyPending => 'Apply pending actions';

  @override
  String get pluginsApplySelectionUpdates =>
      'Apply your selection changes and pending updates to your desktop.';

  @override
  String get pluginsApplySelection =>
      'Apply your plugin selection changes to your desktop.';

  @override
  String get pluginsApplyUnchanged =>
      'Your switches are unchanged. Pending plugin updates need to be applied to your desktop.';

  @override
  String get pluginsStaleSelection =>
      'The selection changed elsewhere. Discard your draft to load the latest selection.';

  @override
  String get pluginsUpdated => 'Denial was updated.';

  @override
  String get pluginsFailureVersion =>
      'Your saved plugins were built for another Denial version. Rebuild them with the matching installed build tools.';

  @override
  String get pluginsFailurePanel =>
      'More than one desktop panel is selected. Keep one enabled, then apply again.';

  @override
  String get pluginsFailureConflict =>
      'Multiple plugins provide the same feature. Choose one, then apply again. Details identify the conflicting plugins.';

  @override
  String get pluginsFailureMissing =>
      'A required desktop feature is missing. Enable a plugin that provides it, then apply again.';

  @override
  String get pluginsFailureLogin =>
      'Log out and back into Denial once to finish the update. Your choices are saved.';

  @override
  String get pluginsFailureWorker =>
      'The background operation stopped unexpectedly. Check Activity before trying again.';

  @override
  String get pluginsFailureDownload =>
      'A download failed. Check your connection and try again.';

  @override
  String get pluginsFailureGeneric =>
      'This change could not be completed. Open details to see the cause.';

  @override
  String get pluginsToolsUnavailable =>
      'Plugin tools are temporarily unavailable. Retrying automatically.';

  @override
  String get pluginsDartCompatible => 'Compatible Dart is required';

  @override
  String get pluginsDartRequired => 'Dart is required';

  @override
  String get pluginsToolsAttention => 'Plugin tools need attention';

  @override
  String get pluginsSetupFailed =>
      'Preparation could not finish. See Activity for details, then try again.';

  @override
  String get pluginsWaitingStart => 'Waiting to start';

  @override
  String get pluginsCloseWhileWorking =>
      'You can close this window. We’ll keep going.';

  @override
  String get pluginsPreparingPlugins => 'Preparing your plugins';

  @override
  String get pluginsCheckingCompatibility => 'Checking plugin compatibility';

  @override
  String get pluginsPreparingBuild => 'Preparing your desktop build';

  @override
  String get pluginsCompilingSources => 'Compiling Dart sources';

  @override
  String get pluginsOptimizing => 'Optimizing and generating native code';

  @override
  String get pluginsPreparingAssets => 'Preparing assets';

  @override
  String get pluginsLoadingDesktop => 'Loading your saved desktop';

  @override
  String get pluginsCompilingDesktop => 'Compiling your desktop';

  @override
  String get pluginsVerifyingDesktop => 'Verifying your desktop';

  @override
  String get pluginsSwitchingPause => 'Switching when you pause';

  @override
  String get pluginsApplyingDesktop => 'Applying and checking your desktop';

  @override
  String get pluginsVerifyingTools => 'Verifying plugin tools';

  @override
  String get pluginsPreparingTools => 'Preparing plugin tools';

  @override
  String get pluginsConfigurationDescription =>
      'Choose plugins from your library, then apply your changes together. Denial takes care of preparing everything your desktop needs.\n\nYou can also add plugins using a repository link. Previous working desktops remain available in the desktop menu.';

  @override
  String pluginsSelectedCount(int count) {
    String _temp0 = intl.Intl.pluralLogic(
      count,
      locale: localeName,
      other: '$count selected',
      one: '1 selected',
      zero: '0 selected',
    );
    return '$_temp0';
  }

  @override
  String pluginsSwitchSemantics(String name) {
    return '$name plugin';
  }

  @override
  String pluginsCandidateLabel(String name, String path) {
    return '$name · $path';
  }

  @override
  String pluginsStepsComplete(int completed, int total) {
    return '$completed of $total steps complete';
  }

  @override
  String pluginsStep(int step, int total, String label) {
    return 'Step $step of $total · $label';
  }

  @override
  String pluginsElapsed(String stage, String clock) {
    return '$stage · $clock elapsed';
  }

  @override
  String pluginsInstalledVersion(String version) {
    return 'Denial $version is installed.';
  }

  @override
  String pluginsRebuildDescription(String introduction) {
    return '$introduction Rebuild your plugins to bring them back, with all their settings. No need to log out.';
  }

  @override
  String pluginsDartIncompatible(String installed, String constraint) {
    return 'Dart $installed is installed, but Denial requires $constraint. Install a compatible Dart package and make sure dart is available in PATH, then try again.';
  }

  @override
  String pluginsDartInstall(String expected) {
    return 'Install Dart with your system package manager. Denial recommends Dart $expected. Make sure dart is available in PATH, then try again.';
  }

  @override
  String pluginsProviderConflict(
    String feature,
    String plugins,
    String owner,
    int maximum,
  ) {
    return '$feature is provided by $plugins. $owner accepts at most $maximum providers. Disable extra plugins before applying.';
  }

  @override
  String pluginsProviderMissing(String owner, int minimum, String feature) {
    return '$owner needs at least $minimum providers for $feature. Enable a compatible plugin before applying.';
  }

  @override
  String pluginsInvalidDeclaration(String plugins) {
    return '$plugins has invalid compatibility declarations. Open details to see the cause.';
  }

  @override
  String get pluginsFailureDeclaration =>
      'Plugin compatibility information needs attention. Check your selection and open details before applying again.';

  @override
  String get pluginsDesktopFeature => 'Desktop';

  @override
  String get inputDeckTitle => 'Keyboard & touchpad display';

  @override
  String get inputDeckHeading => 'Keyboard & touchpad';

  @override
  String get inputDeckEnable => 'Use touch display as keyboard and touchpad';

  @override
  String get inputDeckUnavailable =>
      'Connect a touch display to configure this mode.';

  @override
  String inputDeckEnableDescription(String output) {
    return 'Use $output for input whenever another display is available. Disconnect the external display to return to tablet mode.';
  }

  @override
  String get inputDeckWaiting =>
      'Ready when a second display is connected and powered on.';

  @override
  String get inputDeckTouchDisplay => 'Touch display';

  @override
  String get inputDeckTouchDisplayDescription =>
      'Display to use for keyboard and touchpad input.';

  @override
  String get inputDeckKeyboardSize => 'Keyboard size';

  @override
  String get inputDeckTouchpadWidth => 'Touchpad width';

  @override
  String get inputDeckTouchpadHeight => 'Touchpad height';

  @override
  String get inputDeckPointerSpeed => 'Pointer speed';

  @override
  String get inputDeckNaturalScroll => 'Natural scrolling';

  @override
  String get inputDeckNaturalScrollDescription =>
      'Content follows the movement of your fingers.';

  @override
  String get inputDeckCpuChart => 'CPU chart';

  @override
  String get inputDeckCpuDescription =>
      'Show processor usage above the keyboard.';

  @override
  String get inputDeckGpuCharts => 'GPU charts';

  @override
  String get inputDeckGpuDescription => 'Show usage for GPUs that report it.';

  @override
  String get inputDeckUseAsDisplay => 'Use as display';

  @override
  String get inputDeckTouchpad => 'Touchpad';

  @override
  String get inputDeckTouchpadHint =>
      'Touchpad. One finger moves the pointer. Tap to click. Two fingers scroll or tap for right click. Double tap and hold to drag.';

  @override
  String get inputDeckLeftClick => 'Left click';

  @override
  String get inputDeckRightClick => 'Right click';

  @override
  String get lockPinAfterRestart => 'PIN required after restart';

  @override
  String get lockPinAfterFingerprints => 'Too many failed fingerprint attempts';

  @override
  String get lockEnterPin => 'Enter PIN';

  @override
  String lockEnterPinToOpen(String applicationName) {
    return 'Enter PIN to open $applicationName';
  }

  @override
  String get lockShortcutFlashlight => 'Flashlight';

  @override
  String get lockShortcutCamera => 'Camera';

  @override
  String get lockCameraLeave => 'Back to the lock screen';

  @override
  String lockPinProgress(int entered, int length) {
    return 'PIN, $entered of $length digits entered';
  }

  @override
  String get lockPinObscured => 'PIN, obscured';

  @override
  String get lockWrongPin => 'Wrong PIN';

  @override
  String get lockUsePassword => 'Use password';

  @override
  String get lockUsePin => 'Use PIN';

  @override
  String get lockPinDelete => 'Delete';

  @override
  String get settingsLockPinTitle => 'PIN';

  @override
  String get settingsLockPinLabel => 'Unlock with a PIN';

  @override
  String get settingsLockPinDescription =>
      'Type a short numeric PIN on the lock screen instead of your password. The password still unlocks too, and everything else keeps asking for it.';

  @override
  String settingsLockPinOn(int length) {
    return 'On, $length digits';
  }

  @override
  String get settingsLockPinOff => 'Off';

  @override
  String get settingsLockPinSetUp => 'Set up PIN';

  @override
  String get settingsLockPinChange => 'Change PIN';

  @override
  String get settingsLockPinRemove => 'Remove PIN';

  @override
  String get settingsLockPinSave => 'Save PIN';

  @override
  String get settingsLockPinPassword => 'Account password';

  @override
  String get settingsLockPinNew => 'New PIN';

  @override
  String get settingsLockPinConfirm => 'Confirm PIN';

  @override
  String get settingsLockPinLengthHint => '4 to 12 digits';

  @override
  String get settingsLockPinMismatch => 'The PINs don’t match';

  @override
  String get settingsLockPinWrongPassword => 'Wrong password';

  @override
  String get settingsLockPinUnavailable =>
      'Couldn’t change the PIN. Try again.';

  @override
  String timeTwelveHour(String hour, String minute, String period) {
    return '$hour:$minute $period';
  }

  @override
  String get timeMorning => 'AM';

  @override
  String get timeAfternoon => 'PM';

  @override
  String get settingsNavigationPermissions => 'Permissions';

  @override
  String get settingsPermissionsSection => 'Permissions';

  @override
  String get settingsPermissionsTitle =>
      'Choose what apps may do. An app appears here once it has asked.';

  @override
  String get settingsPermissionsKeyboardShortcutsTitle => 'Keyboard shortcuts';

  @override
  String get settingsPermissionsKeyboardShortcutsDescription =>
      'While it has focus, an allowed app receives the keys Denial uses for its own shortcuts, such as Super.';

  @override
  String get settingsPermissionsNone => 'No app has asked yet.';

  @override
  String get settingsPermissionsUnavailable =>
      'Permissions can’t be read: the portal permission store is not available.';

  @override
  String get settingsPermissionsSaveFailed => 'Couldn’t save the change.';

  @override
  String get settingsPermissionAsk => 'Ask';

  @override
  String get settingsPermissionAllow => 'Always allow';

  @override
  String get settingsPermissionDeny => 'Never allow';

  @override
  String get colorTuningAction => 'Tune colors';

  @override
  String get colorTuningDesktop => 'Desktop';

  @override
  String get colorTuningNoApp => 'Tap a window';

  @override
  String get colorTuningBase => 'Look';

  @override
  String get colorTuningNoBase => 'None';

  @override
  String get colorTuningBefore => 'Before';

  @override
  String get colorTuningReset => 'Reset';

  @override
  String get colorTuningClose => 'Close';

  @override
  String get colorTuningShadows => 'Shadows';

  @override
  String get colorTuningMidtones => 'Midtones';

  @override
  String get colorTuningHighlights => 'Highlights';

  @override
  String get colorTuningExposure => 'Exposure';

  @override
  String get colorTuningContrast => 'Contrast';

  @override
  String get colorTuningSaturation => 'Saturation';

  @override
  String get colorTuningVibrance => 'Vibrance';

  @override
  String get colorTuningWarmth => 'Warmth';

  @override
  String get colorTuningTint => 'Tint';

  @override
  String get colorTuningFailed => 'Couldn’t change the colors.';

  @override
  String get colorPresetWarm => 'Warm';

  @override
  String get colorPresetCool => 'Cool';

  @override
  String get colorPresetLogix => 'Logix';

  @override
  String get colorPresetMatte => 'Matte';

  @override
  String get colorPresetFilm => 'Film';

  @override
  String get colorPresetNight => 'Night';

  @override
  String get colorPresetMono => 'Mono';

  @override
  String get colorTuningPresets => 'Presets';

  @override
  String get moveToMonitor => 'Move to monitor';

  @override
  String get setupWelcome => 'Welcome';

  @override
  String get setupLanguageBody => 'Choose your language.';

  @override
  String get setupWifiTitle => 'Wi-Fi';

  @override
  String get setupWifiBody => 'Connect now, or later from the shade.';

  @override
  String get setupTimeZoneTitle => 'Time zone';

  @override
  String get setupTimeZoneSearch => 'Search for a city';

  @override
  String get setupPersonTitle => 'About you';

  @override
  String get setupName => 'Your name';

  @override
  String get setupUsername => 'Username';

  @override
  String get setupUsernameRules =>
      'Lowercase letters, digits, - and _, starting with a letter.';

  @override
  String get setupNameRules => 'Enter a name without a colon.';

  @override
  String get setupPasswordTitle => 'Password';

  @override
  String get setupPasswordBody =>
      'It unlocks the device and allows changes to the system.';

  @override
  String get setupPassword => 'Password';

  @override
  String get setupPasswordAgain => 'Password again';

  @override
  String get setupPasswordMismatch => 'The passwords differ.';

  @override
  String get setupPinTitle => 'Lock PIN';

  @override
  String get setupPinBody =>
      'Six digits unlock the device faster than the password. Skip it to add one later in Settings.';

  @override
  String get setupPin => 'Choose six digits';

  @override
  String get setupPinAgain => 'Enter them again';

  @override
  String get setupPinNotSet =>
      'The account is ready, but its PIN was not set. Add one in Settings.';

  @override
  String get setupPinMismatch => 'The PINs differ.';

  @override
  String get setupFingerprintTitle => 'Fingerprint';

  @override
  String get setupFingerprintBody =>
      'Unlock with a finger on the sensor. Skip it to add one later in Settings.';

  @override
  String get setupFingerprintAdd => 'Add fingerprint';

  @override
  String get setupFingerprintHold =>
      'Hold your finger on the circle until the ring moves, then lift it.';

  @override
  String get setupDeviceTitle => 'Device name';

  @override
  String get setupDeviceBody =>
      'Other devices see this name on Wi-Fi, Bluetooth and USB.';

  @override
  String get setupBack => 'Back';

  @override
  String get setupNext => 'Next';

  @override
  String get setupSkip => 'Skip';

  @override
  String get setupFinish => 'Finish';

  @override
  String get setupStarting => 'Starting…';

  @override
  String get setupNotAllowed => 'Setup may not make an account here.';

  @override
  String setupStartFailed(String reason) {
    return 'The device did not start as your account: $reason';
  }

  @override
  String setupFailed(String reason) {
    return 'The account was not made: $reason';
  }

  @override
  String get setupEncryptionTitle => 'Your data is not encrypted';

  @override
  String get setupEncryptionTrustZone =>
      'This device’s TrustZone, the part of its chip that keeps the encryption key, does not seem to work. Go on without encryption? Anyone who holds the device could then read your data. Settings shows how to encrypt it later.';

  @override
  String get setupEncryptionFailed =>
      'Encrypting your data did not work. Go on without encryption? Anyone who holds the device could then read your data. Settings shows how to encrypt it later.';

  @override
  String get setupEncryptionNoTrustZoneTitle => 'No secure encryption';

  @override
  String get setupEncryptionNoTrustZone =>
      'This device does not have the hardware, or the driver for it, to encrypt your data securely. It can be encrypted with your PIN alone, which someone who has the device and time could break. Continue?';

  @override
  String get setupEncryptionContinue => 'Continue';

  @override
  String get setupEncryptionSkip => 'Without encryption';

  @override
  String get setupEncryptionRetry => 'Try again';

  @override
  String get setupRecoveryTitle => 'Recovery key';

  @override
  String get setupRecoveryBody =>
      'If the PIN ever stops opening your data, for example after Android or a firmware update clears the device’s TrustZone, a recovery key still opens it. Anyone who has the key can open your data too: skip it and none is made.';

  @override
  String get setupRecoveryWriteDown =>
      'Write these 48 digits down and keep them away from the device. They show only now, and the device keeps no copy.';

  @override
  String get setupRecoverySkip => 'No recovery key';

  @override
  String get setupRecoveryCreate => 'Create one';

  @override
  String get setupRecoveryDone => 'I wrote it down';

  @override
  String get setupRecoveryRest => 'Show the rest';

  @override
  String setupEncryptionReason(String reason) {
    return 'What went wrong: $reason';
  }

  @override
  String setupRecoveryFailed(String reason) {
    return 'The recovery key was not made: $reason';
  }

  @override
  String get userVerificationTitle => 'Confirm it’s you';

  @override
  String userVerificationAsksPin(String applicationName) {
    return '$applicationName asks for your PIN';
  }

  @override
  String userVerificationAsksPassword(String applicationName) {
    return '$applicationName asks for your password';
  }

  @override
  String get userVerificationWrongPassword => 'Wrong password';

  @override
  String get userVerificationConfirm => 'Confirm';

  @override
  String get lockEditorHint => 'Drag the clock to move it, pinch it to resize';

  @override
  String get lockEditorSwapSides => 'Swap sides';

  @override
  String get lockEditorReset => 'Reset';

  @override
  String get lockEditorCancel => 'Cancel';

  @override
  String get lockEditorDone => 'Done';

  @override
  String get lockEditorPinPad => 'PIN pad';

  @override
  String get lockEditorNotifications => 'Notifications';

  @override
  String get lockEditorPortrait =>
      'Turn the tablet to landscape to edit the lock screen';

  @override
  String get mobilePowerTapToRestart => 'Tap again to restart';

  @override
  String get mobilePowerTapToPowerOff => 'Tap again to power off';

  @override
  String get mobilePowerMenuSemantics => 'Power menu';

  @override
  String get homeEditorAddPage => 'Add page';

  @override
  String get homeEditorRemovePage => 'Remove page';

  @override
  String get homeEditorDrawer => 'App drawer';

  @override
  String get homeEditorDrawerDetail => 'Swipe up on home to see every app';

  @override
  String get homeEditorNewApps => 'New apps on home';

  @override
  String get homeEditorNewAppsDetail => 'Off, new apps wait in the drawer';

  @override
  String get homeEditorNewAppsNeedsDrawer => 'Needs the app drawer';

  @override
  String get homeEditorSharedRow => 'Fixed bottom row';

  @override
  String get homeEditorSharedRowDetail =>
      'The bottom row stays put when you change page';

  @override
  String get homeEditorIconsPerRow => 'Icons per row';

  @override
  String get homeEditorIconsPerRowAuto => 'Auto';

  @override
  String get homeEditorIconSize => 'Icon size';

  @override
  String get homeEditorNameSize => 'Name size';

  @override
  String get homeEditorDone => 'Done';

  @override
  String get homeDrawerSemantics => 'All apps';

  @override
  String get homeAppMenuAppInfo => 'App info';

  @override
  String get homeAppMenuRemoveFromHome => 'Remove from home';

  @override
  String get homeAppMenuRemoveFromFolder => 'Remove from folder';

  @override
  String get homeUndoRemove => 'Undo';

  @override
  String get powerActionRestartDenial => 'Restart Denial';

  @override
  String get powerActionRestartDenialDescription =>
      'Start Denial again; open apps close';

  @override
  String get powerConfirmRestartDenialTitle => 'Restart Denial?';

  @override
  String get powerConfirmRestartDenialBody =>
      'Open apps close and Denial starts again.';

  @override
  String get mobilePowerTapToRestartDenial =>
      'Tap again to restart Denial. Open apps close.';

  @override
  String get triggerPointsTile => 'Trigger points';

  @override
  String get triggerPointsHint =>
      'Drag L and R to where each shoulder trigger should touch. Hold one to clear it.';

  @override
  String get triggerPointsReset => 'Clear both';

  @override
  String get weatherConditionClear => 'Clear';

  @override
  String get weatherConditionPartlyCloudy => 'Partly cloudy';

  @override
  String get weatherConditionCloudy => 'Cloudy';

  @override
  String get weatherConditionFog => 'Fog';

  @override
  String get weatherConditionDrizzle => 'Drizzle';

  @override
  String get weatherConditionRain => 'Rain';

  @override
  String get weatherConditionSnow => 'Snow';

  @override
  String get weatherConditionStorm => 'Storm';

  @override
  String get homeEditorWidgets => 'Widgets';

  @override
  String get homeEditorWidgetsDetail => 'Add widgets to your home pages';

  @override
  String get homeWidgetPickerTitle => 'Widgets';

  @override
  String get homeWidgetPickerRefresh => 'Refresh widgets';

  @override
  String get homeClocks => 'Clock';

  @override
  String get homeClockClassic => 'Classic';

  @override
  String get homeClockClassicDetail => 'Time, date and battery';

  @override
  String get homeClockGlance => 'Glance';

  @override
  String get homeClockGlanceDetail => 'Time, date and weather in one line';

  @override
  String get homeClockToday => 'Today';

  @override
  String get homeClockTodayDetail => 'Date, weather, time and next alarm';

  @override
  String get homeClockDial => 'Dial';

  @override
  String get homeClockDialDetail => 'Hands, date and next alarm';

  @override
  String get homeClockStack => 'Stack';

  @override
  String get homeClockStackDetail => 'Large hours over minutes';

  @override
  String get homeClockSky => 'Sky';

  @override
  String get homeClockSkyDetail => 'Weather and time';

  @override
  String homeClockNextAlarm(String time) {
    return 'Next alarm $time';
  }

  @override
  String get homeWidgetRemove => 'Remove';

  @override
  String get homeWidgetConfigure => 'Configure';

  @override
  String get homeWidgetTapToStart => 'Tap to start';

  @override
  String get homeWidgetUnavailable => 'Widget unavailable';

  @override
  String get homeWidgetNeedsSetup => 'Tap to set up';

  @override
  String get selectionActionCopy => 'Copy';

  @override
  String get selectionActionCut => 'Cut';

  @override
  String get selectionActionPaste => 'Paste';

  @override
  String get selectionActionSelectAll => 'Select all';

  @override
  String get selectionActionDismiss => 'Dismiss selection actions';
}
