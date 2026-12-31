import 'dart:math' as math;

import 'package:denial_flutter_sdk/panels.dart';
import 'package:flutter/foundation.dart' show listEquals;
import 'package:flutter/widgets.dart';

import 'output_configuration.dart' show DenialOutputTransform;

export 'package:denial_flutter_sdk/panels.dart' show PanelEdge;

typedef SystemBarSide = PanelEdge;

@immutable
class DisplayOutput {
  const DisplayOutput({
    required this.monitorId,
    required this.name,
    required this.logicalRect,
    required this.pixelSize,
    required this.scale,
    required this.refreshRate,
    this.activeWorkspace = 1,
    this.inputOnly = false,
    this.transform = DenialOutputTransform.normal,
  });

  final int monitorId;
  final String name;
  final Rect logicalRect;
  final Size pixelSize;
  final double scale;
  final double refreshRate;
  final int activeWorkspace;

  /// Reserved for shell input controls while still participating in scanout.
  final bool inputOnly;

  /// How the picture is turned on the panel, as when a phone is on its side.
  final DenialOutputTransform transform;

  /// Whether it is the device's own screen, not a monitor.
  bool get builtIn =>
      name.startsWith('DSI-') ||
      name.startsWith('eDP-') ||
      name.startsWith('LVDS-');
}

/// The desktop shell's own scale on one output, and the system bar thickness
/// and maximize padding it makes there, in the output's logical pixels.
@immutable
class OutputShellMetrics {
  const OutputShellMetrics({
    required this.scale,
    required this.systemBarThickness,
    required this.maximizePadding,
    this.reservationThicknesses = const <double>[],
  });

  /// How many of the output's logical pixels one shell unit takes.
  final double scale;
  final double systemBarThickness;
  final double maximizePadding;

  /// The thickness of each of [DisplayLayout.edgeReservations] here, in
  /// their order.
  final List<double> reservationThicknesses;

  @override
  bool operator ==(Object other) =>
      other is OutputShellMetrics &&
      other.scale == scale &&
      other.systemBarThickness == systemBarThickness &&
      other.maximizePadding == maximizePadding &&
      listEquals(other.reservationThicknesses, reservationThicknesses);

  @override
  int get hashCode => Object.hash(
    scale,
    systemBarThickness,
    maximizePadding,
    Object.hashAll(reservationThicknesses),
  );
}

/// An output edge a shell plugin keeps windows off, besides the system bar.
/// On one edge of one output the thickest reservation and the bar count.
@immutable
class EdgeReservation {
  const EdgeReservation({
    required this.side,
    required this.thickness,
    required this.monitorIds,
  });

  /// Never [SystemBarSide.hidden].
  final SystemBarSide side;

  /// Logical pixels from the output edge.
  final double thickness;

  /// The outputs that carry it.
  final List<int> monitorIds;

  @override
  bool operator ==(Object other) =>
      other is EdgeReservation &&
      other.side == side &&
      other.thickness == thickness &&
      listEquals(other.monitorIds, monitorIds);

  @override
  int get hashCode => Object.hash(side, thickness, Object.hashAll(monitorIds));
}

@immutable
class DisplayLayout {
  const DisplayLayout({
    required this.epoch,
    required this.globalOrigin,
    required this.logicalSize,
    required this.pixelSize,
    required this.engineScale,
    required this.tickerMonitorId,
    required this.systemBarMonitorId,
    this.systemBarMonitorIds = const <int>[],
    required this.systemBarSide,
    required this.outputs,
    this.systemBarThickness = 0.0,
    this.maximizePadding = 0.0,
    this.shellMetrics = const <int, OutputShellMetrics>{},
    this.edgeReservations = const <EdgeReservation>[],
  });

  factory DisplayLayout.fallback(Size logicalSize, double scale) {
    final safeScale = scale.isFinite && scale > 0.0 ? scale : 1.0;
    return DisplayLayout(
      epoch: 0,
      globalOrigin: Offset.zero,
      logicalSize: logicalSize,
      pixelSize: logicalSize * safeScale,
      engineScale: safeScale,
      tickerMonitorId: 0,
      systemBarMonitorId: 0,
      systemBarMonitorIds: const <int>[0],
      systemBarSide: SystemBarSide.top,
      systemBarThickness: 32.0,
      maximizePadding: 10.0,
      outputs: <DisplayOutput>[
        DisplayOutput(
          monitorId: 0,
          name: 'default',
          logicalRect: Offset.zero & logicalSize,
          pixelSize: logicalSize * safeScale,
          scale: safeScale,
          refreshRate: 60.0,
        ),
      ],
    );
  }

