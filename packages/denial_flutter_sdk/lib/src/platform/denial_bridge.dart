import 'dart:async';

import 'package:flutter/services.dart';

import '../input/input_layout.dart';
import '../models/audio.dart';
import '../models/denial_cursor_state.dart';
import '../models/denial_drag_icon.dart';
import '../models/denial_pet.dart';
import '../models/denial_split_divider.dart';
import '../models/denial_widget.dart';
import '../models/denial_window.dart';
import '../models/denial_window_event.dart';
import '../models/denial_window_place.dart';
import '../models/denial_window_snapshot.dart';
import '../models/desktop_notification.dart';
import '../models/display_layout.dart';
import '../models/input_device_capabilities.dart';
import '../models/keyboard_configuration.dart';
import '../models/output_configuration.dart';
import '../models/power_button_action.dart';
import '../models/shortcut_configuration.dart';
import '../models/suspend_mode.dart';
import '../models/system_tray_item.dart';
import '../models/ui_development.dart';
import 'bridge/audio_client.dart';
import 'bridge/brightness_client.dart';
import 'bridge/configuration_client.dart';
import 'bridge/context.dart';
import 'bridge/displays_client.dart';
import 'bridge/events_client.dart';
import 'bridge/activation_client.dart';
import 'bridge/flashlight_client.dart';
import 'bridge/lock_camera_client.dart';
import 'bridge/input_client.dart';
import 'bridge/input_deck_client.dart';
import 'bridge/shell_drop_client.dart';
import 'bridge/input_method_panel_client.dart';
import 'bridge/weather_client.dart';
export 'bridge/input_deck_client.dart' show InputDeckSnapshot;
export 'bridge/weather_client.dart'
    show ShellWeatherCondition, ShellWeatherSnapshot;
import 'bridge/platform_transport.dart';
import 'bridge/rotation_client.dart';
import 'bridge/session_client.dart';
import 'bridge/settings_document_client.dart';
import 'bridge/user_verification_client.dart';
export 'bridge/user_verification_client.dart'
    show
        DenialUserVerification,
        DenialUserVerificationEvent,
        DenialUserVerificationShown,
        DenialUserVerificationRejected,
        DenialUserVerificationClosed;
import 'bridge/widgets_client.dart';
import 'bridge/windows_client.dart';
import 'denial_bridge_models.dart';
import 'denial_wire.dart' as wire;
import 'ui_development_protocol.dart';

export 'denial_bridge_models.dart';
export 'bridge/control_client.dart' show DenialOutputControlException;

/// One shared, connected platform client. Window subscriptions are optional.
class DenialBridge {
  DenialBridge({this.useControlSocket = false, this.controlSocketPath}) {
    final messenger = ServicesBinding.instance.defaultBinaryMessenger;
    final platform = BridgePlatformTransport(
      messenger.send,
      messenger.setMessageHandler,
    );
    _context = BridgeContext(
      platform,
      useControlSocket: useControlSocket,
      controlSocketPath: controlSocketPath,
    );
    _settingsDocument = BridgeSettingsDocumentClient(_context);
    _configuration = BridgeConfigurationClient(_context);
    _widgets = BridgeWidgetsClient(_context);
    _windows = BridgeWindowsClient(_context, _widgets);
    _displays = BridgeDisplaysClient(_context);
    _input = BridgeInputClient(_context);
    _inputDeck = BridgeInputDeckClient(_context);
    _weather = BridgeWeatherClient();
    _rotation = BridgeRotationClient(_context);
    _lockCamera = BridgeLockCameraClient(_context);
    _inputMethodPanel = BridgeInputMethodPanelClient(_context);
    shellDrops = BridgeShellDropClient(_context);
    _brightness = BridgeBrightnessClient(_context);
    _flashlight = BridgeFlashlightClient(_context);
    _activation = BridgeActivationClient(_context);
    _audio = BridgeAudioClient(_context);
    _session = BridgeSessionClient(_context);
    _userVerification = BridgeUserVerificationClient(_context);
    _events = BridgeEventsClient(
      _context,
      _windows,
      _widgets,
      _displays,
      _settingsDocument,
      _configuration,
    );

    platform.bind({
      'denial/input_deck_state': _inputDeck.handleState,
      'denial/weather_state': _weather.handleState,
      BridgeRotationClient.offerChannel: _rotation.handleOffer,
      BridgeLockCameraClient.stateChannel: _lockCamera.handleState,
      BridgeInputMethodPanelClient.stateChannel: _inputMethodPanel.handleState,
      'denial/shell_drop_events': shellDrops.handleEvent,
      wire.denialWireToFlutterChannel: _events.handleMessage,
      'denial/call_volume_state': _audio.handleCallVolume,
      'denial/call_volume_snapshot': _audio.handleCallVolumeSnapshot,
      'denial/ring_volume_state': _audio.handleRingVolume,
      'denial/alarm_volume_state': _audio.handleAlarmVolume,
      'denial/audio_state': _audio.handleState,
      'denial/audio_streams_state': _audio.handleStreams,
      'denial/audio_devices_state': _audio.handleDevices,
      'denial/audio_inputs_state': _audio.handleInputs,
      'denial/brightness_state': _brightness.handleBrightnessState,
      'denial/software_dimming_state': _brightness.handleSoftwareDimmingState,
      'denial/flashlight_state': _flashlight.handleFlashlightState,
      BridgeActivationClient.stateChannel: _activation.handleState,
      denialUiDevelopmentStateChannel: _session.handleDevelopmentState,
      BridgeSessionClient.ambientDisplayChannel: _session.handleAmbientDisplay,
      BridgeSessionClient.displayPowerChannel: _session.handleDisplayPower,
      BridgeSessionClient.stayAwakeChannel: _session.handleStayAwake,
      BridgeSessionClient.launchEndChannel: _session.handleLaunchEnd,
      BridgeUserVerificationClient.channel: _userVerification.handleMessage,
    });
  }
  final bool useControlSocket;
  final String? controlSocketPath;
  late final BridgeContext _context;
  late final BridgeSettingsDocumentClient _settingsDocument;
  late final BridgeConfigurationClient _configuration;
  late final BridgeWidgetsClient _widgets;
  late final BridgeWindowsClient _windows;
  late final BridgeDisplaysClient _displays;
  late final BridgeInputClient _input;
  late final BridgeInputDeckClient _inputDeck;
  late final BridgeWeatherClient _weather;
  late final BridgeRotationClient _rotation;
  late final BridgeLockCameraClient _lockCamera;
  late final BridgeInputMethodPanelClient _inputMethodPanel;
  late final BridgeShellDropClient shellDrops;
  late final BridgeBrightnessClient _brightness;
  late final BridgeFlashlightClient _flashlight;
  late final BridgeActivationClient _activation;
  late final BridgeAudioClient _audio;
  late final BridgeSessionClient _session;
  late final BridgeUserVerificationClient _userVerification;
  late final BridgeEventsClient _events;

