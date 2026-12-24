import 'dart:ui';

import 'package:flutter/foundation.dart';

const String defaultShellWallpaperAsset =
    'packages/denial_flutter_sdk/assets/wallpapers/trails-h-accent-9-dark.png';

enum WallpaperResourceKind { asset, file }

@immutable
class WallpaperResource {
  const WallpaperResource.asset(this.path) : kind = WallpaperResourceKind.asset;

  const WallpaperResource.file(this.path) : kind = WallpaperResourceKind.file;

  final WallpaperResourceKind kind;
  final String path;

  static const WallpaperResource defaultWallpaper = WallpaperResource.asset(
    defaultShellWallpaperAsset,
  );

  String get persistenceValue => switch (kind) {
    WallpaperResourceKind.asset => 'asset:$path',
    WallpaperResourceKind.file => 'file:$path',
  };

  static WallpaperResource? fromPersistenceValue(String value) {
    if (value.startsWith('asset:')) {
      final path = value.substring('asset:'.length);
      if (path.isEmpty) {
        return null;
      }
      // Preserve persisted stock-wallpaper selections after asset ownership
      // moved from the shell application to the SDK package.
      if (path == 'assets/wallpapers/trails-h-accent-9-dark.png') {
        return defaultWallpaper;
      }
      return WallpaperResource.asset(path);
    }
    if (value.startsWith('file:')) {
      final path = value.substring('file:'.length);
      return path.isEmpty ? null : WallpaperResource.file(path);
    }
    return null;
  }

  @override
  bool operator ==(Object other) =>
      other is WallpaperResource && other.kind == kind && other.path == path;

  @override
  int get hashCode => Object.hash(kind, path);
}

@immutable
class WallpaperTarget {
  const WallpaperTarget.all() : outputName = null;

  const WallpaperTarget.output(String outputName)
    : assert(outputName != ''),
      outputName = outputName;

  final String? outputName;

  bool get isAll => outputName == null;

  @override
  bool operator ==(Object other) =>
      other is WallpaperTarget && other.outputName == outputName;

  @override
  int get hashCode => outputName.hashCode;
}

/// Where a phone's wallpaper picker sets a picture.
enum WallpaperPlace {
  /// Home alone: the lock screen keeps the picture it shows.
  home,

  /// The lock screen's own picture (`lockScreen.wallpaper`).
  lock,

  /// Home, with the lock screen following it.
  both,
}

enum WallpaperHorizontalAlignment { left, center, right }

enum WallpaperVerticalAlignment { top, center, bottom }

@immutable
class WallpaperSpanAlignment {
  const WallpaperSpanAlignment({
    WallpaperHorizontalAlignment horizontal =
        WallpaperHorizontalAlignment.center,
    WallpaperVerticalAlignment vertical = WallpaperVerticalAlignment.center,
  }) : x = horizontal == WallpaperHorizontalAlignment.left
           ? -1.0
           : horizontal == WallpaperHorizontalAlignment.right
           ? 1.0
           : 0.0,
       y = vertical == WallpaperVerticalAlignment.top
           ? -1.0
           : vertical == WallpaperVerticalAlignment.bottom
           ? 1.0
           : 0.0;

  const WallpaperSpanAlignment.precise({required this.x, required this.y})
    : assert(x >= -1.0 && x <= 1.0),
      assert(y >= -1.0 && y <= 1.0);

  /// Continuous `BoxFit.cover` alignment, from the leading edge at `-1` to
  /// the trailing edge at `1`. Desktop and mobile controls retain every
  /// position between the legacy anchor values.
  final double x;
  final double y;

  WallpaperHorizontalAlignment get horizontal => switch (x) {
    < -0.5 => WallpaperHorizontalAlignment.left,
    > 0.5 => WallpaperHorizontalAlignment.right,
    _ => WallpaperHorizontalAlignment.center,
  };

  WallpaperVerticalAlignment get vertical => switch (y) {
    < -0.5 => WallpaperVerticalAlignment.top,
    > 0.5 => WallpaperVerticalAlignment.bottom,
    _ => WallpaperVerticalAlignment.center,
  };

  WallpaperSpanAlignment copyWith({
    WallpaperHorizontalAlignment? horizontal,
    WallpaperVerticalAlignment? vertical,
  }) {
    return WallpaperSpanAlignment.precise(
      x: horizontal == null
          ? x
          : WallpaperSpanAlignment(horizontal: horizontal).x,
      y: vertical == null ? y : WallpaperSpanAlignment(vertical: vertical).y,
    );
  }

  @override
  bool operator ==(Object other) {
    return other is WallpaperSpanAlignment && other.x == x && other.y == y;
  }

  @override
  int get hashCode => Object.hash(x, y);
}

