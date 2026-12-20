import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:denial_flutter_sdk/src/launcher/repositories/widget_catalog_repository.dart';
import 'package:denial_flutter_sdk/src/models/widget_catalog.dart';
import 'package:path/path.dart' as p;
import 'package:test/test.dart';

/// Builds a minimal valid PNG header with the given IHDR dimensions.
Uint8List _fakePngBytes({required int width, required int height}) {
  final bytes = Uint8List(33);
  const sig = <int>[137, 80, 78, 71, 13, 10, 26, 10];
  bytes.setRange(0, 8, sig);
  final data = ByteData.sublistView(bytes);
  data.setUint32(8, 13, Endian.big); // IHDR length
  bytes.setRange(12, 16, 'IHDR'.codeUnits);
  data.setUint32(16, width, Endian.big);
  data.setUint32(20, height, Endian.big);
  bytes[24] = 8; // bit depth
  bytes[25] = 6; // RGBA
  return bytes;
}

void main() {
  late Directory tempDir;
  late Directory dataHome;
  late Directory dataDir;
  late Directory cacheHome;
  late WidgetCatalogRepository repo;

  setUp(() {
    tempDir = Directory.systemTemp.createTempSync('denial_widget_cat_test_');
    dataHome = Directory(p.join(tempDir.path, 'data_home'))..createSync();
    dataDir = Directory(p.join(tempDir.path, 'sys_share'))..createSync();
    cacheHome = Directory(p.join(tempDir.path, 'cache_home'))..createSync();
    repo = WidgetCatalogRepository(
      dataHome: dataHome.path,
      dataDirs: <String>[dataDir.path],
      cacheHome: cacheHome.path,
    );
  });

  tearDown(() {
    if (tempDir.existsSync()) {
      tempDir.deleteSync(recursive: true);
    }
  });

  test('validates provider ids and preview keys strictly', () {
    expect(isValidWidgetProviderId('droidloom'), isTrue);
    expect(isValidWidgetProviderId('org.denial.clock_1-2'), isTrue);
    expect(isValidWidgetProviderId(''), isFalse);
    expect(isValidWidgetProviderId('.'), isFalse);
    expect(isValidWidgetProviderId('..'), isFalse);
    expect(isValidWidgetProviderId('../escape'), isFalse);
    expect(isValidWidgetProviderId('UPPER'), isFalse);

    expect(isValidWidgetPreviewKey('abc123_-'), isTrue);
    expect(isValidWidgetPreviewKey(''), isFalse);
    expect(isValidWidgetPreviewKey('bad/key'), isFalse);
    expect(isValidWidgetPreviewKey('BadKey'), isFalse);
  });

  test(
    'reads launch policy only from trusted XDG_DATA_DIRS, never XDG_DATA_HOME',
    () {
      // Untrusted user-writable provider.json tries to inject a launch unit.
      final userProviderDir = Directory(
        p.join(dataHome.path, 'denial', 'widget-providers', 'untrusted'),
      )..createSync(recursive: true);
      File(p.join(userProviderDir.path, 'provider.json')).writeAsStringSync(
        jsonEncode(<String, Object?>{
          'version': 1,
          'provider': 'untrusted',
          'launch': <String, Object?>{'systemd_user_unit': 'evil.service'},
        }),
      );
      File(p.join(userProviderDir.path, 'manifest.json')).writeAsStringSync(
        jsonEncode(<String, Object?>{
          'version': 1,
          'provider': 'untrusted',
          'generation': 1,
          'widgets': <Object?>[
            <String, Object?>{
              'kind': 'w1',
              'app_id': 'app.one',
              'app_name': 'App One',
              'label': 'Widget One',
            },
          ],
        }),
      );

      // Trusted system provider.json grants a structured launch unit.
      final sysProviderDir = Directory(
        p.join(dataDir.path, 'denial', 'widget-providers', 'droidloom'),
      )..createSync(recursive: true);
      File(p.join(sysProviderDir.path, 'provider.json')).writeAsStringSync(
        jsonEncode(<String, Object?>{
          'version': 1,
          'provider': 'droidloom',
          'exec': <String>['/usr/bin/droidloom-wayland'],
          'launch': <String, Object?>{'systemd_user_unit': 'droidloom.service'},
        }),
      );

      final snapshot = repo.loadCatalog();
      final untrusted = snapshot.providerFor('untrusted');
      expect(untrusted, isNotNull);
      expect(untrusted!.launch, isNull);
      expect(untrusted.widgets, hasLength(1));

      final droidloom = snapshot.providerFor('droidloom');
      expect(droidloom, isNotNull);
      expect(
        droidloom!.launch,
        const DenialWidgetLaunchSpec.systemdUserUnit('droidloom.service'),
      );
      expect(droidloom.widgets, isEmpty);
    },
  );

  test('parses manifest entries, ignores unknown fields, and prefers user manifest over system', () {
    final sysDir = Directory(
      p.join(dataDir.path, 'denial', 'widget-providers', 'droidloom'),
    )..createSync(recursive: true);
    File(p.join(sysDir.path, 'manifest.json')).writeAsStringSync(
      jsonEncode(<String, Object?>{
        'version': 1,
        'provider': 'droidloom',
        'generation': 1,
        'widgets': <Object?>[
          <String, Object?>{
            'kind': 'com.example/.Old',
            'app_id': 'com.example',
            'app_name': 'Old',
            'label': 'Old',
          },
        ],
      }),
    );

    final userDir = Directory(
      p.join(dataHome.path, 'denial', 'widget-providers', 'droidloom'),
    )..createSync(recursive: true);
    final iconDir = Directory(p.join(userDir.path, 'icons'))..createSync();
    final iconFile = File(p.join(iconDir.path, 'clock.png'))
      ..writeAsBytesSync(_fakePngBytes(width: 96, height: 96));

    File(p.join(userDir.path, 'manifest.json')).writeAsStringSync(
      jsonEncode(<String, Object?>{
        'version': 1,
        'provider': 'droidloom',
        'generation': 7,
        'future_top_level_field': 'ignored',
        'widgets': <Object?>[
          <String, Object?>{
            'kind': 'com.example/.ClockWidget',
            'app_id': 'com.example',
            'app_name': 'Clock',
            'label': 'Analog Clock',
            'description': 'Shows time',
            'icon_path': 'icons/clock.png',
            'in_picker': true,
            'default_width': 240,
            'default_height': 180,
            'min_width': 120,
            'min_height': 120,
            'max_width': 480,
            'max_height': 360,
            'target_cols': 2,
            'target_rows': 2,
            'resize_axes': 3,
            'needs_setup': true,
            'reconfigurable': true,
            'preview_key': 'clock_v1',
            'unknown_nested': <String, Object?>{'a': 1},
          },
        ],
      }),
    );

    final snapshot = repo.loadCatalog();
    final provider = snapshot.providerFor('droidloom')!;
    expect(provider.generation, 7);
    expect(provider.widgets, hasLength(1));
    final entry = provider.widgets.single;
    expect(entry.kind, 'com.example/.ClockWidget');
    expect(entry.iconPath, iconFile.path);
    expect(entry.targetCols, 2);
    expect(entry.targetRows, 2);
    expect(entry.resizableHorizontal, isTrue);
    expect(entry.resizableVertical, isTrue);
    expect(entry.needsSetup, isTrue);
    expect(entry.reconfigurable, isTrue);
    expect(entry.previewKey, 'clock_v1');
  });

  test(
    'rejects unsafe PNG files (symlinks, traversal, non-PNG, >4 MiB, >2048 px)',
    () {
      final root = Directory(p.join(tempDir.path, 'png_root'))..createSync();
      final outside = File(p.join(tempDir.path, 'outside.png'))
        ..writeAsBytesSync(_fakePngBytes(width: 64, height: 64));

      final valid = File(p.join(root.path, 'ok.png'))
        ..writeAsBytesSync(_fakePngBytes(width: 512, height: 256));
      expect(isSafeWidgetPngFile(valid.path, allowedRoot: root.path), isTrue);

      final symlink = Link(p.join(root.path, 'sym.png'))
        ..createSync(outside.path);
      expect(
        isSafeWidgetPngFile(symlink.path, allowedRoot: root.path),
        isFalse,
      );

      final escapedPath = p.join(root.path, '..', 'outside.png');
      expect(isSafeWidgetPngFile(escapedPath, allowedRoot: root.path), isFalse);

      final notPng = File(p.join(root.path, 'bad.png'))
        ..writeAsStringSync('not a png file at all');
      expect(isSafeWidgetPngFile(notPng.path, allowedRoot: root.path), isFalse);

      final tooWide = File(p.join(root.path, 'huge_dim.png'))
        ..writeAsBytesSync(_fakePngBytes(width: 2049, height: 64));
      expect(
        isSafeWidgetPngFile(tooWide.path, allowedRoot: root.path),
        isFalse,
      );

      final tooLarge = File(p.join(root.path, 'too_big.png'));
      final bigBytes = Uint8List(widgetCatalogMaxPngBytes + 1);
      bigBytes.setRange(0, 33, _fakePngBytes(width: 64, height: 64));
      tooLarge.writeAsBytesSync(bigBytes);
      expect(
        isSafeWidgetPngFile(tooLarge.path, allowedRoot: root.path),
        isFalse,
      );
    },
  );

  test('validates cached preview path containment and rejects traversal', () {
    final previewDir = Directory(
      p.join(cacheHome.path, 'denial', 'widget-previews', 'droidloom'),
    )..createSync(recursive: true);
    final goodPreview = File(p.join(previewDir.path, 'clock_v1-220x128.png'))
      ..writeAsBytesSync(_fakePngBytes(width: 220, height: 128));

    const entry = WidgetCatalogEntry(
      providerId: 'droidloom',
      kind: 'com.example/.Clock',
      appId: 'com.example',
      appName: 'Clock',
      label: 'Clock',
      description: '',
      defaultWidth: 200,
      defaultHeight: 120,
      minWidth: 100,
      minHeight: 100,
      maxWidth: 400,
      maxHeight: 400,
      targetCols: 2,
      targetRows: 1,
      resizeAxes: 3,
      needsSetup: false,
      reconfigurable: false,
      previewKey: 'clock_v1',
    );
    expect(
      repo.existingPreviewPathFor(entry, 220, 128),
      goodPreview.resolveSymbolicLinksSync(),
    );
    expect(repo.existingPreviewPathFor(entry, 300, 128), isNull);

    const badKeyEntry = WidgetCatalogEntry(
      providerId: 'droidloom',
      kind: 'com.example/.Bad',
      appId: 'com.example',
      appName: 'Bad',
      label: 'Bad',
      description: '',
      defaultWidth: 200,
      defaultHeight: 120,
      minWidth: 100,
      minHeight: 100,
      maxWidth: 400,
      maxHeight: 400,
      targetCols: 2,
      targetRows: 1,
      resizeAxes: 0,
      needsSetup: false,
      reconfigurable: false,
      previewKey: '../escape',
    );
    expect(repo.existingPreviewPathFor(badKeyEntry, 220, 128), isNull);
  });

  test('fingerprint detects manifest changes cleanly', () {
    final before = repo.computeFingerprint();
    final userDir = Directory(
      p.join(dataHome.path, 'denial', 'widget-providers', 'droidloom'),
    )..createSync(recursive: true);
    File(p.join(userDir.path, 'manifest.json')).writeAsStringSync(
      jsonEncode(<String, Object?>{
        'version': 1,
        'provider': 'droidloom',
        'generation': 1,
        'widgets': const <Object?>[],
      }),
    );
    final after = repo.computeFingerprint();
    expect(after, isNot(before));
  });
}