  Stream<DenialWindowEvent> get windowEvents => _windows.windowEvents;

  /// Unsolicited snapshots delivered synchronously with native texture metadata.
  Stream<DenialWindowSnapshot> get windowSnapshots => _windows.windowSnapshots;
  Stream<void> get windowsChanged => _windows.windowsChanged;

  /// Every native activation, including reactivating the already-focused app.
  Stream<int> get windowActivations => _windows.windowActivations;

  List<DenialWidget> get currentWidgets => _widgets.currentWidgets;
  Stream<List<DenialWidget>> get widgetSnapshots => _widgets.widgetSnapshots;
  Stream<DenialWidgetEvent> get widgetEvents => _widgets.widgetEvents;

  bool syncWidgetInstances({
    required bool authoritative,
    required List<DenialWidgetInstanceSpec> instances,
  }) => _widgets.syncInstances(
    authoritative: authoritative,
    instances: instances,
  );

  bool createWidgetInstance(DenialWidgetInstanceSpec spec) =>
      _widgets.createInstance(spec);

  bool configureWidget({
    required String instanceId,
    required int width,
    required int height,
    int? monitorId,
  }) => _widgets.configure(
    instanceId: instanceId,
    width: width,
    height: height,
    monitorId: monitorId,
  );

  bool updateWidgetSizes({
    required String instanceId,
    required List<DenialWidgetSize> sizes,
  }) => _widgets.updateSizes(instanceId: instanceId, sizes: sizes);

  bool setWidgetState({
    required String instanceId,
    required DenialWidgetState state,
    int? monitorId,
  }) => _widgets.setState(
    instanceId: instanceId,
    state: state,
    monitorId: monitorId,
  );

  bool setWidgetAppearance({
    required String instanceId,
    required bool onLightBackground,
  }) => _widgets.setAppearance(
    instanceId: instanceId,
    onLightBackground: onLightBackground,
  );

  bool reconfigureWidget(String instanceId) => _widgets.reconfigure(instanceId);

  bool removeWidget(String instanceId) => _widgets.remove(instanceId);

  bool requestWidgetPreview({
    required String providerId,
    required String widgetKind,
    required int width,
    required int height,
    required int scale120,
    required int serial,
  }) => _widgets.requestPreview(
    providerId: providerId,
    widgetKind: widgetKind,
    width: width,
    height: height,
    scale120: scale120,
    serial: serial,
  );

  bool refreshWidgetCatalog({String? providerId}) =>
      _widgets.refreshCatalog(providerId: providerId);

  bool claimWidgetTouch(int widgetId) => _widgets.claimTouch(widgetId);

  Stream<DenialShellActionEvent> get shellActions => _events.shellActions;

  ShellWeatherSnapshot get currentWeather => _weather.current;
  Stream<ShellWeatherSnapshot> get weatherStates => _weather.states;

  /// Quarter turns, as the device was turned clockwise, that a rotation lock
  /// keeps the screen from following; 0 when it is held as the screen shows.
  Stream<int> get rotationOffers => _rotation.offers;

  /// Turns the screen by [turns] of [rotationOffers] and keeps it locked.
  void acceptRotationOffer(int turns) => _rotation.accept(turns);

