import 'dart:convert';
import 'dart:typed_data';

import 'package:flat_buffers/flat_buffers.dart' as fb;
import 'package:flutter/widgets.dart';

import 'package:denial_wire_protocol/denial_denial.wire_generated.dart'
    as generated;

import '../core/utf8_size.dart';
import '../input/input_layout.dart';
import '../models/display_layout.dart';
import '../models/denial_drag_icon.dart';
import '../models/denial_cursor_state.dart';
import '../models/desktop_notification.dart' as model;
import '../models/input_device_capabilities.dart';
import '../models/keyboard_configuration.dart';
import '../models/output_configuration.dart' show DenialOutputTransform;
import '../models/shortcut_configuration.dart';
import '../models/system_tray_item.dart' as tray_model;
import '../models/denial_pet.dart';
import '../models/denial_split_divider.dart';
import '../models/denial_widget.dart';
import '../models/denial_window.dart';
import '../models/denial_window_event.dart';
import '../models/denial_window_place.dart';

export 'package:denial_wire_protocol/denial_denial.wire_generated.dart';

part 'denial_wire_aligned_builders.dart';

const int denialWireVersion = 1;
const int denialWireMaxBytes = 1024 * 1024;
const int denialWireMaxWindows = 4096;
const int denialWireMaxRegions = 8192;
const int denialWireMaxSurfaces = 32768;
const int denialWireMaxStringLength = 4096;
const int denialWireMaxNotificationActions = 16;
const int denialWireMaxNotificationMessages = 5;
const int denialWireMaxNotificationImageBytes = 512 * 1024;
const int denialWireMaxTrayIconBytes = 512 * 1024;
const int denialWireMaxLocalAppIdBytes = 256;
const int denialWireMaxLocalWindowTitleBytes = 1024;
const int denialWireMaxSettingsDocumentBytes = 256 * 1024;
const int denialWireMaxWidgets = 256;
const int denialWireMaxSplitDividers = 512;
const int denialWireMaxWidgetSizes = 16;
const int denialWireMaxWidgetGestureRegions = 64;
const int denialWireMaxWidgetIdBytes = 128;
const int denialWireMaxWidgetKindBytes = 256;
const double denialWireMaxSystemBarThickness = 512;

/// How many reservations besides the system bar's the shell may make.
const int denialWireMaxWorkAreaReservations = 16;
const double denialWireMaxMaximizePadding = 256;
const int _maxShortcutBindings = 256;
const int _maxShortcutInputs = 256;
const int _maxShortcutCommandArguments = 64;

const String denialWireToNativeChannel = 'denial/wire/to_native';
const String denialWireToFlutterChannel = 'denial/wire/to_flutter';

const int _inputLayoutKeyboardCapture = 1 << 0;
const int _inputLayoutExclusiveShell = 1 << 1;
const int _inputLayoutObserveClientPointerPresses = 1 << 2;
const int _inputLayoutPresentationSpecified = 1 << 3;
const int _inputLayoutMobilePresentation = 1 << 4;
const int _inputWindowVisible = 1 << 0;
const int _inputWindowHitTestDisabled = 1 << 1;
const int _inputWindowGeometryLocked = 1 << 2;
const int _inputWindowSharedTouch = 1 << 3;
const int _widgetAppearanceOnLightBackground = 1 << 0;
const int _keyboardCtrl = 1 << 0;
const int _keyboardPressed = 1 << 1;
const int _keyboardReleased = 1 << 2;
const int _placementPacketBytes = 80;
const int _dragIconPacketBytes = 128;
const int _placementPacketMagic = 0x504e4544; // DENP, little-endian.
const int _dragIconPacketMagic = 0x444e4544; // DEND, little-endian.
const int _structuredPacketMagic = 0x574e4544; // DENW, little-endian.

enum DenialKeyboardKeyPhase { tap, pressed, released }

bool isDenialPlacementPacket(ByteData? data) {
  return data != null &&
      data.lengthInBytes >= 4 &&
      data.getUint32(0, Endian.little) == _placementPacketMagic;
}

bool isDenialDragIconPacket(ByteData? data) {
  return data != null &&
      data.lengthInBytes >= 4 &&
      data.getUint32(0, Endian.little) == _dragIconPacketMagic;
}

class DenialDecodedEnvelope {
  const DenialDecodedEnvelope({
    required this.sequence,
    required this.requestId,
    required this.payloadType,
    required this.payload,
  });

  final int sequence;
  final int requestId;
  final generated.PayloadTypeId payloadType;
  final Object payload;
}

class DenialWireCodec {
  Map<int, DenialWindow>? _publishedWindows;
  List<DenialWindow>? _publishedWindowList;
  List<DenialWidget> _publishedWidgets = const <DenialWidget>[];
  List<DenialSplitDivider> _publishedSplitDividers =
      const <DenialSplitDivider>[];
  int _lastWindowSequence = 0;
  int _nextSequence = 1;
  int _lastPlacementSequence = 0;
  int _lastDragIconSequence = 0;
  int rejectedStructuredMessages = 0;
  int rejectedPlacementPackets = 0;
  int rejectedDragIconPackets = 0;

  Uint8List? encodePluginActionCatalog(
    int generation,
    List<Map<String, Object>> actions,
  ) => _encodeEnvelope(
    generated.PayloadTypeId.PluginActionCatalog,
    generated.PluginActionCatalogObjectBuilder(
      generation: generation,
      actionsJson: jsonEncode(actions),
    ),
  );

  Uint8List? encodeSettingsPages(String pagesJson) => _encodeEnvelope(
    generated.PayloadTypeId.PluginSettingsPages,
    generated.PluginSettingsPagesObjectBuilder(pagesJson: pagesJson),
  );

  Uint8List? encodeWindowRules(String rulesJson) => _encodeEnvelope(
    generated.PayloadTypeId.PluginWindowRules,
    generated.PluginWindowRulesObjectBuilder(rulesJson: rulesJson),
  );

