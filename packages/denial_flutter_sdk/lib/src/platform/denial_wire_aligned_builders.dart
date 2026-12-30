part of 'denial_wire.dart';

// flat_buffers 25.9.23's Dart writeListOfStructs() does not pre-align the
// vector. Without this padding, the trailing fields of one region are read as
// fields of a neighbour, so z/flags migrate between windows. All three wire
// structs are 8-byte aligned and have sizes that are multiples of that
// alignment.
class _AlignedInputLayoutObjectBuilder extends fb.ObjectBuilder {
  _AlignedInputLayoutObjectBuilder({
    required this.epoch,
    required this.flags,
    required this.shellRegions,
    required this.windows,
    required this.visibleSurfaceIds,
    required this.softwareKeyboardRegions,
    required this.edgeSwipeRegions,
  });

  final int epoch;
  final int flags;
  final List<generated.WireRectObjectBuilder> shellRegions;
  final List<generated.InputWindowRegionObjectBuilder> windows;
  final List<int> visibleSurfaceIds;
  final List<generated.WireRectObjectBuilder> softwareKeyboardRegions;

  /// Omitted when empty, so layouts without edge swipes keep their encoding.
  final List<generated.EdgeSwipeRegionObjectBuilder> edgeSwipeRegions;

  @override
  int finish(fb.Builder builder) {
    final shellRegionsOffset = _writeAlignedStructVector(builder, shellRegions);
    final windowsOffset = _writeAlignedStructVector(builder, windows);
    final visibleSurfaceIdsOffset = _writeAlignedUint64Vector(
      builder,
      visibleSurfaceIds,
    );
    final softwareKeyboardRegionsOffset = _writeAlignedStructVector(
      builder,
      softwareKeyboardRegions,
    );
    final edgeSwipeRegionsOffset = edgeSwipeRegions.isEmpty
        ? null
        : _writeAlignedStructVector(builder, edgeSwipeRegions);
    builder.startTable(edgeSwipeRegionsOffset == null ? 6 : 7);
    builder.addUint64(0, epoch);
    builder.addUint32(1, flags);
    builder.addOffset(2, shellRegionsOffset);
    builder.addOffset(3, windowsOffset);
    builder.addOffset(4, visibleSurfaceIdsOffset);
    builder.addOffset(5, softwareKeyboardRegionsOffset);
    builder.addOffset(6, edgeSwipeRegionsOffset);
    return builder.endTable();
  }

  @override
  Uint8List toBytes([String? fileIdentifier]) {
    final builder = fb.Builder(deduplicateTables: false);
    builder.finish(finish(builder), fileIdentifier);
    return builder.buffer;
  }
}

// flat_buffers 25.9.23 has the same length-prefix alignment bug for generated
// List<int> int64 vectors. Keep the setting request strict-verifier compatible
// instead of weakening native verification for all Flutter messages.
class _AlignedSystemBarRequestObjectBuilder extends fb.ObjectBuilder {
  _AlignedSystemBarRequestObjectBuilder({
    required this.side,
    required this.monitorIds,
    required this.systemBarThickness,
    required this.maximizePadding,
    this.outputMonitorId = -1,
    this.reservations = const [],
    this.reservationThicknesses = const <double>[],
  });

  final generated.SystemBarSide side;
  final List<int> monitorIds;
  final double systemBarThickness;
  final double maximizePadding;

  /// With a monitor id, the thickness and padding are that output's alone.
  final int outputMonitorId;

  /// The reservations besides the system bar's; omitted when empty, so a
  /// request without them keeps its encoding.
  final List<
    ({generated.SystemBarSide side, double thickness, List<int> monitorIds})
  >
  reservations;

  /// With a monitor id, the thickness of each reservation on that output.
  final List<double> reservationThicknesses;

  @override
  int finish(fb.Builder builder) {
    int? reservationsOffset;
    if (reservations.isNotEmpty) {
      final offsets = <int>[];
      for (final reservation in reservations) {
        final reservationMonitors = _writeAlignedInt64Vector(
          builder,
          reservation.monitorIds,
        );
        builder.startTable(3);
        builder.addUint8(0, reservation.side.value);
        builder.addFloat64(1, reservation.thickness);
        builder.addOffset(2, reservationMonitors);
        offsets.add(builder.endTable());
      }
      reservationsOffset = builder.writeList(offsets);
    }
    final thicknessesOffset = reservationThicknesses.isEmpty
        ? null
        : _writeAlignedFloat64Vector(builder, reservationThicknesses);
    final monitorIdsOffset = _writeAlignedInt64Vector(builder, monitorIds);
    builder.startTable(
      reservationsOffset == null && thicknessesOffset == null ? 12 : 19,
    );
    builder.addUint8(0, generated.WindowRequestKind.ConfigureSystemBar.value);
    builder.addUint8(5, side.value);
    builder.addOffset(6, monitorIdsOffset);
    if (outputMonitorId != -1) {
      builder.addInt64(8, outputMonitorId);
    }
    builder.addFloat64(10, systemBarThickness);
    builder.addFloat64(11, maximizePadding);
    if (reservationsOffset != null) {
      builder.addOffset(17, reservationsOffset);
    }
    if (thicknessesOffset != null) {
      builder.addOffset(18, thicknessesOffset);
    }
    return builder.endTable();
  }