  /// What Denial let the lock screen's camera do, and the last of it.
  Stream<DenialLockCamera> get lockCameraChanges => _lockCamera.changes;
  DenialLockCamera get lockCamera => _lockCamera.current;

  /// Asks Denial for the camera over the lock screen.
  void openLockCamera() => _lockCamera.open();

  /// The person went home or back from the camera over the lock screen.
  void leaveLockCamera() => _lockCamera.leave();

  /// fcitx5's candidates while it composes in the focused editor.
  DenialInputMethodPanel get currentInputMethodPanel =>
      _inputMethodPanel.current;
  Stream<DenialInputMethodPanel> get inputMethodPanels =>
      _inputMethodPanel.panels;
  void selectInputMethodCandidate(int index) => _inputMethodPanel.select(index);
  void switchInputMethod(String name) => _inputMethodPanel.switchTo(name);
  void turnInputMethodPage({required bool forward}) =>
      _inputMethodPanel.turnPage(forward: forward);

  Stream<({int generation, String id, int? monitorId})> get pluginActions =>
      _events.pluginActions;

  void publishSettingsPages(String pagesJson) =>
      _events.publishSettingsPages(pagesJson);

  void publishWindowRules(String rulesJson) =>
      _events.publishWindowRules(rulesJson);

  void publishPluginActions(
    int generation,
    List<Map<String, Object>> actions,
  ) => _events.publishPluginActions(generation, actions);

  Stream<String> get cursorShapes => _events.cursorShapes;

  Stream<DenialCursorState> get cursorStates => _events.cursorStates;

  Stream<Offset> get cursorPositions => _events.cursorPositions;

  Stream<DenialDragIcon?> get dragIcons => _events.dragIcons;

  Stream<DenialCallVolume> get callVolumes => _audio.callVolumes;
  DenialCallVolumeSnapshot? get currentCallVolume => _audio.currentCallVolume;
  Stream<DenialCallVolumeSnapshot> get callVolumeSnapshots =>
      _audio.callVolumeSnapshots;
  Stream<DenialRingVolume> get ringVolumes => _audio.ringVolumes;
  Stream<DenialRingVolume> get alarmVolumes => _audio.alarmVolumes;
  Stream<DenialAudioState> get audioStates => _audio.audioStates;

  Stream<List<DenialAudioStream>> get audioStreamStates =>
      _audio.audioStreamStates;

  Stream<List<DenialAudioDevice>> get audioDeviceStates =>
      _audio.audioDeviceStates;

  Stream<DenialBrightnessState> get brightnessStates =>
      _brightness.brightnessStates;

  Stream<DenialSoftwareDimmingState> get softwareDimmingStates =>
      _brightness.softwareDimmingStates;

  Stream<DenialFlashlightState> get flashlightStates =>
      _flashlight.flashlightStates;

  Future<DenialFlashlightState?> readFlashlight() =>
      _flashlight.readFlashlight();

  bool setFlashlight({required bool on, double? level}) =>
      _flashlight.setFlashlight(on: on, level: level);

  bool toggleFlashlight() => _flashlight.toggleFlashlight();

  /// A one-shot XDG activation token for an app the user asks, from the
  /// shell, to show itself; null when deniald hands none out.
  Future<String?> requestActivationToken() => _activation.requestToken();

  Stream<DesktopNotificationEvent> get notificationEvents =>
      _events.notificationEvents;

  Stream<XEmbedTrayEvent> get xembedTrayEvents => _events.xembedTrayEvents;

  Map<int, SystemTrayItem> get xembedTrayItems => _events.xembedTrayItems;

  Stream<DenialUiDevelopmentState> get uiDevelopmentStates =>
      _session.uiDevelopmentStates;

  Stream<DenialKeyboardConfiguration> get keyboardConfigurations =>
      _configuration.keyboardConfigurations;

  Stream<DenialInputDeviceCapabilities> get inputDeviceCapabilities =>
      _configuration.inputDeviceCapabilities;

  Stream<DenialShortcutConfiguration> get shortcutConfigurations =>
      _configuration.shortcutConfigurations;

  DenialTextInputState? get currentTextInputState =>
      _events.currentTextInputState;

  Stream<DenialTextInputState> get textInputStates => _events.textInputStates;

  Stream<DenialTextPrediction> get textPredictions => _events.textPredictions;

  Stream<DenialSettingsDocument> get settingsDocuments =>
      _settingsDocument.settingsDocuments;

  Stream<DisplayLayout> get displayLayouts => _displays.displayLayouts;

  /// Assigns optional window callbacks; native reception starts at construction.
  /// Prefer windowSnapshots, windowsChanged and windowActivations for managed subscriptions.
  void start({
    required VoidCallback onWindowsChanged,
    ValueChanged<DenialWindowSnapshot>? onWindowSnapshot,
    required ValueChanged<int> onWindowActivated,
  }) => _windows.setWindowCallbacks(
    onWindowsChanged: onWindowsChanged,
    onWindowSnapshot: onWindowSnapshot,
    onWindowActivated: onWindowActivated,
  );