@immutable
class WallpaperAssignment {
  WallpaperAssignment({
    required this.all,
    this.spanAlignment = const WallpaperSpanAlignment(),
    this.zoom = 1.0,
    this.allDarkness = 0.0,
    Map<String, WallpaperResource> outputOverrides =
        const <String, WallpaperResource>{},
    Map<String, WallpaperSpanAlignment> outputAlignmentOverrides =
        const <String, WallpaperSpanAlignment>{},
    Map<String, double> outputDarknessOverrides = const <String, double>{},
    Map<String, double> outputZoomOverrides = const <String, double>{},
  }) : assert(zoom >= 1.0 && zoom <= maxZoom),
       assert(
         outputZoomOverrides.values.every(
           (value) => value >= 1.0 && value <= maxZoom,
         ),
       ),
       assert(allDarkness >= 0.0 && allDarkness <= 1.0),
       assert(
         outputDarknessOverrides.values.every(
           (value) => value.isFinite && value >= 0.0 && value <= 1.0,
         ),
       ),
       outputOverrides = Map<String, WallpaperResource>.unmodifiable(
         outputOverrides,
       ),
       outputAlignmentOverrides =
           Map<String, WallpaperSpanAlignment>.unmodifiable(
             outputAlignmentOverrides,
           ),
       outputDarknessOverrides = Map<String, double>.unmodifiable(
         outputDarknessOverrides,
       ),
       outputZoomOverrides = Map<String, double>.unmodifiable(
         outputZoomOverrides,
       );

  factory WallpaperAssignment.initial() {
    return WallpaperAssignment(all: WallpaperResource.defaultWallpaper);
  }

  final WallpaperResource all;
  final WallpaperSpanAlignment spanAlignment;

  /// How far the wallpaper is enlarged past `BoxFit.cover`, about the point
  /// its alignment names, on every output: 1 shows it as covered.
  final double zoom;

  /// The largest [zoom].
  static const double maxZoom = 4.0;

  final double allDarkness;
  final Map<String, WallpaperResource> outputOverrides;
  final Map<String, WallpaperSpanAlignment> outputAlignmentOverrides;
  final Map<String, double> outputDarknessOverrides;

  /// The [zoom] of outputs placed on their own, such as a monitor beside a
  /// phone.
  final Map<String, double> outputZoomOverrides;

  double zoomForOutput(String outputName) {
    return outputZoomOverrides[outputName] ?? zoom;
  }

  WallpaperResource forOutput(String outputName) {
    return outputOverrides[outputName] ?? all;
  }

  WallpaperResource forTarget(WallpaperTarget target) {
    final outputName = target.outputName;
    return outputName == null ? all : forOutput(outputName);
  }

  WallpaperSpanAlignment alignmentForOutput(String outputName) {
    return outputAlignmentOverrides[outputName] ?? spanAlignment;
  }

  WallpaperSpanAlignment alignmentForTarget(WallpaperTarget target) {
    final outputName = target.outputName;
    return outputName == null ? spanAlignment : alignmentForOutput(outputName);
  }

  double zoomForTarget(WallpaperTarget target) {
    final outputName = target.outputName;
    return outputName == null ? zoom : zoomForOutput(outputName);
  }

  double darknessForOutput(String outputName) {
    return outputDarknessOverrides[outputName] ?? allDarkness;
  }

  double darknessForTarget(WallpaperTarget target) {
    final outputName = target.outputName;
    return outputName == null ? allDarkness : darknessForOutput(outputName);
  }

  WallpaperAssignment apply(
    WallpaperTarget target,
    WallpaperResource resource,
  ) {
    final outputName = target.outputName;
    if (outputName == null) {
      return WallpaperAssignment(
        all: resource,
        spanAlignment: spanAlignment,
        zoom: zoom,
        allDarkness: allDarkness,
        outputAlignmentOverrides: outputAlignmentOverrides,
        outputZoomOverrides: outputZoomOverrides,
        outputDarknessOverrides: outputDarknessOverrides,
      );
    }
    final updated = Map<String, WallpaperResource>.of(outputOverrides);
    if (resource == all) {
      updated.remove(outputName);
    } else {
      updated[outputName] = resource;
    }
    return WallpaperAssignment(
      all: all,
      spanAlignment: spanAlignment,
      zoom: zoom,
      allDarkness: allDarkness,
      outputOverrides: updated,
      outputAlignmentOverrides: outputAlignmentOverrides,
      outputZoomOverrides: outputZoomOverrides,
      outputDarknessOverrides: outputDarknessOverrides,
    );
  }

  WallpaperAssignment withAlignment(
    WallpaperTarget target,
    WallpaperSpanAlignment alignment,
  ) {
    final outputName = target.outputName;
    if (outputName != null) {
      final updated = Map<String, WallpaperSpanAlignment>.of(
        outputAlignmentOverrides,
      );
      updated[outputName] = alignment;
      return WallpaperAssignment(
        all: all,
        spanAlignment: spanAlignment,
        zoom: zoom,
        allDarkness: allDarkness,
        outputOverrides: outputOverrides,
        outputAlignmentOverrides: updated,
        outputZoomOverrides: outputZoomOverrides,
        outputDarknessOverrides: outputDarknessOverrides,
      );
    }
    return WallpaperAssignment(
      all: all,
      spanAlignment: alignment,
      zoom: zoom,
      allDarkness: allDarkness,
      outputOverrides: outputOverrides,
      outputDarknessOverrides: outputDarknessOverrides,
    );
  }

