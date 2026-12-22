import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/src/platform/denial_wire.dart' as wire;
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('encodes mobile split requests and rejects invalid inputs', () {
    final codec = wire.DenialWireCodec();

    expect(
      codec.encodeJoinSplitGroup(windowId: 10, targetWindowId: 10),
      isNull,
    );
    expect(codec.encodeJoinSplitGroup(windowId: 0, targetWindowId: 20), isNull);

    final joinBytes = codec.encodeJoinSplitGroup(
      windowId: 10,
      targetWindowId: 20,
      direction: DenialSplitDirection.right,
    );
    expect(joinBytes, isNotNull);
    final joinEnv = wire.Envelope(joinBytes!);
    final joinReq = joinEnv.payload as wire.WindowRequest;
    expect(joinReq.kind, wire.WindowRequestKind.JoinSplitGroup);
    expect(joinReq.windowId, 10);
    expect(joinReq.targetWindowId, 20);
    expect(joinReq.flags, DenialSplitDirection.right.wireFlags);

    expect(codec.encodeLeaveSplitGroup(0), isNull);
    final leaveBytes = codec.encodeLeaveSplitGroup(10);
    expect(leaveBytes, isNotNull);
    final leaveReq = wire.Envelope(leaveBytes!).payload as wire.WindowRequest;
    expect(leaveReq.kind, wire.WindowRequestKind.LeaveSplitGroup);
    expect(leaveReq.windowId, 10);

    expect(
      codec.encodeResizeSplitDivider(groupId: 0, path: 0, ratio: 0.5),
      isNull,
    );
    expect(
      codec.encodeResizeSplitDivider(groupId: 3, path: 0, ratio: 1.0),
      isNull,
    );
    final resizeBytes = codec.encodeResizeSplitDivider(
      groupId: 3,
      path: 2,
      ratio: 0.42,
    );
    expect(resizeBytes, isNotNull);
    final resizeReq = wire.Envelope(resizeBytes!).payload as wire.WindowRequest;
    expect(resizeReq.kind, wire.WindowRequestKind.ResizeSplitDivider);
    expect(resizeReq.splitGroupId, 3);
    expect(resizeReq.splitPath, 2);
    expect(resizeReq.splitRatio, closeTo(0.42, 1e-9));
  });

  test('decodes splitGroupId and retains splitDividers across deltas', () {
    final codec = wire.DenialWireCodec();

    wire.WindowObjectBuilder makeWindow(int id, int splitGroupId) =>
        wire.WindowObjectBuilder(
          objectId: id,
          surfaceId: id,
          windowId: id,
          textureId: id,
          title: 'App $id',
          appId: 'app.$id',
          width: 400,
          height: 600,
          surfaceWidth: 400,
          surfaceHeight: 600,
          textureSourceWidth: 400,
          textureSourceHeight: 600,
          geometryWidth: 400,
          geometryHeight: 600,
          scale120: 120,
          workspaceId: 1,
          splitGroupId: splitGroupId,
        );

    final fullBytes = wire.WindowSnapshotObjectBuilder(
      windows: [makeWindow(10, 5), makeWindow(20, 5)],
      splitDividersIncluded: true,
      splitDividers: [
        wire.SplitDividerObjectBuilder(
          groupId: 5,
          path: 0,
          axis: 1,
          ratio: 0.5,
          rect: wire.WireRectObjectBuilder(
            x: 8,
            y: 620,
            width: 396,
            height: 12,
          ),
          bounds: wire.WireRectObjectBuilder(
            x: 8,
            y: 56,
            width: 396,
            height: 1140,
          ),
          firstWindowId: 10,
          secondWindowId: 20,
        ),
      ],
    ).toBytes();
    final fullSnapshot = wire.WindowSnapshot(fullBytes);
    final windows = codec.decodeWindows(fullSnapshot, sequence: 1);
    final dividers = codec.decodeSplitDividers(fullSnapshot, sequence: 1);
    expect(windows, hasLength(2));
    expect(windows![0].splitGroupId, 5);
    expect(windows[0].inSplitGroup, isTrue);
    expect(dividers, hasLength(1));
    expect(dividers![0].groupId, 5);
    expect(dividers[0].axis, DenialSplitAxis.vertical);
    expect(dividers[0].rect, const Rect.fromLTWH(8, 620, 396, 12));
    expect(dividers[0].firstWindowId, 10);
    expect(dividers[0].secondWindowId, 20);

    // Delta without splitDividersIncluded retains previous dividers.
    final deltaBytes = wire.WindowSnapshotObjectBuilder(
      delta: true,
      windowOrder: const [10, 20],
      windows: const [],
      splitDividersIncluded: false,
    ).toBytes();
    final deltaSnapshot = wire.WindowSnapshot(deltaBytes);
    expect(codec.decodeWindows(deltaSnapshot, sequence: 2), hasLength(2));
    final retained = codec.decodeSplitDividers(deltaSnapshot, sequence: 2);
    expect(retained, equals(dividers));

    // Explicit empty update clears dividers.
    final clearBytes = wire.WindowSnapshotObjectBuilder(
      delta: true,
      windowOrder: const [10, 20],
      windows: const [],
      splitDividersIncluded: true,
      splitDividers: const [],
    ).toBytes();
    final clearSnapshot = wire.WindowSnapshot(clearBytes);
    expect(codec.decodeWindows(clearSnapshot, sequence: 3), hasLength(2));
    expect(codec.decodeSplitDividers(clearSnapshot, sequence: 3), isEmpty);
  });
}