  Future<DenialWindowSnapshot> listWindows(List<DenialWindow> fallback) =>
      _windows.listWindows(fallback);

  /// Read mapped desktop-background metadata without starting the shell scene.
  Future<Map<String, Object?>> getWallpaperStatus() =>
      _session.getWallpaperStatus();

  Future<DisplayLayout?> getDisplayLayout() => _displays.getDisplayLayout();

  Future<Map<String, Object?>> readColorGrade({String? appId}) =>
      _displays.readColorGrade(appId: appId);

  Future<Map<String, Object?>> writeColorGrade({
    String? appId,
    required Map<String, Object> grade,
    required bool save,
  }) => _displays.writeColorGrade(appId: appId, grade: grade, save: save);

  Future<void> setColorBase({String? appId, String? path}) =>
      _displays.setColorBase(appId: appId, path: path);

  Future<bool> prepareColorTuning() => _displays.prepareColorTuning();

  Future<DisplayLayout?> configureSystemBar({
    required SystemBarSide side,
    required List<int> monitorIds,
    required double systemBarThickness,
    required double maximizePadding,
    required List<EdgeReservation> reservations,
  }) => _displays.configureSystemBar(
    side: side,
    monitorIds: monitorIds,
    systemBarThickness: systemBarThickness,
    maximizePadding: maximizePadding,
    reservations: reservations,
  );

  /// The system bar's thickness, the maximize padding and the thickness of
  /// each other reservation on the output [monitorId] alone, where the
  /// shell's scale makes them differ; both null forgets them.
  Future<DisplayLayout?> configureOutputWorkArea({
    required int monitorId,
    double? systemBarThickness,
    double? maximizePadding,
    List<double> reservationThicknesses = const <double>[],
  }) => _displays.configureOutputWorkArea(
    monitorId: monitorId,
    systemBarThickness: systemBarThickness,
    maximizePadding: maximizePadding,
    reservationThicknesses: reservationThicknesses,
  );

  /// Publishes the shell's fully resolved accent to deniald. Standalone
  /// Denial clients deliberately cannot author compositor theme state.
  void publishThemeAccent(int argb) => _session.publishThemeAccent(argb);

  Future<DenialSettingsDocument> readSettingsDocument() =>
      _settingsDocument.readSettingsDocument();

  Future<void> openWallpaperSelector() => _session.openWallpaperSelector();

  Future<DenialSettingsDocument> writeSettingsDocument({
    required int expectedRevision,
    required String document,
  }) => _settingsDocument.writeSettingsDocument(
    expectedRevision: expectedRevision,
    document: document,
  );

  Future<DenialKeyboardConfiguration> readKeyboardConfiguration() =>
      _configuration.readKeyboardConfiguration();

  Future<DenialInputDeviceCapabilities> readInputDeviceCapabilities() =>
      _configuration.readInputDeviceCapabilities();

  Future<DenialInputDeviceCapabilities> configureTouchpad(
    DenialInputDeviceCapabilities capabilities,
  ) => _configuration.configureTouchpad(capabilities);

  Future<DenialInputDeviceCapabilities> configureMouse(
    DenialInputDeviceCapabilities capabilities,
  ) => _configuration.configureMouse(capabilities);

  Future<DenialKeyboardConfiguration> configureKeyboard(
    DenialKeyboardConfiguration configuration,
  ) => _configuration.configureKeyboard(configuration);

  Future<DenialShortcutConfiguration> readShortcutConfiguration() =>
      _configuration.readShortcutConfiguration();

  Future<DenialShortcutValidation> validateShortcut({
    required DenialShortcutBinding shortcut,
    String? existingShortcut,
  }) => _configuration.validateShortcut(
    shortcut: shortcut,
    existingShortcut: existingShortcut,
  );

  Future<DenialShortcutConfiguration> addShortcut({
    required int expectedRevision,
    required DenialShortcutBinding shortcut,
  }) => _configuration.addShortcut(
    expectedRevision: expectedRevision,
    shortcut: shortcut,
  );

  Future<DenialShortcutConfiguration> updateShortcut({
    required int expectedRevision,
    required String existingShortcut,
    required DenialShortcutBinding shortcut,
  }) => _configuration.updateShortcut(
    expectedRevision: expectedRevision,
    existingShortcut: existingShortcut,
    shortcut: shortcut,
  );

  Future<DenialShortcutConfiguration> removeShortcut({
    required int expectedRevision,
    required String shortcut,
  }) => _configuration.removeShortcut(
    expectedRevision: expectedRevision,
    shortcut: shortcut,
  );

  Future<DenialShortcutConfiguration> restoreDefaultShortcuts({
    required int expectedRevision,
  }) => _configuration.restoreDefaultShortcuts(
    expectedRevision: expectedRevision,
  );

  bool publishInputLayout(InputLayoutSnapshot snapshot) =>
      _input.publishInputLayout(snapshot);

  /// Requests a compositor-owned window whose content is built by the
  /// embedded Flutter shell instead of sampled from a client surface.
  bool createLocalWindow({
    required String appId,
    required String title,
    required Rect geometry,
  }) => _windows.createLocalWindow(
    appId: appId,
    title: title,
    geometry: geometry,
  );

