import 'dart:collection';

import 'package:denial_flutter_sdk/src/models/denial_window.dart';
import 'package:denial_flutter_sdk/src/models/surface_occlusion.dart';
import 'package:flutter_test/flutter_test.dart';

typedef _BoxLayer = ({int id, SurfaceBounds rect, bool opaque, bool paints});

class _CountingList<T> extends ListBase<T> {
  _CountingList(this._inner);

  final List<T> _inner;
  int indexReads = 0;
  int toListCalls = 0;
  int iteratorCalls = 0;

  @override
  int get length => _inner.length;

  @override
  set length(int value) => throw UnsupportedError('fixed');

  @override
  T operator [](int index) {
    indexReads += 1;
    return _inner[index];
  }

  @override
  void operator []=(int index, T value) => throw UnsupportedError('fixed');

  @override
  Iterator<T> get iterator {
    iteratorCalls += 1;
    return super.iterator;
  }

  @override
  List<T> toList({bool growable = true}) {
    toListCalls += 1;
    return super.toList(growable: growable);
  }
}

const DenialSurfaceLayer _constBaseLayer = DenialSurfaceLayer(
  surfaceId: 1,
  parentSurfaceId: 0,
  popupRootSurfaceId: 0,
  role: DenialSurfaceRole.root,
  textureId: 101,
  width: 100,
  height: 80,
  surfaceX: 0,
  surfaceY: 0,
  surfaceWidth: 100,
  surfaceHeight: 80,
  textureSourceX: 0,
  textureSourceY: 0,
  textureSourceWidth: 100,
  textureSourceHeight: 80,
  transform: 0,
  scale120: 120,
  compositionOrder: 1,
  opaque: true,
);

const DenialSurfaceLayer _constCoverLayer = DenialSurfaceLayer(
  surfaceId: 2,
  parentSurfaceId: 1,
  popupRootSurfaceId: 0,
  role: DenialSurfaceRole.subsurface,
  textureId: 102,
  width: 100,
  height: 80,
  surfaceX: 0,
  surfaceY: 0,
  surfaceWidth: 100,
  surfaceHeight: 80,
  textureSourceX: 0,
  textureSourceY: 0,
  textureSourceWidth: 100,
  textureSourceHeight: 80,
  transform: 0,
  scale120: 120,
  compositionOrder: 2,
  opaque: true,
);

const DenialWindow _constMultiLayerWindow = DenialWindow(
  objectId: 99,
  objectKind: 'xdg_toplevel',
  surfaceId: 1,
  windowId: 99,
  textureId: 101,
  title: 'const',
  appId: 'org.example.const',
  width: 100,
  height: 80,
  surfaceX: 0,
  surfaceY: 0,
  surfaceWidth: 100,
  surfaceHeight: 80,
  textureSourceX: 0,
  textureSourceY: 0,
  textureSourceWidth: 100,
  textureSourceHeight: 80,
  geometryX: 0,
  geometryY: 0,
  geometryWidth: 100,
  geometryHeight: 80,
  monitorId: 1,
  transform: 0,
  scale120: 120,
  surfaceLayers: <DenialSurfaceLayer>[_constBaseLayer, _constCoverLayer],
);

DenialSurfaceLayer _surfaceLayer(
  int id, {
  int? textureId,
  bool opaque = true,
  double opacity = 1.0,
  double x = 0,
  double y = 0,
  double width = 100,
  double height = 80,
  bool popup = false,
}) => DenialSurfaceLayer(
  surfaceId: id,
  parentSurfaceId: id == 1 ? 0 : 1,
  popupRootSurfaceId: popup ? id : 0,
  role: popup
      ? DenialSurfaceRole.popup
      : id == 1
      ? DenialSurfaceRole.root
      : DenialSurfaceRole.subsurface,
  textureId: textureId ?? id,
  width: 100,
  height: 80,
  surfaceX: x,
  surfaceY: y,
  surfaceWidth: width,
  surfaceHeight: height,
  textureSourceX: 0,
  textureSourceY: 0,
  textureSourceWidth: 100,
  textureSourceHeight: 80,
  transform: 0,
  scale120: 120,
  compositionOrder: id,
  opaque: opaque,
  opacity: opacity,
);

DenialWindow _window({
  int objectId = 1,
  int surfaceId = 1,
  int textureId = 1,
  List<DenialSurfaceLayer> surfaceLayers = const <DenialSurfaceLayer>[],
}) => DenialWindow(
  objectId: objectId,
  objectKind: 'xdg_toplevel',
  surfaceId: surfaceId,
  windowId: objectId,
  textureId: textureId,
  title: 'window',
  appId: 'org.example.window',
  width: 100,
  height: 80,
  surfaceX: 0,
  surfaceY: 0,
  surfaceWidth: 100,
  surfaceHeight: 80,
  textureSourceX: 0,
  textureSourceY: 0,
  textureSourceWidth: 100,
  textureSourceHeight: 80,
  geometryX: 0,
  geometryY: 0,
  geometryWidth: 100,
  geometryHeight: 80,
  monitorId: 1,
  transform: 0,
  scale120: 120,
  surfaceLayers: surfaceLayers,
);

