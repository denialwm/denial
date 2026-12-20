import 'dart:async';
import 'dart:isolate';
import 'dart:math' as math;
import 'dart:ui';

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../input/input_layout.dart';
import '../../models/denial_widget.dart';
import '../../platform/denial_bridge_provider.dart';
import '../launcher_providers.dart';
import '../models/home_grid_item.dart';
import '../repositories/widget_catalog_repository.dart';
import 'home_grid_controller.dart';

final widgetCatalogRepositoryProvider = Provider<WidgetCatalogRepository>((
  ref,
) {
  final paths = ref.watch(runtimePathsProvider);
  return WidgetCatalogRepository(
    dataHome: paths.dataHome,
    dataDirs: paths.dataDirs,
    cacheHome: paths.cacheHome,
  );
});

/// Live compositor widget state keyed by `instanceId`.
final denialWidgetsProvider = StreamProvider<Map<String, DenialWidget>>((
  ref,
) async* {
  final bridge = ref.watch(denialBridgeProvider);
  yield {for (final w in bridge.currentWidgets) w.instanceId: w};
  await for (final list in bridge.widgetSnapshots) {
    yield {for (final w in list) w.instanceId: w};
  }
});

@immutable
class WidgetCatalogState {
  const WidgetCatalogState({
    required this.snapshot,
    this.previewRevisions = const <String, int>{},
    this.failedPreviews = const <String>{},
  });

  final WidgetCatalogSnapshot snapshot;

  /// Monotonic bump per `providerId/kind` whenever `PreviewReady` arrives so
  /// picker cards re-stat and display the freshly written PNG.
  final Map<String, int> previewRevisions;

  /// Keys (`providerId/kind`) whose preview request failed in the current
  /// catalog generation.
  final Set<String> failedPreviews;

  WidgetCatalogState copyWith({
    WidgetCatalogSnapshot? snapshot,
    Map<String, int>? previewRevisions,
    Set<String>? failedPreviews,
  }) => WidgetCatalogState(
    snapshot: snapshot ?? this.snapshot,
    previewRevisions: previewRevisions ?? this.previewRevisions,
    failedPreviews: failedPreviews ?? this.failedPreviews,
  );
}

final widgetCatalogProvider =
    AsyncNotifierProvider<WidgetCatalogNotifier, WidgetCatalogState>(
      WidgetCatalogNotifier.new,
    );

class WidgetCatalogNotifier extends AsyncNotifier<WidgetCatalogState> {
  StreamSubscription<DenialWidgetEvent>? _eventSub;
  bool _loading = false;

  @override
  Future<WidgetCatalogState> build() async {
    final bridge = ref.watch(denialBridgeProvider);
    final repo = ref.watch(widgetCatalogRepositoryProvider);
    _eventSub?.cancel();
    _eventSub = bridge.widgetEvents.listen(_onWidgetEvent);
    ref.onDispose(() {
      _eventSub?.cancel();
      _eventSub = null;
    });
    final snapshot = await Isolate.run(
      repo.loadCatalog,
      debugName: 'denial-widget-catalog-initial',
    );
    return WidgetCatalogState(snapshot: snapshot);
  }

  void _onWidgetEvent(DenialWidgetEvent event) {
    switch (event) {
      case DenialWidgetCatalogChangedEvent():
        unawaited(reload(force: true));
      case DenialWidgetPreviewReadyEvent(:final providerId, :final widgetKind):
        final current = state.asData?.value;
        if (current == null) return;
        final key = '$providerId/$widgetKind';
        final nextRevs = <String, int>{
          ...current.previewRevisions,
          key: (current.previewRevisions[key] ?? 0) + 1,
        };
        final nextFailed = Set<String>.of(current.failedPreviews)..remove(key);
        state = AsyncData(
          current.copyWith(
            previewRevisions: Map<String, int>.unmodifiable(nextRevs),
            failedPreviews: Set<String>.unmodifiable(nextFailed),
          ),
        );
      case DenialWidgetPreviewFailedEvent(:final providerId, :final widgetKind):
        final current = state.asData?.value;
        if (current == null) return;
        final key = '$providerId/$widgetKind';
        final nextFailed = Set<String>.of(current.failedPreviews)..add(key);
        state = AsyncData(
          current.copyWith(
            failedPreviews: Set<String>.unmodifiable(nextFailed),
          ),
        );
      case DenialWidgetSourceConnectedEvent(:final providerId):
        final current = state.asData?.value;
        if (current != null && current.failedPreviews.isNotEmpty) {
          final prefix = '$providerId/';
          final nextFailed = current.failedPreviews
              .where((key) => !key.startsWith(prefix))
              .toSet();
          if (nextFailed.length != current.failedPreviews.length) {
            state = AsyncData(
              current.copyWith(
                failedPreviews: Set<String>.unmodifiable(nextFailed),
              ),
            );
          }
        }
        unawaited(reload(force: false));
      case DenialWidgetSourceDisconnectedEvent():
        break;
    }
  }