  @override
  Uint8List toBytes([String? fileIdentifier]) {
    final builder = fb.Builder(deduplicateTables: false);
    builder.finish(finish(builder), fileIdentifier);
    return builder.buffer;
  }
}

int _writeAlignedStructVector(
  fb.Builder builder,
  List<fb.ObjectBuilder> values,
) {
  builder.pad((-builder.offset) & 7);
  return builder.writeListOfStructs(values);
}

// flat_buffers 25.9.23 aligns writeListUint64()'s 32-bit length prefix rather
// than its first 64-bit element. Build the vector backwards with the public
// scalar API so native verifiers see a specification-compliant alignment.
int _writeAlignedUint64Vector(fb.Builder builder, List<int> values) {
  builder.pad((-builder.offset) & 7);
  for (var index = values.length - 1; index >= 0; index -= 1) {
    builder.putUint64(values[index]);
  }
  return builder.endStructVector(values.length);
}

int _writeAlignedFloat64Vector(fb.Builder builder, List<double> values) {
  builder.pad((-builder.offset) & 7);
  for (var index = values.length - 1; index >= 0; index -= 1) {
    builder.putFloat64(values[index]);
  }
  return builder.endStructVector(values.length);
}

int _writeAlignedInt64Vector(fb.Builder builder, List<int> values) {
  builder.pad((-builder.offset) & 7);
  for (var index = values.length - 1; index >= 0; index -= 1) {
    builder.putInt64(values[index]);
  }
  return builder.endStructVector(values.length);
}

generated.WireInsetsObjectBuilder _insetsBuilder(
  DenialWindowFrameMargins margins,
) {
  return generated.WireInsetsObjectBuilder(
    left: margins.left,
    top: margins.top,
    right: margins.right,
    bottom: margins.bottom,
  );
}

/// [rect] as native accepts a window rectangle: whole pixels, on the scene,
/// no smaller than a window can be.
Rect denialWireWindowGeometry(Rect rect) {
  return Rect.fromLTWH(
    rect.left.round().clamp(0, 16384).toDouble(),
    rect.top.round().clamp(0, 16384).toDouble(),
    rect.width.round().clamp(64, 16384).toDouble(),
    rect.height.round().clamp(64, 16384).toDouble(),
  );
}

generated.WireRectObjectBuilder _rectBuilder(Rect rect) {
  return generated.WireRectObjectBuilder(
    x: rect.left,
    y: rect.top,
    width: rect.width,
    height: rect.height,
  );
}

generated.ShortcutBindingObjectBuilder _shortcutBindingBuilder(
  DenialShortcutBinding binding,
) {
  return switch (binding.target) {
    DenialShortcutPluginActionTarget(:final id) =>
      generated.ShortcutBindingObjectBuilder(
        shortcut: binding.shortcut,
        targetType: generated.ShortcutTargetTypeId.ShortcutPluginActionTarget,
        target: generated.ShortcutPluginActionTargetObjectBuilder(id: id),
      ),
    DenialShortcutActionTarget(:final action) =>
      generated.ShortcutBindingObjectBuilder(
        shortcut: binding.shortcut,
        targetType: generated.ShortcutTargetTypeId.ShortcutDenialActionTarget,
        target: generated.ShortcutDenialActionTargetObjectBuilder(
          action: _shortcutActionToWire(action),
        ),
      ),
    DenialShortcutSpawnTarget(:final command, :final desktopFileId) =>
      generated.ShortcutBindingObjectBuilder(
        shortcut: binding.shortcut,
        targetType: generated.ShortcutTargetTypeId.ShortcutSpawnTarget,
        target: generated.ShortcutSpawnTargetObjectBuilder(
          command: command,
          desktopFileId: desktopFileId,
        ),
      ),
    DenialShortcutSpawnShTarget(:final command) =>
      generated.ShortcutBindingObjectBuilder(
        shortcut: binding.shortcut,
        targetType: generated.ShortcutTargetTypeId.ShortcutSpawnShTarget,
        target: generated.ShortcutSpawnShTargetObjectBuilder(command: command),
      ),
  };
}

