import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';

/// One cell of a [BackdropSample]: the mean colour of the backdrop under it
/// in linear light, and how much of the cell the backdrop covered.
@immutable
class BackdropCell {
  const BackdropCell(this.red, this.green, this.blue, this.coverage);

  static const BackdropCell none = BackdropCell(0, 0, 0, 0);

  /// Linear-light channels, 0 to 1.
  final double red;
  final double green;
  final double blue;

  /// The part of the cell the backdrop covered, 0 to 1. A cell with
  /// coverage 0 has nothing behind it: its colour means nothing.
  final double coverage;

  bool get covered => coverage > 0;

  /// Relative luminance (WCAG), 0 to 1.
  double get luminance => 0.2126 * red + 0.7152 * green + 0.0722 * blue;

  /// The mean colour as an sRGB [Color].
  Color get color => Color.from(
    alpha: 1,
    red: _encode(red),
    green: _encode(green),
    blue: _encode(blue),
  );

  @override
  bool operator ==(Object other) =>
      other is BackdropCell &&
      other.red == red &&
      other.green == green &&
      other.blue == blue &&
      other.coverage == coverage;

  @override
  int get hashCode => Object.hash(red, green, blue, coverage);

  @override
  String toString() =>
      'BackdropCell(${red.toStringAsFixed(3)}, ${green.toStringAsFixed(3)}, '
      '${blue.toStringAsFixed(3)}, coverage ${coverage.toStringAsFixed(2)})';
}

/// What lies behind a [BackdropSampler]: a [columns] by [rows]
/// grid of [BackdropCell]s, row by row, over the sampler's whole area.
@immutable
class BackdropSample {
  BackdropSample({
    required this.columns,
    required this.rows,
    required List<BackdropCell> cells,
  }) : assert(cells.length == columns * rows),
       cells = List.unmodifiable(cells);

  final int columns;
  final int rows;
  final List<BackdropCell> cells;

  BackdropCell cell(int column, int row) => cells[row * columns + column];

  /// Whether any cell has a backdrop sample. False when nothing lies under
  /// the sampler: fall back to the theme.
  bool get covered => cells.any((cell) => cell.covered);

  /// The coverage-weighted mean of the cells within [fraction] of the
  /// sampler's area (0 to 1 on each axis; the whole area by default), or
  /// [BackdropCell.none] when none of them is covered.
  BackdropCell mean([Rect fraction = const Rect.fromLTWH(0, 0, 1, 1)]) {
    var red = 0.0, green = 0.0, blue = 0.0, weight = 0.0, cellsIn = 0;
    for (final (column, row) in _cellsIn(fraction)) {
      final value = cell(column, row);
      cellsIn++;
      red += value.red * value.coverage;
      green += value.green * value.coverage;
      blue += value.blue * value.coverage;
      weight += value.coverage;
    }
    if (weight == 0) return BackdropCell.none;
    return BackdropCell(
      red / weight,
      green / weight,
      blue / weight,
      weight / cellsIn,
    );
  }

  /// Mean relative luminance over [fraction] of the area.
  double luminance([Rect fraction = const Rect.fromLTWH(0, 0, 1, 1)]) =>
      mean(fraction).luminance;

  /// The darkest and brightest covered cell's luminance within [fraction];
  /// both 0 when none is covered.
  (double, double) luminanceRange([
    Rect fraction = const Rect.fromLTWH(0, 0, 1, 1),
  ]) {
    var darkest = double.infinity, brightest = double.negativeInfinity;
    for (final (column, row) in _cellsIn(fraction)) {
      final value = cell(column, row);
      if (!value.covered) continue;
      darkest = math.min(darkest, value.luminance);
      brightest = math.max(brightest, value.luminance);
    }
    return darkest.isFinite ? (darkest, brightest) : (0.0, 0.0);
  }

  /// How busy the backdrop is within [fraction]: the luminance between its
  /// darkest and brightest cells, 0 for an even backdrop. A busy one may
  /// want a firmer backing behind its text.
  double busyness([Rect fraction = const Rect.fromLTWH(0, 0, 1, 1)]) {
    final (darkest, brightest) = luminanceRange(fraction);
    return brightest - darkest;
  }