  /// Re-scans provider manifests off the UI thread when mtime changed (or
  /// unconditionally when [force] is true).
  Future<void> reload({bool force = false}) async {
    if (_loading) return;
    _loading = true;
    try {
      final repo = ref.read(widgetCatalogRepositoryProvider);
      final current = state.asData?.value;
      if (!force && current != null) {
        final fp = await Isolate.run(
          repo.computeFingerprint,
          debugName: 'denial-widget-catalog-stat',
        );
        if (!ref.mounted) return;
        if (fp == current.snapshot.fingerprint) return;
      }
      final snapshot = await Isolate.run(
        repo.loadCatalog,
        debugName: 'denial-widget-catalog-reload',
      );
      if (!ref.mounted) return;
      state = AsyncData(
        (current ?? WidgetCatalogState(snapshot: snapshot)).copyWith(
          snapshot: snapshot,
          failedPreviews: const <String>{},
        ),
      );
    } finally {
      _loading = false;
    }
  }
}

/// Converts logical px limits from a [WidgetCatalogEntry] into grid spans for
/// the current cell geometry.
({
  int defaultColSpan,
  int defaultRowSpan,
  int minColSpan,
  int maxColSpan,
  int minRowSpan,
  int maxRowSpan,
})
computeWidgetSpanMetrics(
  WidgetCatalogEntry entry, {
  required Size tileSize,
  required double gap,
  required int columns,
  required int upperRows,
}) {
  final safeCols = math.max(1, columns);
  final safeRows = math.max(1, upperRows);
  final stepX = math.max(1.0, tileSize.width + gap);
  final stepY = math.max(1.0, tileSize.height + gap);

  int colsForPx(int px, {bool roundUp = true}) {
    if (px <= 0) return 1;
    final raw = (px + gap) / stepX;
    return (roundUp ? raw.ceil() : raw.floor()).clamp(1, safeCols).toInt();
  }

  int rowsForPx(int px, {bool roundUp = true}) {
    if (px <= 0) return 1;
    final raw = (px + gap) / stepY;
    return (roundUp ? raw.ceil() : raw.floor()).clamp(1, safeRows).toInt();
  }

  final defaultCols = entry.targetCols > 0
      ? entry.targetCols.clamp(1, safeCols).toInt()
      : colsForPx(entry.defaultWidth);
  final defaultRows = entry.targetRows > 0
      ? entry.targetRows.clamp(1, safeRows).toInt()
      : rowsForPx(entry.defaultHeight);

  final minCols = entry.resizableHorizontal
      ? colsForPx(entry.minWidth).clamp(1, defaultCols).toInt()
      : defaultCols;
  final maxCols = entry.resizableHorizontal
      ? (entry.maxWidth > 0
            ? colsForPx(
                entry.maxWidth,
                roundUp: false,
              ).clamp(defaultCols, safeCols).toInt()
            : safeCols)
      : defaultCols;

  final minRows = entry.resizableVertical
      ? rowsForPx(entry.minHeight).clamp(1, defaultRows).toInt()
      : defaultRows;
  final maxRows = entry.resizableVertical
      ? (entry.maxHeight > 0
            ? rowsForPx(
                entry.maxHeight,
                roundUp: false,
              ).clamp(defaultRows, safeRows).toInt()
            : safeRows)
      : defaultRows;

  return (
    defaultColSpan: defaultCols.clamp(minCols, maxCols).toInt(),
    defaultRowSpan: defaultRows.clamp(minRows, maxRows).toInt(),
    minColSpan: minCols,
    maxColSpan: maxCols,
    minRowSpan: minRows,
    maxRowSpan: maxRows,
  );
}

/// Generates an RFC 4122 version 4 UUID string for a newly placed widget.
String generateWidgetInstanceId() {
  final rng = math.Random.secure();
  final bytes = Uint8List(16);
  for (var i = 0; i < 16; i += 1) {
    bytes[i] = rng.nextInt(256);
  }
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  String hex(int start, int end) => [
    for (var i = start; i < end; i += 1)
      bytes[i].toRadixString(16).padLeft(2, '0'),
  ].join();
  return '${hex(0, 4)}-${hex(4, 6)}-${hex(6, 8)}-${hex(8, 10)}-${hex(10, 16)}';
}