DenialShortcutBinding? _decodeShortcutBinding(
  generated.ShortcutBinding binding,
) {
  final shortcut = binding.shortcut;
  if (shortcut == null || !_validShortcutWireString(shortcut)) {
    return null;
  }
  final target = binding.target;
  return switch ((binding.targetType, target)) {
    (
      generated.ShortcutTargetTypeId.ShortcutPluginActionTarget,
      generated.ShortcutPluginActionTarget(id: final id?),
    )
        when _validShortcutWireString(id) =>
      DenialShortcutBinding(
        shortcut: shortcut,
        target: DenialShortcutPluginActionTarget(id),
      ),
    (
      generated.ShortcutTargetTypeId.ShortcutDenialActionTarget,
      generated.ShortcutDenialActionTarget(:final action),
    ) =>
      DenialShortcutBinding(
        shortcut: shortcut,
        target: DenialShortcutActionTarget(_shortcutActionFromWire(action)),
      ),
    (
      generated.ShortcutTargetTypeId.ShortcutSpawnTarget,
      generated.ShortcutSpawnTarget(
        command: final command?,
        desktopFileId: final desktopFileId,
      ),
    )
        when command.isNotEmpty &&
            command.length <= _maxShortcutCommandArguments &&
            command.every(
              (argument) =>
                  _validShortcutWireString(argument, emptyAllowed: true),
            ) &&
            command.first.isNotEmpty &&
            (desktopFileId == null || _validDesktopFileId(desktopFileId)) =>
      DenialShortcutBinding(
        shortcut: shortcut,
        target: DenialShortcutSpawnTarget(
          command,
          desktopFileId: desktopFileId,
        ),
      ),
    (
      generated.ShortcutTargetTypeId.ShortcutSpawnShTarget,
      generated.ShortcutSpawnShTarget(command: final command?),
    )
        when _validShortcutWireString(command) =>
      DenialShortcutBinding(
        shortcut: shortcut,
        target: DenialShortcutSpawnShTarget(command),
      ),
    _ => null,
  };
}

