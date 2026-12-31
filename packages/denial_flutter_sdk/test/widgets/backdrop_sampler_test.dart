import 'dart:typed_data';

import 'package:denial_flutter_sdk/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

ByteData _samplePacket(
  int id,
  int columns,
  int rows,
  List<List<double>> cells,
) {
  final data = ByteData(2 + 6 + cells.length * 16);
  data
    ..setUint8(0, 1)
    ..setUint8(1, 1)
    ..setUint32(2, id, Endian.little)
    ..setUint8(6, columns)
    ..setUint8(7, rows);
  var at = 8;
  for (final cell in cells) {
    for (final value in cell) {
      data.setFloat32(at, value, Endian.little);
      at += 4;
    }
  }
  return data;
}

BackdropSample _sample(List<BackdropCell> cells) =>
    BackdropSample(columns: cells.length, rows: 1, cells: cells);

void main() {
  test('decodes cells row by row and clamps them', () {
    final samples = BackdropSample.decode(
      _samplePacket(3, 2, 1, [
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 0.0, 2.0, 0.5],
      ]),
    );
    final sample = samples[3]!;
    expect(sample.columns, 2);
    expect(sample.cell(0, 0), const BackdropCell(1, 0, 0, 1));
    expect(sample.cell(1, 0), const BackdropCell(0, 0, 1, 0.5));
  });

  test('ignores a malformed packet', () {
    expect(BackdropSample.decode(ByteData(1)), isEmpty);
    final short = _samplePacket(3, 2, 1, [
      [1, 1, 1, 1],
      [1, 1, 1, 1],
    ]);
    expect(
      BackdropSample.decode(
        ByteData.sublistView(short, 0, short.lengthInBytes - 4),
      ),
      isEmpty,
    );
  });

  test('derives luminance, range and busyness over part of the area', () {
    final sample = _sample(const [
      BackdropCell(0, 0, 0, 1),
      BackdropCell(1, 1, 1, 1),
      BackdropCell(0.5, 0.5, 0.5, 0),
    ]);
    expect(sample.luminance(const Rect.fromLTRB(0, 0, 1 / 3, 1)), 0);
    expect(
      sample.luminance(const Rect.fromLTRB(1 / 3, 0, 2 / 3, 1)),
      closeTo(1, 1e-9),
    );
    // The uncovered cell does not count.
    expect(sample.luminance(), closeTo(0.5, 1e-9));
    final (darkest, brightest) = sample.luminanceRange();
    expect(darkest, 0);
    expect(brightest, closeTo(1, 1e-9));
    expect(sample.busyness(), closeTo(1, 1e-9));
    expect(sample.mean(const Rect.fromLTRB(2 / 3, 0, 1, 1)), BackdropCell.none);
  });

  test('picks the ink that reads best and holds it near the middle', () {
    const white = Color(0xFFFFFFFF);
    const black = Color(0xFF000000);
    final dark = _sample(const [BackdropCell(0.02, 0.02, 0.02, 1)]);
    final bright = _sample(const [BackdropCell(0.9, 0.9, 0.9, 1)]);
    expect(dark.inkFor(), white);
    expect(bright.inkFor(), black);
    // Mid grey (luminance ~0.18) reads about equally with either.
    final middle = _sample(const [BackdropCell(0.18, 0.18, 0.18, 1)]);
    expect(middle.inkFor(current: white), white);
    expect(middle.inkFor(current: black), black);
    expect(_sample(const [BackdropCell.none]).inkFor(), isNull);
  });

  testWidgets('sends its rectangle and builds with what comes back', (
    tester,
  ) async {
    final messenger = tester.binding.defaultBinaryMessenger;
    final sent = <ByteData>[];
    messenger.setMockMessageHandler('denial/backdrop_sample', (data) async {
      sent.add(data!);
      return null;
    });
    addTearDown(
      () => messenger.setMockMessageHandler('denial/backdrop_sample', null),
    );
    BackdropSample? built;
    await tester.pumpWidget(
      Directionality(
        textDirection: TextDirection.ltr,
        child: Align(
          alignment: Alignment.topLeft,
          child: Padding(
            padding: const EdgeInsets.only(left: 10, top: 20),
            child: SizedBox(
              width: 200,
              height: 40,
              child: BackdropSampler(
                columns: 4,
                interval: const Duration(milliseconds: 50),
                builder: (context, sample, child) {
                  built = sample;
                  return const SizedBox.expand();
                },
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pump();
    expect(sent, isNotEmpty);
    final request = sent.last;
    expect(request.getUint8(0), 1);
    expect(request.getUint8(1), 1);
    final id = request.getUint32(2, Endian.little);
    final ratio = tester.view.devicePixelRatio;
    expect(request.getFloat32(14, Endian.little), closeTo(10 * ratio, 1e-3));
    expect(request.getFloat32(18, Endian.little), closeTo(20 * ratio, 1e-3));
    expect(request.getFloat32(22, Endian.little), closeTo(210 * ratio, 1e-3));
    expect(request.getFloat32(26, Endian.little), closeTo(60 * ratio, 1e-3));
    expect(request.getUint8(30), 4);
    expect(request.getUint8(31), 1);
    // Intervals below 100 ms are raised.
    expect(request.getUint16(32, Endian.little), 100);

    await messenger.handlePlatformMessage(
      'denial/backdrop_sample_state',
      _samplePacket(id, 4, 1, [
        for (var i = 0; i < 4; i++) [0.5, 0.5, 0.5, 1.0],
      ]),
      (_) {},
    );
    await tester.pump();
    expect(built?.columns, 4);
    expect(built?.luminance(), closeTo(0.5, 1e-6));

    // Removing the sampler sends an empty list.
    await tester.pumpWidget(const SizedBox());
    await tester.pump();
    expect(sent.last.getUint8(1), 0);
  });

  testWidgets('keeps its request when a global key moves it', (tester) async {
    final messenger = tester.binding.defaultBinaryMessenger;
    final sent = <ByteData>[];
    messenger.setMockMessageHandler('denial/backdrop_sample', (data) async {
      sent.add(data!);
      return null;
    });
    addTearDown(
      () => messenger.setMockMessageHandler('denial/backdrop_sample', null),
    );
    final key = GlobalKey();
    BackdropSample? built;
    Widget scene({required bool faded}) {
      final sampler = RepaintBoundary(
        key: key,
        child: SizedBox(
          width: 200,
          height: 40,
          child: BackdropSampler(
            builder: (context, sample, child) {
              built = sample;
              return const SizedBox.expand();
            },
          ),
        ),
      );
      return Directionality(
        textDirection: TextDirection.ltr,
        child: Align(
          alignment: Alignment.topLeft,
          child: faded ? Opacity(opacity: 0.5, child: sampler) : sampler,
        ),
      );
    }

    await tester.pumpWidget(scene(faded: false));
    await tester.pump();
    final id = sent.last.getUint32(2, Endian.little);
    await messenger.handlePlatformMessage(
      'denial/backdrop_sample_state',
      _samplePacket(id, 1, 1, [
        [0.5, 0.5, 0.5, 1.0],
      ]),
      (_) {},
    );
    await tester.pump();
    expect(built?.luminance(), closeTo(0.5, 1e-6));

    // An Opacity wraps it, then lets it go: the same sampler, still asking.
    for (final faded in [true, false]) {
      await tester.pumpWidget(scene(faded: faded));
      await tester.pump();
      expect(sent.last.getUint8(1), 1, reason: 'faded: $faded');
      expect(sent.last.getUint32(2, Endian.little), id);
      expect(built?.luminance(), closeTo(0.5, 1e-6));
    }
  });
}