  final int epoch;
  final Offset globalOrigin;
  final Size logicalSize;
  final Size pixelSize;
  final double engineScale;
  final int tickerMonitorId;

  /// All outputs which host independent copies of the system bar. Empty is
  /// the legacy wire representation and falls back to [systemBarMonitorId].
  final List<int> systemBarMonitorIds;
  final int systemBarMonitorId;
  final SystemBarSide systemBarSide;
  final double systemBarThickness;

  /// Logical pixels of breathing room between a maximized window and every
  /// output edge the system bar does not occupy. Zero keeps maximized
  /// windows flush with the output edges.
  final double maximizePadding;
  final List<DisplayOutput> outputs;

  /// The outputs where the desktop shell is drawn at a scale of its own, by
  /// monitor id. Elsewhere its scale is 1 and the bar thickness and padding
  /// are [systemBarThickness] and [maximizePadding].
  final Map<int, OutputShellMetrics> shellMetrics;

  /// Every reservation besides the system bar's.
  final List<EdgeReservation> edgeReservations;

  /// The desktop shell's own scale on the output [monitorId].
  double shellScaleOf(int monitorId) => shellMetrics[monitorId]?.scale ?? 1.0;

  /// This layout with the shell's own scale on each output [metrics] lists.
  DisplayLayout withShellMetrics(Map<int, OutputShellMetrics> metrics) =>
      DisplayLayout(
        epoch: epoch,
        globalOrigin: globalOrigin,
        logicalSize: logicalSize,
        pixelSize: pixelSize,
        engineScale: engineScale,
        tickerMonitorId: tickerMonitorId,
        systemBarMonitorId: systemBarMonitorId,
        systemBarMonitorIds: systemBarMonitorIds,
        systemBarSide: systemBarSide,
        systemBarThickness: systemBarThickness,
        maximizePadding: maximizePadding,
        outputs: outputs,
        shellMetrics: Map<int, OutputShellMetrics>.unmodifiable(metrics),
        edgeReservations: edgeReservations,
      );

  OutputShellMetrics? _metricsAt(Rect outputRect) {
    if (shellMetrics.isEmpty) return null;
    final output = _outputAt(outputRect);
    return output == null ? null : shellMetrics[output.monitorId];
  }

  DisplayOutput? _outputAt(Rect outputRect) {
    for (final output in outputs) {
      if (output.logicalRect == outputRect) {
        return output;
      }
    }
    return null;
  }

  /// How far the reservations besides the bar's keep windows from the
  /// [side] edge of the output at [outputRect], at most half of it.
  double _reservedAt(Rect outputRect, SystemBarSide side) {
    final output = _outputAt(outputRect);
    if (output == null || output.inputOnly || edgeReservations.isEmpty) {
      return 0.0;
    }
    final scaled = shellMetrics[output.monitorId]?.reservationThicknesses;
    var thickest = 0.0;
    for (var index = 0; index < edgeReservations.length; index += 1) {
      final reservation = edgeReservations[index];
      if (reservation.side != side ||
          !reservation.monitorIds.contains(output.monitorId)) {
        continue;
      }
      final thickness = scaled != null && index < scaled.length
          ? scaled[index]
          : reservation.thickness;
      if (thickness.isFinite && thickness > thickest) {
        thickest = thickness;
      }
    }
    final extent = side.isHorizontal ? outputRect.height : outputRect.width;
    return math.min(thickest, extent / 2.0);
  }

  /// How far the bars along the [side] edge of [output] keep windows from it:
  /// 0 without a bar there, whatever [maximizePadding] is.
  double barExtentOf(DisplayOutput output, SystemBarSide side) {
    final bar = side == systemBarSide ? systemBarRectFor(output) : Rect.zero;
    return math.max(
      side.isHorizontal ? bar.height : bar.width,
      _reservedAt(output.logicalRect, side),
    );
  }

  /// Whether the rectangular Flutter atlas contains space that belongs to no
  /// physical output. This occurs in mixed-orientation and offset layouts.
  /// Output topology rejects overlaps, so summing clipped output areas is the
  /// exact covered area of the atlas.
  bool get hasAtlasGaps {
    if (outputs.isEmpty || logicalSize.isEmpty) {
      return false;
    }
    final canvas = Offset.zero & logicalSize;
    var coveredArea = 0.0;
    for (final output in outputs) {
      final visible = output.logicalRect.intersect(canvas);
      if (!visible.isEmpty) {
        coveredArea += visible.width * visible.height;
      }
    }
    final canvasArea = canvas.width * canvas.height;
    return coveredArea < canvasArea - 0.01;
  }

