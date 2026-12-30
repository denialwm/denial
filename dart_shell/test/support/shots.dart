import 'dart:io';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

/// Pictures of what a widget test draws, joined left to right in one file:
/// `build/shots/NAME.png`. For checking a change, never a committed golden.
///
///     final shots = await Shots.start(tester, 'unlock', const Size(412, 915));
///     await tester.pumpWidget(...);
///     await shots.film(frames: 6, every: const Duration(milliseconds: 60));
///     await shots.save();
class Shots {
  Shots._(this._tester, this._name, this._width);

  final WidgetTester _tester;
  final String _name;
  final double _width;
  final List<ui.Image> _images = <ui.Image>[];

  /// Sizes the view, one pixel a point, and loads the shell's own fonts:
  /// without them a test draws every letter as a box. Shots are [width] wide.
  static Future<Shots> start(
    WidgetTester tester,
    String name,
    Size size, {
    double width = 240,
  }) async {
    tester.view.devicePixelRatio = 1;
    tester.view.physicalSize = size;
    addTearDown(tester.view.reset);
    await tester.runAsync(() async {
      const fonts = '../packages/denial_flutter_sdk/assets/fonts';
      const families = <String, List<String>>{
        'RobotoFlex': <String>['roboto_flex/RobotoFlex.ttf'],
        'JetBrainsMono': <String>[
          'JetBrainsMono-Regular.ttf',
          'JetBrainsMono-Medium.ttf',
          'JetBrainsMono-Bold.ttf',
        ],
      };
      for (final family in families.entries) {
        for (final prefix in const <String>[
          '',
          'packages/denial_flutter_sdk/',
        ]) {
          final loader = FontLoader('$prefix${family.key}');
          for (final file in family.value) {
            final bytes = File('$fonts/$file').readAsBytesSync();
            loader.addFont(Future<ByteData>.value(ByteData.sublistView(bytes)));
          }
          await loader.load();
        }
      }
    });
    return Shots._(tester, name, width);
  }

  /// Takes one picture of the frame on screen.
  Future<void> take() async {
    final view = _tester.binding.renderViews.first;
    final size = view.size;
    // The debug layer is how the test framework's own goldens read a frame.
    // ignore: invalid_use_of_protected_member
    final layer = view.debugLayer! as OffsetLayer;
    await _tester.runAsync(() async {
      _images.add(
        await layer.toImage(
          Offset.zero & size,
          pixelRatio: math.min(1, _width / size.width),
        ),
      );
    });
  }

  /// Takes the frame on screen, then [frames] more, [every] apart.
  Future<void> film({required int frames, required Duration every}) async {
    await take();
    for (var frame = 0; frame < frames; frame += 1) {
      await _tester.pump(every);
      await take();
    }
  }

  /// Writes the pictures and says where.
  Future<void> save() async {
    const gap = 4.0;
    var width = -gap;
    var height = 0.0;
    final recorder = ui.PictureRecorder();
    final canvas = Canvas(recorder);
    for (final image in _images) {
      final place = Offset(width + gap, 0);
      // Grey, so white and black drawn over nothing both show.
      canvas.drawRect(
        place & Size(image.width.toDouble(), image.height.toDouble()),
        Paint()..color = const Color(0xff808080),
      );
      canvas.drawImage(image, place, Paint());
      width += gap + image.width;
      height = math.max(height, image.height.toDouble());
    }
    final picture = recorder.endRecording();
    await _tester.runAsync(() async {
      final sheet = await picture.toImage(width.ceil(), height.ceil());
      final bytes = await sheet.toByteData(format: ui.ImageByteFormat.png);
      final file = File('build/shots/$_name.png')
        ..createSync(recursive: true)
        ..writeAsBytesSync(Uint8List.sublistView(bytes!));
      debugPrint('shots: ${file.absolute.path}');
      sheet.dispose();
    });
    picture.dispose();
    for (final image in _images) {
      image.dispose();
    }
    _images.clear();
  }
}