  void closeWindow(DenialWindow window) => _windows.closeWindow(window);

  /// Sends the system Back action to [window].
  void navigateBack(DenialWindow window) => _windows.navigateBack(window);

  /// Releases the native last-frame texture retained for a finished close
  /// animation. Native also owns a bounded watchdog, so a lost message cannot
  /// leak a client buffer or Flutter texture.
  bool completeWindowClose(int windowId) =>
      _windows.completeWindowClose(windowId);

  bool acknowledgeCursorPresented(int epoch) =>
      _input.acknowledgeCursorPresented(epoch);

  void focusWindow(DenialWindow window) => _windows.focusWindow(window);

  void minimizeWindow(DenialWindow window) => _windows.minimizeWindow(window);

  /// Joins [window] into a mobile split group with [target].
  void joinSplitGroup(
    DenialWindow window,
    DenialWindow target, {
    DenialSplitDirection? direction,
  }) => _windows.joinSplitGroup(window, target, direction: direction);

  /// Removes [window] from its mobile split group.
  void leaveSplitGroup(DenialWindow window) => _windows.leaveSplitGroup(window);

  /// Sets the split ratio for an internal mobile split divider.
  void resizeSplitDivider({
    required int groupId,
    required int path,
    required double ratio,
  }) => _windows.resizeSplitDivider(groupId: groupId, path: path, ratio: ratio);

  void switchWorkspace({required int monitorId, required int workspaceId}) =>
      _windows.switchWorkspace(monitorId: monitorId, workspaceId: workspaceId);

  /// Names the hold a desktop pet the user drags takes if let go now, or
  /// none. See `ShellPetHolds`.
  void holdPet(int petId, DenialPetHold? hold) => _windows.holdPet(petId, hold);

  /// Tells native how fast a held desktop pet moves on screen, in logical
  /// px/s, its window's animations included. Zero when it stops.
  void carryPet(int petId, Offset velocity) =>
      _windows.carryPet(petId, velocity);

  void moveWindowToWorkspace(
    DenialWindow window, {
    int? monitorId,
    required int workspaceId,
    bool follow = true,
  }) => _windows.moveWindowToWorkspace(
    window,
    monitorId: monitorId,
    workspaceId: workspaceId,
    follow: follow,
  );

  /// Moves [window] between the phone and a desk output.
  void moveWindowToOutput(DenialWindow window, {required int monitorId}) =>
      _windows.moveWindowToOutput(window, monitorId: monitorId);

  /// Commits an overview drop onto a possibly hidden workspace. [point] is
  /// in that workspace's own scene coordinates.
  void dropWindowOnWorkspace(
    DenialWindow window, {
    required int monitorId,
    required int workspaceId,
    required Offset point,
  }) => _windows.dropWindowOnWorkspace(
    window,
    monitorId: monitorId,
    workspaceId: workspaceId,
    point: point,
  );

  /// Plans [dropWindowOnWorkspace]; a null [point] ends the preview.
  void previewWindowDropOnWorkspace(
    DenialWindow window, {
    required int monitorId,
    required int workspaceId,
    Offset? point,
  }) => _windows.previewWindowDropOnWorkspace(
    window,
    monitorId: monitorId,
    workspaceId: workspaceId,
    point: point,
  );

  void configureWindow(
    DenialWindow window,
    Rect contentRect, {
    bool exact = false,
    bool layoutDrop = false,
  }) => _windows.configureWindow(
    window,
    contentRect,
    exact: exact,
    layoutDrop: layoutDrop,
  );

  /// Puts [window] at [place]: free at a rectangle, a share of a work area,
  /// fullscreen, or back to its last free place. The compositor turns the
  /// place into pixels and answers with the rectangle the window got.
  Future<DenialWindowPlaceResult> placeWindow(
    DenialWindow window,
    DenialWindowPlace place,
  ) => _windows.placeWindow(window, place);

  /// Answers where [place] would put [window] and changes nothing.
  Future<DenialWindowPlaceResult> resolveWindowPlace(
    DenialWindow window,
    DenialWindowPlace place,
  ) => _windows.resolveWindowPlace(window, place);

  /// Hands the press the shell is holding, the primary mouse button or a
  /// touch, to a compositor move of [window]. The compositor moves the window
  /// with the pointer or the finger and reports it through [windowEvents]
  /// until the button is released or the finger lifts.
  void beginWindowMove(DenialWindow window) => _windows.beginWindowMove(window);

  /// As [beginWindowMove], for a resize of [edge].
  void beginWindowResize(DenialWindow window, DenialWindowResizeEdge edge) =>
      _windows.beginWindowResize(window, edge);

  /// Declares the frame the shell draws around decorated windows, and around
  /// maximized ones when [maximized] is given.
  /// With [monitorId], the frame on that output only, over the one for
  /// every output; declaring the one for every output forgets them.
  bool configureWindowFrame(
    DenialWindowFrameMargins margins, {
    DenialWindowFrameMargins? maximized,
    int? monitorId,
  }) => _windows.configureWindowFrame(
    margins,
    maximized: maximized,
    monitorId: monitorId,
  );