  List<int> get effectiveSystemBarMonitorIds {
    if (systemBarMonitorIds.isNotEmpty) {
      return systemBarMonitorIds;
    }
    return systemBarMonitorId < 0 ? const <int>[] : <int>[systemBarMonitorId];
  }

  bool hostsSystemBar(DisplayOutput output) =>
      !output.inputOnly &&
      effectiveSystemBarMonitorIds.contains(output.monitorId);

  /// Default output selection for visual shell surfaces is independent of
  /// native work-area reservations. Mobile startup has no system-bar host;
  /// desktop presentation still needs surfaces on the primary output.
  bool hostsDefaultShellSurface(DisplayOutput output) =>
      !output.inputOnly &&
      (effectiveSystemBarMonitorIds.isEmpty
          ? output.monitorId == mainOutput?.monitorId
          : hostsSystemBar(output));

  List<DisplayOutput> get systemBarOutputs =>
      List<DisplayOutput>.unmodifiable(outputs.where(hostsSystemBar));

  DisplayOutput? get systemBarOutput {
    for (final output in outputs) {
      if (output.monitorId == systemBarMonitorId) {
        return output;
      }
    }
    final selected = systemBarOutputs;
    return selected.isEmpty ? null : selected.first;
  }

  /// Whether a system bar strip is configured and can land on an output.
  bool get systemBarActive =>
      systemBarSide != SystemBarSide.hidden &&
      systemBarThickness > 0.0 &&
      systemBarOutputs.isNotEmpty;

  /// The flush strip the system bar occupies inside [outputRect], or
  /// [Rect.zero] when the bar is hidden. The strip is clamped so a
  /// misconfigured thickness can never swallow the whole output.
  Rect systemBarRectWithin(Rect outputRect) {
    final systemBarThickness =
        _metricsAt(outputRect)?.systemBarThickness ?? this.systemBarThickness;
    if (systemBarSide == SystemBarSide.hidden ||
        this.systemBarThickness <= 0.0 ||
        systemBarThickness <= 0.0 ||
        outputRect.isEmpty) {
      return Rect.zero;
    }
    if (systemBarSide.isHorizontal) {
      final thickness = math.min(systemBarThickness, outputRect.height / 2.0);
      return systemBarSide == SystemBarSide.top
          ? Rect.fromLTWH(
              outputRect.left,
              outputRect.top,
              outputRect.width,
              thickness,
            )
          : Rect.fromLTWH(
              outputRect.left,
              outputRect.bottom - thickness,
              outputRect.width,
              thickness,
            );
    }
    final thickness = math.min(systemBarThickness, outputRect.width / 2.0);
    return systemBarSide == SystemBarSide.left
        ? Rect.fromLTWH(
            outputRect.left,
            outputRect.top,
            thickness,
            outputRect.height,
          )
        : Rect.fromLTWH(
            outputRect.right - thickness,
            outputRect.top,
            thickness,
            outputRect.height,
          );
  }

  /// The system bar strip in desktop scene coordinates, or [Rect.zero] when
  /// the bar is hidden.
  Rect get systemBarRect {
    final output = systemBarOutput;
    if (!systemBarActive || output == null) {
      return Rect.zero;
    }
    return systemBarRectWithin(output.logicalRect);
  }

  /// The bar strip for one selected output, or [Rect.zero] when that output
  /// does not host a clone.
  Rect systemBarRectFor(DisplayOutput output) {
    if (!systemBarActive || !hostsSystemBar(output)) {
      return Rect.zero;
    }
    return systemBarRectWithin(output.logicalRect);
  }

  /// [outputRect] minus the system bar strip [bar] on [barSide] and the
  /// other reservations on their edges, the thickest one where they meet,
  /// and minus [maximizePadding] on every edge nobody reserves. The padding
  /// is clamped so a misconfigured value can never swallow the output.
  Rect _workAreaInset(Rect outputRect, Rect bar, SystemBarSide barSide) {
    final maximizePadding =
        _metricsAt(outputRect)?.maximizePadding ?? this.maximizePadding;
    final padding = maximizePadding.isFinite && maximizePadding > 0.0
        ? math.min(
            maximizePadding,
            math.min(outputRect.width, outputRect.height) / 4.0,
          )
        : 0.0;
    double inset(SystemBarSide side, double barInset) {
      final reserved = _reservedAt(outputRect, side);
      if (barSide == side) return math.max(barInset, reserved);
      return reserved > 0.0 ? reserved : padding;
    }

    return Rect.fromLTRB(
      outputRect.left + inset(SystemBarSide.left, bar.right - outputRect.left),
      outputRect.top + inset(SystemBarSide.top, bar.bottom - outputRect.top),
      outputRect.right -
          inset(SystemBarSide.right, outputRect.right - bar.left),
      outputRect.bottom -
          inset(SystemBarSide.bottom, outputRect.bottom - bar.top),
    );
  }