/// Interactive and visible widget regions reported by the active home surface
/// so `ReferenceInputLayoutCoordinator` can publish `INPUT_WINDOW_SHARED_TOUCH`
/// regions and `visibleSurfaceIds`.
@immutable
class HomeWidgetRegionsSnapshot {
  const HomeWidgetRegionsSnapshot({
    this.interactiveRegions = const <InputWidgetRegion>[],
    this.visibleSurfaceIds = const <int>[],
  });

  static const HomeWidgetRegionsSnapshot empty = HomeWidgetRegionsSnapshot();

  final List<InputWidgetRegion> interactiveRegions;
  final List<int> visibleSurfaceIds;

  bool sameAs(HomeWidgetRegionsSnapshot other) {
    if (interactiveRegions.length != other.interactiveRegions.length ||
        visibleSurfaceIds.length != other.visibleSurfaceIds.length) {
      return false;
    }
    for (var i = 0; i < interactiveRegions.length; i += 1) {
      if (!interactiveRegions[i].hasSameRoutingAs(
        other.interactiveRegions[i],
      )) {
        return false;
      }
    }
    for (var i = 0; i < visibleSurfaceIds.length; i += 1) {
      if (visibleSurfaceIds[i] != other.visibleSurfaceIds[i]) {
        return false;
      }
    }
    return true;
  }
}

final homeWidgetRegionsProvider =
    NotifierProvider<HomeWidgetRegionsNotifier, HomeWidgetRegionsSnapshot>(
      HomeWidgetRegionsNotifier.new,
    );

class HomeWidgetRegionsNotifier extends Notifier<HomeWidgetRegionsSnapshot> {
  @override
  HomeWidgetRegionsSnapshot build() => HomeWidgetRegionsSnapshot.empty;

  void update(HomeWidgetRegionsSnapshot next) {
    if (state.sameAs(next)) return;
    state = next;
  }

  void clear() {
    if (!ref.mounted) return;
    if (state.interactiveRegions.isEmpty && state.visibleSurfaceIds.isEmpty) {
      return;
    }
    state = HomeWidgetRegionsSnapshot.empty;
  }
}

/// Coordinates placed home grid widgets with the compositor (`DenialBridge`):
/// startup authoritative sync, debounced `live`/`frozen` transitions with a
/// 1 s off-page grace window, per-tile wallpaper appearance, resize configure,
/// lazy preview requests, and explicit on-demand provider startup.
final homeWidgetsControllerProvider = Provider<HomeWidgetsController>((ref) {
  final controller = HomeWidgetsController(ref);
  ref.onDispose(controller.dispose);
  return controller;
});

class HomeWidgetsController {
  HomeWidgetsController(this._ref) {
    _eventSub = _ref
        .read(denialBridgeProvider)
        .widgetEvents
        .listen(_onWidgetEvent);
  }

  static const Duration offPageFreezeGrace = Duration(seconds: 1);

  final Ref _ref;
  StreamSubscription<DenialWidgetEvent>? _eventSub;
  bool _initialSyncSent = false;
  int _nextPreviewSerial = 1;
  final Map<String, DenialWidgetState> _states = <String, DenialWidgetState>{};
  final Map<String, Timer> _freezeTimers = <String, Timer>{};
  final Map<String, bool> _appearances = <String, bool>{};
  final Map<String, ({int width, int height, int? monitorId})> _configured =
      <String, ({int width, int height, int? monitorId})>{};
  final Map<String, List<DenialWidgetSize>> _sentSizes =
      <String, List<DenialWidgetSize>>{};
  final Set<String> _requestedPreviews = <String>{};
  final Set<String> _startingProviders = <String>{};

  void _onWidgetEvent(DenialWidgetEvent event) {
    switch (event) {
      case DenialWidgetSourceConnectedEvent(:final providerId) ||
          DenialWidgetCatalogChangedEvent(:final providerId):
        final prefix = '$providerId/';
        _requestedPreviews.removeWhere((key) => key.startsWith(prefix));
      case DenialWidgetPreviewReadyEvent() ||
          DenialWidgetPreviewFailedEvent() ||
          DenialWidgetSourceDisconnectedEvent():
        break;
    }
  }