  /// The ink of [light] and [dark] that reads best over [fraction] of the
  /// area: the one with the higher contrast against its worst cell. With
  /// [current] given, it changes only once the other ink reads better by
  /// [hysteresis] (a contrast ratio factor), so text over a moving backdrop
  /// does not flicker between the two. Null when nothing is covered.
  Color? inkFor({
    Rect fraction = const Rect.fromLTWH(0, 0, 1, 1),
    Color light = const Color(0xFFFFFFFF),
    Color dark = const Color(0xFF000000),
    Color? current,
    double hysteresis = 1.15,
  }) {
    if (!_cellsIn(fraction).any((at) => cell(at.$1, at.$2).covered)) {
      return null;
    }
    final (darkest, brightest) = luminanceRange(fraction);
    final lightInk = light.computeLuminance();
    final darkInk = dark.computeLuminance();
    final lightContrast = contrastRatio(lightInk, brightest);
    final darkContrast = contrastRatio(darkInk, darkest);
    if (current == light && lightContrast * hysteresis >= darkContrast) {
      return light;
    }
    if (current == dark && darkContrast * hysteresis >= lightContrast) {
      return dark;
    }
    return lightContrast >= darkContrast ? light : dark;
  }

  /// The WCAG contrast ratio of two relative luminances, 1 to 21.
  static double contrastRatio(double a, double b) =>
      (math.max(a, b) + 0.05) / (math.min(a, b) + 0.05);

  Iterable<(int, int)> _cellsIn(Rect fraction) sync* {
    final left = (fraction.left.clamp(0.0, 1.0) * columns).floor();
    final top = (fraction.top.clamp(0.0, 1.0) * rows).floor();
    final right = math.max(
      left + 1,
      (fraction.right.clamp(0.0, 1.0) * columns).ceil(),
    );
    final bottom = math.max(
      top + 1,
      (fraction.bottom.clamp(0.0, 1.0) * rows).ceil(),
    );
    for (var row = top; row < math.min(bottom, rows); row++) {
      for (var column = left; column < math.min(right, columns); column++) {
        yield (column, row);
      }
    }
  }

  /// Decodes `denial/backdrop_sample_state`: samples by request id.
  @visibleForTesting
  static Map<int, BackdropSample> decode(ByteData data) {
    final samples = <int, BackdropSample>{};
    if (data.lengthInBytes < 2 || data.getUint8(0) != 1) return samples;
    final count = data.getUint8(1);
    var at = 2;
    for (var i = 0; i < count; i++) {
      if (at + 6 > data.lengthInBytes) break;
      final id = data.getUint32(at, Endian.little);
      final columns = data.getUint8(at + 4);
      final rows = data.getUint8(at + 5);
      at += 6;
      final length = columns * rows;
      if (length == 0 || at + length * 16 > data.lengthInBytes) break;
      final cells = <BackdropCell>[
        for (var cell = 0; cell < length; cell++)
          BackdropCell(
            _unit(data.getFloat32(at + cell * 16, Endian.little)),
            _unit(data.getFloat32(at + cell * 16 + 4, Endian.little)),
            _unit(data.getFloat32(at + cell * 16 + 8, Endian.little)),
            _unit(data.getFloat32(at + cell * 16 + 12, Endian.little)),
          ),
      ];
      at += length * 16;
      samples[id] = BackdropSample(columns: columns, rows: rows, cells: cells);
    }
    return samples;
  }

  @override
  bool operator ==(Object other) =>
      other is BackdropSample &&
      other.columns == columns &&
      other.rows == rows &&
      listEquals(other.cells, cells);

  @override
  int get hashCode => Object.hash(columns, rows, Object.hashAll(cells));
}

double _unit(double value) => value.isFinite ? value.clamp(0.0, 1.0) : 0.0;

double _encode(double linear) => linear <= 0.0031308
    ? linear * 12.92
    : 1.055 * math.pow(linear, 1 / 2.4) - 0.055;