generated.ShortcutActionKind _shortcutActionToWire(
  DenialShortcutAction action,
) {
  return switch (action) {
    DenialShortcutAction.shutdown => generated.ShortcutActionKind.Shutdown,
    DenialShortcutAction.openApplications =>
      generated.ShortcutActionKind.OpenApplications,
    DenialShortcutAction.openDashboard =>
      generated.ShortcutActionKind.OpenDashboard,
    DenialShortcutAction.toggleOverview =>
      generated.ShortcutActionKind.ToggleOverview,
    DenialShortcutAction.openOverview =>
      generated.ShortcutActionKind.OpenOverview,
    DenialShortcutAction.closeOverview =>
      generated.ShortcutActionKind.CloseOverview,
    DenialShortcutAction.resizeGrowWidth =>
      generated.ShortcutActionKind.ResizeGrowWidth,
    DenialShortcutAction.resizeShrinkWidth =>
      generated.ShortcutActionKind.ResizeShrinkWidth,
    DenialShortcutAction.resizeGrowHeight =>
      generated.ShortcutActionKind.ResizeGrowHeight,
    DenialShortcutAction.resizeShrinkHeight =>
      generated.ShortcutActionKind.ResizeShrinkHeight,
    DenialShortcutAction.resetWindowHeight =>
      generated.ShortcutActionKind.ResetWindowHeight,
    DenialShortcutAction.resetWindowWidth =>
      generated.ShortcutActionKind.ResetWindowWidth,
    DenialShortcutAction.cyclePresetWindowWidth =>
      generated.ShortcutActionKind.CyclePresetWindowWidth,
    DenialShortcutAction.toggleVerticalMaximize =>
      generated.ShortcutActionKind.ToggleVerticalMaximize,
    DenialShortcutAction.windowSwitcher =>
      generated.ShortcutActionKind.WindowSwitcher,
    DenialShortcutAction.openClipboard =>
      generated.ShortcutActionKind.OpenClipboard,
    DenialShortcutAction.captureRegion =>
      generated.ShortcutActionKind.CaptureRegion,
    DenialShortcutAction.closeWindow =>
      generated.ShortcutActionKind.CloseWindow,
    DenialShortcutAction.minimizeWindow =>
      generated.ShortcutActionKind.MinimizeWindow,
    DenialShortcutAction.minimizeAllWindows =>
      generated.ShortcutActionKind.MinimizeAllWindows,
    DenialShortcutAction.toggleMaximize =>
      generated.ShortcutActionKind.ToggleMaximize,
    DenialShortcutAction.toggleFullscreen =>
      generated.ShortcutActionKind.ToggleFullscreen,
    DenialShortcutAction.toggleWindowAlwaysOnTop =>
      generated.ShortcutActionKind.ToggleWindowAlwaysOnTop,
    DenialShortcutAction.releasePointer =>
      generated.ShortcutActionKind.ReleasePointer,
    DenialShortcutAction.lockScreen => generated.ShortcutActionKind.LockScreen,
    DenialShortcutAction.volumeUp => generated.ShortcutActionKind.VolumeUp,
    DenialShortcutAction.volumeDown => generated.ShortcutActionKind.VolumeDown,
    DenialShortcutAction.volumeMute => generated.ShortcutActionKind.VolumeMute,
    DenialShortcutAction.brightnessUp =>
      generated.ShortcutActionKind.BrightnessUp,
    DenialShortcutAction.brightnessDown =>
      generated.ShortcutActionKind.BrightnessDown,
    DenialShortcutAction.nextKeyboardLayout =>
      generated.ShortcutActionKind.NextKeyboardLayout,
    DenialShortcutAction.previousKeyboardLayout =>
      generated.ShortcutActionKind.PreviousKeyboardLayout,
    DenialShortcutAction.openSettings =>
      generated.ShortcutActionKind.OpenSettings,
    DenialShortcutAction.focusLeft => generated.ShortcutActionKind.FocusLeft,
    DenialShortcutAction.focusRight => generated.ShortcutActionKind.FocusRight,
    DenialShortcutAction.focusUp => generated.ShortcutActionKind.FocusUp,
    DenialShortcutAction.focusDown => generated.ShortcutActionKind.FocusDown,
    DenialShortcutAction.focusNextMonitor =>
      generated.ShortcutActionKind.FocusNextMonitor,
    DenialShortcutAction.focusPreviousMonitor =>
      generated.ShortcutActionKind.FocusPreviousMonitor,
    DenialShortcutAction.swapLeft => generated.ShortcutActionKind.SwapLeft,
    DenialShortcutAction.swapRight => generated.ShortcutActionKind.SwapRight,
    DenialShortcutAction.swapUp => generated.ShortcutActionKind.SwapUp,
    DenialShortcutAction.swapDown => generated.ShortcutActionKind.SwapDown,
    DenialShortcutAction.previousWorkspace =>
      generated.ShortcutActionKind.PreviousWorkspace,
    DenialShortcutAction.nextWorkspace =>
      generated.ShortcutActionKind.NextWorkspace,
    DenialShortcutAction.moveToPreviousWorkspace =>
      generated.ShortcutActionKind.MoveToPreviousWorkspace,
    DenialShortcutAction.moveToNextWorkspace =>
      generated.ShortcutActionKind.MoveToNextWorkspace,
    DenialShortcutAction.switchWorkspace1 =>
      generated.ShortcutActionKind.SwitchWorkspace1,
    DenialShortcutAction.switchWorkspace2 =>
      generated.ShortcutActionKind.SwitchWorkspace2,
    DenialShortcutAction.switchWorkspace3 =>
      generated.ShortcutActionKind.SwitchWorkspace3,
    DenialShortcutAction.switchWorkspace4 =>
      generated.ShortcutActionKind.SwitchWorkspace4,
    DenialShortcutAction.switchWorkspace5 =>
      generated.ShortcutActionKind.SwitchWorkspace5,
    DenialShortcutAction.switchWorkspace6 =>
      generated.ShortcutActionKind.SwitchWorkspace6,
    DenialShortcutAction.switchWorkspace7 =>
      generated.ShortcutActionKind.SwitchWorkspace7,
    DenialShortcutAction.switchWorkspace8 =>
      generated.ShortcutActionKind.SwitchWorkspace8,
    DenialShortcutAction.switchWorkspace9 =>
      generated.ShortcutActionKind.SwitchWorkspace9,
    DenialShortcutAction.moveToWorkspace1 =>
      generated.ShortcutActionKind.MoveToWorkspace1,
    DenialShortcutAction.moveToWorkspace2 =>
      generated.ShortcutActionKind.MoveToWorkspace2,
    DenialShortcutAction.moveToWorkspace3 =>
      generated.ShortcutActionKind.MoveToWorkspace3,
    DenialShortcutAction.moveToWorkspace4 =>
      generated.ShortcutActionKind.MoveToWorkspace4,
    DenialShortcutAction.moveToWorkspace5 =>
      generated.ShortcutActionKind.MoveToWorkspace5,
    DenialShortcutAction.moveToWorkspace6 =>
      generated.ShortcutActionKind.MoveToWorkspace6,
    DenialShortcutAction.moveToWorkspace7 =>
      generated.ShortcutActionKind.MoveToWorkspace7,
    DenialShortcutAction.moveToWorkspace8 =>
      generated.ShortcutActionKind.MoveToWorkspace8,
    DenialShortcutAction.scrollLayoutUp =>
      generated.ShortcutActionKind.ScrollLayoutUp,
    DenialShortcutAction.scrollLayoutDown =>
      generated.ShortcutActionKind.ScrollLayoutDown,
    DenialShortcutAction.moveToWorkspace9 =>
      generated.ShortcutActionKind.MoveToWorkspace9,
  };
}