  Stream<InputDeckSnapshot> get inputDeckStates => _inputDeck.states;
  void readInputDeck() => unawaited(_inputDeck.read());
  void configureInputDeck(String? output) =>
      _inputDeck.send({'kind': 'configure', 'output': output});
  void moveInputDeckPointer(double dx, double dy) =>
      _inputDeck.send({'kind': 'motion', 'dx': dx, 'dy': dy});
  void inputDeckButton(int button, bool pressed, {int source = 0}) =>
      _inputDeck.send({
        'kind': 'button',
        'button': button,
        'pressed': pressed,
        'source': source,
      });
  void scrollInputDeck(double dx, double dy, {bool stop = false}) =>
      _inputDeck.send({'kind': 'scroll', 'dx': dx, 'dy': dy, 'stop': stop});
  void inputDeckKey(int keycode, bool pressed, {bool cancelled = false}) =>
      _inputDeck.send({
        'kind': 'key',
        'keycode': keycode,
        'pressed': pressed,
        'cancelled': cancelled,
      });
  void acknowledgeInputDeckContactCancelled(int device) =>
      _inputDeck.send({'kind': 'cancel_contact', 'device': device});

  /// Where palms rest beside the deck's controls, on the deck's output.
  /// Contacts that land there are no fingers of a swipe.
  void setInputDeckPalmRests(List<Rect> areas) => _inputDeck.send({
    'kind': 'palm_rests',
    'areas': [
      for (final area in areas) [area.left, area.top, area.right, area.bottom],
    ],
  });
  void releaseInputDeck() => _inputDeck.send({'kind': 'release'});

  void sendKeyboardText(String text) => _input.sendKeyboardText(text);

  void sendKeyboardKey(String key, {bool ctrl = false}) =>
      _input.sendKeyboardKey(key, ctrl: ctrl);

  /// Replaces [replaced], the text just before the cursor, with [text].
  void sendKeyboardReplace(String replaced, String text) =>
      _input.sendKeyboardReplace(replaced, text);

  /// Copies the focused editor or client's active selection to the clipboard.
  void sendKeyboardCopy() => _input.sendKeyboardCopy();

  /// Cuts the focused editor's active selection to the clipboard.
  void sendKeyboardCut() => _input.sendKeyboardCut();

  /// Pastes the active clipboard contents into the focused editor or client.
  void sendKeyboardPaste() => _input.sendKeyboardPaste();

  /// Selects all text in the focused editor or client.
  void sendKeyboardSelectAll() => _input.sendKeyboardSelectAll();

  /// Asks for suggestions for [word]; only the newest request is answered,
  /// on [textPredictions].
  void requestTextPrediction({
    required int serial,
    required String word,
    required List<double> touchX,
    required List<double> touchY,
    bool manualCapital = false,
  }) => _input.requestTextPrediction(
    serial: serial,
    word: word,
    touchX: touchX,
    touchY: touchY,
    manualCapital: manualCapital,
  );

  /// Asks for the words a swipe across the letters may mean, like
  /// [requestTextPrediction]; see [DenialWireCodec.encodeSwipePredictionRequest]
  /// for the path's units.
  void requestSwipePrediction({
    required int serial,
    required List<double> x,
    required List<double> y,
    required List<int> milliseconds,
  }) => _input.requestSwipePrediction(
    serial: serial,
    x: x,
    y: y,
    milliseconds: milliseconds,
  );

  void dismissKeyboardPanel(int activationSerial) =>
      _input.dismissKeyboardPanel(activationSerial);

  /// Switches every keyboard to the next configured layout, as Super+Space.
  void nextKeyboardLayout() => _input.nextKeyboardLayout();

  /// Tells applications laid out around the keyboard (denial-insets-v1) that
  /// the keyboard panel starts moving to [height] logical pixels, zero when
  /// hidden, over [duration]. Once per motion, never per frame.
  void reportKeyboardPanelMotion(int height, Duration duration) =>
      _input.reportKeyboardPanelMotion(height, duration);

  void pressKeyboardKey(String key) => _input.pressKeyboardKey(key);

  void releaseKeyboardKey(String key) => _input.releaseKeyboardKey(key);

  bool requestBrightness({required int monitorId, required String connector}) =>
      _brightness.requestBrightness(monitorId: monitorId, connector: connector);

  Future<double?> readBrightnessLevel({
    required int monitorId,
    required String connector,
  }) => _brightness.readBrightnessLevel(
    monitorId: monitorId,
    connector: connector,
  );

  bool setBrightness({
    required int monitorId,
    required String connector,
    required double level,
  }) => _brightness.setBrightness(
    monitorId: monitorId,
    connector: connector,
    level: level,
  );

  Future<double?> readSoftwareDimmingLevel({required int monitorId}) =>
      _brightness.readSoftwareDimmingLevel(monitorId: monitorId);