  /// The hold a pet the user drags takes if let go now, or none.
  Uint8List? encodePetHold(int petId, DenialPetHold? hold) {
    if (petId <= 0 ||
        (hold != null &&
            (hold.windowId <= 0 ||
                !hold.share.isFinite ||
                hold.share < 0.0 ||
                hold.share > 1.0))) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.PetRequest,
      generated.PetRequestObjectBuilder(
        kind: generated.PetRequestKind.Hold,
        petId: petId,
        windowId: hold?.windowId ?? 0,
        hold: hold?.hold.value ?? 0,
        share: hold?.share ?? 0.0,
      ),
    );
  }

  /// How fast a held pet moves on screen, in logical px/s.
  Uint8List? encodePetCarried(int petId, Offset velocity) {
    if (petId <= 0 || !velocity.isFinite) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.PetRequest,
      generated.PetRequestObjectBuilder(
        kind: generated.PetRequestKind.Carried,
        petId: petId,
        velocityX: velocity.dx,
        velocityY: velocity.dy,
      ),
    );
  }

  Uint8List? encodeThemeAccent(int argb) {
    if (argb < 0 || argb > 0xffffffff) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.ThemeState,
      generated.ThemeStateObjectBuilder(accentSrgb: argb & 0x00ffffff),
    );
  }

  static bool _validWidgetToken(String value, int maxBytes) {
    if (value.isEmpty || value.contains('\x00')) return false;
    return fitsUtf8ByteLimit(value, maxBytes);
  }

  static generated.WidgetState _wireWidgetState(DenialWidgetState state) =>
      switch (state) {
        DenialWidgetState.frozen => generated.WidgetState.Frozen,
        DenialWidgetState.live => generated.WidgetState.Live,
      };

  static generated.WidgetInstanceSpecObjectBuilder? _buildWidgetInstanceSpec(
    DenialWidgetInstanceSpec spec,
  ) {
    if (!_validWidgetToken(spec.instanceId, denialWireMaxWidgetIdBytes) ||
        !_validWidgetToken(spec.providerId, denialWireMaxWidgetIdBytes) ||
        !_validWidgetToken(spec.kind, denialWireMaxWidgetKindBytes) ||
        spec.width <= 0 ||
        spec.height <= 0 ||
        spec.width > 16384 ||
        spec.height > 16384 ||
        spec.sizes.length > denialWireMaxWidgetSizes) {
      return null;
    }
    final sizes = <generated.WidgetSizeObjectBuilder>[];
    for (final size in spec.sizes) {
      if (size.width <= 0 ||
          size.height <= 0 ||
          size.width > 16384 ||
          size.height > 16384) {
        return null;
      }
      sizes.add(
        generated.WidgetSizeObjectBuilder(
          width: size.width,
          height: size.height,
        ),
      );
    }
    return generated.WidgetInstanceSpecObjectBuilder(
      instanceId: spec.instanceId,
      providerId: spec.providerId,
      kind: spec.kind,
      width: spec.width,
      height: spec.height,
      sizes: sizes,
      state: _wireWidgetState(spec.state),
      appearanceFlags: spec.onLightBackground
          ? _widgetAppearanceOnLightBackground
          : 0,
      monitorId: spec.monitorId ?? -1,
    );
  }

  Uint8List? encodeSyncWidgetInstances({
    required bool authoritative,
    required List<DenialWidgetInstanceSpec> instances,
  }) {
    if (instances.length > denialWireMaxWidgets) {
      return null;
    }
    final built = <generated.WidgetInstanceSpecObjectBuilder>[];
    final seen = <String>{};
    for (final spec in instances) {
      if (!seen.add(spec.instanceId)) {
        return null;
      }
      final item = _buildWidgetInstanceSpec(spec);
      if (item == null) return null;
      built.add(item);
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.WidgetRequest,
      generated.WidgetRequestObjectBuilder(
        kind: generated.WidgetRequestKind.SyncInstances,
        authoritative: authoritative,
        instances: built,
      ),
    );
  }

  Uint8List? encodeCreateWidgetInstance(DenialWidgetInstanceSpec spec) {
    final built = _buildWidgetInstanceSpec(spec);
    if (built == null) return null;
    return _encodeEnvelope(
      generated.PayloadTypeId.WidgetRequest,
      generated.WidgetRequestObjectBuilder(
        kind: generated.WidgetRequestKind.CreateInstance,
        instance: built,
      ),
    );
  }

  Uint8List? encodeConfigureWidget({
    required String instanceId,
    required int width,
    required int height,
    int? monitorId,
  }) {
    if (!_validWidgetToken(instanceId, denialWireMaxWidgetIdBytes) ||
        width <= 0 ||
        height <= 0 ||
        width > 16384 ||
        height > 16384) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.WidgetRequest,
      generated.WidgetRequestObjectBuilder(
        kind: generated.WidgetRequestKind.Configure,
        instanceId: instanceId,
        width: width,
        height: height,
        monitorId: monitorId ?? -1,
      ),
    );
  }

  Uint8List? encodeUpdateWidgetSizes({
    required String instanceId,
    required List<DenialWidgetSize> sizes,
  }) {
    if (!_validWidgetToken(instanceId, denialWireMaxWidgetIdBytes) ||
        sizes.length > denialWireMaxWidgetSizes) {
      return null;
    }
    final built = <generated.WidgetSizeObjectBuilder>[];
    for (final size in sizes) {
      if (size.width <= 0 ||
          size.height <= 0 ||
          size.width > 16384 ||
          size.height > 16384) {
        return null;
      }
      built.add(
        generated.WidgetSizeObjectBuilder(
          width: size.width,
          height: size.height,
        ),
      );
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.WidgetRequest,
      generated.WidgetRequestObjectBuilder(
        kind: generated.WidgetRequestKind.UpdateSizes,
        instanceId: instanceId,
        sizes: built,
      ),
    );
  }

  Uint8List? encodeSetWidgetState({
    required String instanceId,
    required DenialWidgetState state,
    int? monitorId,
  }) {
    if (!_validWidgetToken(instanceId, denialWireMaxWidgetIdBytes)) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.WidgetRequest,
      generated.WidgetRequestObjectBuilder(
        kind: generated.WidgetRequestKind.SetState,
        instanceId: instanceId,
        state: _wireWidgetState(state),
        monitorId: monitorId ?? -1,
      ),
    );
  }

  Uint8List? encodeSetWidgetAppearance({
    required String instanceId,
    required bool onLightBackground,
  }) {
    if (!_validWidgetToken(instanceId, denialWireMaxWidgetIdBytes)) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.WidgetRequest,
      generated.WidgetRequestObjectBuilder(
        kind: generated.WidgetRequestKind.SetAppearance,
        instanceId: instanceId,
        appearanceFlags: onLightBackground
            ? _widgetAppearanceOnLightBackground
            : 0,
      ),
    );
  }

  Uint8List? encodeReconfigureWidget(String instanceId) {
    if (!_validWidgetToken(instanceId, denialWireMaxWidgetIdBytes)) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.WidgetRequest,
      generated.WidgetRequestObjectBuilder(
        kind: generated.WidgetRequestKind.Reconfigure,
        instanceId: instanceId,
      ),
    );
  }

  Uint8List? encodeRemoveWidget(String instanceId) {
    if (!_validWidgetToken(instanceId, denialWireMaxWidgetIdBytes)) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.WidgetRequest,
      generated.WidgetRequestObjectBuilder(
        kind: generated.WidgetRequestKind.Remove,
        instanceId: instanceId,
      ),
    );
  }

  Uint8List? encodeRequestWidgetPreview({
    required String providerId,
    required String widgetKind,
    required int width,
    required int height,
    required int scale120,
    required int serial,
  }) {
    if (!_validWidgetToken(providerId, denialWireMaxWidgetIdBytes) ||
        !_validWidgetToken(widgetKind, denialWireMaxWidgetKindBytes) ||
        width <= 0 ||
        height <= 0 ||
        width > 2048 ||
        height > 2048 ||
        scale120 <= 0) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.WidgetRequest,
      generated.WidgetRequestObjectBuilder(
        kind: generated.WidgetRequestKind.RequestPreview,
        providerId: providerId,
        widgetKind: widgetKind,
        width: width,
        height: height,
        scale120: scale120,
        serial: serial,
      ),
    );
  }

  Uint8List? encodeRefreshWidgetCatalog({String? providerId}) {
    if (providerId != null &&
        !_validWidgetToken(providerId, denialWireMaxWidgetIdBytes)) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.WidgetRequest,
      generated.WidgetRequestObjectBuilder(
        kind: generated.WidgetRequestKind.RefreshCatalog,
        providerId: providerId,
      ),
    );
  }

  Uint8List? encodeClaimWidgetTouch(int widgetId) {
    if (widgetId <= 0) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.WidgetRequest,
      generated.WidgetRequestObjectBuilder(
        kind: generated.WidgetRequestKind.ClaimTouch,
        widgetId: widgetId,
      ),
    );
  }

  Uint8List? encodeInputLayout(InputLayoutSnapshot snapshot) {
    if (snapshot.shellRegions.length > denialWireMaxRegions ||
        snapshot.softwareKeyboardRegions.length > denialWireMaxRegions ||
        snapshot.edgeSwipeRegions.length > denialWireMaxRegions ||
        snapshot.windows.length + snapshot.sharedWidgetRegions.length >
            denialWireMaxRegions ||
        snapshot.visibleSurfaceIds.length > denialWireMaxSurfaces ||
        snapshot.visibleSurfaceIds.any((surfaceId) => surfaceId <= 0)) {
      return null;
    }

    final shellRegions = <generated.WireRectObjectBuilder>[];
    for (final rect in snapshot.shellRegions) {
      if (!_validRect(rect)) {
        return null;
      }
      shellRegions.add(_rectBuilder(rect));
    }

    final softwareKeyboardRegions = <generated.WireRectObjectBuilder>[];
    for (final rect in snapshot.softwareKeyboardRegions) {
      if (!_validRect(rect)) {
        return null;
      }
      softwareKeyboardRegions.add(_rectBuilder(rect));
    }

    final edgeSwipeRegions = <generated.EdgeSwipeRegionObjectBuilder>[];
    for (final region in snapshot.edgeSwipeRegions) {
      if (!_validRect(region.rect)) {
        return null;
      }
      edgeSwipeRegions.add(
        generated.EdgeSwipeRegionObjectBuilder(
          rect: _rectBuilder(region.rect),
          edge: switch (region.edge) {
            InputEdge.left => generated.InputEdge.Left,
            InputEdge.right => generated.InputEdge.Right,
            InputEdge.top => generated.InputEdge.Top,
            InputEdge.bottom => generated.InputEdge.Bottom,
          },
        ),
      );
    }

    final combinedEntries =
        <
          ({
            int z,
            int surfaceId,
            generated.InputWindowRegionObjectBuilder builder,
          })
        >[];
    final seenSurfaceIds = <int>{};
    for (final window in snapshot.windows) {
      if (window.window.objectId <= 0 ||
          window.targetSurfaceId <= 0 ||
          window.window.windowId <= 0 ||
          !_validRect(window.rect) ||
          !_validRect(window.sourceRect)) {
        return null;
      }
      if (!seenSurfaceIds.add(window.targetSurfaceId)) {
        return null;
      }
      var flags = 0;
      if (window.visible) {
        flags |= _inputWindowVisible;
      }
      // Preserve the JSON protocol's safe default: a missing input flag means
      // the visible client is hit-testable. Only explicit opt-out sets a bit.
      if (!window.hitTest) {
        flags |= _inputWindowHitTestDisabled;
      }
      if (window.geometryLocked) {
        flags |= _inputWindowGeometryLocked;
      }
      combinedEntries.add((
        z: window.z,
        surfaceId: window.targetSurfaceId,
        builder: generated.InputWindowRegionObjectBuilder(
          objectId: window.window.objectId,
          surfaceId: window.targetSurfaceId,
          windowId: window.window.windowId,
          rect: _rectBuilder(window.rect),
          sourceRect: _rectBuilder(window.sourceRect),
          z: window.z,
          flags: flags,
        ),
      ));
    }
    for (final widget in snapshot.sharedWidgetRegions) {
      if (widget.widgetId <= 0 ||
          widget.surfaceId <= 0 ||
          !_validRect(widget.rect) ||
          !_validRect(widget.sourceRect)) {
        return null;
      }
      if (!seenSurfaceIds.add(widget.surfaceId)) {
        continue;
      }
      var flags = _inputWindowSharedTouch;
      if (widget.visible) {
        flags |= _inputWindowVisible;
      }
      if (!widget.hitTest) {
        flags |= _inputWindowHitTestDisabled;
      }
      combinedEntries.add((
        z: widget.z,
        surfaceId: widget.surfaceId,
        builder: generated.InputWindowRegionObjectBuilder(
          objectId: widget.widgetId,
          surfaceId: widget.surfaceId,
          windowId: widget.widgetId,
          rect: _rectBuilder(widget.rect),
          sourceRect: _rectBuilder(widget.sourceRect),
          z: widget.z,
          flags: flags,
        ),
      ));
    }
    combinedEntries.sort((left, right) {
      final z = right.z.compareTo(left.z);
      return z != 0 ? z : right.surfaceId.compareTo(left.surfaceId);
    });
    final windows = <generated.InputWindowRegionObjectBuilder>[
      for (final entry in combinedEntries) entry.builder,
    ];

    var flags = 0;
    if (snapshot.keyboardCapture) {
      flags |= _inputLayoutKeyboardCapture;
    }
    if (snapshot.exclusiveShellMode) {
      flags |= _inputLayoutExclusiveShell;
    }
    if (snapshot.observeClientPointerPresses) {
      flags |= _inputLayoutObserveClientPointerPresses;
    }
    if (snapshot.mobilePresentation case final mobile?) {
      flags |= _inputLayoutPresentationSpecified;
      if (mobile) {
        flags |= _inputLayoutMobilePresentation;
      }
    }

    return _encodeEnvelope(
      generated.PayloadTypeId.InputLayout,
      _AlignedInputLayoutObjectBuilder(
        epoch: snapshot.epoch,
        flags: flags,
        shellRegions: shellRegions,
        windows: windows,
        visibleSurfaceIds: snapshot.visibleSurfaceIds,
        softwareKeyboardRegions: softwareKeyboardRegions,
        edgeSwipeRegions: edgeSwipeRegions,
      ),
    );
  }

  Uint8List encodeWindowRequest(
    generated.WindowRequestKind kind, {
    int requestId = 0,
    int windowId = 0,
    Rect? geometry,
    String? appId,
    String? title,
    generated.SystemBarSide? systemBarSide,
    List<int>? systemBarMonitorIds,
    int flags = 0,
    int monitorId = -1,
    int workspaceId = 1,
    generated.WindowPlaceKind? placeKind,
    Rect? placeShare,
    DenialWindowFrameMargins? frameMargins,
    DenialWindowFrameMargins? maximizedFrameMargins,
    int targetWindowId = 0,
    int splitGroupId = 0,
    int splitPath = 0,
    double splitRatio = 0.5,
  }) {
    return _encodeEnvelope(
      generated.PayloadTypeId.WindowRequest,
      generated.WindowRequestObjectBuilder(
        kind: kind,
        windowId: windowId,
        geometry: geometry == null ? null : _rectBuilder(geometry),
        appId: appId,
        title: title,
        systemBarSide: systemBarSide,
        systemBarMonitorIds: systemBarMonitorIds,
        flags: flags,
        monitorId: monitorId,
        workspaceId: workspaceId,
        windowDeltas: kind == generated.WindowRequestKind.ListWindows,
        placeKind: placeKind,
        placeShare: placeShare == null ? null : _rectBuilder(placeShare),
        frameMargins: frameMargins == null
            ? null
            : _insetsBuilder(frameMargins),
        maximizedFrameMargins: maximizedFrameMargins == null
            ? null
            : _insetsBuilder(maximizedFrameMargins),
        targetWindowId: targetWindowId,
        splitGroupId: splitGroupId,
        splitPath: splitPath,
        splitRatio: splitRatio,
      ),
      requestId: requestId,
    );
  }

  Uint8List? encodeJoinSplitGroup({
    required int windowId,
    required int targetWindowId,
    DenialSplitDirection? direction,
  }) {
    if (windowId <= 0 || targetWindowId <= 0 || windowId == targetWindowId) {
      return null;
    }
    return encodeWindowRequest(
      generated.WindowRequestKind.JoinSplitGroup,
      windowId: windowId,
      targetWindowId: targetWindowId,
      flags: direction?.wireFlags ?? 0,
    );
  }

  Uint8List? encodeLeaveSplitGroup(int windowId) {
    if (windowId <= 0) {
      return null;
    }
    return encodeWindowRequest(
      generated.WindowRequestKind.LeaveSplitGroup,
      windowId: windowId,
    );
  }

  Uint8List? encodeResizeSplitDivider({
    required int groupId,
    required int path,
    required double ratio,
  }) {
    if (groupId <= 0 ||
        path < 0 ||
        !ratio.isFinite ||
        ratio <= 0.0 ||
        ratio >= 1.0) {
      return null;
    }
    return encodeWindowRequest(
      generated.WindowRequestKind.ResizeSplitDivider,
      splitGroupId: groupId,
      splitPath: path,
      splitRatio: ratio,
    );
  }

  /// A place for [windowId], applied or only resolved. Native answers under
  /// [requestId]. Null when the place cannot be put on the wire.
  Uint8List? encodeWindowPlace({
    required int requestId,
    required int windowId,
    required DenialWindowPlace place,
    required bool apply,
  }) {
    if (requestId <= 0 || windowId <= 0) {
      return null;
    }
    final kind = apply
        ? generated.WindowRequestKind.PlaceWindow
        : generated.WindowRequestKind.ResolveWindowPlace;
    bool validMonitor(int? monitorId) => monitorId == null || monitorId >= 0;
    switch (place) {
      case DenialFreeWindowPlace(:final frame):
        if (!_validRect(frame)) {
          return null;
        }
        return encodeWindowRequest(
          kind,
          requestId: requestId,
          windowId: windowId,
          placeKind: generated.WindowPlaceKind.Free,
          geometry: denialWireWindowGeometry(frame),
        );
      case DenialAreaWindowPlace(:final share, :final monitorId):
        // The slack only absorbs thirds and the like written as doubles.
        const slack = 1e-9;
        if (!_validRect(share) ||
            share.left < 0.0 ||
            share.top < 0.0 ||
            share.right > 1.0 + slack ||
            share.bottom > 1.0 + slack ||
            !validMonitor(monitorId)) {
          return null;
        }
        return encodeWindowRequest(
          kind,
          requestId: requestId,
          windowId: windowId,
          monitorId: monitorId ?? -1,
          placeKind: generated.WindowPlaceKind.Area,
          placeShare: share,
        );
      case DenialFullscreenWindowPlace(:final monitorId):
        if (!validMonitor(monitorId)) {
          return null;
        }
        return encodeWindowRequest(
          kind,
          requestId: requestId,
          windowId: windowId,
          monitorId: monitorId ?? -1,
          placeKind: generated.WindowPlaceKind.Fullscreen,
        );
      case DenialRestoreWindowPlace():
        return encodeWindowRequest(
          kind,
          requestId: requestId,
          windowId: windowId,
          placeKind: generated.WindowPlaceKind.Restore,
        );
    }
  }

  /// Native's answer to a place, or null when it is not one.
  DenialWindowPlaceResult? decodeWindowPlaceResult(
    generated.WindowResponse response,
  ) {
    if (response.kind != generated.WindowResponseKind.Place ||
        response.windowId <= 0) {
      return null;
    }
    final status = switch (response.placeStatus) {
      generated.WindowPlaceStatus.Applied => DenialWindowPlaceStatus.applied,
      generated.WindowPlaceStatus.Adjusted => DenialWindowPlaceStatus.adjusted,
      generated.WindowPlaceStatus.Refused => DenialWindowPlaceStatus.refused,
    };
    final frame = response.frame;
    final geometry = response.geometry;
    if (status == DenialWindowPlaceStatus.refused ||
        !response.success ||
        frame == null ||
        geometry == null) {
      return DenialWindowPlaceResult.refused(response.windowId);
    }
    final frameRect = Rect.fromLTWH(
      frame.x,
      frame.y,
      frame.width,
      frame.height,
    );
    final contentRect = Rect.fromLTWH(
      geometry.x,
      geometry.y,
      geometry.width,
      geometry.height,
    );
    if (!_validRect(frameRect) || !_validRect(contentRect)) {
      return DenialWindowPlaceResult.refused(response.windowId);
    }
    return DenialWindowPlaceResult(
      windowId: response.windowId,
      status: status,
      frame: frameRect,
      contentRect: contentRect,
      monitorId: response.monitorId < 0 ? null : response.monitorId,
    );
  }

  /// Hands the pointer press the shell holds to a native drag of [windowId]:
  /// a move when [resize] is null, else a resize of that edge or corner.
  Uint8List? encodeWindowDrag(int windowId, {DenialWindowResizeEdge? resize}) {
    if (windowId <= 0) {
      return null;
    }
    if (resize == null) {
      return encodeWindowRequest(
        generated.WindowRequestKind.BeginWindowMove,
        windowId: windowId,
      );
    }
    const top = 1;
    const bottom = 2;
    const left = 4;
    const right = 8;
    return encodeWindowRequest(
      generated.WindowRequestKind.BeginWindowResize,
      windowId: windowId,
      flags: switch (resize) {
        DenialWindowResizeEdge.top => top,
        DenialWindowResizeEdge.bottom => bottom,
        DenialWindowResizeEdge.left => left,
        DenialWindowResizeEdge.right => right,
        DenialWindowResizeEdge.topLeft => top | left,
        DenialWindowResizeEdge.topRight => top | right,
        DenialWindowResizeEdge.bottomLeft => bottom | left,
        DenialWindowResizeEdge.bottomRight => bottom | right,
      },
    );
  }

  /// The frame the shell draws around decorated windows, and around
  /// maximized ones when that differs from none.
  /// With [monitorId], on that output only.
  Uint8List? encodeWindowFrame(
    DenialWindowFrameMargins margins, {
    DenialWindowFrameMargins? maximized,
    int? monitorId,
  }) {
    if (!margins.isValid ||
        !(maximized?.isValid ?? true) ||
        (monitorId != null && monitorId < 0)) {
      return null;
    }
    return encodeWindowRequest(
      generated.WindowRequestKind.ConfigureWindowFrame,
      monitorId: monitorId ?? -1,
      frameMargins: margins,
      maximizedFrameMargins: maximized,
    );
  }

  /// The system bar's thickness and the maximize padding on the output
  /// [monitorId] alone, where they differ from every output's; both null
  /// forgets them. Native answers with the display layout under [requestId].
  Uint8List? encodeOutputWorkArea({
    required int requestId,
    required int monitorId,
    double? systemBarThickness,
    double? maximizePadding,
    List<double> reservationThicknesses = const <double>[],
  }) {
    final clear = systemBarThickness == null && maximizePadding == null;
    if (requestId <= 0 ||
        monitorId < 0 ||
        reservationThicknesses.length > denialWireMaxWorkAreaReservations ||
        reservationThicknesses.any(
          (thickness) =>
              !thickness.isFinite ||
              thickness < 0 ||
              thickness > denialWireMaxSystemBarThickness,
        ) ||
        (!clear &&
            (systemBarThickness == null ||
                maximizePadding == null ||
                !systemBarThickness.isFinite ||
                systemBarThickness < 0 ||
                systemBarThickness > denialWireMaxSystemBarThickness ||
                !maximizePadding.isFinite ||
                maximizePadding < 0 ||
                maximizePadding > denialWireMaxMaximizePadding))) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.WindowRequest,
      _AlignedSystemBarRequestObjectBuilder(
        side: generated.SystemBarSide.Top,
        monitorIds: const <int>[],
        systemBarThickness: systemBarThickness ?? -1.0,
        maximizePadding: maximizePadding ?? -1.0,
        outputMonitorId: monitorId,
        reservationThicknesses: clear
            ? const <double>[]
            : List<double>.unmodifiable(reservationThicknesses),
      ),
      requestId: requestId,
    );
  }

  Uint8List? encodeSystemBarConfiguration({
    required int requestId,
    required SystemBarSide side,
    required List<int> monitorIds,
    required double systemBarThickness,
    required double maximizePadding,
    List<EdgeReservation> reservations = const <EdgeReservation>[],
  }) {
    final hidden = side == SystemBarSide.hidden;
    if (requestId <= 0 ||
        reservations.length > denialWireMaxWorkAreaReservations ||
        reservations.any(
          (reservation) =>
              reservation.side == SystemBarSide.hidden ||
              !reservation.thickness.isFinite ||
              reservation.thickness <= 0 ||
              reservation.thickness > denialWireMaxSystemBarThickness ||
              reservation.monitorIds.isEmpty ||
              reservation.monitorIds.any((monitorId) => monitorId < 0) ||
              reservation.monitorIds.toSet().length !=
                  reservation.monitorIds.length,
        ) ||
        (hidden ? monitorIds.isNotEmpty : monitorIds.isEmpty) ||
        monitorIds.length > denialWireMaxWindows ||
        monitorIds.any((monitorId) => monitorId < 0) ||
        monitorIds.toSet().length != monitorIds.length ||
        !systemBarThickness.isFinite ||
        (hidden ? systemBarThickness != 0 : systemBarThickness <= 0) ||
        systemBarThickness > denialWireMaxSystemBarThickness ||
        !maximizePadding.isFinite ||
        maximizePadding < 0 ||
        maximizePadding > denialWireMaxMaximizePadding) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.WindowRequest,
      _AlignedSystemBarRequestObjectBuilder(
        side: _wireSystemBarSide(side),
        monitorIds: List<int>.unmodifiable(monitorIds),
        systemBarThickness: systemBarThickness,
        maximizePadding: maximizePadding,
        reservations: [
          for (final reservation in reservations)
            (
              side: _wireSystemBarSide(reservation.side),
              thickness: reservation.thickness,
              monitorIds: List<int>.unmodifiable(reservation.monitorIds),
            ),
        ],
      ),
      requestId: requestId,
    );
  }

  Uint8List? encodeCreateLocalWindow({
    required String appId,
    required String title,
    required Rect geometry,
  }) {
    final appIdBytes = utf8.encode(appId);
    final titleBytes = utf8.encode(title);
    if (appIdBytes.isEmpty ||
        appIdBytes.length > denialWireMaxLocalAppIdBytes ||
        titleBytes.isEmpty ||
        titleBytes.length > denialWireMaxLocalWindowTitleBytes ||
        appId.contains('\u0000') ||
        title.contains('\u0000') ||
        !_validWindowGeometry(geometry)) {
      return null;
    }
    return encodeWindowRequest(
      generated.WindowRequestKind.CreateLocalWindow,
      geometry: geometry,
      appId: appId,
      title: title,
    );
  }

  Uint8List encodeKeyboardText(String text) {
    return _encodeEnvelope(
      generated.PayloadTypeId.KeyboardCommand,
      generated.KeyboardCommandObjectBuilder(
        kind: generated.KeyboardCommandKind.Text,
        text: text,
      ),
    );
  }

  Uint8List encodeKeyboardReplace(String replaced, String text) {
    return _encodeEnvelope(
      generated.PayloadTypeId.KeyboardCommand,
      generated.KeyboardCommandObjectBuilder(
        kind: generated.KeyboardCommandKind.Replace,
        replaced: replaced,
        text: text,
      ),
    );
  }

  /// [touchX] and [touchY] hold one offset per character of [word], in key
  /// pitches from the key's center (NaN when unknown), or are both empty.
  Uint8List encodeTextPredictionRequest({
    required int serial,
    required String word,
    required List<double> touchX,
    required List<double> touchY,
    required bool manualCapital,
  }) {
    return _encodeEnvelope(
      generated.PayloadTypeId.TextPredictionRequest,
      generated.TextPredictionRequestObjectBuilder(
        serial: serial,
        word: word,
        touchX: touchX,
        touchY: touchY,
        manualCapital: manualCapital,
      ),
    );
  }

  /// A swipe across the letters: one sample per entry, [x] in letter
  /// pitches right of the center of the top letter row's first key, [y] in
  /// row pitches below it, [milliseconds] since the finger landed.
  Uint8List encodeSwipePredictionRequest({
    required int serial,
    required List<double> x,
    required List<double> y,
    required List<int> milliseconds,
  }) {
    return _encodeEnvelope(
      generated.PayloadTypeId.TextPredictionRequest,
      generated.TextPredictionRequestObjectBuilder(
        serial: serial,
        word: '',
        swipeX: x,
        swipeY: y,
        swipeMs: milliseconds,
      ),
    );
  }

  Uint8List encodeKeyboardPanelDismissal(int activationSerial) {
    return _encodeEnvelope(
      generated.PayloadTypeId.KeyboardCommand,
      generated.KeyboardCommandObjectBuilder(
        kind: generated.KeyboardCommandKind.DismissPanel,
        activationSerial: activationSerial,
      ),
    );
  }

  Uint8List encodeNextKeyboardLayout() {
    return _encodeEnvelope(
      generated.PayloadTypeId.KeyboardCommand,
      generated.KeyboardCommandObjectBuilder(
        kind: generated.KeyboardCommandKind.NextLayout,
      ),
    );
  }

  Uint8List encodeKeyboardCopy() {
    return _encodeEnvelope(
      generated.PayloadTypeId.KeyboardCommand,
      generated.KeyboardCommandObjectBuilder(
        kind: generated.KeyboardCommandKind.Copy,
      ),
    );
  }

  Uint8List encodeKeyboardCut() {
    return _encodeEnvelope(
      generated.PayloadTypeId.KeyboardCommand,
      generated.KeyboardCommandObjectBuilder(
        kind: generated.KeyboardCommandKind.Cut,
      ),
    );
  }

  Uint8List encodeKeyboardPaste() {
    return _encodeEnvelope(
      generated.PayloadTypeId.KeyboardCommand,
      generated.KeyboardCommandObjectBuilder(
        kind: generated.KeyboardCommandKind.Paste,
      ),
    );
  }

  Uint8List encodeKeyboardSelectAll() {
    return _encodeEnvelope(
      generated.PayloadTypeId.KeyboardCommand,
      generated.KeyboardCommandObjectBuilder(
        kind: generated.KeyboardCommandKind.SelectAll,
      ),
    );
  }

  Uint8List encodeKeyboardPanelMotion(int height, Duration duration) {
    return _encodeEnvelope(
      generated.PayloadTypeId.KeyboardCommand,
      generated.KeyboardCommandObjectBuilder(
        kind: generated.KeyboardCommandKind.PanelMotion,
        panelHeight: height,
        panelDurationMs: duration.inMilliseconds,
      ),
    );
  }

  Uint8List encodeKeyboardKey(
    String key, {
    bool ctrl = false,
    DenialKeyboardKeyPhase phase = DenialKeyboardKeyPhase.tap,
  }) {
    final phaseFlag = switch (phase) {
      DenialKeyboardKeyPhase.tap => 0,
      DenialKeyboardKeyPhase.pressed => _keyboardPressed,
      DenialKeyboardKeyPhase.released => _keyboardReleased,
    };
    return _encodeEnvelope(
      generated.PayloadTypeId.KeyboardCommand,
      generated.KeyboardCommandObjectBuilder(
        kind: generated.KeyboardCommandKind.Key,
        key: key,
        flags: (ctrl ? _keyboardCtrl : 0) | phaseFlag,
      ),
    );
  }

  Uint8List encodeSettingsRead(
    generated.SettingsRequestKind kind, {
    required int requestId,
  }) {
    if (requestId <= 0 ||
        (kind != generated.SettingsRequestKind.ReadDocument &&
            kind != generated.SettingsRequestKind.ReadKeyboard &&
            kind != generated.SettingsRequestKind.ReadInputDevices)) {
      throw ArgumentError('invalid settings read request');
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.SettingsRequest,
      generated.SettingsRequestObjectBuilder(kind: kind),
      requestId: requestId,
    );
  }

  Uint8List? encodeSettingsDocumentWrite({
    required int requestId,
    required int expectedRevision,
    required String document,
  }) {
    final bytes = utf8.encode(document);
    if (requestId <= 0 ||
        expectedRevision <= 0 ||
        bytes.isEmpty ||
        bytes.length > denialWireMaxSettingsDocumentBytes ||
        bytes.contains(0)) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.SettingsRequest,
      generated.SettingsRequestObjectBuilder(
        kind: generated.SettingsRequestKind.WriteDocument,
        expectedRevision: expectedRevision,
        document: document,
      ),
      requestId: requestId,
    );
  }

  Uint8List? encodeKeyboardConfiguration({
    required int requestId,
    required DenialKeyboardConfiguration configuration,
  }) {
    if (requestId <= 0 ||
        configuration.revision <= 0 ||
        configuration.layouts.isEmpty ||
        configuration.layouts.length > 8 ||
        configuration.options.length > 32 ||
        configuration.repeatDelayMs < 100 ||
        configuration.repeatDelayMs > 5000 ||
        configuration.repeatRateHz < 0 ||
        configuration.repeatRateHz > 100) {
      return null;
    }
    final layouts = <generated.KeyboardLayoutObjectBuilder>[];
    for (final layout in configuration.layouts) {
      if (!_validXkbName(layout.layout, emptyAllowed: false) ||
          !_validXkbName(layout.variant, emptyAllowed: true)) {
        return null;
      }
      layouts.add(
        generated.KeyboardLayoutObjectBuilder(
          layout: layout.layout,
          variant: layout.variant,
        ),
      );
    }
    if (configuration.options.any((option) => !_validXkbOption(option)) ||
        configuration.options.toSet().length != configuration.options.length) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.SettingsRequest,
      generated.SettingsRequestObjectBuilder(
        kind: generated.SettingsRequestKind.ConfigureKeyboard,
        expectedRevision: configuration.revision,
        keyboard: generated.KeyboardConfigurationObjectBuilder(
          layouts: layouts,
          options: configuration.options,
          repeatDelayMs: configuration.repeatDelayMs,
          repeatRateHz: configuration.repeatRateHz,
          activeLayout: 0,
        ),
      ),
      requestId: requestId,
    );
  }

  Uint8List? encodeTouchpadConfiguration({
    required int requestId,
    required DenialInputDeviceCapabilities capabilities,
  }) {
    if (requestId <= 0 ||
        capabilities.revision <= 0 ||
        !capabilities.scrollSpeedFactor.isFinite ||
        capabilities.scrollSpeedFactor < touchpadScrollSpeedFactorMinimum ||
        capabilities.scrollSpeedFactor > touchpadScrollSpeedFactorMaximum ||
        !capabilities.scrollingLayoutSwipeSpeedFactor.isFinite ||
        capabilities.scrollingLayoutSwipeSpeedFactor <
            touchpadScrollingLayoutSwipeSpeedFactorMinimum ||
        capabilities.scrollingLayoutSwipeSpeedFactor >
            touchpadScrollingLayoutSwipeSpeedFactorMaximum) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.SettingsRequest,
      generated.SettingsRequestObjectBuilder(
        kind: generated.SettingsRequestKind.ConfigureTouchpad,
        expectedRevision: capabilities.revision,
        touchpad: generated.TouchpadConfigurationObjectBuilder(
          tapToClickEnabled: capabilities.tapToClickEnabled,
          naturalScrollEnabled: capabilities.naturalScrollEnabled,
          scrollSpeedFactor: capabilities.scrollSpeedFactor,
          scrollingLayoutSwipeSpeedFactor:
              capabilities.scrollingLayoutSwipeSpeedFactor,
        ),
      ),
      requestId: requestId,
    );
  }

  Uint8List? encodeMouseConfiguration({
    required int requestId,
    required DenialInputDeviceCapabilities capabilities,
  }) {
    if (requestId <= 0 ||
        capabilities.revision <= 0 ||
        !capabilities.mouseSpeed.isFinite ||
        capabilities.mouseSpeed < mouseSpeedMinimum ||
        capabilities.mouseSpeed > mouseSpeedMaximum) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.SettingsRequest,
      generated.SettingsRequestObjectBuilder(
        kind: generated.SettingsRequestKind.ConfigureMouse,
        expectedRevision: capabilities.revision,
        mouse: generated.MouseConfigurationObjectBuilder(
          speed: capabilities.mouseSpeed,
          accelerationEnabled: capabilities.mouseAccelerationEnabled,
          naturalScrollEnabled: capabilities.mouseNaturalScrollEnabled,
        ),
      ),
      requestId: requestId,
    );
  }

  Uint8List encodeShortcutRead({required int requestId}) {
    if (requestId <= 0) {
      throw ArgumentError('invalid shortcut read request');
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.SettingsRequest,
      generated.SettingsRequestObjectBuilder(
        kind: generated.SettingsRequestKind.ReadShortcuts,
      ),
      requestId: requestId,
    );
  }

  Uint8List? encodeShortcutValidation({
    required int requestId,
    required DenialShortcutBinding shortcut,
    String? existingShortcut,
  }) {
    if (requestId <= 0 ||
        !_validShortcutBindingWire(shortcut, emptyShortcutAllowed: true) ||
        (existingShortcut != null &&
            !_validShortcutWireString(existingShortcut))) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.SettingsRequest,
      generated.SettingsRequestObjectBuilder(
        kind: generated.SettingsRequestKind.ValidateShortcut,
        shortcut: _shortcutBindingBuilder(shortcut),
        existingShortcut: existingShortcut,
      ),
      requestId: requestId,
    );
  }

  Uint8List? encodeShortcutMutation({
    required generated.SettingsRequestKind kind,
    required int requestId,
    required int expectedRevision,
    DenialShortcutBinding? shortcut,
    String? existingShortcut,
  }) {
    final shapeIsValid = switch (kind) {
      generated.SettingsRequestKind.AddShortcut =>
        shortcut != null && existingShortcut == null,
      generated.SettingsRequestKind.UpdateShortcut =>
        shortcut != null && existingShortcut != null,
      generated.SettingsRequestKind.RemoveShortcut =>
        shortcut == null && existingShortcut != null,
      generated.SettingsRequestKind.RestoreShortcuts =>
        shortcut == null && existingShortcut == null,
      _ => false,
    };
    if (!shapeIsValid ||
        requestId <= 0 ||
        expectedRevision <= 0 ||
        (shortcut != null &&
            !_validShortcutBindingWire(shortcut, emptyShortcutAllowed: true)) ||
        (existingShortcut != null &&
            !_validShortcutWireString(existingShortcut))) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.SettingsRequest,
      generated.SettingsRequestObjectBuilder(
        kind: kind,
        expectedRevision: expectedRevision,
        shortcut: shortcut == null ? null : _shortcutBindingBuilder(shortcut),
        existingShortcut: existingShortcut,
      ),
      requestId: requestId,
    );
  }

  DenialInputDeviceCapabilities? decodeInputDeviceCapabilities(
    generated.SettingsResponse response,
  ) {
    final inputDevices = response.inputDevices;
    final touchpad = inputDevices?.touchpad;
    final mouse = inputDevices?.mouse;
    final scrollSpeedFactor = touchpad?.scrollSpeedFactor;
    final scrollingLayoutSwipeSpeedFactor =
        touchpad?.scrollingLayoutSwipeSpeedFactor;
    final mouseSpeed = mouse?.speed;
    if (!response.success ||
        response.kind != generated.SettingsResponseKind.InputDevices ||
        response.revision <= 0 ||
        inputDevices == null ||
        touchpad == null ||
        mouse == null ||
        scrollSpeedFactor == null ||
        scrollingLayoutSwipeSpeedFactor == null ||
        mouseSpeed == null ||
        !scrollSpeedFactor.isFinite ||
        scrollSpeedFactor < touchpadScrollSpeedFactorMinimum ||
        scrollSpeedFactor > touchpadScrollSpeedFactorMaximum ||
        !scrollingLayoutSwipeSpeedFactor.isFinite ||
        scrollingLayoutSwipeSpeedFactor <
            touchpadScrollingLayoutSwipeSpeedFactorMinimum ||
        scrollingLayoutSwipeSpeedFactor >
            touchpadScrollingLayoutSwipeSpeedFactorMaximum ||
        !mouseSpeed.isFinite ||
        mouseSpeed < mouseSpeedMinimum ||
        mouseSpeed > mouseSpeedMaximum) {
      rejectedStructuredMessages += 1;
      return null;
    }
    return DenialInputDeviceCapabilities(
      revision: response.revision,
      hasMouse: inputDevices.hasMouse,
      mouseSpeed: mouseSpeed,
      mouseAccelerationEnabled: mouse.accelerationEnabled,
      mouseNaturalScrollEnabled: mouse.naturalScrollEnabled,
      hasTouchpad: inputDevices.hasTouchpad,
      tapToClickEnabled: touchpad.tapToClickEnabled,
      naturalScrollEnabled: touchpad.naturalScrollEnabled,
      scrollSpeedFactor: scrollSpeedFactor,
      scrollingLayoutSwipeSpeedFactor: scrollingLayoutSwipeSpeedFactor,
    );
  }

  DenialKeyboardConfiguration? decodeKeyboardConfiguration(
    generated.SettingsResponse response,
  ) {
    final keyboard = response.keyboard;
    final sourceLayouts = keyboard?.layouts;
    final sourceOptions = keyboard?.options;
    if (response.kind != generated.SettingsResponseKind.Keyboard ||
        response.revision <= 0 ||
        keyboard == null ||
        sourceLayouts == null ||
        sourceLayouts.isEmpty ||
        sourceLayouts.length > 8 ||
        sourceOptions == null ||
        sourceOptions.length > 32 ||
        keyboard.activeLayout < 0 ||
        keyboard.activeLayout >= sourceLayouts.length ||
        keyboard.repeatDelayMs < 100 ||
        keyboard.repeatDelayMs > 5000 ||
        keyboard.repeatRateHz < 0 ||
        keyboard.repeatRateHz > 100) {
      rejectedStructuredMessages += 1;
      return null;
    }
    final layouts = <DenialKeyboardLayout>[];
    for (final source in sourceLayouts) {
      final layout = source.layout ?? '';
      final variant = source.variant ?? '';
      final displayName = source.displayName ?? '';
      if (!_validXkbName(layout, emptyAllowed: false) ||
          !_validXkbName(variant, emptyAllowed: true) ||
          !fitsUtf8ByteLimit(displayName, denialWireMaxStringLength)) {
        rejectedStructuredMessages += 1;
        return null;
      }
      layouts.add(
        DenialKeyboardLayout(
          layout: layout,
          variant: variant,
          displayName: displayName,
        ),
      );
    }
    if (sourceOptions.any((option) => !_validXkbOption(option)) ||
        sourceOptions.toSet().length != sourceOptions.length) {
      rejectedStructuredMessages += 1;
      return null;
    }
    return DenialKeyboardConfiguration(
      revision: response.revision,
      layouts: List<DenialKeyboardLayout>.unmodifiable(layouts),
      options: List<String>.unmodifiable(sourceOptions),
      repeatDelayMs: keyboard.repeatDelayMs,
      repeatRateHz: keyboard.repeatRateHz,
      activeLayout: keyboard.activeLayout,
    );
  }

  DenialShortcutConfiguration? decodeShortcutConfiguration(
    generated.SettingsResponse response,
  ) {
    final configuration = response.shortcuts;
    final sourceShortcuts = configuration?.shortcuts;
    final sourceActions = configuration?.supportedActions;
    final sourceInputs = configuration?.supportedInputs;
    if (response.kind != generated.SettingsResponseKind.Shortcuts ||
        response.revision <= 0 ||
        configuration == null ||
        sourceShortcuts == null ||
        sourceShortcuts.length > _maxShortcutBindings ||
        sourceActions == null ||
        sourceActions.isEmpty ||
        sourceActions.length > DenialShortcutAction.values.length ||
        sourceInputs == null ||
        sourceInputs.length > _maxShortcutInputs) {
      rejectedStructuredMessages += 1;
      return null;
    }

    final shortcuts = <DenialShortcutBinding>[];
    final shortcutIdentities = <String>{};
    for (final source in sourceShortcuts) {
      final binding = _decodeShortcutBinding(source);
      if (binding == null || !shortcutIdentities.add(binding.shortcut)) {
        rejectedStructuredMessages += 1;
        return null;
      }
      shortcuts.add(binding);
    }

    final actions = sourceActions.map(_shortcutActionFromWire).toList();
    if (actions.toSet().length != actions.length) {
      rejectedStructuredMessages += 1;
      return null;
    }

    final inputs = <DenialShortcutInput>[];
    final inputIdentities = <String>{};
    for (final source in sourceInputs) {
      final canonical = source.canonical;
      final aliases = source.aliases;
      if (canonical == null ||
          !_validShortcutWireString(canonical) ||
          aliases == null ||
          aliases.any((alias) => !_validShortcutWireString(alias)) ||
          aliases.toSet().length != aliases.length ||
          !inputIdentities.add(canonical)) {
        rejectedStructuredMessages += 1;
        return null;
      }
      inputs.add(
        DenialShortcutInput(
          canonical: canonical,
          kind: _shortcutInputKindFromWire(source.kind),
          category: _shortcutInputCategoryFromWire(source.category),
          aliases: aliases,
        ),
      );
    }

    return DenialShortcutConfiguration(
      revision: response.revision,
      shortcuts: shortcuts,
      supportedActions: actions,
      actionGeneration: configuration.actionGeneration,
      pluginActions:
          (jsonDecode(configuration.pluginActionsJson ?? '[]') as List)
              .map(
                (a) => PluginActionDescriptor.fromJson(
                  (a as Map).cast<String, Object?>(),
                ),
              )
              .toList(),
      supportedInputs: inputs,
    );
  }

  DenialShortcutValidation? decodeShortcutValidation(
    generated.SettingsResponse response,
  ) {
    final validation = response.shortcutValidation;
    if (!response.success ||
        response.kind != generated.SettingsResponseKind.ShortcutValidation ||
        response.revision <= 0 ||
        validation == null) {
      rejectedStructuredMessages += 1;
      return null;
    }
    final canonical = validation.canonical;
    final conflict = validation.conflict == null
        ? null
        : _decodeShortcutBinding(validation.conflict!);
    final error = validation.error;
    final kind = switch (validation.kind) {
      generated.ShortcutValidationKind.Valid =>
        DenialShortcutValidationKind.valid,
      generated.ShortcutValidationKind.Conflict =>
        DenialShortcutValidationKind.conflict,
      generated.ShortcutValidationKind.Invalid =>
        DenialShortcutValidationKind.invalid,
    };
    final shapeIsValid = switch (kind) {
      DenialShortcutValidationKind.valid =>
        canonical != null && conflict == null && error == null,
      DenialShortcutValidationKind.conflict =>
        canonical != null && conflict != null && error == null,
      DenialShortcutValidationKind.invalid =>
        canonical == null &&
            conflict == null &&
            error != null &&
            _validShortcutWireString(error),
    };
    if (!shapeIsValid ||
        (canonical != null && !_validShortcutWireString(canonical))) {
      rejectedStructuredMessages += 1;
      return null;
    }
    return DenialShortcutValidation(
      revision: response.revision,
      kind: kind,
      canonical: canonical,
      conflict: conflict,
      error: error,
    );
  }

  Uint8List? encodeNotificationCommand(
    generated.DesktopNotificationCommandKind kind,
    int notificationId, {
    String? actionKey,
  }) {
    if (notificationId <= 0 || notificationId > 0xffffffff) {
      return null;
    }
    final invokesNamedAction =
        kind == generated.DesktopNotificationCommandKind.InvokeAction;
    if (invokesNamedAction) {
      if (actionKey == null ||
          actionKey.isEmpty ||
          !fitsUtf8ByteLimit(actionKey, denialWireMaxStringLength)) {
        return null;
      }
    } else if (actionKey != null && actionKey.isNotEmpty) {
      return null;
    }

    return _encodeEnvelope(
      generated.PayloadTypeId.DesktopNotificationCommand,
      generated.DesktopNotificationCommandObjectBuilder(
        kind: kind,
        notificationId: notificationId,
        actionKey: invokesNamedAction ? actionKey : null,
      ),
    );
  }

  Uint8List? encodeXEmbedTrayCommand(
    generated.XembedTrayCommandKind kind,
    int windowId,
    Offset position,
  ) {
    if (windowId <= 0 ||
        windowId > 0xffffffff ||
        !position.dx.isFinite ||
        !position.dy.isFinite) {
      return null;
    }
    final x = position.dx.round();
    final y = position.dy.round();
    if (x < -0x80000000 ||
        x > 0x7fffffff ||
        y < -0x80000000 ||
        y > 0x7fffffff) {
      return null;
    }
    return _encodeEnvelope(
      generated.PayloadTypeId.XEmbedTrayCommand,
      generated.XembedTrayCommandObjectBuilder(
        kind: kind,
        windowId: windowId,
        x: x,
        y: y,
      ),
    );
  }

  tray_model.XEmbedTrayEvent? decodeXEmbedTrayEvent(
    generated.XembedTrayEvent event,
  ) {
    if (event.windowId <= 0) {
      rejectedStructuredMessages += 1;
      return null;
    }
    final kind = switch (event.kind) {
      generated.XembedTrayEventKind.Added =>
        tray_model.XEmbedTrayEventKind.added,
      generated.XembedTrayEventKind.Updated =>
        tray_model.XEmbedTrayEventKind.updated,
      generated.XembedTrayEventKind.Removed =>
        tray_model.XEmbedTrayEventKind.removed,
    };
    if (kind == tray_model.XEmbedTrayEventKind.removed) {
      if (event.icon != null) {
        rejectedStructuredMessages += 1;
        return null;
      }
      return tray_model.XEmbedTrayEvent(kind: kind, windowId: event.windowId);
    }
    final icon = event.icon;
    final rgba = icon?.rgba;
    if (icon == null ||
        icon.windowId != event.windowId ||
        icon.width <= 0 ||
        icon.height <= 0 ||
        icon.width > 512 ||
        icon.height > 512 ||
        (icon.title?.length ?? 0) > denialWireMaxStringLength ||
        rgba == null ||
        rgba.length != icon.width * icon.height * 4 ||
        rgba.length > denialWireMaxTrayIconBytes) {
      rejectedStructuredMessages += 1;
      return null;
    }
    return tray_model.XEmbedTrayEvent(
      kind: kind,
      windowId: event.windowId,
      item: tray_model.SystemTrayItem(
        id: 'xembed:${event.windowId}',
        source: tray_model.SystemTrayItemSource.xEmbed,
        title: icon.title ?? 'X11 tray icon',
        status: tray_model.SystemTrayStatus.active,
        iconName: '',
        iconThemePath: '',
        iconPixmap: tray_model.SystemTrayIconPixmap(
          width: icon.width,
          height: icon.height,
          rgba: Uint8List.fromList(rgba),
        ),
        menuAvailable: true,
        primaryOpensMenu: false,
      ),
    );
  }

  DenialCursorState? decodeCursorState(generated.CursorState state) {
    final hotspot = state.hotspot;
    final shape = state.shape?.trim().toLowerCase() ?? '';
    final sourceLayers = state.surfaces ?? const <generated.SurfaceLayer>[];
    if (state.epoch <= 0 ||
        hotspot == null ||
        !hotspot.x.isFinite ||
        !hotspot.y.isFinite ||
        sourceLayers.length > denialWireMaxSurfaces) {
      rejectedStructuredMessages += 1;
      return null;
    }

    final kind = switch (state.kind) {
      generated.CursorStateKind.Hidden => DenialCursorStateKind.hidden,
      generated.CursorStateKind.Named => DenialCursorStateKind.named,
      generated.CursorStateKind.Surface => DenialCursorStateKind.surface,
    };
    if ((kind == DenialCursorStateKind.named &&
            (shape.isEmpty || shape.length > denialWireMaxStringLength)) ||
        (kind != DenialCursorStateKind.named && shape.isNotEmpty) ||
        (kind != DenialCursorStateKind.surface && sourceLayers.isNotEmpty)) {
      rejectedStructuredMessages += 1;
      return null;
    }

    final sourceDragLayers =
        state.dragSurfaces ?? const <generated.SurfaceLayer>[];
    if (sourceDragLayers.length > denialWireMaxSurfaces ||
        (!state.dragActive && sourceDragLayers.isNotEmpty)) {
      rejectedStructuredMessages += 1;
      return null;
    }
    final identities = <int>{};
    List<DenialSurfaceLayer>? decodeTree(
      List<generated.SurfaceLayer> sourceLayers,
    ) {
      final layers = <DenialSurfaceLayer>[];
      final treeIdentities = <int>{};
      var lastCompositionOrder = -1;
      for (var index = 0; index < sourceLayers.length; index += 1) {
        final layer = _decodeSurfaceLayer(sourceLayers[index]);
        final isRoot = index == 0;
        if (!_validSurfaceLayer(layer) ||
            layer.transform > 7 ||
            layer.scale120 <= 0 ||
            !identities.add(layer.surfaceId) ||
            !treeIdentities.add(layer.surfaceId) ||
            layer.popupRootSurfaceId != 0 ||
            layer.compositionOrder < lastCompositionOrder ||
            (isRoot &&
                (layer.role != DenialSurfaceRole.root ||
                    layer.parentSurfaceId != 0)) ||
            (!isRoot &&
                (layer.role != DenialSurfaceRole.subsurface ||
                    layer.parentSurfaceId <= 0 ||
                    !treeIdentities.contains(layer.parentSurfaceId)))) {
          return null;
        }
        lastCompositionOrder = layer.compositionOrder;
        layers.add(layer);
      }
      return List<DenialSurfaceLayer>.unmodifiable(layers);
    }

    final layers = decodeTree(sourceLayers);
    final dragLayers = decodeTree(sourceDragLayers);
    if (layers == null || dragLayers == null) {
      rejectedStructuredMessages += 1;
      return null;
    }
    return DenialCursorState(
      epoch: state.epoch,
      kind: kind,
      shape: shape,
      hotspot: Offset(hotspot.x, hotspot.y),
      surfaceLayers: layers,
      dragActive: state.dragActive,
      dragSurfaceLayers: dragLayers,
    );
  }

  DenialDecodedEnvelope? decodeStructured(ByteData? data) {
    if (data == null ||
        data.lengthInBytes < 12 ||
        data.lengthInBytes > denialWireMaxBytes) {
      rejectedStructuredMessages += 1;
      return null;
    }

    final bytes = Uint8List.view(
      data.buffer,
      data.offsetInBytes,
      data.lengthInBytes,
    );
    if (data.getUint32(4, Endian.little) != _structuredPacketMagic) {
      rejectedStructuredMessages += 1;
      return null;
    }

    try {
      final envelope = generated.Envelope(bytes);
      final sequence = envelope.sequence;
      final payloadType = envelope.payloadType;
      final payload = envelope.payload;
      if (envelope.protocolVersion != denialWireVersion ||
          sequence <= 0 ||
          payloadType == null ||
          payloadType == generated.PayloadTypeId.NONE ||
          payload == null ||
          !_nativePayloadType(payloadType)) {
        rejectedStructuredMessages += 1;
        return null;
      }
      return DenialDecodedEnvelope(
        sequence: sequence,
        requestId: envelope.requestId,
        payloadType: payloadType,
        payload: payload as Object,
      );
    } on Object {
      rejectedStructuredMessages += 1;
      return null;
    }
  }

  DenialWindowPlacementEvent? decodePlacement(ByteData? data) {
    if (data == null || data.lengthInBytes != _placementPacketBytes) {
      rejectedPlacementPackets += 1;
      return null;
    }

    try {
      if (!isDenialPlacementPacket(data) ||
          data.getUint16(4, Endian.little) != denialWireVersion ||
          data.getUint16(6, Endian.little) != 2 ||
          data.getUint32(8, Endian.little) != _placementPacketBytes ||
          data.getUint16(46, Endian.little) != 0) {
        rejectedPlacementPackets += 1;
        return null;
      }

      final sequence = data.getUint64(12, Endian.little);
      final windowId = data.getUint64(20, Endian.little);
      final monitorId = data.getInt64(28, Endian.little);
      final workspaceId = data.getInt64(36, Endian.little);
      final rawPhase = data.getUint8(44);
      final rawChange = data.getUint8(45);
      final x = data.getFloat64(48, Endian.little);
      final y = data.getFloat64(56, Endian.little);
      final width = data.getFloat64(64, Endian.little);
      final height = data.getFloat64(72, Endian.little);
      if (sequence <= _lastPlacementSequence ||
          windowId <= 0 ||
          monitorId < 0 ||
          workspaceId == -1 ||
          rawPhase > 2 ||
          rawChange > 2 ||
          !x.isFinite ||
          !y.isFinite ||
          !width.isFinite ||
          !height.isFinite ||
          width < 1.0 ||
          height < 1.0) {
        rejectedPlacementPackets += 1;
        return null;
      }
      _lastPlacementSequence = sequence;
      return DenialWindowPlacementEvent(
        sequence: sequence,
        windowId: windowId,
        contentRect: Rect.fromLTWH(x, y, width, height),
        monitorId: monitorId,
        workspaceId: workspaceId,
        phase: DenialWindowPlacementPhase.values[rawPhase],
        change: DenialWindowPlacementChange.values[rawChange],
      );
    } on Object {
      rejectedPlacementPackets += 1;
      return null;
    }
  }

  DenialDragIconUpdate? decodeDragIcon(ByteData? data) {
    if (data == null || data.lengthInBytes != _dragIconPacketBytes) {
      rejectedDragIconPackets += 1;
      return null;
    }

    try {
      if (!isDenialDragIconPacket(data) ||
          data.getUint16(4, Endian.little) != denialWireVersion ||
          data.getUint16(6, Endian.little) != 3 ||
          data.getUint32(8, Endian.little) != _dragIconPacketBytes ||
          data.getUint32(24, Endian.little) != 0 ||
          data.getUint32(60, Endian.little) != 0) {
        rejectedDragIconPackets += 1;
        return null;
      }

      final sequence = data.getUint64(12, Endian.little);
      final flags = data.getUint32(20, Endian.little);
      if (sequence <= _lastDragIconSequence || (flags & ~1) != 0) {
        rejectedDragIconPackets += 1;
        return null;
      }

      if ((flags & 1) == 0) {
        _lastDragIconSequence = sequence;
        return DenialDragIconUpdate(sequence: sequence, icon: null);
      }

      final surfaceId = data.getUint64(28, Endian.little);
      final textureId = data.getUint64(36, Endian.little);
      final width = data.getUint32(44, Endian.little);
      final height = data.getUint32(48, Endian.little);
      final transform = data.getUint32(52, Endian.little);
      final scale120 = data.getUint32(56, Endian.little);
      final offsetX = data.getFloat64(64, Endian.little);
      final offsetY = data.getFloat64(72, Endian.little);
      final surfaceWidth = data.getFloat64(80, Endian.little);
      final surfaceHeight = data.getFloat64(88, Endian.little);
      final sourceX = data.getFloat64(96, Endian.little);
      final sourceY = data.getFloat64(104, Endian.little);
      final sourceWidth = data.getFloat64(112, Endian.little);
      final sourceHeight = data.getFloat64(120, Endian.little);
      if (surfaceId <= 0 ||
          textureId <= 0 ||
          textureId > 0x7fffffffffffffff ||
          width <= 0 ||
          height <= 0 ||
          transform > 7 ||
          scale120 <= 0 ||
          !offsetX.isFinite ||
          !offsetY.isFinite ||
          !surfaceWidth.isFinite ||
          !surfaceHeight.isFinite ||
          !sourceX.isFinite ||
          !sourceY.isFinite ||
          !sourceWidth.isFinite ||
          !sourceHeight.isFinite ||
          surfaceWidth <= 0 ||
          surfaceHeight <= 0 ||
          sourceX < 0 ||
          sourceY < 0 ||
          sourceWidth <= 0 ||
          sourceHeight <= 0 ||
          sourceX + sourceWidth > width ||
          sourceY + sourceHeight > height) {
        rejectedDragIconPackets += 1;
        return null;
      }

      _lastDragIconSequence = sequence;
      final layer = DenialSurfaceLayer(
        surfaceId: surfaceId,
        parentSurfaceId: 0,
        popupRootSurfaceId: 0,
        role: DenialSurfaceRole.root,
        textureId: textureId,
        width: width,
        height: height,
        surfaceX: 0,
        surfaceY: 0,
        surfaceWidth: surfaceWidth,
        surfaceHeight: surfaceHeight,
        textureSourceX: sourceX,
        textureSourceY: sourceY,
        textureSourceWidth: sourceWidth,
        textureSourceHeight: sourceHeight,
        transform: transform,
        scale120: scale120,
        compositionOrder: 0,
      );
      return DenialDragIconUpdate(
        sequence: sequence,
        icon: DenialDragIcon(
          sequence: sequence,
          surfaceId: surfaceId,
          offset: Offset(offsetX, offsetY),
          size: Size(surfaceWidth, surfaceHeight),
          layer: layer,
        ),
      );
    } on Object {
      rejectedDragIconPackets += 1;
      return null;
    }
  }

  model.DesktopNotificationEvent? decodeNotificationEvent(
    generated.DesktopNotificationEvent event,
  ) {
    if (event.notificationId <= 0) {
      rejectedStructuredMessages += 1;
      return null;
    }

    final kind = switch (event.kind) {
      generated.DesktopNotificationEventKind.Added =>
        model.DesktopNotificationEventKind.added,
      generated.DesktopNotificationEventKind.Replaced =>
        model.DesktopNotificationEventKind.replaced,
      generated.DesktopNotificationEventKind.Closed =>
        model.DesktopNotificationEventKind.closed,
    };
    if (kind == model.DesktopNotificationEventKind.closed) {
      if (event.closeReason < 1 || event.closeReason > 4) {
        rejectedStructuredMessages += 1;
        return null;
      }
      return model.DesktopNotificationEvent(
        kind: kind,
        notificationId: event.notificationId,
        closeReason: event.closeReason,
      );
    }

    final source = event.notification;
    if (source == null || source.id != event.notificationId) {
      rejectedStructuredMessages += 1;
      return null;
    }
    final sender = source.sender ?? '';
    final appName = source.appName ?? '';
    final appIcon = source.appIcon ?? '';
    final summary = source.summary ?? '';
    final body = source.body ?? '';
    final category = source.category ?? '';
    final desktopEntry = source.desktopEntry ?? '';
    final imagePath = source.imagePath ?? '';
    final soundName = source.soundName ?? '';
    final soundFile = source.soundFile ?? '';
    final groupKey = source.groupKey ?? '';
    final sourceMessages =
        source.messages ?? const <generated.DesktopNotificationMessage>[];
    final sourceActions =
        source.actions ?? const <generated.DesktopNotificationAction>[];
    if (sender.length > denialWireMaxStringLength ||
        appName.length > denialWireMaxStringLength ||
        appIcon.length > denialWireMaxStringLength ||
        summary.length > denialWireMaxStringLength ||
        body.length > denialWireMaxStringLength ||
        category.length > denialWireMaxStringLength ||
        desktopEntry.length > denialWireMaxStringLength ||
        imagePath.length > denialWireMaxStringLength ||
        soundName.length > denialWireMaxStringLength ||
        soundFile.length > denialWireMaxStringLength ||
        groupKey.length > denialWireMaxStringLength ||
        sourceActions.length > denialWireMaxNotificationActions ||
        sourceMessages.length > denialWireMaxNotificationMessages) {
      rejectedStructuredMessages += 1;
      return null;
    }

    final actions = <model.DesktopNotificationAction>[];
    for (final action in sourceActions) {
      final key = action.key ?? '';
      final label = action.label ?? '';
      if (key.length > denialWireMaxStringLength ||
          label.length > denialWireMaxStringLength) {
        rejectedStructuredMessages += 1;
        return null;
      }
      actions.add(model.DesktopNotificationAction(key: key, label: label));
    }

    final messages = <model.DesktopNotificationMessage>[];
    for (final message in sourceMessages) {
      final sender = message.sender ?? '';
      final text = message.text ?? '';
      if (sender.length > denialWireMaxStringLength ||
          text.length > denialWireMaxStringLength) {
        rejectedStructuredMessages += 1;
        return null;
      }
      messages.add(
        model.DesktopNotificationMessage(sender: sender, text: text),
      );
    }

    model.DesktopNotificationImageData? image;
    final sourceImage = source.imageData;
    if (sourceImage != null) {
      final data = sourceImage.data ?? const <int>[];
      final expectedChannels = sourceImage.hasAlpha ? 4 : 3;
      final requiredBytes = sourceImage.rowStride * sourceImage.height;
      if (sourceImage.width <= 0 ||
          sourceImage.height <= 0 ||
          sourceImage.width > 4096 ||
          sourceImage.height > 4096 ||
          sourceImage.bitsPerSample != 8 ||
          sourceImage.channels != expectedChannels ||
          sourceImage.rowStride < sourceImage.width * sourceImage.channels ||
          requiredBytes <= 0 ||
          requiredBytes > denialWireMaxNotificationImageBytes ||
          data.length != requiredBytes) {
        rejectedStructuredMessages += 1;
        return null;
      }
      image = model.DesktopNotificationImageData(
        width: sourceImage.width,
        height: sourceImage.height,
        rowStride: sourceImage.rowStride,
        hasAlpha: sourceImage.hasAlpha,
        bitsPerSample: sourceImage.bitsPerSample,
        channels: sourceImage.channels,
        data: Uint8List.fromList(data),
      );
    }

    return model.DesktopNotificationEvent(
      kind: kind,
      notificationId: event.notificationId,
      closeReason: 0,
      notification: model.DesktopNotification(
        id: source.id,
        sender: sender,
        appName: appName,
        appIcon: appIcon,
        summary: summary,
        body: body,
        actions: List<model.DesktopNotificationAction>.unmodifiable(actions),
        urgency: switch (source.urgency) {
          generated.DesktopNotificationUrgency.Low =>
            model.DesktopNotificationUrgency.low,
          generated.DesktopNotificationUrgency.Normal =>
            model.DesktopNotificationUrgency.normal,
          generated.DesktopNotificationUrgency.Critical =>
            model.DesktopNotificationUrgency.critical,
        },
        category: category,
        desktopEntry: desktopEntry,
        imagePath: imagePath,
        imageData: image,
        resident: source.resident,
        transient: source.transient,
        suppressSound: source.suppressSound,
        actionIcons: source.actionIcons,
        soundName: soundName,
        soundFile: soundFile,
        x: source.x,
        y: source.y,
        hasPosition: source.hasPosition,
        progress: source.progress,
        hasProgress: source.hasProgress,
        expireTimeoutMs: source.expireTimeoutMs,
        alert: source.alert,
        groupKey: groupKey,
        groupSummary: source.groupSummary,
        timeMs: source.timeMs,
        messages: List<model.DesktopNotificationMessage>.unmodifiable(messages),
        clearable: source.clearable,
      ),
    );
  }

  List<DenialWindow>? decodeWindows(
    generated.WindowSnapshot snapshot, {
    int sequence = 0,
  }) {
    // An outstanding full-list response may arrive after a newer publication.
    // It must not roll back the base used by subsequent deltas.
    if (sequence > 0 && sequence < _lastWindowSequence) {
      return _publishedWindowList;
    }
    final source = snapshot.windows ?? const <generated.Window>[];
    final delta = snapshot.delta;
    final order = snapshot.windowOrder ?? const <int>[];
    if (order.length > denialWireMaxWindows) {
      rejectedStructuredMessages += 1;
      return null;
    }
    final orderedIds = order.toSet();
    if ((delta && _publishedWindows == null) ||
        (delta &&
            (orderedIds.length != order.length ||
                order.any((id) => id <= 0))) ||
        (!delta && order.isNotEmpty)) {
      rejectedStructuredMessages += 1;
      return null;
    }
    final restoredSource = snapshot.restoredWindowIds ?? const <int>[];
    final restoredWindowIds = <int>{};
    if (source.length > denialWireMaxWindows ||
        restoredSource.length > (delta ? order.length : source.length) ||
        restoredSource.any(
          (windowId) => windowId <= 0 || !restoredWindowIds.add(windowId),
        )) {
      rejectedStructuredMessages += 1;
      return null;
    }

    final windows = <DenialWindow>[];
    final windowIds = <int>{};
    var surfaceCount = 0;
    for (final window in source) {
      final objectId = window.objectId;
      final surfaceId = window.surfaceId;
      final windowId = window.windowId;
      final width = window.width;
      final height = window.height;
      final title = window.title ?? '';
      final appId = window.appId ?? '';
      if (objectId <= 0 ||
          surfaceId <= 0 ||
          windowId <= 0 ||
          !windowIds.add(windowId) ||
          width <= 0 ||
          height <= 0 ||
          title.length > denialWireMaxStringLength ||
          appId.length > denialWireMaxStringLength) {
        rejectedStructuredMessages += 1;
        return null;
      }
      final sourceLayers = window.surfaces ?? const <generated.SurfaceLayer>[];
      final textureId = window.textureId;
      final contentKind = switch (window.contentKind) {
        generated.WindowContentKind.SurfaceTree =>
          DenialWindowContentKind.surfaceTree,
        generated.WindowContentKind.LocalFlutter =>
          DenialWindowContentKind.localFlutter,
        generated.WindowContentKind.LayerShellBackground =>
          DenialWindowContentKind.layerShellBackground,
        generated.WindowContentKind.LayerShellBottom =>
          DenialWindowContentKind.layerShellBottom,
        generated.WindowContentKind.LayerShellTop =>
          DenialWindowContentKind.layerShellTop,
        generated.WindowContentKind.LayerShellOverlay =>
          DenialWindowContentKind.layerShellOverlay,
        generated.WindowContentKind.PopupSurface =>
          DenialWindowContentKind.popupSurface,
      };
      if (contentKind == DenialWindowContentKind.localFlutter &&
          (textureId != 0 || sourceLayers.isNotEmpty)) {
        rejectedStructuredMessages += 1;
        return null;
      }
      surfaceCount += sourceLayers.length;
      if (surfaceCount > denialWireMaxSurfaces) {
        rejectedStructuredMessages += 1;
        return null;
      }
      final surfaceIds = <int>{};
      final layers = <DenialSurfaceLayer>[];
      var lastCompositionOrder = -1;
      for (final sourceLayer in sourceLayers) {
        final layer = _decodeSurfaceLayer(sourceLayer);
        if (!_validSurfaceLayer(layer) ||
            !surfaceIds.add(layer.surfaceId) ||
            layer.compositionOrder < lastCompositionOrder) {
          rejectedStructuredMessages += 1;
          return null;
        }
        lastCompositionOrder = layer.compositionOrder;
        layers.add(layer);
      }
      final nativeClient = window.clientTexture;
      final clientTexture = nativeClient == null
          ? null
          : DenialClientTexture(
              textureId: nativeClient.textureId,
              width: nativeClient.width,
              height: nativeClient.height,
              sourceWidth: nativeClient.sourceWidth,
              sourceHeight: nativeClient.sourceHeight,
            );
      final transientParentId = window.transientParentId;
      final decoded = DenialWindow(
        objectId: objectId,
        objectKind: window.objectKind == generated.ObjectKind.Surface
            ? 'surface'
            : 'root_surface',
        surfaceId: surfaceId,
        windowId: windowId,
        textureId: textureId,
        title: title,
        appId: appId,
        width: width,
        height: height,
        surfaceX: window.surfaceX,
        surfaceY: window.surfaceY,
        surfaceWidth: window.surfaceWidth,
        surfaceHeight: window.surfaceHeight,
        textureSourceX: window.textureSourceX,
        textureSourceY: window.textureSourceY,
        textureSourceWidth: window.textureSourceWidth,
        textureSourceHeight: window.textureSourceHeight,
        geometryX: window.geometryX,
        geometryY: window.geometryY,
        geometryWidth: window.geometryWidth,
        geometryHeight: window.geometryHeight,
        monitorId: window.monitorId,
        workspaceId: window.workspaceId,
        splitGroupId: window.splitGroupId,
        transientParentObjectId: transientParentId == 0
            ? null
            : transientParentId,
        minimized: window.minimized,
        fullscreen: window.fullscreen,
        maximized: window.maximized,
        transform: window.transform,
        scale120: window.scale120,
        pinned: window.pinned,
        suppressAnimations: window.suppressAnimations,
        restoredAcrossFlutterRestart: restoredWindowIds.contains(windowId),
        serverSideDecorated: window.serverSideDecorated,
        opacity: window.opacity,
        statusColorArgb: window.hasStatusColor ? window.statusColorArgb : null,
        contentX: window.contentX,
        contentY: window.contentY,
        contentWidth: window.contentWidth,
        contentHeight: window.contentHeight,
        surfaceLayers: List<DenialSurfaceLayer>.unmodifiable(layers),
        clientTexture: clientTexture,
        contentKind: contentKind,
        opacityClass: switch (window.opacityClass) {
          generated.WindowOpacityClass.BorderAlphaOnly =>
            DenialWindowOpacityClass.borderAlphaOnly,
          generated.WindowOpacityClass.FullyOpaque =>
            DenialWindowOpacityClass.fullyOpaque,
          generated.WindowOpacityClass.ContentTranslucent =>
            DenialWindowOpacityClass.contentTranslucent,
        },
        pet: window.pet
            ? DenialPet(
                holds: window.petHolds,
                anchor: Offset(window.petAnchorX, window.petAnchorY),
                below: window.petBelow,
                dragged: window.petDragged,
                held: switch (DenialWindowHold.fromValue(window.heldHold)) {
                  final hold? when window.heldByWindowId != 0 => DenialPetHold(
                    windowId: window.heldByWindowId,
                    hold: hold,
                    share: window.heldShare,
                  ),
                  // A hold this shell does not know leaves the pet free.
                  _ => null,
                },
              )
            : null,
        keyboardInset: window.keyboardInset,
        clientTitleBar: window.clientTitleBar,
        wantsAttention: window.wantsAttention,
        scrollAxis: switch (window.scrollAxis) {
          1 => Axis.horizontal,
          2 => Axis.vertical,
          _ => null,
        },
        ambientFrame: window.ambient ? window.ambientFrame : null,
      );
      // FlatBuffers getters parse their field on each access. Validate the
      // materialized snapshot so geometry and layer fields are read only once.
      if (!_finiteWindow(decoded)) {
        rejectedStructuredMessages += 1;
        return null;
      }
      windows.add(decoded);
    }
    if (delta && !orderedIds.containsAll(windowIds)) {
      rejectedStructuredMessages += 1;
      return null;
    }
    final changed = {for (final window in windows) window.windowId: window};
    final merged = <DenialWindow>[];
    for (final id in delta ? order : windows.map((window) => window.windowId)) {
      final next = changed[id] ?? _publishedWindows?[id];
      if (next == null ||
          next.restoredAcrossFlutterRestart != restoredWindowIds.contains(id)) {
        rejectedStructuredMessages += 1;
        return null;
      }
      final previous = _publishedWindows?[id];
      merged.add(previous == next ? previous! : next);
    }
    if (!(delta ? orderedIds : windowIds).containsAll(restoredWindowIds) ||
        merged.fold<int>(
              0,
              (count, window) => count + window.surfaceLayers.length,
            ) >
            denialWireMaxSurfaces) {
      rejectedStructuredMessages += 1;
      return null;
    }
    // Commit only after validating the whole update. Unchanged windows (and
    // their layer lists) retain identity; omitted delta IDs are removed.
    _publishedWindows = {for (final window in merged) window.windowId: window};
    if (sequence > 0) _lastWindowSequence = sequence;
    return _publishedWindowList = List<DenialWindow>.unmodifiable(merged);
  }

  List<DenialWidget>? decodeWidgets(
    generated.WindowSnapshot snapshot, {
    int sequence = 0,
  }) {
    if (sequence > 0 && sequence < _lastWindowSequence) {
      return _publishedWidgets;
    }
    if (!snapshot.widgetsIncluded) {
      return _publishedWidgets;
    }
    final source = snapshot.widgets ?? const <generated.WidgetDescription>[];
    if (source.length > denialWireMaxWidgets) {
      rejectedStructuredMessages += 1;
      return null;
    }
    final decoded = <DenialWidget>[];
    final seenIds = <int>{};
    for (final widget in source) {
      final widgetId = widget.widgetId;
      final instanceId = widget.instanceId ?? '';
      final providerId = widget.providerId ?? '';
      final kind = widget.kind ?? '';
      if (widgetId <= 0 ||
          !seenIds.add(widgetId) ||
          instanceId.isEmpty ||
          providerId.isEmpty ||
          kind.isEmpty ||
          instanceId.length > denialWireMaxStringLength ||
          providerId.length > denialWireMaxStringLength ||
          kind.length > denialWireMaxStringLength) {
        rejectedStructuredMessages += 1;
        return null;
      }
      final sourceLayers = widget.surfaces ?? const <generated.SurfaceLayer>[];
      final layers = <DenialSurfaceLayer>[];
      for (final sourceLayer in sourceLayers) {
        final layer = _decodeSurfaceLayer(sourceLayer);
        if (!_validSurfaceLayer(layer)) {
          rejectedStructuredMessages += 1;
          return null;
        }
        layers.add(layer);
      }
      final rawRegions =
          widget.gestureRegions ?? const <generated.WidgetGestureRegion>[];
      if (rawRegions.length > denialWireMaxWidgetGestureRegions) {
        rejectedStructuredMessages += 1;
        return null;
      }
      final gestureRegions = <DenialWidgetGestureRegion>[];
      for (final region in rawRegions) {
        final r = region.rect;
        if (r == null) continue;
        final rect = Rect.fromLTWH(r.x, r.y, r.width, r.height);
        if (!_validRect(rect)) continue;
        final axis = switch (region.axis) {
          generated.WidgetAxis.Vertical => DenialWidgetAxis.vertical,
          generated.WidgetAxis.Horizontal => DenialWidgetAxis.horizontal,
        };
        gestureRegions.add(DenialWidgetGestureRegion(axis: axis, rect: rect));
      }
      final status = switch (widget.status) {
        generated.WidgetStatus.Loading => DenialWidgetStatus.loading,
        generated.WidgetStatus.Ready => DenialWidgetStatus.ready,
        generated.WidgetStatus.NeedsSetup => DenialWidgetStatus.needsSetup,
        generated.WidgetStatus.Unavailable => DenialWidgetStatus.unavailable,
        generated.WidgetStatus.Gone => DenialWidgetStatus.gone,
      };
      final snapshotPath = widget.snapshotPath;
      decoded.add(
        DenialWidget(
          widgetId: widgetId,
          instanceId: instanceId,
          providerId: providerId,
          kind: kind,
          surfaceId: widget.surfaceId,
          textureId: widget.textureId,
          width: widget.width,
          height: widget.height,
          surfaceWidth: widget.surfaceWidth,
          surfaceHeight: widget.surfaceHeight,
          textureSourceX: widget.textureSourceX,
          textureSourceY: widget.textureSourceY,
          textureSourceWidth: widget.textureSourceWidth,
          textureSourceHeight: widget.textureSourceHeight,
          transform: widget.transform,
          scale120: widget.scale120 > 0 ? widget.scale120 : 120,
          surfaceLayers: List<DenialSurfaceLayer>.unmodifiable(layers),
          status: status,
          statusFlags: widget.statusFlags,
          liveSurface: widget.liveSurface,
          sourceConnected: widget.sourceConnected,
          gestureRegions: List<DenialWidgetGestureRegion>.unmodifiable(
            gestureRegions,
          ),
          snapshotPath: snapshotPath != null && snapshotPath.isNotEmpty
              ? snapshotPath
              : null,
          snapshotGeneration: widget.snapshotGeneration,
        ),
      );
    }
    return _publishedWidgets = List<DenialWidget>.unmodifiable(decoded);
  }

  List<DenialSplitDivider>? decodeSplitDividers(
    generated.WindowSnapshot snapshot, {
    int sequence = 0,
  }) {
    if (sequence > 0 && sequence < _lastWindowSequence) {
      return _publishedSplitDividers;
    }
    if (!snapshot.splitDividersIncluded) {
      return _publishedSplitDividers;
    }
    final source = snapshot.splitDividers ?? const <generated.SplitDivider>[];
    if (source.length > denialWireMaxSplitDividers) {
      rejectedStructuredMessages += 1;
      return null;
    }
    final decoded = <DenialSplitDivider>[];
    for (final divider in source) {
      final rawRect = divider.rect;
      final rawBounds = divider.bounds;
      if (divider.groupId <= 0 ||
          divider.path < 0 ||
          (divider.axis != 0 && divider.axis != 1) ||
          !divider.ratio.isFinite ||
          divider.ratio <= 0.0 ||
          divider.ratio >= 1.0 ||
          divider.firstWindowId <= 0 ||
          divider.secondWindowId <= 0 ||
          rawRect == null ||
          rawBounds == null) {
        rejectedStructuredMessages += 1;
        return null;
      }
      final rect = Rect.fromLTWH(
        rawRect.x,
        rawRect.y,
        rawRect.width,
        rawRect.height,
      );
      final bounds = Rect.fromLTWH(
        rawBounds.x,
        rawBounds.y,
        rawBounds.width,
        rawBounds.height,
      );
      if (!rect.left.isFinite ||
          !rect.top.isFinite ||
          !rect.width.isFinite ||
          !rect.height.isFinite ||
          rect.width <= 0.0 ||
          rect.height <= 0.0 ||
          !bounds.left.isFinite ||
          !bounds.top.isFinite ||
          !bounds.width.isFinite ||
          !bounds.height.isFinite ||
          bounds.width <= 0.0 ||
          bounds.height <= 0.0) {
        rejectedStructuredMessages += 1;
        return null;
      }
      decoded.add(
        DenialSplitDivider(
          groupId: divider.groupId,
          path: divider.path,
          axis: divider.axis == 0
              ? DenialSplitAxis.horizontal
              : DenialSplitAxis.vertical,
          ratio: divider.ratio,
          rect: rect,
          bounds: bounds,
          firstWindowId: divider.firstWindowId,
          secondWindowId: divider.secondWindowId,
        ),
      );
    }
    return _publishedSplitDividers = List<DenialSplitDivider>.unmodifiable(
      decoded,
    );
  }

  DenialWidgetEvent? decodeWidgetEvent(generated.WidgetEvent event) {
    final providerId = event.providerId ?? '';
    if (providerId.isEmpty || providerId.length > denialWireMaxWidgetIdBytes) {
      rejectedStructuredMessages += 1;
      return null;
    }
    return switch (event.kind) {
      generated.WidgetEventKind.SourceConnected =>
        DenialWidgetSourceConnectedEvent(providerId: providerId),
      generated.WidgetEventKind.SourceDisconnected =>
        DenialWidgetSourceDisconnectedEvent(providerId: providerId),
      generated.WidgetEventKind.CatalogChanged =>
        DenialWidgetCatalogChangedEvent(
          providerId: providerId,
          generation: event.generation,
        ),
      generated.WidgetEventKind.PreviewReady => DenialWidgetPreviewReadyEvent(
        providerId: providerId,
        serial: event.serial,
        widgetKind: event.widgetKind ?? '',
      ),
      generated.WidgetEventKind.PreviewFailed => DenialWidgetPreviewFailedEvent(
        providerId: providerId,
        serial: event.serial,
        widgetKind: event.widgetKind ?? '',
      ),
    };
  }

  DisplayLayout? decodeDisplayLayout(generated.DisplayLayout layout) {
    final origin = layout.globalOrigin;
    final logicalSize = layout.logicalSize;
    final pixelSize = layout.pixelSize;
    final sourceOutputs = layout.outputs ?? const <generated.DisplayOutput>[];
    if (origin == null ||
        logicalSize == null ||
        pixelSize == null ||
        sourceOutputs.length > denialWireMaxWindows ||
        !origin.x.isFinite ||
        !origin.y.isFinite ||
        !logicalSize.width.isFinite ||
        !logicalSize.height.isFinite ||
        !pixelSize.width.isFinite ||
        !pixelSize.height.isFinite ||
        !layout.engineScale.isFinite ||
        logicalSize.width <= 0.0 ||
        logicalSize.height <= 0.0 ||
        pixelSize.width <= 0.0 ||
        pixelSize.height <= 0.0 ||
        layout.engineScale <= 0.0 ||
        !layout.systemBarThickness.isFinite ||
        layout.systemBarThickness < 0.0 ||
        !layout.maximizePadding.isFinite ||
        layout.maximizePadding < 0.0) {
      rejectedStructuredMessages += 1;
      return null;
    }

    final outputs = <DisplayOutput>[];
    final outputIds = <int>{};
    for (final output in sourceOutputs) {
      final rect = output.logicalRect;
      final outputPixels = output.pixelSize;
      final name = output.name ?? '';
      if (rect == null ||
          outputPixels == null ||
          name.length > denialWireMaxStringLength ||
          !rect.x.isFinite ||
          !rect.y.isFinite ||
          !rect.width.isFinite ||
          !rect.height.isFinite ||
          !outputPixels.width.isFinite ||
          !outputPixels.height.isFinite ||
          !output.scale.isFinite ||
          !output.refreshRate.isFinite ||
          rect.width <= 0.0 ||
          rect.height <= 0.0 ||
          outputPixels.width <= 0.0 ||
          outputPixels.height <= 0.0 ||
          output.scale <= 0.0 ||
          output.refreshRate <= 0.0 ||
          output.activeWorkspace < 1 ||
          output.activeWorkspace > 9 ||
          output.transform >= DenialOutputTransform.values.length ||
          output.monitorId < 0 ||
          !outputIds.add(output.monitorId)) {
        rejectedStructuredMessages += 1;
        return null;
      }
      outputs.add(
        DisplayOutput(
          monitorId: output.monitorId,
          name: name,
          logicalRect: Rect.fromLTWH(rect.x, rect.y, rect.width, rect.height),
          pixelSize: Size(outputPixels.width, outputPixels.height),
          scale: output.scale,
          refreshRate: output.refreshRate,
          activeWorkspace: output.activeWorkspace,
          transform: DenialOutputTransform.values[output.transform],
        ),
      );
    }

    final encodedMonitorIds = layout.systemBarMonitorIds;
    final systemBarMonitorIds =
        encodedMonitorIds == null || encodedMonitorIds.isEmpty
        ? layout.systemBarMonitorId < 0
              ? const <int>[]
              : <int>[layout.systemBarMonitorId]
        : List<int>.of(encodedMonitorIds);
    if (systemBarMonitorIds.length > outputs.length ||
        systemBarMonitorIds.any(
          (monitorId) => !outputIds.contains(monitorId),
        ) ||
        systemBarMonitorIds.toSet().length != systemBarMonitorIds.length) {
      rejectedStructuredMessages += 1;
      return null;
    }

    final sourceReservations =
        layout.workAreaReservations ?? const <generated.WorkAreaReservation>[];
    if (sourceReservations.length > denialWireMaxWorkAreaReservations ||
        sourceReservations.any(
          (reservation) =>
              !reservation.thickness.isFinite || reservation.thickness < 0.0,
        )) {
      rejectedStructuredMessages += 1;
      return null;
    }
    // Native keeps every reservation, in order, so per-output thicknesses
    // line up; one whose outputs are all gone carries no monitor ids.
    final edgeReservations = <EdgeReservation>[
      for (final reservation in sourceReservations)
        EdgeReservation(
          side: _systemBarSide(reservation.side),
          thickness: reservation.thickness,
          monitorIds: List<int>.unmodifiable(
            (reservation.monitorIds ?? const <int>[]).where(outputIds.contains),
          ),
        ),
    ];

    return DisplayLayout(
      epoch: layout.epoch,
      globalOrigin: Offset(origin.x, origin.y),
      logicalSize: Size(logicalSize.width, logicalSize.height),
      pixelSize: Size(pixelSize.width, pixelSize.height),
      engineScale: layout.engineScale,
      tickerMonitorId: layout.tickerMonitorId,
      systemBarMonitorId: layout.systemBarMonitorId,
      systemBarMonitorIds: List<int>.unmodifiable(systemBarMonitorIds),
      systemBarSide: _systemBarSide(layout.systemBarSide),
      systemBarThickness: layout.systemBarThickness,
      maximizePadding: layout.maximizePadding,
      outputs: List<DisplayOutput>.unmodifiable(outputs),
      edgeReservations: List<EdgeReservation>.unmodifiable(edgeReservations),
    );
  }

  static SystemBarSide _systemBarSide(generated.SystemBarSide side) =>
      switch (side) {
        generated.SystemBarSide.Right => SystemBarSide.right,
        generated.SystemBarSide.Top => SystemBarSide.top,
        generated.SystemBarSide.Bottom => SystemBarSide.bottom,
        generated.SystemBarSide.Hidden => SystemBarSide.hidden,
        generated.SystemBarSide.Left => SystemBarSide.left,
      };

  static generated.SystemBarSide _wireSystemBarSide(SystemBarSide side) =>
      switch (side) {
        SystemBarSide.left => generated.SystemBarSide.Left,
        SystemBarSide.right => generated.SystemBarSide.Right,
        SystemBarSide.top => generated.SystemBarSide.Top,
        SystemBarSide.bottom => generated.SystemBarSide.Bottom,
        SystemBarSide.hidden => generated.SystemBarSide.Hidden,
      };

  Uint8List _encodeEnvelope(
    generated.PayloadTypeId payloadType,
    fb.ObjectBuilder payload, {
    int requestId = 0,
  }) {
    final bytes = generated.EnvelopeObjectBuilder(
      protocolVersion: denialWireVersion,
      sequence: _takeSequence(),
      requestId: requestId,
      payloadType: payloadType,
      payload: payload,
    ).toBytes('DENW');
    if (bytes.length > denialWireMaxBytes) {
      throw StateError('Denial wire message exceeds 1 MiB');
    }
    return bytes;
  }

  int _takeSequence() {
    final sequence = _nextSequence;
    _nextSequence = sequence >= 0x7ffffffffffffffe ? 1 : sequence + 1;
    return sequence;
  }
}