DenialShortcutAction _shortcutActionFromWire(
  generated.ShortcutActionKind action,
) {
  return switch (action) {
    generated.ShortcutActionKind.Shutdown => DenialShortcutAction.shutdown,
    generated.ShortcutActionKind.OpenApplications =>
      DenialShortcutAction.openApplications,
    generated.ShortcutActionKind.OpenDashboard =>
      DenialShortcutAction.openDashboard,
    generated.ShortcutActionKind.ToggleOverview =>
      DenialShortcutAction.toggleOverview,
    generated.ShortcutActionKind.OpenOverview =>
      DenialShortcutAction.openOverview,
    generated.ShortcutActionKind.CloseOverview =>
      DenialShortcutAction.closeOverview,
    generated.ShortcutActionKind.ResizeGrowWidth =>
      DenialShortcutAction.resizeGrowWidth,
    generated.ShortcutActionKind.ResizeShrinkWidth =>
      DenialShortcutAction.resizeShrinkWidth,
    generated.ShortcutActionKind.ResizeGrowHeight =>
      DenialShortcutAction.resizeGrowHeight,
    generated.ShortcutActionKind.ResizeShrinkHeight =>
      DenialShortcutAction.resizeShrinkHeight,
    generated.ShortcutActionKind.ResetWindowHeight =>
      DenialShortcutAction.resetWindowHeight,
    generated.ShortcutActionKind.ResetWindowWidth =>
      DenialShortcutAction.resetWindowWidth,
    generated.ShortcutActionKind.CyclePresetWindowWidth =>
      DenialShortcutAction.cyclePresetWindowWidth,
    generated.ShortcutActionKind.ToggleVerticalMaximize =>
      DenialShortcutAction.toggleVerticalMaximize,
    generated.ShortcutActionKind.WindowSwitcher =>
      DenialShortcutAction.windowSwitcher,
    generated.ShortcutActionKind.OpenClipboard =>
      DenialShortcutAction.openClipboard,
    generated.ShortcutActionKind.CaptureRegion =>
      DenialShortcutAction.captureRegion,
    generated.ShortcutActionKind.CloseWindow =>
      DenialShortcutAction.closeWindow,
    generated.ShortcutActionKind.MinimizeWindow =>
      DenialShortcutAction.minimizeWindow,
    generated.ShortcutActionKind.MinimizeAllWindows =>
      DenialShortcutAction.minimizeAllWindows,
    generated.ShortcutActionKind.ToggleMaximize =>
      DenialShortcutAction.toggleMaximize,
    generated.ShortcutActionKind.ToggleFullscreen =>
      DenialShortcutAction.toggleFullscreen,
    generated.ShortcutActionKind.ToggleWindowAlwaysOnTop =>
      DenialShortcutAction.toggleWindowAlwaysOnTop,
    generated.ShortcutActionKind.ReleasePointer =>
      DenialShortcutAction.releasePointer,
    generated.ShortcutActionKind.LockScreen => DenialShortcutAction.lockScreen,
    generated.ShortcutActionKind.VolumeUp => DenialShortcutAction.volumeUp,
    generated.ShortcutActionKind.VolumeDown => DenialShortcutAction.volumeDown,
    generated.ShortcutActionKind.VolumeMute => DenialShortcutAction.volumeMute,
    generated.ShortcutActionKind.BrightnessUp =>
      DenialShortcutAction.brightnessUp,
    generated.ShortcutActionKind.BrightnessDown =>
      DenialShortcutAction.brightnessDown,
    generated.ShortcutActionKind.NextKeyboardLayout =>
      DenialShortcutAction.nextKeyboardLayout,
    generated.ShortcutActionKind.PreviousKeyboardLayout =>
      DenialShortcutAction.previousKeyboardLayout,
    generated.ShortcutActionKind.OpenSettings =>
      DenialShortcutAction.openSettings,
    generated.ShortcutActionKind.FocusLeft => DenialShortcutAction.focusLeft,
    generated.ShortcutActionKind.FocusRight => DenialShortcutAction.focusRight,
    generated.ShortcutActionKind.FocusUp => DenialShortcutAction.focusUp,
    generated.ShortcutActionKind.FocusDown => DenialShortcutAction.focusDown,
    generated.ShortcutActionKind.FocusNextMonitor =>
      DenialShortcutAction.focusNextMonitor,
    generated.ShortcutActionKind.FocusPreviousMonitor =>
      DenialShortcutAction.focusPreviousMonitor,
    generated.ShortcutActionKind.SwapLeft => DenialShortcutAction.swapLeft,
    generated.ShortcutActionKind.SwapRight => DenialShortcutAction.swapRight,
    generated.ShortcutActionKind.SwapUp => DenialShortcutAction.swapUp,
    generated.ShortcutActionKind.SwapDown => DenialShortcutAction.swapDown,
    generated.ShortcutActionKind.PreviousWorkspace =>
      DenialShortcutAction.previousWorkspace,
    generated.ShortcutActionKind.NextWorkspace =>
      DenialShortcutAction.nextWorkspace,
    generated.ShortcutActionKind.MoveToPreviousWorkspace =>
      DenialShortcutAction.moveToPreviousWorkspace,
    generated.ShortcutActionKind.MoveToNextWorkspace =>
      DenialShortcutAction.moveToNextWorkspace,
    generated.ShortcutActionKind.SwitchWorkspace1 =>
      DenialShortcutAction.switchWorkspace1,
    generated.ShortcutActionKind.SwitchWorkspace2 =>
      DenialShortcutAction.switchWorkspace2,
    generated.ShortcutActionKind.SwitchWorkspace3 =>
      DenialShortcutAction.switchWorkspace3,
    generated.ShortcutActionKind.SwitchWorkspace4 =>
      DenialShortcutAction.switchWorkspace4,
    generated.ShortcutActionKind.SwitchWorkspace5 =>
      DenialShortcutAction.switchWorkspace5,
    generated.ShortcutActionKind.SwitchWorkspace6 =>
      DenialShortcutAction.switchWorkspace6,
    generated.ShortcutActionKind.SwitchWorkspace7 =>
      DenialShortcutAction.switchWorkspace7,
    generated.ShortcutActionKind.SwitchWorkspace8 =>
      DenialShortcutAction.switchWorkspace8,
    generated.ShortcutActionKind.SwitchWorkspace9 =>
      DenialShortcutAction.switchWorkspace9,
    generated.ShortcutActionKind.MoveToWorkspace1 =>
      DenialShortcutAction.moveToWorkspace1,
    generated.ShortcutActionKind.MoveToWorkspace2 =>
      DenialShortcutAction.moveToWorkspace2,
    generated.ShortcutActionKind.MoveToWorkspace3 =>
      DenialShortcutAction.moveToWorkspace3,
    generated.ShortcutActionKind.MoveToWorkspace4 =>
      DenialShortcutAction.moveToWorkspace4,
    generated.ShortcutActionKind.MoveToWorkspace5 =>
      DenialShortcutAction.moveToWorkspace5,
    generated.ShortcutActionKind.MoveToWorkspace6 =>
      DenialShortcutAction.moveToWorkspace6,
    generated.ShortcutActionKind.MoveToWorkspace7 =>
      DenialShortcutAction.moveToWorkspace7,
    generated.ShortcutActionKind.MoveToWorkspace8 =>
      DenialShortcutAction.moveToWorkspace8,
    generated.ShortcutActionKind.ScrollLayoutUp =>
      DenialShortcutAction.scrollLayoutUp,
    generated.ShortcutActionKind.ScrollLayoutDown =>
      DenialShortcutAction.scrollLayoutDown,
    generated.ShortcutActionKind.MoveToWorkspace9 =>
      DenialShortcutAction.moveToWorkspace9,
  };
}