Iterable<T> _lazyIterable<T>(List<T> items) sync* {
  for (final item in items) {
    yield item;
  }
}

void main() {
  test('paintedMainSurfaceLayers empty fast path returns const empty list', () {
    final firstWindow = _window();
    final secondWindow = _window(objectId: 2);

    final first = firstWindow.paintedMainSurfaceLayers;
    final second = firstWindow.paintedMainSurfaceLayers;
    final other = secondWindow.paintedMainSurfaceLayers;

    expect(first, isEmpty);
    expect(identical(first, const <DenialSurfaceLayer>[]), isTrue);
    expect(identical(first, second), isTrue);
    expect(identical(first, other), isTrue);
    expect(() => first.add(_surfaceLayer(1)), throwsUnsupportedError);
    expect(() => first.clear(), throwsUnsupportedError);
    expect(
      () => first.sort((a, b) => a.surfaceId.compareTo(b.surfaceId)),
      throwsUnsupportedError,
    );
  });

  test(
    'paintedMainSurfaceLayers caches empty result when all layers are filtered',
    () {
      final window = _window(
        surfaceLayers: List<DenialSurfaceLayer>.unmodifiable([
          _surfaceLayer(1, textureId: 0),
          _surfaceLayer(2, opacity: 0),
          _surfaceLayer(3, x: 200, width: 50),
          _surfaceLayer(4, popup: true),
        ]),
      );

      final first = window.paintedMainSurfaceLayers;
      final second = window.paintedMainSurfaceLayers;

      expect(first, isEmpty);
      expect(identical(first, const <DenialSurfaceLayer>[]), isTrue);
      expect(identical(first, second), isTrue);
      expect(() => first.add(_surfaceLayer(5)), throwsUnsupportedError);
    },
  );

  test(
    'paintedMainSurfaceLayers memoizes by window identity and rejects mutation',
    () {
      final layers = List<DenialSurfaceLayer>.unmodifiable([
        _surfaceLayer(1, opaque: true),
        _surfaceLayer(2, opaque: true),
        _surfaceLayer(3, opaque: false, opacity: 0.5),
        _surfaceLayer(4, popup: true),
      ]);
      final window = _window(surfaceLayers: layers);
      final equalWindow = _window(surfaceLayers: layers);

      final first = window.paintedMainSurfaceLayers;
      final second = window.paintedMainSurfaceLayers;
      final other = equalWindow.paintedMainSurfaceLayers;

      expect(first.map((layer) => layer.surfaceId), [2, 3]);
      expect(identical(first, second), isTrue);
      expect(window == equalWindow, isTrue);
      expect(other, first);
      expect(identical(first, other), isFalse);

      final replacement = _surfaceLayer(99);
      expect(() => first[0] = replacement, throwsUnsupportedError);
      expect(() => first.add(replacement), throwsUnsupportedError);
      expect(() => first.clear(), throwsUnsupportedError);
      expect(() => first.length = 0, throwsUnsupportedError);
      expect(
        () => first.sort((a, b) => b.surfaceId.compareTo(a.surfaceId)),
        throwsUnsupportedError,
      );

      // Failed mutation attempts leave the cached view untouched.
      expect(window.paintedMainSurfaceLayers.map((layer) => layer.surfaceId), [
        2,
        3,
      ]);
      expect(identical(window.paintedMainSurfaceLayers, first), isTrue);

      // Const DenialWindow instances also memoize cleanly.
      final constFirst = _constMultiLayerWindow.paintedMainSurfaceLayers;
      final constSecond = _constMultiLayerWindow.paintedMainSurfaceLayers;
      expect(constFirst.map((layer) => layer.surfaceId), [2]);
      expect(identical(constFirst, constSecond), isTrue);
      expect(() => constFirst[0] = replacement, throwsUnsupportedError);
    },
  );

  test(
    'unoccludedSurfaceLayers avoids copying Lists and matches lazy Iterables',
    () {
      const clip = (left: 0.0, top: 0.0, right: 100.0, bottom: 80.0);
      _BoxLayer box(
        int id, {
        SurfaceBounds rect = clip,
        bool opaque = true,
        bool paints = true,
      }) => (id: id, rect: rect, opaque: opaque, paints: paints);

      final cases = <({List<_BoxLayer> input, List<int> expected})>[
        (input: const <_BoxLayer>[], expected: const <int>[]),
        (input: [box(1), box(2)], expected: [2]),
        (input: [box(1), box(2, opaque: false)], expected: [1, 2]),
        (input: [box(1), box(2, paints: false)], expected: [1]),
        (
          input: [
            box(1),
            box(2, rect: (left: 0, top: 0, right: 50, bottom: 80)),
          ],
          expected: [1, 2],
        ),
        (
          input: [
            box(1),
            box(2, rect: (left: -10, top: -10, right: 110, bottom: 90)),
          ],
          expected: [2],
        ),
        (
          input: [
            box(1),
            box(2, rect: (left: 100, top: 0, right: 150, bottom: 80)),
          ],
          expected: [1],
        ),
        (
          input: [
            box(1),
            box(2, rect: (left: 0.01, top: 0, right: 100, bottom: 80)),
          ],
          expected: [1, 2],
        ),
        (input: [box(1), box(2), box(3, opaque: false)], expected: [2, 3]),
      ];

      for (final testCase in cases) {
        final countingList = _CountingList<_BoxLayer>(testCase.input);
        final fromList = unoccludedSurfaceLayers(
          countingList,
          clip: clip,
          paints: (layer) => layer.paints,
          opaque: (layer) => layer.opaque,
          bounds: (layer) => layer.rect,
        );
        final fromIterable = unoccludedSurfaceLayers(
          _lazyIterable(testCase.input),
          clip: clip,
          paints: (layer) => layer.paints,
          opaque: (layer) => layer.opaque,
          bounds: (layer) => layer.rect,
        );

        expect(countingList.toListCalls, 0);
        expect(countingList.iteratorCalls, 0);
        expect(countingList.indexReads, testCase.input.length);
        expect(fromList.map((layer) => layer.id), testCase.expected);
        expect(fromIterable.map((layer) => layer.id), testCase.expected);
      }
    },
  );

  test('unoccludedSurfaceLayers enforces the 64-cover cap on List and Iterable', () {
    const clip = (left: 0.0, top: 0.0, right: 100.0, bottom: 10.0);
    _BoxLayer strip(int id, int slot) => (
      id: id,
      rect: (
        left: slot.toDouble(),
        top: 0.0,
        right: (slot + 1).toDouble(),
        bottom: 10.0,
      ),
      opaque: true,
      paints: true,
    );

    // Back-to-front order: backward traversal sees top 64 covers (slots 0..63)
    // first, hits the 64-cover cap before recording cover65 (slot 64), hides
    // under64th (slot 63), and conservatively retains under65th (slot 64).
    final under65th = strip(1000, 64);
    final under64th = strip(1001, 63);
    final cover65 = strip(64, 64);
    final topCovers = <_BoxLayer>[
      for (var slot = 63; slot >= 0; slot -= 1) strip(slot, slot),
    ];
    final input = <_BoxLayer>[under65th, under64th, cover65, ...topCovers];
    final expectedIds = <int>[
      under65th.id,
      cover65.id,
      for (final cover in topCovers) cover.id,
    ];

    final countingList = _CountingList<_BoxLayer>(input);
    final fromList = unoccludedSurfaceLayers(
      countingList,
      clip: clip,
      paints: (layer) => layer.paints,
      opaque: (layer) => layer.opaque,
      bounds: (layer) => layer.rect,
    );
    final fromIterable = unoccludedSurfaceLayers(
      _lazyIterable(input),
      clip: clip,
      paints: (layer) => layer.paints,
      opaque: (layer) => layer.opaque,
      bounds: (layer) => layer.rect,
    );

    expect(countingList.toListCalls, 0);
    expect(countingList.iteratorCalls, 0);
    expect(countingList.indexReads, input.length);
    expect(fromList.map((layer) => layer.id), expectedIds);
    expect(fromIterable.map((layer) => layer.id), expectedIds);
  });

  test('visibleSurfaceIds preserves fallback, filtering, and main-then-popup order', () {
    final fallbackVisible = _window(surfaceId: 11, textureId: 7);
    expect(fallbackVisible.mainVisibleSurfaceIds, [11]);
    expect(fallbackVisible.visibleSurfaceIds, [11]);

    final fallbackHidden = _window(surfaceId: 12, textureId: 0);
    expect(fallbackHidden.mainVisibleSurfaceIds, isEmpty);
    expect(fallbackHidden.visibleSurfaceIds, isEmpty);

    final multi = _window(
      surfaceLayers: List<DenialSurfaceLayer>.unmodifiable([
        _surfaceLayer(1, opaque: true), // Occluded by layer 3.
        _surfaceLayer(2, popup: true), // Popup listed before later main layer.
        _surfaceLayer(3, opaque: true), // Visible opaque main layer.
        _surfaceLayer(4, textureId: 0), // Non-painting main layer.
        _surfaceLayer(5, popup: true, textureId: 0), // Untextured popup.
        _surfaceLayer(6, opaque: false, opacity: 0.5), // Visible overlay.
        _surfaceLayer(7, popup: true, opacity: 0), // Textured popup.
      ]),
    );

    final expectedMain = [3, 6];
    final expectedAll = [3, 6, 2, 7];

    expect(multi.mainVisibleSurfaceIds, expectedMain);
    expect(multi.visibleSurfaceIds, expectedAll);
    expect(multi.visibleSurfaceIds.toList(), expectedAll);

    // Output parity with direct concatenation of painted main + popup layers.
    final reference = <int>[
      for (final layer in [
        ...multi.paintedMainSurfaceLayers,
        ...multi.popupSurfaceLayers,
      ])
        if (layer.textureId > 0) layer.surfaceId,
    ];
    expect(multi.visibleSurfaceIds, reference);
  });
}
