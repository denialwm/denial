import 'dart:io';
import 'dart:typed_data';

import 'package:flat_buffers/flat_buffers.dart' as fb;
import 'package:denial_wire_protocol/denial_denial.wire_generated.dart' as wire;

void main() {
  final output = Directory('../protocol/golden')..createSync(recursive: true);
  for (final count in <int>[0, 1, 8, 32]) {
    final bytes = _inputLayout(count);
    final label = switch (count) {
      0 => 'empty',
      1 => 'one',
      8 => 'eight',
      _ => 'many',
    };
    File('${output.path}/dart_input_$label.denw').writeAsBytesSync(bytes);
  }
  File('${output.path}/dart_input_edges.denw')
      .writeAsBytesSync(_inputLayout(3, edgeSwipe: true));
  File('${output.path}/dart_system_bar.denw')
      .writeAsBytesSync(_systemBarConfiguration());
  File('${output.path}/dart_window_place.denw')
      .writeAsBytesSync(_windowPlace());
  File('${output.path}/dart_window_frame.denw')
      .writeAsBytesSync(_windowFrame());
}

// The right half of output 7's work area: a rule with two rectangles' worth
// of doubles beside the 64-bit identities.
List<int> _windowPlace() {
  return wire.EnvelopeObjectBuilder(
    protocolVersion: 1,
    sequence: 1,
    requestId: 77,
    payloadType: wire.PayloadTypeId.WindowRequest,
    payload: wire.WindowRequestObjectBuilder(
      kind: wire.WindowRequestKind.PlaceWindow,
      windowId: 0x100000042,
      flags: 0,
      monitorId: 7,
      workspaceId: 1,
      windowDeltas: false,
      placeKind: wire.WindowPlaceKind.Area,
      placeShare: wire.WireRectObjectBuilder(
        x: 0.5,
        y: 0,
        width: 0.5,
        height: 1,
      ),
      targetWindowId: 0,
      splitGroupId: 0,
      splitPath: 0,
      splitRatio: 0.5,
    ),
  ).toBytes('DENW');
}

// A title bar over a hairline border, and the title bar alone when maximized.
List<int> _windowFrame() {
  return wire.EnvelopeObjectBuilder(
    protocolVersion: 1,
    sequence: 1,
    requestId: 0,
    payloadType: wire.PayloadTypeId.WindowRequest,
    payload: wire.WindowRequestObjectBuilder(
      kind: wire.WindowRequestKind.ConfigureWindowFrame,
      windowId: 0,
      flags: 0,
      monitorId: -1,
      workspaceId: 1,
      windowDeltas: false,
      frameMargins: wire.WireInsetsObjectBuilder(
        left: 1,
        top: 34,
        right: 1,
        bottom: 1,
      ),
      maximizedFrameMargins: wire.WireInsetsObjectBuilder(
        left: 0,
        top: 34,
        right: 0,
        bottom: 0,
      ),
      targetWindowId: 0,
      splitGroupId: 0,
      splitPath: 0,
      splitRatio: 0.5,
    ),
  ).toBytes('DENW');
}

List<int> _systemBarConfiguration() {
  return wire.EnvelopeObjectBuilder(
    protocolVersion: 1,
    sequence: 1,
    requestId: 41,
    payloadType: wire.PayloadTypeId.WindowRequest,
    payload: _AlignedSystemBarRequestObjectBuilder(
      side: wire.SystemBarSide.Right,
      monitorIds: const <int>[7, 9],
      systemBarThickness: 46,
      maximizePadding: 18,
    ),
  ).toBytes('DENW');
}