  bool get initialSyncSent => _initialSyncSent;

  /// Sends the authoritative startup `SyncInstances` handoff once the home
  /// layout has loaded and tile pixel sizes are known. Calling repeatedly after
  /// initial sync reconciles sizes and states without wiping on transient
  /// empty states.
  void syncPlacedWidgets({
    required List<HomeGridItem> placedWidgets,
    required Size Function(int colSpan, int rowSpan) sizeForSpan,
    required Map<String, Map<HomeOrientation, ({int colSpan, int rowSpan})>>
    spansByOrientation,
    required Map<HomeOrientation, Size Function(int colSpan, int rowSpan)>
    sizeCalculatorsByOrientation,
    required Set<String> liveInstanceIds,
    bool authoritative = true,
    int? monitorId,
  }) {
    final bridge = _ref.read(denialBridgeProvider);
    final specs = <DenialWidgetInstanceSpec>[];
    for (final item in placedWidgets) {
      final instanceId = item.widgetInstanceId;
      final providerId = item.widgetProviderId;
      final kind = item.widgetKind;
      if (instanceId == null || providerId == null || kind == null) continue;
      final px = sizeForSpan(item.colSpan, item.rowSpan);
      final width = math.max(1, px.width.round());
      final height = math.max(1, px.height.round());
      final sizes = _buildAllOrientationSizes(
        currentWidth: width,
        currentHeight: height,
        orientationSpans: spansByOrientation[instanceId],
        calculators: sizeCalculatorsByOrientation,
      );
      final state = liveInstanceIds.contains(instanceId)
          ? DenialWidgetState.live
          : DenialWidgetState.frozen;
      final onLight = _appearances[instanceId] ?? false;
      specs.add(
        DenialWidgetInstanceSpec(
          instanceId: instanceId,
          providerId: providerId,
          kind: kind,
          width: width,
          height: height,
          sizes: sizes,
          state: state,
          onLightBackground: onLight,
          monitorId: monitorId,
        ),
      );
    }

    if (!_initialSyncSent) {
      _initialSyncSent = true;
      for (final spec in specs) {
        _states[spec.instanceId] = spec.state;
        _configured[spec.instanceId] = (
          width: spec.width,
          height: spec.height,
          monitorId: spec.monitorId,
        );
        _sentSizes[spec.instanceId] = spec.sizes;
      }
      bridge.syncWidgetInstances(
        authoritative: authoritative,
        instances: specs,
      );
      return;
    }

    // After initial sync, reconcile only size/monitor changes incrementally;
    // live/frozen state transitions belong exclusively to [updateVisibility].
    for (final spec in specs) {
      configureWidget(
        instanceId: spec.instanceId,
        width: spec.width,
        height: spec.height,
        sizes: spec.sizes,
        monitorId: spec.monitorId,
      );
    }
  }

  /// Creates and places a new widget instance on the home grid and notifies
  /// the compositor immediately.
  String createAndPlaceWidget({
    required WidgetCatalogEntry entry,
    required Size tileSize,
    required double gap,
    required int columns,
    required int upperRows,
    required int pageSize,
    required int page,
    Map<HomeOrientation, Size Function(int colSpan, int rowSpan)>
        sizeCalculatorsByOrientation =
        const {},
    int? monitorId,
    bool startLive = true,
  }) {
    final instanceId = generateWidgetInstanceId();
    final metrics = computeWidgetSpanMetrics(
      entry,
      tileSize: tileSize,
      gap: gap,
      columns: columns,
      upperRows: upperRows,
    );
    final item = HomeGridItem.widget(
      instanceId: instanceId,
      providerId: entry.providerId,
      kind: entry.kind,
      colSpan: metrics.defaultColSpan,
      rowSpan: metrics.defaultRowSpan,
      minColSpan: metrics.minColSpan,
      maxColSpan: metrics.maxColSpan,
      minRowSpan: metrics.minRowSpan,
      maxRowSpan: metrics.maxRowSpan,
    );
    final gridController = _ref.read(homeGridControllerProvider.notifier);
    gridController.addWidget(item, pageSize: pageSize, page: page);

    final width = math.max(
      1,
      (item.colSpan * tileSize.width + (item.colSpan - 1) * gap).round(),
    );
    final height = math.max(
      1,
      (item.rowSpan * tileSize.height + (item.rowSpan - 1) * gap).round(),
    );
    final orientationSpans = gridController
        .widgetSpansByOrientation()[instanceId];
    final sizes = _buildAllOrientationSizes(
      currentWidth: width,
      currentHeight: height,
      orientationSpans: orientationSpans,
      calculators: sizeCalculatorsByOrientation,
    );
    final initialState = startLive
        ? DenialWidgetState.live
        : DenialWidgetState.frozen;
    final spec = DenialWidgetInstanceSpec(
      instanceId: instanceId,
      providerId: entry.providerId,
      kind: entry.kind,
      width: width,
      height: height,
      sizes: sizes,
      state: initialState,
      onLightBackground: false,
      monitorId: monitorId,
    );
    _states[instanceId] = initialState;
    _configured[instanceId] = (
      width: width,
      height: height,
      monitorId: monitorId,
    );
    _sentSizes[instanceId] = sizes;
    _ref.read(denialBridgeProvider).createWidgetInstance(spec);
    return instanceId;
  }