  bool setSoftwareDimming({required int monitorId, required double level}) =>
      _brightness.setSoftwareDimming(monitorId: monitorId, level: level);

  /// Configures the compositor-owned lock, DPMS, and suspend idle policy.
  void setIdlePolicy({
    required PowerButtonAction powerButtonAction,
    required PowerButtonLongPressAction powerButtonLongPressAction,
    required bool lockEnabled,
    required Duration lockTimeout,
    required bool dpmsEnabled,
    required Duration dpmsTimeout,
    required bool suspendEnabled,
    required Duration suspendTimeout,
    required SuspendMode suspendMode,
    IdleSleep idleSleep = IdleSleep.suspend,
    Duration? lockAfterScreenOff,
  }) => _session.setIdlePolicy(
    powerButtonAction: powerButtonAction,
    powerButtonLongPressAction: powerButtonLongPressAction,
    lockEnabled: lockEnabled,
    lockTimeout: lockTimeout,
    dpmsEnabled: dpmsEnabled,
    dpmsTimeout: dpmsTimeout,
    suspendEnabled: suspendEnabled,
    suspendTimeout: suspendTimeout,
    suspendMode: suspendMode,
    idleSleep: idleSleep,
    lockAfterScreenOff: lockAfterScreenOff,
  );

  /// Requests compositor-owned DPMS-off for every currently powered output.
  /// The next physical input wakes outputs through the native idle policy.
  void requestDpmsOff() => _session.requestDpmsOff();

  /// Lights the dark outputs as an input would; the idle timeout starts
  /// again.
  void requestDisplayOn() => _session.requestDisplayOn();

  /// True when the panel is about to keep only the always-on picture lit:
  /// the lock screen fades everything else to black, then calls
  /// [ambientDisplayReady]. False when the panel lights up again.
  Stream<bool> get ambientDisplay => _session.ambientDisplay;

  /// The last of [ambientDisplay].
  bool get ambientDisplayActive => _session.ambientDisplayActive;

  /// The always-on picture keeps only the fingerprint sensor's mark, not the
  /// clock. Read it when [ambientDisplay] says true.
  bool get ambientDisplayFingerprintOnly =>
      _session.ambientDisplayFingerprintOnly;

  /// The power button was held: deniald asks the shell for its power menu.
  Stream<void> get powerMenuRequests => _session.powerMenuRequests;

  /// Whether the user keeps the screen on, as Denial last said.
  bool get stayAwake => _session.stayAwake;
  Stream<bool> get stayAwakeChanges => _session.stayAwakeChanges;

  /// Asks Denial to keep the screen on until the session locks, or to stop.
  void requestStayAwake(bool hold) => _session.requestStayAwake(hold);

  /// The session is ending (logout, poweroff or reboot): deniald gives the
  /// apps a few seconds to quit, then exits. The shell covers every output.
  Stream<void> get sessionEnding => _session.sessionEnding;

  /// Whether [sessionEnding] has fired.
  bool get sessionEndingActive => _session.sessionEndingActive;

  void ambientDisplayReady() => _session.ambientDisplayReady();

  /// The always-on picture changed: deniald lights a dark output for one
  /// frame now instead of at the next minute.
  void ambientDisplayRedraw() => _session.ambientDisplayRedraw();

  /// Sheets clients ask for to prove the user, and what became of them.
  Stream<DenialUserVerificationEvent> get userVerifications =>
      _userVerification.events;

  /// Sends what the user typed on sheet [id] to the client that asked.
  void submitUserVerification(
    int id, {
    required bool pin,
    required String secret,
  }) => _userVerification.submit(id, pin: pin, secret: secret);

  /// The user closed sheet [id].
  void cancelUserVerification(int id) => _userVerification.cancel(id);

  /// The user turned from the fingerprint to sheet [id]'s PIN or password.
  void openUserVerification(int id) => _userVerification.open(id);

  /// Asks for the sheet showing, after the shell started.
  void syncUserVerification() => _userVerification.sync();

  int queryUiDevelopmentState() => _session.queryUiDevelopmentState();

  int enableLiveUiDevelopment() => _session.enableLiveUiDevelopment();

  int disableLiveUiDevelopment() => _session.disableLiveUiDevelopment();

  int setUiDevelopmentWorkspace(String workspace) =>
      _session.setUiDevelopmentWorkspace(workspace);

  int hotReloadUi() => _session.hotReloadUi();

  int hotRestartUi() => _session.hotRestartUi();

  int buildAndActivateOptimizedUi() => _session.buildAndActivateOptimizedUi();

  int restoreOfficialUi() => _session.restoreOfficialUi();

  int revertLastWorkingUi() => _session.revertLastWorkingUi();

  int setUiDevelopmentAutoReload(bool enabled) =>
      _session.setUiDevelopmentAutoReload(enabled);

  /// Starts a program with the environment applications get, displays
  /// included, which `Process.start` does not give it. False when the command
  /// could not be sent.
  bool launchApplication(List<String> argv, {int? launchRequestId}) =>
      _session.launchApplication(argv, launchRequestId: launchRequestId);