List<int> _inputLayout(int count, {bool edgeSwipe = false}) {
  final indexes = <int>[for (var index = 0; index < count; index += 1) index]
    ..sort((left, right) {
      final zOrder = (right % 5).compareTo(left % 5);
      return zOrder != 0 ? zOrder : right.compareTo(left);
    });

  var layoutFlags = 0;
  if (count.isOdd) {
    layoutFlags |= 1;
  }
  if (count == 32) {
    layoutFlags |= 2;
  }

  return wire.EnvelopeObjectBuilder(
    protocolVersion: 1,
    sequence: 1,
    requestId: 0,
    payloadType: wire.PayloadTypeId.InputLayout,
    payload: _AlignedInputLayoutObjectBuilder(
      epoch: 0x100000000 + count,
      flags: layoutFlags,
      shellRegions: count == 0
          ? const <wire.WireRectObjectBuilder>[]
          : <wire.WireRectObjectBuilder>[
              wire.WireRectObjectBuilder(
                x: -0.5,
                y: 0.25,
                width: 177.75,
                height: 72.5,
              ),
            ],
      windows: <wire.InputWindowRegionObjectBuilder>[
        for (final index in indexes) _inputWindow(index),
      ],
      visibleSurfaceIds: const <int>[],
      softwareKeyboardRegions: const <wire.WireRectObjectBuilder>[],
      edgeSwipeRegions: <wire.EdgeSwipeRegionObjectBuilder>[
        if (edgeSwipe) ...[
          wire.EdgeSwipeRegionObjectBuilder(
            rect: wire.WireRectObjectBuilder(
              x: 0,
              y: 48,
              width: 24,
              height: 1288.5,
            ),
            edge: wire.InputEdge.Left,
          ),
          wire.EdgeSwipeRegionObjectBuilder(
            rect: wire.WireRectObjectBuilder(
              x: 586.25,
              y: 48,
              width: 24,
              height: 1288.5,
            ),
            edge: wire.InputEdge.Right,
          ),
        ],
      ],
    ),
  ).toBytes('DENW');
}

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
  final List<wire.WireRectObjectBuilder> shellRegions;
  final List<wire.InputWindowRegionObjectBuilder> windows;
  final List<int> visibleSurfaceIds;
  final List<wire.WireRectObjectBuilder> softwareKeyboardRegions;
  final List<wire.EdgeSwipeRegionObjectBuilder> edgeSwipeRegions;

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

class _AlignedSystemBarRequestObjectBuilder extends fb.ObjectBuilder {
  _AlignedSystemBarRequestObjectBuilder({
    required this.side,
    required this.monitorIds,
    required this.systemBarThickness,
    required this.maximizePadding,
  });

  final wire.SystemBarSide side;
  final List<int> monitorIds;
  final double systemBarThickness;
  final double maximizePadding;

  @override
  int finish(fb.Builder builder) {
    final monitorIdsOffset = _writeAlignedInt64Vector(builder, monitorIds);
    builder.startTable(12);
    builder.addUint8(0, wire.WindowRequestKind.ConfigureSystemBar.value);
    builder.addUint8(5, side.value);
    builder.addOffset(6, monitorIdsOffset);
    builder.addFloat64(10, systemBarThickness);
    builder.addFloat64(11, maximizePadding);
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

int _writeAlignedUint64Vector(fb.Builder builder, List<int> values) {
  builder.pad((-builder.offset) & 7);
  for (var index = values.length - 1; index >= 0; index -= 1) {
    builder.putUint64(values[index]);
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

wire.InputWindowRegionObjectBuilder _inputWindow(int index) {
  var flags = 0;
  if (index % 7 != 0 || index == 0) {
    flags |= 1;
  }
  if (index % 3 == 0 && index != 0) {
    flags |= 2;
  }
  if (index.isEven) {
    flags |= 4;
  }

  return wire.InputWindowRegionObjectBuilder(
    objectId: 0x100000000 + index,
    surfaceId: 0x200000000 + index,
    windowId: 0x300000000 + index,
    rect: wire.WireRectObjectBuilder(
      x: -12.5 + index * 3.25,
      y: 4.75 + index,
      width: 640.5,
      height: 480.25,
    ),
    sourceRect: wire.WireRectObjectBuilder(
      x: 0.25,
      y: 1.5,
      width: 1280.5,
      height: 960.25,
    ),
    z: index % 5,
    flags: flags,
  );
}
