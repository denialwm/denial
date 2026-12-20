import 'dart:async';

import 'package:flutter/foundation.dart';

import '../../models/denial_widget.dart';
import '../denial_wire.dart' as wire;
import 'context.dart';

final class BridgeWidgetsClient {
  BridgeWidgetsClient(this._context);

  final BridgeContext _context;
  final StreamController<List<DenialWidget>> _snapshots =
      StreamController<List<DenialWidget>>.broadcast(sync: true);
  final StreamController<DenialWidgetEvent> _events =
      StreamController<DenialWidgetEvent>.broadcast(sync: true);
  List<DenialWidget> _current = const <DenialWidget>[];

  List<DenialWidget> get currentWidgets => _current;
  Stream<List<DenialWidget>> get widgetSnapshots => _snapshots.stream;
  Stream<DenialWidgetEvent> get widgetEvents => _events.stream;

  void updateSnapshot(List<DenialWidget> widgets) {
    if (identical(_current, widgets) || listEquals(_current, widgets)) {
      return;
    }
    _current = List<DenialWidget>.unmodifiable(widgets);
    if (!_snapshots.isClosed) {
      _snapshots.add(_current);
    }
  }

  void handleEvent(wire.WidgetEvent event) {
    final decoded = _context.codec.decodeWidgetEvent(event);
    if (decoded != null && !_events.isClosed) {
      _events.add(decoded);
    }
  }

  bool syncInstances({
    required bool authoritative,
    required List<DenialWidgetInstanceSpec> instances,
  }) {
    final bytes = _context.codec.encodeSyncWidgetInstances(
      authoritative: authoritative,
      instances: instances,
    );
    if (bytes == null) return false;
    _context.sendWire(bytes);
    return true;
  }

  bool createInstance(DenialWidgetInstanceSpec spec) {
    final bytes = _context.codec.encodeCreateWidgetInstance(spec);
    if (bytes == null) return false;
    _context.sendWire(bytes);
    return true;
  }

  bool configure({
    required String instanceId,
    required int width,
    required int height,
    int? monitorId,
  }) {
    final bytes = _context.codec.encodeConfigureWidget(
      instanceId: instanceId,
      width: width,
      height: height,
      monitorId: monitorId,
    );
    if (bytes == null) return false;
    _context.sendWire(bytes);
    return true;
  }

  bool updateSizes({
    required String instanceId,
    required List<DenialWidgetSize> sizes,
  }) {
    final bytes = _context.codec.encodeUpdateWidgetSizes(
      instanceId: instanceId,
      sizes: sizes,
    );
    if (bytes == null) return false;
    _context.sendWire(bytes);
    return true;
  }

  bool setState({
    required String instanceId,
    required DenialWidgetState state,
    int? monitorId,
  }) {
    final bytes = _context.codec.encodeSetWidgetState(
      instanceId: instanceId,
      state: state,
      monitorId: monitorId,
    );
    if (bytes == null) return false;
    _context.sendWire(bytes);
    return true;
  }

  bool setAppearance({
    required String instanceId,
    required bool onLightBackground,
  }) {
    final bytes = _context.codec.encodeSetWidgetAppearance(
      instanceId: instanceId,
      onLightBackground: onLightBackground,
    );
    if (bytes == null) return false;
    _context.sendWire(bytes);
    return true;
  }

  bool reconfigure(String instanceId) {
    final bytes = _context.codec.encodeReconfigureWidget(instanceId);
    if (bytes == null) return false;
    _context.sendWire(bytes);
    return true;
  }

  bool remove(String instanceId) {
    final bytes = _context.codec.encodeRemoveWidget(instanceId);
    if (bytes == null) return false;
    _context.sendWire(bytes);
    return true;
  }

  bool requestPreview({
    required String providerId,
    required String widgetKind,
    required int width,
    required int height,
    required int scale120,
    required int serial,
  }) {
    final bytes = _context.codec.encodeRequestWidgetPreview(
      providerId: providerId,
      widgetKind: widgetKind,
      width: width,
      height: height,
      scale120: scale120,
      serial: serial,
    );
    if (bytes == null) return false;
    _context.sendWire(bytes);
    return true;
  }

  bool refreshCatalog({String? providerId}) {
    final bytes = _context.codec.encodeRefreshWidgetCatalog(
      providerId: providerId,
    );
    if (bytes == null) return false;
    _context.sendWire(bytes);
    return true;
  }

  bool claimTouch(int widgetId) {
    final bytes = _context.codec.encodeClaimWidgetTouch(widgetId);
    if (bytes == null) return false;
    _context.sendWire(bytes);
    return true;
  }

  void dispose() {
    unawaited(_snapshots.close());
    unawaited(_events.close());
  }
}
