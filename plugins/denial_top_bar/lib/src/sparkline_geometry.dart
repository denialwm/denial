import 'dart:math' as math;

/// A 2D coordinate in sparkline logical pixel space.
class SparklinePoint {
  const SparklinePoint(this.x, this.y);

  final double x;
  final double y;

  @override
  bool operator ==(Object other) =>
      other is SparklinePoint && other.x == x && other.y == y;

  @override
  int get hashCode => Object.hash(x, y);

  @override
  String toString() => 'SparklinePoint($x, $y)';
}

/// Upper and lower vertical boundaries of a stroked sparkline ribbon.
class SparklineStrokeEnvelope {
  const SparklineStrokeEnvelope({required this.upper, required this.lower});

  static const SparklineStrokeEnvelope empty = SparklineStrokeEnvelope(
    upper: <SparklinePoint>[],
    lower: <SparklinePoint>[],
  );

  final List<SparklinePoint> upper;
  final List<SparklinePoint> lower;

  bool get isEmpty => upper.length < 2;
}

/// Edge limits matching `DenialDirectSliceCapture` in the Flutter embedder:
/// `EmitPathClip` rejects > 256 edges and `drawPath` rejects > 512 edges.
const int maxSparklineFillVertices = 200;
const int maxSparklineStrokeSamples = 200;
const double defaultSparklineStrokeWidth = 1.5;

/// Maps [history] (oldest first, 0-1 values) onto sparkline coordinates inside
/// `width x height`. The newest sample sits on the right edge; a partial
/// history leaves the left side empty so the line grows leftward as samples
/// arrive.
List<SparklinePoint> sparklinePointCoords(
  List<double> history,
  double width,
  double height, {
  required int capacity,
}) {
  if (history.isEmpty || width <= 0.0 || height <= 0.0 || capacity < 2) {
    return const <SparklinePoint>[];
  }
  final step = width / (capacity - 1);
  return List<SparklinePoint>.generate(history.length, (index) {
    final fromEnd = history.length - 1 - index;
    return SparklinePoint(
      width - fromEnd * step,
      height * (1.0 - history[index].clamp(0.0, 1.0)),
    );
  }, growable: false);
}

/// Builds the closed x-monotone vertex list for the gradient fill under
/// [points] down to [height], or null when there are fewer than two points or
/// every point sits on the baseline.
List<SparklinePoint>? sparklineFillPolygon(
  List<SparklinePoint> points,
  double height,
) {
  if (points.length < 2 || !points.any((point) => point.y < height)) {
    return null;
  }
  final sampled = _downsamplePoints(points, maxSparklineFillVertices);
  return <SparklinePoint>[
    ...sampled,
    SparklinePoint(sampled.last.x, height),
    SparklinePoint(sampled.first.x, height),
  ];
}