/// Samples what Denial composites behind its child, a few times a second,
/// and builds with the latest [BackdropSample]: for a bar, panel or handle
/// whose ink depends on the windows and wallpaper below it.
///
/// Denial takes the topmost shell content inside the sampler's area for the
/// surface that asks and samples what it draws below that, glass included,
/// as it shows. On GLES the sample stays null; before the first one, or
/// where nothing lies below, it has no covered cell: build from the theme
/// then.
///
/// Only samplers that exist cost anything: each due sample is two redraws
/// of the area and one small GPU dispatch on a frame Denial draws anyway,
/// read without waiting.
class BackdropSampler extends StatefulWidget {
  const BackdropSampler({
    required this.builder,
    this.columns = 1,
    this.rows = 1,
    this.interval = const Duration(milliseconds: 250),
    this.child,
    super.key,
  }) : assert(columns >= 1 && columns <= 8),
       assert(rows >= 1 && rows <= 8);

  /// Cells across and down the sampler, 1 to 8 each. A long bar wants
  /// more columns, so each of its parts can pick its own ink.
  final int columns;
  final int rows;

  /// How often a changing backdrop is sampled; at least 100 ms.
  final Duration interval;

  final Widget Function(
    BuildContext context,
    BackdropSample? sample,
    Widget? child,
  )
  builder;

  /// Passed to [builder] untouched, for the part that does not depend on
  /// the sample.
  final Widget? child;

  @override
  State<BackdropSampler> createState() => _BackdropSamplerState();
}

class _BackdropSamplerState extends State<BackdropSampler> {
  late final _BackdropSampleRegistration _registration = _BackdropSampleService
      .instance
      .register(_received);
  BackdropSample? _sample;

  void _received(BackdropSample sample) {
    if (mounted && sample != _sample) {
      setState(() => _sample = sample);
    }
  }

  @override
  void dispose() {
    _registration.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return _BackdropSampleRegion(
      registration: _registration,
      columns: widget.columns,
      rows: widget.rows,
      interval: widget.interval,
      child: widget.builder(context, _sample, widget.child),
    );
  }
}

class _BackdropSampleRegion extends SingleChildRenderObjectWidget {
  const _BackdropSampleRegion({
    required this.registration,
    required this.columns,
    required this.rows,
    required this.interval,
    super.child,
  });

  final _BackdropSampleRegistration registration;
  final int columns;
  final int rows;
  final Duration interval;

  @override
  RenderObject createRenderObject(BuildContext context) {
    final view = View.of(context);
    return _RenderBackdropSampleRegion(
      registration,
      viewId: view.viewId,
      devicePixelRatio: view.devicePixelRatio,
      columns: columns,
      rows: rows,
      interval: interval,
    );
  }

  @override
  void updateRenderObject(
    BuildContext context,
    _RenderBackdropSampleRegion renderObject,
  ) {
    final view = View.of(context);
    renderObject
      ..viewId = view.viewId
      ..devicePixelRatio = view.devicePixelRatio
      ..columns = columns
      ..rows = rows
      ..interval = interval;
  }
}

/// Reports where it painted, in its view's physical pixels.
class _RenderBackdropSampleRegion extends RenderProxyBox {
  _RenderBackdropSampleRegion(
    this._registration, {
    required this.viewId,
    required this.devicePixelRatio,
    required this.columns,
    required this.rows,
    required this.interval,
  });

  final _BackdropSampleRegistration _registration;
  int viewId;
  double devicePixelRatio;
  int columns;
  int rows;
  Duration interval;

  @override
  void paint(PaintingContext context, Offset offset) {
    super.paint(context, offset);
    if (!hasSize || size.isEmpty) {
      _registration.update(null);
      return;
    }
    final rect = MatrixUtils.transformRect(
      getTransformTo(null),
      Offset.zero & size,
    );
    _registration.update(
      _BackdropSampleRequest(
        viewId: viewId,
        rect: Rect.fromLTRB(
          rect.left * devicePixelRatio,
          rect.top * devicePixelRatio,
          rect.right * devicePixelRatio,
          rect.bottom * devicePixelRatio,
        ),
        columns: columns,
        rows: rows,
        interval: interval,
      ),
    );
  }