DenialShortcutInputKind _shortcutInputKindFromWire(
  generated.ShortcutInputKind kind,
) {
  return switch (kind) {
    generated.ShortcutInputKind.Key => DenialShortcutInputKind.key,
    generated.ShortcutInputKind.Gesture => DenialShortcutInputKind.gesture,
    generated.ShortcutInputKind.Pointer => DenialShortcutInputKind.pointer,
  };
}

DenialShortcutInputCategory _shortcutInputCategoryFromWire(
  generated.ShortcutInputCategory category,
) {
  return switch (category) {
    generated.ShortcutInputCategory.Modifier =>
      DenialShortcutInputCategory.modifier,
    generated.ShortcutInputCategory.Navigation =>
      DenialShortcutInputCategory.navigation,
    generated.ShortcutInputCategory.Editing =>
      DenialShortcutInputCategory.editing,
    generated.ShortcutInputCategory.Punctuation =>
      DenialShortcutInputCategory.punctuation,
    generated.ShortcutInputCategory.$Function =>
      DenialShortcutInputCategory.function,
    generated.ShortcutInputCategory.Media => DenialShortcutInputCategory.media,
    generated.ShortcutInputCategory.Hardware =>
      DenialShortcutInputCategory.hardware,
    generated.ShortcutInputCategory.Special =>
      DenialShortcutInputCategory.special,
    generated.ShortcutInputCategory.Gesture =>
      DenialShortcutInputCategory.gesture,
    generated.ShortcutInputCategory.Pointer =>
      DenialShortcutInputCategory.pointer,
  };
}