/// Computes the simple upper and lower vertical envelope of a round-capped,
/// round-joined stroke of width [strokeWidth] along an x-monotone polyline.
///
/// Tracing [SparklineStrokeEnvelope.upper] left-to-right and
/// [SparklineStrokeEnvelope.lower] right-to-left yields a single
/// non-self-intersecting polygon suitable for direct-draw filled `drawPath`
/// without overlapping contours or stroked path attributes.
SparklineStrokeEnvelope sparklineStrokeEnvelopeCoords(
  List<SparklinePoint> points, {
  double strokeWidth = defaultSparklineStrokeWidth,
}) {
  if (points.length < 2 || strokeWidth <= 0.0) {
    return SparklineStrokeEnvelope.empty;
  }
  final radius = strokeWidth / 2.0;
  final radiusSq = radius * radius;
  final segments = <_SparklineCapsuleQuad>[];
  var maxStep = 0.0;
  for (var i = 0; i < points.length - 1; i += 1) {
    final a = points[i];
    final b = points[i + 1];
    final dx = b.x - a.x;
    final dy = b.y - a.y;
    final step = dx.abs();
    if (step > maxStep) {
      maxStep = step;
    }
    final length = math.sqrt(dx * dx + dy * dy);
    if (length <= 1e-6) {
      continue;
    }
    final ox = (dy / length) * radius;
    final oy = (-dx / length) * radius;
    final c0 = SparklinePoint(a.x + ox, a.y + oy);
    final c1 = SparklinePoint(b.x + ox, b.y + oy);
    final c2 = SparklinePoint(b.x - ox, b.y - oy);
    final c3 = SparklinePoint(a.x - ox, a.y - oy);
    segments.add(
      _SparklineCapsuleQuad(
        c0: c0,
        c1: c1,
        c2: c2,
        c3: c3,
        minX: math.min(a.x, b.x) - ox.abs(),
        maxX: math.max(a.x, b.x) + ox.abs(),
      ),
    );
  }

  final minX = math.min(points.first.x, points.last.x);
  final maxX = math.max(points.first.x, points.last.x);
  final rawXs = <double>[minX - radius, minX - radius * 0.5];
  if (maxStep <= radius * 1.5) {
    for (final point in points) {
      rawXs.add(point.x);
    }
  } else {
    for (final point in points) {
      final left = point.x - radius;
      if (left > minX - radius) {
        rawXs.add(left);
      }
      rawXs.add(point.x);
      final right = point.x + radius;
      if (right < maxX + radius) {
        rawXs.add(right);
      }
    }
  }
  rawXs
    ..add(maxX + radius * 0.5)
    ..add(maxX + radius)
    ..sort();

  final dedupedXs = <double>[rawXs.first];
  for (var i = 1; i < rawXs.length; i += 1) {
    final x = rawXs[i];
    if (i == rawXs.length - 1) {
      if ((x - dedupedXs.last).abs() <= 1e-4 && dedupedXs.length > 1) {
        dedupedXs[dedupedXs.length - 1] = x;
      } else {
        dedupedXs.add(x);
      }
    } else if (x - dedupedXs.last > 1e-4) {
      dedupedXs.add(x);
    }
  }
  final xs = _downsampleDoubles(dedupedXs, maxSparklineStrokeSamples);

  final upper = <SparklinePoint>[];
  final lower = <SparklinePoint>[];
  for (final x in xs) {
    var minY = double.infinity;
    var maxY = double.negativeInfinity;
    for (final point in points) {
      final distX = (x - point.x).abs();
      if (distX <= radius + 1e-9) {
        final halfChord = distX >= radius
            ? 0.0
            : math.sqrt(math.max(0.0, radiusSq - distX * distX));
        final top = point.y - halfChord;
        final bottom = point.y + halfChord;
        if (top < minY) minY = top;
        if (bottom > maxY) maxY = bottom;
      }
    }
    void includeEdge(SparklinePoint u, SparklinePoint v) {
      final lo = math.min(u.x, v.x);
      final hi = math.max(u.x, v.x);
      if (x < lo - 1e-9 || x > hi + 1e-9) {
        return;
      }
      final span = v.x - u.x;
      if (span.abs() < 1e-9) {
        final top = math.min(u.y, v.y);
        final bottom = math.max(u.y, v.y);
        if (top < minY) minY = top;
        if (bottom > maxY) maxY = bottom;
        return;
      }
      final t = ((x - u.x) / span).clamp(0.0, 1.0);
      final y = u.y + t * (v.y - u.y);
      if (y < minY) minY = y;
      if (y > maxY) maxY = y;
    }

    for (final seg in segments) {
      if (x < seg.minX - 1e-9 || x > seg.maxX + 1e-9) {
        continue;
      }
      includeEdge(seg.c0, seg.c1);
      includeEdge(seg.c1, seg.c2);
      includeEdge(seg.c2, seg.c3);
      includeEdge(seg.c3, seg.c0);
    }
    if (minY.isFinite && maxY.isFinite) {
      upper.add(SparklinePoint(x, minY));
      lower.add(SparklinePoint(x, maxY));
    }
  }
  return SparklineStrokeEnvelope(upper: upper, lower: lower);
}

/// Converts [sparklineStrokeEnvelopeCoords] into a single closed polygon
/// vertex list.
List<SparklinePoint> sparklineStrokePolygon(
  List<SparklinePoint> points, {
  double strokeWidth = defaultSparklineStrokeWidth,
}) {
  final envelope = sparklineStrokeEnvelopeCoords(
    points,
    strokeWidth: strokeWidth,
  );
  if (envelope.isEmpty) {
    return const <SparklinePoint>[];
  }
  final upper = envelope.upper;
  final lower = envelope.lower;
  final vertices = <SparklinePoint>[...upper];
  final startLower = (lower.last.y - upper.last.y).abs() <= 1e-6
      ? lower.length - 2
      : lower.length - 1;
  final endLower = (lower.first.y - upper.first.y).abs() <= 1e-6 ? 1 : 0;
  for (var i = startLower; i >= endLower; i -= 1) {
    vertices.add(lower[i]);
  }
  return vertices;
}

/// Counts edges that `DenialDirectEdgeCollector` retains (`a.y != b.y`).
int countNonHorizontalPolygonEdges(List<SparklinePoint> vertices) {
  if (vertices.length < 3) {
    return 0;
  }
  var count = 0;
  for (var i = 0; i < vertices.length; i += 1) {
    final a = vertices[i];
    final b = vertices[(i + 1) % vertices.length];
    if (a.y != b.y) {
      count += 1;
    }
  }
  return count;
}

class _SparklineCapsuleQuad {
  const _SparklineCapsuleQuad({
    required this.c0,
    required this.c1,
    required this.c2,
    required this.c3,
    required this.minX,
    required this.maxX,
  });

  final SparklinePoint c0;
  final SparklinePoint c1;
  final SparklinePoint c2;
  final SparklinePoint c3;
  final double minX;
  final double maxX;
}

List<SparklinePoint> _downsamplePoints(
  List<SparklinePoint> points,
  int maxCount,
) {
  if (points.length <= maxCount) {
    return points;
  }
  final step = (points.length - 1) / (maxCount - 1);
  return List<SparklinePoint>.generate(
    maxCount,
    (index) =>
        index == maxCount - 1 ? points.last : points[(index * step).round()],
    growable: false,
  );
}

List<double> _downsampleDoubles(List<double> values, int maxCount) {
  if (values.length <= maxCount) {
    return values;
  }
  final step = (values.length - 1) / (maxCount - 1);
  return List<double>.generate(
    maxCount,
    (index) =>
        index == maxCount - 1 ? values.last : values[(index * step).round()],
    growable: false,
  );
}