  /// [outputRect] minus the system bar strip when the bar lives on that
  /// output, and minus [maximizePadding] on every bar-free edge; windows
  /// maximize into this area while true fullscreen keeps the complete output
  /// rect.
  Rect workAreaWithin(Rect outputRect) {
    final bar = systemBarRectWithin(outputRect);
    final barSide = bar.isEmpty ? SystemBarSide.hidden : systemBarSide;
    return _workAreaInset(outputRect, bar, barSide);
  }

  Rect workAreaOf(DisplayOutput output) {
    if (!systemBarActive || !hostsSystemBar(output)) {
      return _workAreaInset(
        output.logicalRect,
        Rect.zero,
        SystemBarSide.hidden,
      );
    }
    return workAreaWithin(output.logicalRect);
  }

  DisplayLayout withInputOnlyOutput(String? name) => DisplayLayout(
    epoch: epoch,
    globalOrigin: globalOrigin,
    logicalSize: logicalSize,
    pixelSize: pixelSize,
    engineScale: engineScale,
    tickerMonitorId: tickerMonitorId,
    systemBarMonitorId: systemBarMonitorId,
    systemBarMonitorIds: systemBarMonitorIds,
    systemBarSide: systemBarSide,
    systemBarThickness: systemBarThickness,
    maximizePadding: maximizePadding,
    outputs: [
      for (final output in outputs)
        DisplayOutput(
          monitorId: output.monitorId,
          name: output.name,
          logicalRect: output.logicalRect,
          pixelSize: output.pixelSize,
          scale: output.scale,
          refreshRate: output.refreshRate,
          activeWorkspace: output.activeWorkspace,
          inputOnly: output.name == name,
          transform: output.transform,
        ),
    ],
    shellMetrics: shellMetrics,
    edgeReservations: edgeReservations,
  );

  DisplayLayout copyWithSystemBar({
    required SystemBarSide side,
    required List<int> monitorIds,
    double? thickness,
    double? windowPadding,
    List<EdgeReservation>? reservations,
  }) {
    final selected = List<int>.unmodifiable(monitorIds);
    final primary = selected.contains(tickerMonitorId)
        ? tickerMonitorId
        : selected.isEmpty
        ? -1
        : selected.first;
    return DisplayLayout(
      epoch: epoch,
      globalOrigin: globalOrigin,
      logicalSize: logicalSize,
      pixelSize: pixelSize,
      engineScale: engineScale,
      tickerMonitorId: tickerMonitorId,
      systemBarMonitorId: primary,
      systemBarMonitorIds: selected,
      systemBarSide: side,
      systemBarThickness: thickness ?? systemBarThickness,
      maximizePadding: windowPadding ?? maximizePadding,
      outputs: outputs,
      shellMetrics: shellMetrics,
      edgeReservations: reservations == null
          ? edgeReservations
          : List<EdgeReservation>.unmodifiable(reservations),
    );
  }

  DisplayLayout copyWithShellMetrics({
    required double systemBarThickness,
    required double maximizePadding,
  }) {
    return copyWithSystemBar(
      side: systemBarSide,
      monitorIds: effectiveSystemBarMonitorIds,
      thickness: systemBarThickness,
      windowPadding: maximizePadding,
    );
  }

  Map<int, Rect> workAreasByMonitor() {
    return <int, Rect>{
      for (final output in outputs) output.monitorId: workAreaOf(output),
    };
  }

  /// The output that owns shell experiences intended for the user's primary
  /// display. The compositor's render ticker carries either the configured
  /// primary output or its highest-refresh default. A stable top-left fallback
  /// keeps malformed or older layouts deterministic without coupling primary
  /// display selection to the system-bar host.
  DisplayOutput? get mainOutput {
    for (final output in outputs.where((output) => !output.inputOnly)) {
      if (output.monitorId == tickerMonitorId) {
        return output;
      }
    }
    final desktops = outputs
        .where((output) => !output.inputOnly)
        .toList(growable: false);
    if (desktops.isEmpty) {
      return null;
    }
    var result = desktops.first;
    for (final output in desktops.skip(1)) {
      final isFurtherLeft = output.logicalRect.left < result.logicalRect.left;
      final isFurtherUp =
          output.logicalRect.left == result.logicalRect.left &&
          output.logicalRect.top < result.logicalRect.top;
      if (isFurtherLeft || isFurtherUp) {
        result = output;
      }
    }
    return result;
  }
}