bool _validShortcutWireString(String value, {bool emptyAllowed = false}) {
  final bytes = utf8.encode(value);
  return (emptyAllowed || bytes.isNotEmpty) &&
      bytes.length <= denialWireMaxStringLength &&
      !bytes.contains(0);
}

bool _validDesktopFileId(String value) {
  return _validShortcutWireString(value) &&
      value.endsWith('.desktop') &&
      !value.contains('/');
}

bool _validShortcutBindingWire(
  DenialShortcutBinding binding, {
  bool emptyShortcutAllowed = false,
}) {
  if (!_validShortcutWireString(
    binding.shortcut,
    emptyAllowed: emptyShortcutAllowed,
  )) {
    return false;
  }
  return switch (binding.target) {
    DenialShortcutPluginActionTarget(:final id) =>
      id.length <= 256 &&
          !id.startsWith('native.') &&
          RegExp(r'^[a-z0-9_]+\.[A-Za-z0-9_.-]+$').hasMatch(id),
    DenialShortcutActionTarget() => true,
    DenialShortcutSpawnTarget(:final command, :final desktopFileId) =>
      command.length <= _maxShortcutCommandArguments &&
          command.every(
            (argument) =>
                _validShortcutWireString(argument, emptyAllowed: true),
          ) &&
          (desktopFileId == null || _validDesktopFileId(desktopFileId)),
    DenialShortcutSpawnShTarget(:final command) => _validShortcutWireString(
      command,
      emptyAllowed: true,
    ),
  };
}

bool _validRect(Rect rect) {
  return rect.left.isFinite &&
      rect.top.isFinite &&
      rect.width.isFinite &&
      rect.height.isFinite &&
      rect.width > 0.0 &&
      rect.height > 0.0;
}

bool _validWindowGeometry(Rect rect) {
  return _validRect(rect) &&
      rect.left >= 0.0 &&
      rect.top >= 0.0 &&
      rect.left <= 16384.0 &&
      rect.top <= 16384.0 &&
      rect.width >= 64.0 &&
      rect.height >= 64.0 &&
      rect.width <= 16384.0 &&
      rect.height <= 16384.0 &&
      rect.right.isFinite &&
      rect.bottom.isFinite &&
      rect.right <= 0x7fffffff &&
      rect.bottom <= 0x7fffffff;
}

bool _nativePayloadType(generated.PayloadTypeId type) {
  return type == generated.PayloadTypeId.WindowSnapshot ||
      type == generated.PayloadTypeId.DisplayLayout ||
      type == generated.PayloadTypeId.WindowResponse ||
      type == generated.PayloadTypeId.WindowEvent ||
      type == generated.PayloadTypeId.ShellAction ||
      type == generated.PayloadTypeId.PluginActionInvocation ||
      type == generated.PayloadTypeId.CursorShape ||
      type == generated.PayloadTypeId.CursorState ||
      type == generated.PayloadTypeId.CursorPosition ||
      type == generated.PayloadTypeId.TextInputState ||
      type == generated.PayloadTypeId.TextPrediction ||
      type == generated.PayloadTypeId.DesktopNotificationEvent ||
      type == generated.PayloadTypeId.SettingsResponse ||
      type == generated.PayloadTypeId.XEmbedTrayEvent ||
      type == generated.PayloadTypeId.WidgetEvent;
}