  /// Explicitly removes a widget from all orientations and tells the
  /// compositor to send `removed` and delete its snapshot.
  void removeWidget(String instanceId) {
    _freezeTimers.remove(instanceId)?.cancel();
    _states.remove(instanceId);
    _appearances.remove(instanceId);
    _configured.remove(instanceId);
    _sentSizes.remove(instanceId);
    _ref.read(homeGridControllerProvider.notifier).removeWidget(instanceId);
    _ref.read(denialBridgeProvider).removeWidget(instanceId);
  }

  void configureWidget({
    required String instanceId,
    required int width,
    required int height,
    List<DenialWidgetSize>? sizes,
    int? monitorId,
  }) {
    if (width <= 0 || height <= 0) return;
    final bridge = _ref.read(denialBridgeProvider);
    final prev = _configured[instanceId];
    if (prev == null ||
        prev.width != width ||
        prev.height != height ||
        prev.monitorId != monitorId) {
      _configured[instanceId] = (
        width: width,
        height: height,
        monitorId: monitorId,
      );
      bridge.configureWidget(
        instanceId: instanceId,
        width: width,
        height: height,
        monitorId: monitorId,
      );
    }
    if (sizes != null &&
        sizes.isNotEmpty &&
        !listEquals(_sentSizes[instanceId], sizes)) {
      _sentSizes[instanceId] = List<DenialWidgetSize>.unmodifiable(sizes);
      bridge.updateWidgetSizes(instanceId: instanceId, sizes: sizes);
    }
  }

  /// Updates `live`/`frozen` state for every placed widget.
  ///
  /// When [homeVisible] is false (app in foreground, shade covering home,
  /// locked, or display off), every widget freezes immediately. When
  /// [homeVisible] is true, widgets in [visibleOnActivePage] become `live`
  /// immediately, while widgets that moved off-page freeze after a 1 s grace
  /// timer so quick horizontal swiping back and forth does not thrash live
  /// surfaces.
  void updateVisibility({
    required bool homeVisible,
    required Iterable<String> allInstanceIds,
    required Set<String> visibleOnActivePage,
    int? monitorId,
  }) {
    final bridge = _ref.read(denialBridgeProvider);
    for (final instanceId in allInstanceIds) {
      final shouldBeLive =
          homeVisible && visibleOnActivePage.contains(instanceId);
      if (shouldBeLive) {
        _freezeTimers.remove(instanceId)?.cancel();
        if (_states[instanceId] != DenialWidgetState.live) {
          _states[instanceId] = DenialWidgetState.live;
          bridge.setWidgetState(
            instanceId: instanceId,
            state: DenialWidgetState.live,
            monitorId: monitorId,
          );
        }
      } else if (!homeVisible) {
        _freezeTimers.remove(instanceId)?.cancel();
        if (_states[instanceId] != DenialWidgetState.frozen) {
          _states[instanceId] = DenialWidgetState.frozen;
          bridge.setWidgetState(
            instanceId: instanceId,
            state: DenialWidgetState.frozen,
            monitorId: monitorId,
          );
        }
      } else {
        // Home is visible, widget is off-page: apply 1 s off-page grace.
        if (_states[instanceId] == DenialWidgetState.live &&
            !_freezeTimers.containsKey(instanceId)) {
          _freezeTimers[instanceId] = Timer(offPageFreezeGrace, () {
            _freezeTimers.remove(instanceId);
            if (_states[instanceId] != DenialWidgetState.frozen) {
              _states[instanceId] = DenialWidgetState.frozen;
              bridge.setWidgetState(
                instanceId: instanceId,
                state: DenialWidgetState.frozen,
                monitorId: monitorId,
              );
            }
          });
        }
      }
    }
  }