  // Moved under a global key, the region is detached, which withdraws its
  // request, and attached again; a clean repaint boundary above it would
  // keep its layer without painting it, so it asks to be painted.
  @override
  void attach(PipelineOwner owner) {
    super.attach(owner);
    markNeedsPaint();
  }

  @override
  void detach() {
    _registration.update(null);
    super.detach();
  }
}

@immutable
class _BackdropSampleRequest {
  const _BackdropSampleRequest({
    required this.viewId,
    required this.rect,
    required this.columns,
    required this.rows,
    required this.interval,
  });

  final int viewId;
  final Rect rect;
  final int columns;
  final int rows;
  final Duration interval;

  @override
  bool operator ==(Object other) =>
      other is _BackdropSampleRequest &&
      other.viewId == viewId &&
      other.rect == rect &&
      other.columns == columns &&
      other.rows == rows &&
      other.interval == interval;

  @override
  int get hashCode => Object.hash(viewId, rect, columns, rows, interval);
}

class _BackdropSampleRegistration {
  _BackdropSampleRegistration(this._service, this.id, this._onSample);

  final _BackdropSampleService _service;
  final int id;
  final void Function(BackdropSample) _onSample;
  _BackdropSampleRequest? request;

  void update(_BackdropSampleRequest? value) {
    if (value == request) return;
    request = value;
    _service._changed();
  }

  void dispose() => _service._unregister(this);
}

/// Every sampler's request, sent as one list whenever one changes, and the
/// samples Denial sends back.
class _BackdropSampleService {
  _BackdropSampleService._();

  static final _BackdropSampleService instance = _BackdropSampleService._();

  static const String _requestChannel = 'denial/backdrop_sample';
  static const String _stateChannel = 'denial/backdrop_sample_state';
  static const int _maxRequests = 16;

  final Map<int, _BackdropSampleRegistration> _registrations = {};
  int _nextId = 1;
  bool _sendScheduled = false;
  bool _listening = false;

  _BackdropSampleRegistration register(void Function(BackdropSample) onSample) {
    final registration = _BackdropSampleRegistration(this, _nextId++, onSample);
    _registrations[registration.id] = registration;
    if (!_listening) {
      _listening = true;
      ServicesBinding.instance.defaultBinaryMessenger.setMessageHandler(
        _stateChannel,
        _receive,
      );
    }
    return registration;
  }

  void _unregister(_BackdropSampleRegistration registration) {
    if (_registrations.remove(registration.id) != null &&
        registration.request != null) {
      _changed();
    }
  }

  Future<ByteData?> _receive(ByteData? data) async {
    if (data == null) return null;
    BackdropSample.decode(data).forEach((id, sample) {
      _registrations[id]?._onSample(sample);
    });
    return null;
  }

  /// Sends the list once, after the frame that changed it.
  void _changed() {
    if (_sendScheduled) return;
    _sendScheduled = true;
    SchedulerBinding.instance.addPostFrameCallback((_) {
      _sendScheduled = false;
      _send();
    });
    SchedulerBinding.instance.ensureVisualUpdate();
  }

  void _send() {
    final requests = _registrations.values
        .where((registration) => registration.request != null)
        .take(_maxRequests)
        .toList();
    final data = ByteData(2 + requests.length * 32);
    data
      ..setUint8(0, 1)
      ..setUint8(1, requests.length);
    var at = 2;
    for (final registration in requests) {
      final request = registration.request!;
      data
        ..setUint32(at, registration.id, Endian.little)
        ..setInt64(at + 4, request.viewId, Endian.little)
        ..setFloat32(at + 12, request.rect.left, Endian.little)
        ..setFloat32(at + 16, request.rect.top, Endian.little)
        ..setFloat32(at + 20, request.rect.right, Endian.little)
        ..setFloat32(at + 24, request.rect.bottom, Endian.little)
        ..setUint8(at + 28, request.columns)
        ..setUint8(at + 29, request.rows)
        ..setUint16(
          at + 30,
          request.interval.inMilliseconds.clamp(100, 0xffff),
          Endian.little,
        );
      at += 32;
    }
    ServicesBinding.instance.defaultBinaryMessenger.send(_requestChannel, data);
  }
}
