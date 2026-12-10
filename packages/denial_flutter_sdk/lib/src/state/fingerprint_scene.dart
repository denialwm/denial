import 'dart:async';
import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

final fingerprintSceneProvider =
    NotifierProvider<FingerprintSceneController, FingerprintScene>(
      FingerprintSceneController.new,
    );

class FingerprintScene {
  const FingerprintScene({
    this.epoch = 0,
    this.black = false,
    this.dimAlpha = 0.0,
    this.reveal = false,
    this.fade = false,
    this.texture,
    this.target = Rect.zero,
    this.imageTransform = const [1.0, 0.0, 0.0, 1.0],
    this.output = Rect.zero,
  });
  final int epoch;
  final bool black;
  final double dimAlpha;
  final bool reveal;
  final bool fade;
  bool get fading => reveal || fade;
  final int? texture;
  final Rect target;

  /// Where the image's native +x and +y point on screen, as columns of a
  /// 2x2 matrix: the client draws it for the unrotated panel, so the stage
  /// turns it with the output and scanout turns it back.
  final List<double> imageTransform;
  final Rect output;
}

class FingerprintSceneController extends Notifier<FingerprintScene> {
  static const _channel = BasicMessageChannel<String>(
    'denial/fingerprint_scene',
    StringCodec(),
  );
  bool _disposed = false;
  int _acknowledged = 0;
  @override
  FingerprintScene build() {
    _disposed = false;
    _channel.setMessageHandler((message) async {
      _receive(message);
      return '';
    });
    ref.onDispose(() {
      _disposed = true;
      _channel.setMessageHandler(null);
    });
    unawaited(
      _channel.send('sync').then((message) {
        if (!_disposed && state.epoch == 0) _receive(message);
      }),
    );
    return const FingerprintScene();
  }

  void _receive(String? message) {
    if (_disposed || message == null || message.isEmpty) return;
    final data = jsonDecode(message) as Map<String, dynamic>;
    final epoch = data['epoch'] as int;
    if (epoch <= state.epoch) return;
    double n(String key) => (data[key] as num).toDouble();
    state = FingerprintScene(
      epoch: epoch,
      black: data['black'] as bool,
      dimAlpha: ((data['dimAlpha'] as num?)?.toDouble() ?? 0.0).clamp(0.0, 1.0),
      reveal: data['reveal'] as bool,
      fade: data['fade'] as bool? ?? false,
      texture: data['texture'] as int?,
      target: Rect.fromLTWH(n('x'), n('y'), n('width'), n('height')),
      imageTransform: switch (data['imageTransform']) {
        [final num a, final num b, final num c, final num d] => [
          a.toDouble(),
          b.toDouble(),
          c.toDouble(),
          d.toDouble(),
        ],
        _ => const [1.0, 0.0, 0.0, 1.0],
      },
      output: Rect.fromLTWH(
        n('outputX'),
        n('outputY'),
        n('outputWidth'),
        n('outputHeight'),
      ),
    );
  }

  Future<void> laidOut(int epoch) async {
    if (_disposed ||
        epoch == 0 ||
        state.epoch != epoch ||
        _acknowledged == epoch) {
      return;
    }
    _acknowledged = epoch;
    await _channel.send('$epoch');
    if (!_disposed && state.epoch == epoch) {
      WidgetsBinding.instance.scheduleFrame();
    }
  }
}