  void reportAppearance(String instanceId, {required bool onLightBackground}) {
    if (_appearances[instanceId] == onLightBackground) return;
    _appearances[instanceId] = onLightBackground;
    _ref
        .read(denialBridgeProvider)
        .setWidgetAppearance(
          instanceId: instanceId,
          onLightBackground: onLightBackground,
        );
  }

  void reconfigureWidget(String instanceId) {
    _ref.read(denialBridgeProvider).reconfigureWidget(instanceId);
  }

  void claimTouch(int widgetId) {
    if (widgetId <= 0) return;
    _ref.read(denialBridgeProvider).claimWidgetTouch(widgetId);
  }

  void refreshCatalog({String? providerId}) {
    _requestedPreviews.clear();
    _ref
        .read(denialBridgeProvider)
        .refreshWidgetCatalog(providerId: providerId);
    unawaited(_ref.read(widgetCatalogProvider.notifier).reload(force: true));
  }

  /// Requests a lazy preview PNG for [entry] at [width] x [height] logical px
  /// if it is not already cached on disk or in flight. Checks disk cache off
  /// the UI isolate unless [alreadyVerifiedMissing] is true.
  Future<void> requestPreviewIfNeeded(
    WidgetCatalogEntry entry, {
    required int width,
    required int height,
    required int scale120,
    bool alreadyVerifiedMissing = false,
  }) async {
    if (entry.previewKey.isEmpty || width <= 0 || height <= 0) return;
    final dedupeKey =
        '${entry.providerId}/${entry.kind}/${entry.previewKey}/${width}x$height';
    if (_requestedPreviews.contains(dedupeKey)) return;
    if (!alreadyVerifiedMissing) {
      final repo = _ref.read(widgetCatalogRepositoryProvider);
      final cached = await _lookupExistingPreviewPath(
        repo,
        entry,
        width,
        height,
      );
      if (cached != null) return;
    }
    if (!_requestedPreviews.add(dedupeKey)) return;
    final serial = _nextPreviewSerial++;
    _ref
        .read(denialBridgeProvider)
        .requestWidgetPreview(
          providerId: entry.providerId,
          widgetKind: entry.kind,
          width: width,
          height: height,
          scale120: math.max(1, scale120),
          serial: serial,
        );
  }

  /// Explicitly starts a stopped widget provider (e.g. `droidloom.service`)
  /// in response to a direct user tap on a stopped widget placeholder.
  Future<bool> startProviderOnDemand(String providerId) async {
    if (!_startingProviders.add(providerId)) return false;
    try {
      final catalog = _ref.read(widgetCatalogProvider).asData?.value.snapshot;
      final launch = catalog?.providerFor(providerId)?.launch;
      if (launch == null) return false;
      return await _ref
          .read(widgetCatalogRepositoryProvider)
          .launchProvider(launch);
    } finally {
      _startingProviders.remove(providerId);
    }
  }

  void dispose() {
    _eventSub?.cancel();
    _eventSub = null;
    for (final timer in _freezeTimers.values) {
      timer.cancel();
    }
    _freezeTimers.clear();
  }

  static List<DenialWidgetSize> _buildAllOrientationSizes({
    required int currentWidth,
    required int currentHeight,
    required Map<HomeOrientation, ({int colSpan, int rowSpan})>?
    orientationSpans,
    required Map<HomeOrientation, Size Function(int colSpan, int rowSpan)>
    calculators,
  }) {
    final result = <DenialWidgetSize>[
      DenialWidgetSize(width: currentWidth, height: currentHeight),
    ];
    if (orientationSpans != null) {
      for (final MapEntry(:key, :value) in orientationSpans.entries) {
        final calc = calculators[key];
        if (calc == null) continue;
        final size = calc(value.colSpan, value.rowSpan);
        final w = math.max(1, size.width.round());
        final h = math.max(1, size.height.round());
        final candidate = DenialWidgetSize(width: w, height: h);
        if (!result.contains(candidate)) {
          result.add(candidate);
        }
      }
    }
    return List<DenialWidgetSize>.unmodifiable(result);
  }
}

Future<String?> _lookupExistingPreviewPath(
  WidgetCatalogRepository repo,
  WidgetCatalogEntry entry,
  int width,
  int height,
) => Isolate.run(
  () => repo.existingPreviewPathFor(entry, width, height),
  debugName: 'denial-widget-preview-stat',
);