  /// Launches with a request id that ended before their window came. After a
  /// failure none will come; otherwise only an application that ran before can
  /// still open one. A program that left something running, or that asked a
  /// service for the application, is not reported: its window may take long.
  Stream<({int requestId, bool failed})> get launchEnds => _session.launchEnds;

  bool launchDesktopApplication(
    String desktopFileId,
    List<String> argv, {
    int? launchRequestId,
  }) => _session.launchDesktopApplication(
    desktopFileId,
    argv,
    launchRequestId: launchRequestId,
  );

  bool takeScreenshot() => _session.takeScreenshot();

  bool screenshotPrepared(int requestId) =>
      _session.screenshotPrepared(requestId);

  bool finishScreenshotRegion(int requestId, Rect region) =>
      _session.finishScreenshotRegion(requestId, region);

  bool cancelScreenshot(int requestId) => _session.cancelScreenshot(requestId);

  /// Asks the native compositor to end this graphical session cleanly.
  ///
  /// This is deliberately not a process launch: deniald terminates its own
  /// Wayland loop and executes the normal runtime/compositor teardown path.
  bool requestLogout() => _session.requestLogout();

  /// Ends the session like [requestLogout] and starts Denial again.
  bool requestRestart() => _session.requestRestart();

  Future<DenialOutputConfiguration> readOutputConfiguration() =>
      _displays.readOutputConfiguration();

  Future<DenialOutputConfiguration> applyOutputConfiguration({
    required int serial,
    required List<DenialOutput> outputs,
    required bool persistent,
    String? primaryOutput,
    int? confirmationTimeoutMilliseconds,
  }) => _displays.applyOutputConfiguration(
    serial: serial,
    outputs: outputs,
    persistent: persistent,
    primaryOutput: primaryOutput,
    confirmationTimeoutMilliseconds: confirmationTimeoutMilliseconds,
  );

  Future<void> confirmOutputConfiguration(int token) =>
      _displays.confirmOutputConfiguration(token);

  Future<void> rollbackOutputConfiguration(int token) =>
      _displays.rollbackOutputConfiguration(token);

  bool dismissNotification(int notificationId) =>
      _events.dismissNotification(notificationId);

  bool invokeNotificationAction(int notificationId, String actionKey) =>
      _events.invokeNotificationAction(notificationId, actionKey);

  bool invokeDefaultNotificationAction(int notificationId) =>
      _events.invokeDefaultNotificationAction(notificationId);

  bool invokeXEmbedTrayAction(
    int windowId,
    SystemTrayAction action,
    Offset position,
  ) => _events.invokeXEmbedTrayAction(windowId, action, position);

  void prewarmHaptics() => _session.prewarmHaptics();

  void sendHapticTap() => _session.sendHapticTap();

  /// [code]: 1 click, 2 tick, 3 heavy click, 5 texture tick.
  void sendHaptic(int code) => _session.sendHaptic(code);

  /// Percent of the calibrated feel, up to 200; zero turns vibration off.
  void sendHapticStrength(int percent) => _session.sendHapticStrength(percent);

  Future<double?> readAudioLevel() => _audio.readAudioLevel();

  void setCallVolume(int step) => _audio.setCallVolume(step);

  void readCallVolume() => _audio.readCallVolume();

  void setAnyCallVolume(int step) => _audio.setAnyCallVolume(step);

  void setRingVolume(int percent) => _audio.setRingVolume(percent);

  void setAlarmVolume(int percent) => _audio.setAlarmVolume(percent);

  void setAudioLevel(int percent, {required int requestSerial}) =>
      _audio.setAudioLevel(percent, requestSerial: requestSerial);

  void requestAudioStreams() => _audio.requestAudioStreams();

  void setAudioStreamLevel(int streamId, int percent) =>
      _audio.setAudioStreamLevel(streamId, percent);

  void requestAudioDevices() => _audio.requestAudioDevices();

  void setAudioDevice(String name) => _audio.setAudioDevice(name);

  void setAudioMuted(AudioMuteTarget target, bool muted, {int streamId = 0}) =>
      _audio.setMuted(target, muted, streamId: streamId);

  void setAudioStreamDevice(int streamId, String name) =>
      _audio.setStreamDevice(streamId, name);

  Stream<AudioInputState> get audioInputs => _audio.inputs;

  void requestAudioInputs() => _audio.requestInputs();

  void setAudioInputDevice(String name) => _audio.setInputDevice(name);

  void setAudioInputLevel(int percent) => _audio.setInputLevel(percent);

  void dispose() {
    if (_context.platform.isDisposed) return;
    releaseInputDeck();
    _inputDeck.dispose();
    _weather.dispose();
    _rotation.dispose();
    _lockCamera.dispose();
    _inputMethodPanel.dispose();
    shellDrops.dispose();
    _context.platform.dispose();
    _settingsDocument.dispose();
    _configuration.dispose();
    _widgets.dispose();
    _windows.dispose();
    _displays.dispose();
    _brightness.dispose();
    _flashlight.dispose();
    _activation.dispose();
    _audio.dispose();
    _session.dispose();
    _events.dispose();
  }
}
