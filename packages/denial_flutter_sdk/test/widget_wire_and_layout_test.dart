import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/input.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/platform.dart';
import 'package:denial_flutter_sdk/src/platform/denial_wire.dart' as wire;
import 'package:denial_flutter_sdk/state.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:path/path.dart' as p;

class _RecordingBridge extends DenialBridge {
  final List<String> calls = <String>[];
  final StreamController<DenialWidgetEvent> widgetEventStream =
      StreamController<DenialWidgetEvent>.broadcast();

  @override
  Stream<DenialWidgetEvent> get widgetEvents => widgetEventStream.stream;

  @override
  bool syncWidgetInstances({
    required bool authoritative,
    required List<DenialWidgetInstanceSpec> instances,
  }) {
    calls.add('sync:$authoritative:${instances.length}');
    return true;
  }

  @override
  bool createWidgetInstance(DenialWidgetInstanceSpec instance) {
    calls.add(
      'create:${instance.instanceId}:${instance.width}x${instance.height}',
    );
    return true;
  }

  @override
  bool configureWidget({
    required String instanceId,
    required int width,
    required int height,
    int? monitorId,
  }) {
    calls.add('configure:$instanceId:${width}x$height:$monitorId');
    return true;
  }

  @override
  bool updateWidgetSizes({
    required String instanceId,
    required List<DenialWidgetSize> sizes,
  }) {
    calls.add('sizes:$instanceId:${sizes.length}');
    return true;
  }

  @override
  bool setWidgetState({
    required String instanceId,
    required DenialWidgetState state,
    int? monitorId,
  }) {
    calls.add('state:$instanceId:${state.name}');
    return true;
  }

  @override
  bool setWidgetAppearance({
    required String instanceId,
    required bool onLightBackground,
  }) {
    calls.add('appearance:$instanceId:$onLightBackground');
    return true;
  }

  @override
  bool removeWidget(String instanceId) {
    calls.add('remove:$instanceId');
    return true;
  }

  @override
  bool reconfigureWidget(String instanceId) {
    calls.add('reconfigure:$instanceId');
    return true;
  }

  @override
  bool claimWidgetTouch(int widgetId) {
    calls.add('claim:$widgetId');
    return true;
  }

  @override
  bool requestWidgetPreview({
    required String providerId,
    required String widgetKind,
    required int width,
    required int height,
    required int scale120,
    required int serial,
  }) {
    calls.add('preview:$providerId/$widgetKind:${width}x$height:$serial');
    return true;
  }

  @override
  bool refreshWidgetCatalog({String? providerId}) {
    calls.add('refresh:$providerId');
    return true;
  }

  @override
  void dispose() {
    unawaited(widgetEventStream.close());
    super.dispose();
  }
}

