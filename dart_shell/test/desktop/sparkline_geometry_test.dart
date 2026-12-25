import 'dart:math' as math;

import 'package:denial_sdk/system.dart' show LoadSeries;
import 'package:denial_top_bar/src/sparkline_geometry.dart';
import 'package:test/test.dart';

void main() {
  group('sparklinePointCoords', () {
    test('returns empty for empty history or degenerate dimensions', () {
      expect(
        sparklinePointCoords(const <double>[], 38, 14, capacity: 45),
        isEmpty,
      );
      expect(
        sparklinePointCoords(const <double>[0.5, 0.5], 0, 14, capacity: 45),
        isEmpty,
      );
      expect(
        sparklinePointCoords(const <double>[0.5, 0.5], 38, 0, capacity: 45),
        isEmpty,
      );
    });

    test(
      'anchors newest sample on trailing edge and clamps values to 0..1',
      () {
        final pts = sparklinePointCoords(
          const <double>[-0.5, 0.5, 1.5],
          38,
          14,
          capacity: LoadSeries.capacity,
        );
        expect(pts, hasLength(3));
        expect(pts.last.x, closeTo(38.0, 1e-9));
        expect(pts[0].y, closeTo(14.0, 1e-9));
        expect(pts[1].y, closeTo(7.0, 1e-9));
        expect(pts[2].y, closeTo(0.0, 1e-9));
        expect(pts[0].x, lessThan(pts[1].x));
        expect(pts[1].x, lessThan(pts[2].x));
      },
    );
  });

  group('sparklineFillPolygon', () {
    test('returns null for fewer than 2 points or flat zero baseline', () {
      expect(
        sparklineFillPolygon(const <SparklinePoint>[SparklinePoint(38, 7)], 14),
        isNull,
      );
      final flatZero = sparklinePointCoords(
        List<double>.filled(10, 0.0),
        38,
        14,
        capacity: LoadSeries.capacity,
      );
      expect(sparklineFillPolygon(flatZero, 14), isNull);
    });

    test('stays within direct-draw clipPath edge limit for full history', () {
      final history = List<double>.generate(
        LoadSeries.capacity,
        (i) => i.isEven ? 0.1 : 0.9,
      );
      final pts = sparklinePointCoords(
        history,
        38,
        14,
        capacity: LoadSeries.capacity,
      );
      final fill = sparklineFillPolygon(pts, 14);
      expect(fill, isNotNull);
      expect(fill!.length, LoadSeries.capacity + 2);
      expect(countNonHorizontalPolygonEdges(fill), lessThanOrEqualTo(256));
    });

    test('downsamples oversized inputs under clipPath 256-edge limit', () {
      final pts = List<SparklinePoint>.generate(
        320,
        (i) => SparklinePoint(i.toDouble(), i.isEven ? 2.0 : 12.0),
      );
      final fill = sparklineFillPolygon(pts, 14);
      expect(fill, isNotNull);
      expect(countNonHorizontalPolygonEdges(fill!), lessThanOrEqualTo(256));
      expect(fill.first, pts.first);
      expect(fill[fill.length - 3], pts.last);
    });
  });

  group('sparklineStrokeEnvelopeCoords and sparklineStrokePolygon', () {
    test('flat line produces exact thickness with rounded endcaps', () {
      final pts = <SparklinePoint>[
        const SparklinePoint(0, 7),
        const SparklinePoint(38, 7),
      ];
      final env = sparklineStrokeEnvelopeCoords(pts, strokeWidth: 1.5);
      expect(env.isEmpty, isFalse);
      expect(env.upper.first.x, closeTo(-0.75, 1e-6));
      expect(env.upper.first.y, closeTo(7.0, 1e-6));
      expect(env.lower.first.y, closeTo(7.0, 1e-6));
      expect(env.upper.last.x, closeTo(38.75, 1e-6));
      expect(env.upper.last.y, closeTo(7.0, 1e-6));
      expect(env.lower.last.y, closeTo(7.0, 1e-6));

      final midIndex = env.upper.indexWhere((p) => (p.x - 0.0).abs() < 1e-6);
      expect(midIndex, greaterThan(0));
      expect(env.upper[midIndex].y, closeTo(6.25, 1e-6));
      expect(env.lower[midIndex].y, closeTo(7.75, 1e-6));
    });

    test('diagonal line preserves exact perpendicular stroke width', () {
      final pts = <SparklinePoint>[
        const SparklinePoint(0, 14),
        const SparklinePoint(14, 0),
      ];
      final env = sparklineStrokeEnvelopeCoords(pts, strokeWidth: 1.5);
      // At x = 0.75 (inside the diagonal away from endcaps), vertical half-span
      // of a 45-degree stroke of radius r = 0.75 is r * sqrt(2).
      final sampleIdx = env.upper.indexWhere((p) => (p.x - 0.75).abs() < 1e-4);
      expect(sampleIdx, greaterThan(0));
      final centerlineY = 14.0 - 0.75;
      final expectedHalfSpan = 0.75 * math.sqrt2;
      expect(
        env.upper[sampleIdx].y,
        closeTo(centerlineY - expectedHalfSpan, 1e-4),
      );
      expect(
        env.lower[sampleIdx].y,
        closeTo(centerlineY + expectedHalfSpan, 1e-4),
      );
    });

    test('worst-case 45-sample sawtooth stays simple and under 512 edges', () {
      final history = List<double>.generate(
        LoadSeries.capacity,
        (i) => i.isEven ? 0.0 : 1.0,
      );
      final pts = sparklinePointCoords(
        history,
        38,
        14,
        capacity: LoadSeries.capacity,
      );
      final env = sparklineStrokeEnvelopeCoords(pts, strokeWidth: 1.5);
      expect(env.upper.length, env.lower.length);
      expect(env.upper.length, greaterThanOrEqualTo(LoadSeries.capacity));

      // Strictly increasing x and strictly positive interior thickness guarantee
      // a single simple (non-self-intersecting) polygon.
      for (var i = 1; i < env.upper.length; i += 1) {
        expect(env.upper[i].x, greaterThan(env.upper[i - 1].x));
        expect(env.lower[i].x, closeTo(env.upper[i].x, 1e-9));
      }
      for (var i = 1; i < env.upper.length - 1; i += 1) {
        expect(env.upper[i].y, lessThan(env.lower[i].y));
      }

      // Every input sample lies inside the ribbon with at least radius margin.
      for (final p in pts) {
        final idx = env.upper.indexWhere((u) => (u.x - p.x).abs() < 1e-4);
        expect(idx, greaterThanOrEqualTo(0));
        expect(env.upper[idx].y, lessThanOrEqualTo(p.y - 0.75 + 1e-5));
        expect(env.lower[idx].y, greaterThanOrEqualTo(p.y + 0.75 - 1e-5));
      }

      final poly = sparklineStrokePolygon(pts, strokeWidth: 1.5);
      expect(poly.length, lessThanOrEqualTo(120));
      expect(countNonHorizontalPolygonEdges(poly), lessThanOrEqualTo(512));
    });

    test(
      'wide step before steep spike keeps flat segment flat until x - r',
      () {
        final pts = <SparklinePoint>[
          const SparklinePoint(0, 14),
          const SparklinePoint(20, 14),
          const SparklinePoint(20.86, 0),
          const SparklinePoint(21.72, 14),
        ];
        final env = sparklineStrokeEnvelopeCoords(pts, strokeWidth: 1.5);
        final preSpikeIdx = env.upper.indexWhere(
          (p) => (p.x - 19.25).abs() < 1e-4,
        );
        expect(preSpikeIdx, greaterThan(0));
        expect(env.upper[preSpikeIdx].y, closeTo(13.25, 1e-4));
        expect(env.lower[preSpikeIdx].y, closeTo(14.75, 1e-4));
      },
    );

    test('oversized history caps stroke polygon under 512 edges', () {
      final pts = List<SparklinePoint>.generate(
        350,
        (i) => SparklinePoint(i * 0.5, i.isEven ? 1.0 : 13.0),
      );
      final poly = sparklineStrokePolygon(pts, strokeWidth: 1.5);
      expect(countNonHorizontalPolygonEdges(poly), lessThanOrEqualTo(512));
    });
  });
}