  WallpaperAssignment withDarkness(WallpaperTarget target, double darkness) {
    final safeDarkness = darkness.isFinite
        ? darkness.clamp(0.0, 1.0).toDouble()
        : 0.0;
    final outputName = target.outputName;
    if (outputName == null) {
      return WallpaperAssignment(
        all: all,
        spanAlignment: spanAlignment,
        zoom: zoom,
        allDarkness: safeDarkness,
        outputOverrides: outputOverrides,
        outputAlignmentOverrides: outputAlignmentOverrides,
        outputZoomOverrides: outputZoomOverrides,
      );
    }

    final updated = Map<String, double>.of(outputDarknessOverrides);
    if (safeDarkness == allDarkness) {
      updated.remove(outputName);
    } else {
      updated[outputName] = safeDarkness;
    }
    return WallpaperAssignment(
      all: all,
      spanAlignment: spanAlignment,
      zoom: zoom,
      allDarkness: allDarkness,
      outputOverrides: outputOverrides,
      outputAlignmentOverrides: outputAlignmentOverrides,
      outputZoomOverrides: outputZoomOverrides,
      outputDarknessOverrides: updated,
    );
  }

  @override
  bool operator ==(Object other) {
    return other is WallpaperAssignment &&
        other.all == all &&
        other.spanAlignment == spanAlignment &&
        other.zoom == zoom &&
        other.allDarkness == allDarkness &&
        mapEquals(other.outputOverrides, outputOverrides) &&
        mapEquals(other.outputAlignmentOverrides, outputAlignmentOverrides) &&
        mapEquals(other.outputDarknessOverrides, outputDarknessOverrides) &&
        mapEquals(other.outputZoomOverrides, outputZoomOverrides);
  }

  @override
  int get hashCode {
    final orderedEntries = outputOverrides.entries.toList(growable: false)
      ..sort((a, b) => a.key.compareTo(b.key));
    final orderedDarknessEntries = outputDarknessOverrides.entries.toList(
      growable: false,
    )..sort((a, b) => a.key.compareTo(b.key));
    final orderedAlignmentEntries = outputAlignmentOverrides.entries.toList(
      growable: false,
    )..sort((a, b) => a.key.compareTo(b.key));
    final orderedZoomEntries = outputZoomOverrides.entries.toList(
      growable: false,
    )..sort((a, b) => a.key.compareTo(b.key));
    return Object.hash(
      all,
      spanAlignment,
      zoom,
      allDarkness,
      Object.hashAll(
        orderedEntries.map((entry) => Object.hash(entry.key, entry.value)),
      ),
      Object.hashAll(
        orderedAlignmentEntries.map(
          (entry) => Object.hash(entry.key, entry.value),
        ),
      ),
      Object.hashAll(
        orderedDarknessEntries.map(
          (entry) => Object.hash(entry.key, entry.value),
        ),
      ),
      Object.hashAll(
        orderedZoomEntries.map((entry) => Object.hash(entry.key, entry.value)),
      ),
    );
  }
}

@immutable
class WallpaperCandidate {
  const WallpaperCandidate({
    required this.id,
    required this.providerId,
    required this.label,
    required this.previewUri,
    required this.width,
    required this.height,
    this.resource,
    this.downloadUri,
    this.sourceUri,
  });

  final String id;
  final String providerId;
  final String label;
  final Uri previewUri;
  final int width;
  final int height;
  final WallpaperResource? resource;
  final Uri? downloadUri;
  final Uri? sourceUri;

  double get aspectRatio => height > 0 ? width / height : 1.0;

  String get key => '$providerId:$id';

  WallpaperCandidate copyWith({WallpaperResource? resource}) {
    return WallpaperCandidate(
      id: id,
      providerId: providerId,
      label: label,
      previewUri: previewUri,
      width: width,
      height: height,
      resource: resource ?? this.resource,
      downloadUri: downloadUri,
      sourceUri: sourceUri,
    );
  }
}

@immutable
class WallpaperQuery {
  const WallpaperQuery({
    required this.text,
    required this.page,
    required this.limit,
    required this.targetPixelSize,
  });

  final String text;
  final int page;
  final int limit;
  final Size targetPixelSize;

  double get targetAspectRatio {
    if (targetPixelSize.width <= 0.0 || targetPixelSize.height <= 0.0) {
      return 1.0;
    }
    return targetPixelSize.width / targetPixelSize.height;
  }
}

@immutable
class WallpaperPage {
  const WallpaperPage({
    required this.items,
    required this.page,
    required this.hasMore,
    this.lastPage,
  });

  final List<WallpaperCandidate> items;
  final int page;
  final bool hasMore;
  final int? lastPage;
}