WidgetCatalogEntry _entry({
  String kind = 'com.example/.Clock',
  int defaultWidth = 220,
  int defaultHeight = 140,
  int minWidth = 100,
  int minHeight = 80,
  int maxWidth = 440,
  int maxHeight = 320,
  int targetCols = 2,
  int targetRows = 2,
  int resizeAxes = 3,
}) => WidgetCatalogEntry(
  providerId: 'droidloom',
  kind: kind,
  appId: 'com.example',
  appName: 'Example',
  label: 'Clock',
  description: 'Clock widget',
  defaultWidth: defaultWidth,
  defaultHeight: defaultHeight,
  minWidth: minWidth,
  minHeight: minHeight,
  maxWidth: maxWidth,
  maxHeight: maxHeight,
  targetCols: targetCols,
  targetRows: targetRows,
  resizeAxes: resizeAxes,
  needsSetup: false,
  reconfigurable: true,
  previewKey: 'clock_v1',
);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  group('DenialWireCodec widget envelopes and shared touch input layout', () {
    final codec = wire.DenialWireCodec();

    test('encodes all 11 widget request kinds cleanly', () {
      const spec = DenialWidgetInstanceSpec(
        instanceId: '550e8400-e29b-41d4-a716-446655440000',
        providerId: 'droidloom',
        kind: 'com.example/.Clock',
        width: 240,
        height: 160,
        sizes: <DenialWidgetSize>[
          DenialWidgetSize(width: 240, height: 160),
          DenialWidgetSize(width: 320, height: 160),
        ],
        state: DenialWidgetState.live,
        onLightBackground: true,
        monitorId: 1,
      );
      expect(
        codec.encodeSyncWidgetInstances(
          authoritative: true,
          instances: const <DenialWidgetInstanceSpec>[spec],
        ),
        isNotNull,
      );
      expect(codec.encodeCreateWidgetInstance(spec), isNotNull);
      expect(
        codec.encodeConfigureWidget(
          instanceId: spec.instanceId,
          width: 300,
          height: 200,
          monitorId: 1,
        ),
        isNotNull,
      );
      expect(
        codec.encodeUpdateWidgetSizes(
          instanceId: spec.instanceId,
          sizes: spec.sizes,
        ),
        isNotNull,
      );
      expect(
        codec.encodeSetWidgetState(
          instanceId: spec.instanceId,
          state: DenialWidgetState.frozen,
          monitorId: 1,
        ),
        isNotNull,
      );
      expect(
        codec.encodeSetWidgetAppearance(
          instanceId: spec.instanceId,
          onLightBackground: true,
        ),
        isNotNull,
      );
      expect(codec.encodeRemoveWidget(spec.instanceId), isNotNull);
      expect(codec.encodeReconfigureWidget(spec.instanceId), isNotNull);
      expect(codec.encodeClaimWidgetTouch(42), isNotNull);
      expect(codec.encodeClaimWidgetTouch(0), isNull);
      expect(
        codec.encodeRequestWidgetPreview(
          providerId: 'droidloom',
          widgetKind: 'com.example/.Clock',
          width: 220,
          height: 128,
          scale120: 240,
          serial: 1,
        ),
        isNotNull,
      );
      expect(
        codec.encodeRefreshWidgetCatalog(providerId: 'droidloom'),
        isNotNull,
      );
    });

    test('merges sharedWidgetRegions into InputLayout with descending (z, surfaceId)', () {
      final layout = InputLayoutSnapshot(
        epoch: 1,
        shellRegions: const <Rect>[Rect.fromLTWH(0, 0, 400, 32)],
        windows: const <InputWindowRegion>[],
        sharedWidgetRegions: const <InputWidgetRegion>[
          InputWidgetRegion(
            widgetId: 10,
            surfaceId: 100,
            rect: Rect.fromLTWH(16, 80, 180, 120),
            sourceRect: Rect.fromLTWH(0, 0, 180, 120),
          ),
          InputWidgetRegion(
            widgetId: 11,
            surfaceId: 250,
            rect: Rect.fromLTWH(200, 80, 180, 120),
            sourceRect: Rect.fromLTWH(0, 0, 180, 120),
          ),
        ],
        visibleSurfaceIds: const <int>[100, 250],
      );
      final encoded = codec.encodeInputLayout(layout);
      expect(encoded, isNotNull);
      final envelope = wire.Envelope(encoded!);
      final input = envelope.payload as wire.InputLayout;
      expect(input.windows, hasLength(2));
      expect(input.windows![0].surfaceId, 250);
      expect(input.windows![1].surfaceId, 100);
      expect(input.windows![0].windowId, 11);
      expect(input.windows![1].windowId, 10);
      expect(input.windows![0].flags & (1 << 3), isNonZero);
      expect(input.windows![1].flags & (1 << 3), isNonZero);
    });
  });

  group('HomeLayoutRepository v5->v6 and HomeGridLayout widgets', () {
    late Directory tempDir;
    late RuntimePaths paths;
    late HomeLayoutRepository layoutRepo;

    setUp(() {
      tempDir = Directory.systemTemp.createTempSync('denial_home_layout_test_');
      paths = RuntimePaths(
        environment: <String, String>{
          'HOME': tempDir.path,
          'XDG_CONFIG_HOME': p.join(tempDir.path, 'config'),
        },
      );
      layoutRepo = HomeLayoutRepository(paths: paths);
      HomeGridLayout.columns = 4;
    });

    tearDown(() {
      if (tempDir.existsSync()) tempDir.deleteSync(recursive: true);
    });

    test(
      'reads v5 layout cleanly and persists v6 shared widget instances',
      () async {
        final configFile = await paths.layoutFile();
        configFile.writeAsStringSync(
          jsonEncode(<String, Object?>{
            'version': 5,
            'drawer': true,
            'portrait': <Object?>[
              <String, Object?>{
                'id': 'widget:clock',
                'colSpan': 2,
                'rowSpan': 1,
              },
              null,
              <String, Object?>{'id': 'app:calc'},
            ],
          }),
        );

        final loadedV5 = await layoutRepo.readSavedLayouts();
        expect(loadedV5.drawer, isTrue);
        expect(
          loadedV5.layouts[HomeOrientation.portrait]?.first?.id,
          'widget:clock',
        );

        const instanceId = '550e8400-e29b-41d4-a716-446655440000';
        final widgetPortrait = HomeGridItem.widget(
          instanceId: instanceId,
          providerId: 'droidloom',
          kind: 'com.example/.Clock',
          colSpan: 2,
          rowSpan: 2,
        );
        final widgetLandscape = HomeGridItem.widget(
          instanceId: instanceId,
          providerId: 'droidloom',
          kind: 'com.example/.Clock',
          colSpan: 3,
          rowSpan: 1,
        );
        await layoutRepo.saveLayouts(
          HomeSavedLayouts(
            layouts: <HomeOrientation, List<HomeLayoutSlot?>>{
              HomeOrientation.portrait: <HomeLayoutSlot?>[
                HomeLayoutSlot.of(widgetPortrait),
              ],
              HomeOrientation.landscape: <HomeLayoutSlot?>[
                HomeLayoutSlot.of(widgetLandscape),
              ],
            },
          ),
        );

        final roundTripped = await layoutRepo.readSavedLayouts();
        expect(roundTripped.loadStatus, HomeLayoutLoadStatus.loaded);
        expect(roundTripped.isAuthoritative, isTrue);
        final pSlot = roundTripped.layouts[HomeOrientation.portrait]!.first!;
        final lSlot = roundTripped.layouts[HomeOrientation.landscape]!.first!;
        expect(pSlot.instanceId, instanceId);
        expect(lSlot.instanceId, instanceId);
        expect(pSlot.providerId, 'droidloom');
        expect(pSlot.widgetKind, 'com.example/.Clock');
        expect(pSlot.colSpan, 2);
        expect(pSlot.rowSpan, 2);
        expect(lSlot.colSpan, 3);
        expect(lSlot.rowSpan, 1);
      },
    );

    test('distinguishes missing layout (authoritative) from corrupt JSON (non-authoritative + backup)', () async {
      final missing = await layoutRepo.readSavedLayouts();
      expect(missing.loadStatus, HomeLayoutLoadStatus.missing);
      expect(missing.isAuthoritative, isTrue);

      final file = await paths.layoutFile();
      file.writeAsStringSync('{corrupt json');
      final failed = await layoutRepo.readSavedLayouts();
      expect(failed.loadStatus, HomeLayoutLoadStatus.failed);
      expect(failed.isAuthoritative, isFalse);
      expect(File('${file.path}.corrupt').existsSync(), isTrue);
    });

    test('computes widget span metrics respecting min/max and resize axes', () {
      final metrics = computeWidgetSpanMetrics(
        _entry(),
        tileSize: const Size(84, 84),
        gap: 12,
        columns: 4,
        upperRows: 6,
      );
      expect(metrics.defaultColSpan, 2);
      expect(metrics.defaultRowSpan, 2);
      expect(metrics.minColSpan, 2);
      expect(metrics.maxColSpan, 4);
      expect(metrics.minRowSpan, 1);
      expect(metrics.maxRowSpan, 3);

      final fixed = computeWidgetSpanMetrics(
        _entry(resizeAxes: 0, targetCols: 2, targetRows: 1),
        tileSize: const Size(84, 84),
        gap: 12,
        columns: 4,
        upperRows: 6,
      );
      expect(fixed.minColSpan, 2);
      expect(fixed.maxColSpan, 2);
      expect(fixed.minRowSpan, 1);
      expect(fixed.maxRowSpan, 1);
    });
  });

  group('HomeWidgetsController lifecycle and visibility grace', () {
    test('syncs once authoritatively, debounces off-page freeze by 1 s, and freezes immediately when home hides', () async {
      final bridge = _RecordingBridge();
      final container = ProviderContainer(
        overrides: [denialBridgeProvider.overrideWithValue(bridge)],
      );
      addTearDown(() {
        container.dispose();
        bridge.dispose();
      });

      final controller = container.read(homeWidgetsControllerProvider);
      final w1 = HomeGridItem.widget(
        instanceId: 'id-1',
        providerId: 'droidloom',
        kind: 'com.example/.A',
        colSpan: 2,
        rowSpan: 2,
      );
      final w2 = HomeGridItem.widget(
        instanceId: 'id-2',
        providerId: 'droidloom',
        kind: 'com.example/.B',
        colSpan: 2,
        rowSpan: 1,
      );

      controller.syncPlacedWidgets(
        placedWidgets: <HomeGridItem>[w1, w2],
        sizeForSpan: (c, r) => Size(c * 100.0, r * 100.0),
        spansByOrientation: const {},
        sizeCalculatorsByOrientation: const {},
        liveInstanceIds: const <String>{'id-1'},
        monitorId: 0,
      );
      expect(bridge.calls, <String>['sync:true:2']);

      // Subsequent sync with same size emits nothing; changing size emits configure + sizes.
      controller.syncPlacedWidgets(
        placedWidgets: <HomeGridItem>[w1, w2],
        sizeForSpan: (c, r) => Size(c * 100.0, r * 100.0),
        spansByOrientation: const {},
        sizeCalculatorsByOrientation: const {},
        liveInstanceIds: const <String>{'id-1'},
        monitorId: 0,
      );
      expect(bridge.calls, <String>['sync:true:2']);

      controller.syncPlacedWidgets(
        placedWidgets: <HomeGridItem>[w1, w2],
        sizeForSpan: (c, r) => Size(c * 110.0, r * 100.0),
        spansByOrientation: const {},
        sizeCalculatorsByOrientation: const {},
        liveInstanceIds: const <String>{'id-1'},
        monitorId: 0,
      );
      expect(
        bridge.calls,
        containsAll(<String>[
          'configure:id-1:220x200:0',
          'sizes:id-1:1',
          'configure:id-2:220x100:0',
          'sizes:id-2:1',
        ]),
      );

      bridge.calls.clear();
      // Swipe page from id-1 to id-2: id-2 becomes live immediately, id-1 waits 1 s.
      controller.updateVisibility(
        homeVisible: true,
        allInstanceIds: const <String>['id-1', 'id-2'],
        visibleOnActivePage: const <String>{'id-2'},
        monitorId: 0,
      );
      expect(bridge.calls, <String>['state:id-2:live']);

      // Swiping back before 1 s cancels the freeze timer on id-1.
      await Future<void>.delayed(const Duration(milliseconds: 200));
      controller.updateVisibility(
        homeVisible: true,
        allInstanceIds: const <String>['id-1', 'id-2'],
        visibleOnActivePage: const <String>{'id-1'},
        monitorId: 0,
      );
      expect(bridge.calls, <String>['state:id-2:live']);

      // Wait > 1 s so id-2 freezes off-page.
      await Future<void>.delayed(const Duration(milliseconds: 1150));
      expect(bridge.calls, <String>['state:id-2:live', 'state:id-2:frozen']);

      // Home goes hidden (e.g. app launched or screen locked): id-1 freezes immediately.
      bridge.calls.clear();
      controller.updateVisibility(
        homeVisible: false,
        allInstanceIds: const <String>['id-1', 'id-2'],
        visibleOnActivePage: const <String>{'id-1'},
        monitorId: 0,
      );
      expect(bridge.calls, <String>['state:id-1:frozen']);
    });
  });
}