DenialSurfaceLayer _decodeSurfaceLayer(generated.SurfaceLayer layer) {
  return DenialSurfaceLayer(
    surfaceId: layer.surfaceId,
    parentSurfaceId: layer.parentSurfaceId,
    popupRootSurfaceId: layer.popupRootSurfaceId,
    role: switch (layer.role) {
      generated.SurfaceRole.Subsurface => DenialSurfaceRole.subsurface,
      generated.SurfaceRole.Popup => DenialSurfaceRole.popup,
      generated.SurfaceRole.Root => DenialSurfaceRole.root,
    },
    textureId: layer.textureId,
    width: layer.width,
    height: layer.height,
    surfaceX: layer.surfaceX,
    surfaceY: layer.surfaceY,
    surfaceWidth: layer.surfaceWidth,
    surfaceHeight: layer.surfaceHeight,
    textureSourceX: layer.textureSourceX,
    textureSourceY: layer.textureSourceY,
    textureSourceWidth: layer.textureSourceWidth,
    textureSourceHeight: layer.textureSourceHeight,
    transform: layer.transform,
    scale120: layer.scale120,
    compositionOrder: layer.compositionOrder,
    opacity: layer.opacity,
    opaque: layer.opaque,
    windowGeometry: _decodeSurfaceWindowGeometry(layer),
  );
}

/// Only a non-empty geometry inside the surface can restrict its materials;
/// anything else conservatively treats the complete surface as visible.
Rect? _decodeSurfaceWindowGeometry(generated.SurfaceLayer layer) {
  final geometry = layer.windowGeometry;
  if (geometry == null) {
    return null;
  }
  final rect = Rect.fromLTWH(
    geometry.x,
    geometry.y,
    geometry.width,
    geometry.height,
  );
  final surface = Rect.fromLTWH(0, 0, layer.surfaceWidth, layer.surfaceHeight);
  return _validRect(rect) &&
          rect.left >= 0 &&
          rect.top >= 0 &&
          rect.right <= surface.right &&
          rect.bottom <= surface.bottom
      ? rect
      : null;
}

bool _validXkbName(String value, {required bool emptyAllowed}) {
  final bytes = value.codeUnits;
  return (emptyAllowed || bytes.isNotEmpty) &&
      bytes.length <= 64 &&
      bytes.every(
        (byte) =>
            (byte >= 0x30 && byte <= 0x39) ||
            (byte >= 0x41 && byte <= 0x5a) ||
            (byte >= 0x61 && byte <= 0x7a) ||
            byte == 0x5f ||
            byte == 0x2b ||
            byte == 0x2d,
      );
}

bool _validXkbOption(String value) {
  if (value.isEmpty || value.length > 64) {
    return false;
  }
  return _validXkbName(value.replaceAll(':', ''), emptyAllowed: false);
}

bool _finiteWindow(DenialWindow window) {
  return (window.clientTexture == null ||
          (window.clientTexture!.isValid &&
              window.contentKind == DenialWindowContentKind.surfaceTree)) &&
      window.surfaceX.isFinite &&
      window.surfaceY.isFinite &&
      window.surfaceWidth.isFinite &&
      window.surfaceHeight.isFinite &&
      window.textureSourceX.isFinite &&
      window.textureSourceY.isFinite &&
      window.textureSourceWidth.isFinite &&
      window.textureSourceHeight.isFinite &&
      window.geometryX.isFinite &&
      window.geometryY.isFinite &&
      window.geometryWidth.isFinite &&
      window.geometryHeight.isFinite &&
      window.contentX.isFinite &&
      window.contentY.isFinite &&
      window.contentWidth.isFinite &&
      window.contentHeight.isFinite &&
      window.opacity.isFinite &&
      window.opacity >= 0.0 &&
      window.opacity <= 1.0 &&
      (window.pet == null ||
          (window.pet!.anchor.isFinite &&
              (window.pet!.held?.share.isFinite ?? true))) &&
      (window.surfaceLayers.isEmpty ||
          (window.contentWidth > 0.0 && window.contentHeight > 0.0));
}

bool _validSurfaceLayer(DenialSurfaceLayer layer) {
  final hasTexture = layer.textureId > 0;
  return layer.surfaceId > 0 &&
      layer.surfaceX.isFinite &&
      layer.surfaceY.isFinite &&
      layer.surfaceWidth.isFinite &&
      layer.surfaceHeight.isFinite &&
      layer.textureSourceX.isFinite &&
      layer.textureSourceY.isFinite &&
      layer.textureSourceWidth.isFinite &&
      layer.textureSourceHeight.isFinite &&
      layer.opacity.isFinite &&
      layer.opacity >= 0.0 &&
      layer.opacity <= 1.0 &&
      layer.surfaceWidth > 0.0 &&
      layer.surfaceHeight > 0.0 &&
      (!hasTexture ||
          (layer.width > 0 &&
              layer.height > 0 &&
              layer.textureSourceWidth > 0.0 &&
              layer.textureSourceHeight > 0.0));
}
