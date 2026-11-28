import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../models/display_layout.dart';
import '../settings/shell_scale.dart';
import '../platform/denial_bridge.dart';
import '../platform/denial_bridge_provider.dart';
import 'notifier_lifecycle.dart';
import 'system_bar_outputs.dart';

final displayLayoutProvider =
    NotifierProvider<DisplayLayoutController, DisplayLayout?>(
      DisplayLayoutController.new,
    );

/// An edge a shell plugin reserves besides the system bar: the outputs by
/// name, none for the compositor's default.
typedef ShellEdgeReservation = ({
  SystemBarSide side,
  double thickness,
  List<String> outputNames,
});

class DisplayLayoutController extends Notifier<DisplayLayout?>
    with NotifierLifecycle<DisplayLayout?> {
  @override
  DisplayLayout? build() {
    _bridge = ref.watch(denialBridgeProvider);
    _inputOnlyOutput = null;
    _preDeckBarIds = null;
    cancelOnDispose(
      _bridge.inputDeckStates.listen((snapshot) {
        if (_inputOnlyOutput == snapshot.activeOutput) return;
        final current = state;
        if (current == null) {
          _inputOnlyOutput = snapshot.activeOutput;
          return;
        }
        final previousIds = _preDeckBarIds;
        if (_inputOnlyOutput == null && snapshot.activeOutput != null) {
          _preDeckBarIds = current.effectiveSystemBarMonitorIds;
        }
        _inputOnlyOutput = snapshot.activeOutput;
        final base = _inputOnlyOutput == null && previousIds != null
            ? current.copyWithSystemBar(
                side: current.systemBarSide,
                monitorIds: previousIds,
              )
            : current;
        final configured = _applyConfiguredValues(base);
        state = configured;
        _publishConfiguredSystemBar(current, configured);
        if (_inputOnlyOutput == null) _preDeckBarIds = null;
      }),
    );
    _retryAttempt = 0;
    _retryTimer = null;
    _requestInFlight = null;
    _configurationSerial = 0;
    _configuredSide = null;
    _configuredOutputNames = const <String>[];
    _configuredThickness = null;
    _configuredMaximizePadding = null;
    _configuredShellScales = const <String, double>{};
    _configuredReservations = const <ShellEdgeReservation>[];
    _desktopPanels = true;
    _sentOutputWorkAreas.clear();
    _buildGeneration = beginBuildGeneration();
    final generation = _buildGeneration;
    cancelOnDispose(
      _bridge.displayLayouts.listen((layout) {
        if (!isBuildGenerationActive(generation) || layout.outputs.isEmpty) {
          return;
        }
        _retryAttempt = 0;
        _retryTimer?.cancel();
        _retryTimer = null;
        final configured = _applyConfiguredValues(layout);
        state = configured;
        _publishConfiguredSystemBar(layout, configured);
      }),
    );
    ref.onDispose(() {
      _retryTimer?.cancel();
      _retryTimer = null;
    });
    scheduleMicrotask(() {
      if (isBuildGenerationActive(generation)) {
        unawaited(ensureLoaded());
      }
    });
    return null;
  }

  static const List<Duration> _retryDelays = <Duration>[
    Duration(milliseconds: 250),
    Duration(milliseconds: 500),
    Duration(seconds: 1),
    Duration(seconds: 2),
    Duration(seconds: 4),
  ];

  String? _inputOnlyOutput;
  List<int>? _preDeckBarIds;
  late DenialBridge _bridge;
  late int _buildGeneration;
  int _retryAttempt = 0;
  Timer? _retryTimer;
  Future<DisplayLayout?>? _requestInFlight;
  int _configurationSerial = 0;
  SystemBarSide? _configuredSide;
  List<String> _configuredOutputNames = const <String>[];
  double? _configuredThickness;
  double? _configuredMaximizePadding;
  Map<String, double> _configuredShellScales = const <String, double>{};
  List<ShellEdgeReservation> _configuredReservations =
      const <ShellEdgeReservation>[];
  bool _desktopPanels = true;

  /// What each output was last told of its own bar thickness and padding;
  /// null where it was told to forget them.
  final Map<int, OutputShellMetrics?> _sentOutputWorkAreas =
      <int, OutputShellMetrics?>{};

  Future<DisplayLayout?> ensureLoaded() {
    final current = state;
    if (current != null) {
      return Future<DisplayLayout?>.value(current);
    }
    final inFlight = _requestInFlight;
    if (inFlight != null) {
      return inFlight;
    }
    _retryTimer?.cancel();
    _retryTimer = null;
    final generation = _buildGeneration;
    final request = _load(generation);
    _requestInFlight = request;
    unawaited(
      request.whenComplete(() {
        if (identical(_requestInFlight, request)) {
          _requestInFlight = null;
        }
      }),
    );
    return request;
  }

  Future<DisplayLayout?> _load(int generation) async {
    DisplayLayout? layout;
    try {
      layout = await _bridge.getDisplayLayout();
    } on Object {
      layout = null;
    }
    if (!isBuildGenerationActive(generation)) {
      return null;
    }
    if (layout != null && layout.outputs.isNotEmpty) {
      _retryAttempt = 0;
      final configured = _applyConfiguredValues(layout);
      state = configured;
      _publishConfiguredSystemBar(layout, configured);
      return configured;
    }
    _scheduleRetry(generation);
    return null;
  }

  void _scheduleRetry(int generation) {
    if (!isBuildGenerationActive(generation) || _retryTimer != null) {
      return;
    }
    final delayIndex = _retryAttempt.clamp(0, _retryDelays.length - 1).toInt();
    final delay = _retryDelays[delayIndex];
    _retryAttempt += 1;
    _retryTimer = Timer(delay, () {
      _retryTimer = null;
      if (isBuildGenerationActive(generation)) {
        unawaited(ensureLoaded());
      }
    });
  }

  Future<bool> configureSystemBar({
    required SystemBarSide side,
    required Iterable<int> monitorIds,
  }) async {
    final previous = state;
    if (previous == null || side == SystemBarSide.hidden) {
      return false;
    }
    final requested = monitorIds.toSet();
    if (requested.isEmpty ||
        requested.any(
          (monitorId) =>
              !previous.outputs.any((output) => output.monitorId == monitorId),
        )) {
      return false;
    }
    final ordered = previous.outputs
        .where((output) => requested.contains(output.monitorId))
        .map((output) => output.monitorId)
        .toList(growable: false);
    final currentIds = previous.effectiveSystemBarMonitorIds.toSet();
    if (side == previous.systemBarSide &&
        currentIds.length == requested.length &&
        currentIds.containsAll(requested)) {
      return true;
    }

    final serial = ++_configurationSerial;
    final generation = _buildGeneration;
    state = previous.copyWithSystemBar(side: side, monitorIds: ordered);
    DisplayLayout? resolved;
    try {
      resolved = await _bridge.configureSystemBar(
        side: side,
        monitorIds: ordered,
        systemBarThickness: previous.systemBarThickness,
        maximizePadding: previous.maximizePadding,
        reservations: previous.edgeReservations,
      );
    } on Object {
      resolved = null;
    }
    if (!isBuildGenerationActive(generation) ||
        serial != _configurationSerial) {
      return resolved != null;
    }
    state = _applyConfiguredValues(resolved ?? previous);
    return resolved != null;
  }

  /// Updates Settings' local topology preview without sending an embedder
  /// command. The committed settings document is what instructs the embedded
  /// shell to publish the real compositor work area.
  void previewSystemBar({
    required SystemBarSide side,
    required Iterable<int> monitorIds,
  }) {
    final current = state;
    if (current == null) return;
    final requested = monitorIds.toSet();
    final ordered = current.outputs
        .where((output) => requested.contains(output.monitorId))
        .map((output) => output.monitorId)
        .toList(growable: false);
    if (ordered.isEmpty && side != SystemBarSide.hidden) return;
    state = current.copyWithSystemBar(side: side, monitorIds: ordered);
  }

  /// Applies persisted shell policy without coupling this runtime controller
  /// to the Settings UI or its serialization model.
  ///
  /// [shellScales] are the stored shell scales by output name. With
  /// [desktopPanels] false the mobile shell has the built-in panels, and the
  /// desktop shell's scale there is 1.
  void applyShellConfiguration({
    required SystemBarSide? side,
    required Iterable<String> outputNames,
    required double systemBarThickness,
    required double maximizePadding,
    Map<String, double> shellScales = const <String, double>{},
    bool desktopPanels = true,
    List<ShellEdgeReservation> reservations = const <ShellEdgeReservation>[],
  }) {
    _configuredReservations = List<ShellEdgeReservation>.unmodifiable(
      reservations,
    );
    _configuredSide = side;
    _configuredOutputNames = List<String>.unmodifiable(outputNames);
    _configuredThickness = systemBarThickness;
    _configuredMaximizePadding = maximizePadding;
    _configuredShellScales = shellScales;
    _desktopPanels = desktopPanels;
    final current = state;
    if (current == null) {
      return;
    }
    final configured = _applyConfiguredValues(current);
    if (!_sameShellConfiguration(current, configured) ||
        !mapEquals(current.shellMetrics, configured.shellMetrics)) {
      state = configured;
    }
    _publishConfiguredSystemBar(current, configured);
  }

  DisplayLayout _applyConfiguredValues(DisplayLayout layout) {
    layout = layout.withInputOnlyOutput(_inputOnlyOutput);
    final side = _configuredSide ?? layout.systemBarSide;
    final monitorIds = side == SystemBarSide.hidden
        ? const <int>[]
        : resolveSystemBarMonitorIds(
            outputs: layout.outputs
                .where((output) => !output.inputOnly)
                .map(
                  (output) => (monitorId: output.monitorId, name: output.name),
                ),
            outputNames: _configuredOutputNames,
            currentMonitorIds: layout.effectiveSystemBarMonitorIds,
            mainMonitorId: layout.mainOutput?.monitorId,
          );
    final hosts = layout.outputs
        .where((output) => !output.inputOnly)
        .map((output) => (monitorId: output.monitorId, name: output.name))
        .toList(growable: false);
    final reservations = <EdgeReservation>[
      for (var index = 0; index < _configuredReservations.length; index += 1)
        EdgeReservation(
          side: _configuredReservations[index].side,
          thickness: _configuredReservations[index].thickness,
          monitorIds: List<int>.unmodifiable(
            resolveSystemBarMonitorIds(
              outputs: hosts,
              outputNames: _configuredReservations[index].outputNames,
              currentMonitorIds: index < layout.edgeReservations.length
                  ? layout.edgeReservations[index].monitorIds
                  : const <int>[],
              mainMonitorId: layout.mainOutput?.monitorId,
            ),
          ),
        ),
    ];
    final configured = layout.copyWithSystemBar(
      side: side,
      monitorIds: monitorIds,
      thickness: side == SystemBarSide.hidden
          ? 0
          : _configuredThickness ?? layout.systemBarThickness,
      windowPadding: _configuredMaximizePadding ?? layout.maximizePadding,
      reservations: reservations,
    );
    return configured.withShellMetrics(_shellMetrics(configured));
  }

  /// The shell's own scale on every output where it is not 1, and the bar
  /// thickness and padding it makes there. The scale is brought as near as
  /// it takes for the bar to be a whole number of pixels, which the bar then
  /// fills exactly.
  Map<int, OutputShellMetrics> _shellMetrics(DisplayLayout layout) {
    final metrics = <int, OutputShellMetrics>{};
    for (final output in layout.outputs) {
      final scale = ShellScale.forDesktop(
        output,
        _configuredShellScales,
        desktopPanels: _desktopPanels,
      );
      if (scale == 1.0) continue;
      final thickness = layout.systemBarThickness;
      final scaledThickness = ShellScale.length(thickness, scale, output.scale);
      metrics[output.monitorId] = OutputShellMetrics(
        scale: thickness > 0.0 ? scaledThickness / thickness : scale,
        systemBarThickness: scaledThickness,
        maximizePadding: ShellScale.length(
          layout.maximizePadding,
          scale,
          output.scale,
        ),
        reservationThicknesses: List<double>.unmodifiable([
          for (final reservation in layout.edgeReservations)
            ShellScale.length(reservation.thickness, scale, output.scale),
        ]),
      );
    }
    return metrics;
  }

  bool _sameShellConfiguration(DisplayLayout left, DisplayLayout right) {
    return left.systemBarSide == right.systemBarSide &&
        left.systemBarThickness == right.systemBarThickness &&
        left.maximizePadding == right.maximizePadding &&
        listEquals(left.edgeReservations, right.edgeReservations) &&
        listEquals(
          left.effectiveSystemBarMonitorIds,
          right.effectiveSystemBarMonitorIds,
        );
  }

  /// Tells each output its own bar thickness and padding where the shell's
  /// scale makes them differ, and to forget them where it no longer does.
  void _publishOutputWorkAreas(DisplayLayout configured) {
    for (final output in configured.outputs) {
      final metrics = configured.shellMetrics[output.monitorId];
      if (_sentOutputWorkAreas.containsKey(output.monitorId) &&
          _sentOutputWorkAreas[output.monitorId] == metrics) {
        continue;
      }
      _sentOutputWorkAreas[output.monitorId] = metrics;
      unawaited(
        _bridge
            .configureOutputWorkArea(
              monitorId: output.monitorId,
              systemBarThickness: metrics?.systemBarThickness,
              maximizePadding: metrics?.maximizePadding,
              reservationThicknesses:
                  metrics?.reservationThicknesses ?? const <double>[],
            )
            .then<void>((_) {}, onError: (Object _) {}),
      );
    }
  }

  void _publishConfiguredSystemBar(
    DisplayLayout native,
    DisplayLayout configured,
  ) {
    _publishOutputWorkAreas(configured);
    if ((configured.systemBarSide != SystemBarSide.hidden &&
            configured.effectiveSystemBarMonitorIds.isEmpty) ||
        _sameShellConfiguration(native, configured)) {
      return;
    }
    unawaited(_sendConfiguredSystemBar(configured));
  }

  Future<void> _sendConfiguredSystemBar(DisplayLayout configured) async {
    try {
      await _bridge.configureSystemBar(
        side: configured.systemBarSide,
        monitorIds: configured.effectiveSystemBarMonitorIds,
        systemBarThickness: configured.systemBarThickness,
        maximizePadding: configured.maximizePadding,
        reservations: configured.edgeReservations,
      );
    } on Object {
      // Persisted policy is applied locally even when the native bridge is
      // temporarily unavailable; bridge failure must not take down the shell.
    }
  }
}
