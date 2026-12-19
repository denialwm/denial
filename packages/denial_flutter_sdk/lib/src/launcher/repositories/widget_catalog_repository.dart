import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:dbus/dbus.dart';
import 'package:path/path.dart' as p;

import '../../models/widget_catalog.dart';

const int widgetCatalogMaxManifestBytes = 1024 * 1024;
const int widgetCatalogMaxProviderPolicyBytes = 64 * 1024;
const int widgetCatalogMaxPngBytes = 4 * 1024 * 1024;
const int widgetCatalogMaxPngDimension = 2048;

final RegExp _providerIdPattern = RegExp(r'^[a-z0-9._-]{1,128}$');
final RegExp _previewKeyPattern = RegExp(r'^[a-z0-9_-]{1,64}$');
final RegExp _systemdUnitPattern = RegExp(r'^[a-zA-Z0-9_.@-]+\.service$');
final RegExp _dbusNamePattern = RegExp(
  r'^[a-zA-Z_][a-zA-Z0-9_-]*(\.[a-zA-Z_][a-zA-Z0-9_-]*)+$',
);

/// Validates a widget provider id per `docs/protocol/widget-v1.md`.
bool isValidWidgetProviderId(String id) =>
    id != '.' && id != '..' && _providerIdPattern.hasMatch(id);

/// Validates a preview cache key per `docs/protocol/widget-v1.md`.
bool isValidWidgetPreviewKey(String key) => _previewKeyPattern.hasMatch(key);

/// Validates that [path] is a regular (non-symlink) PNG file within 4 MiB and
/// 2048x2048 pixels, optionally confined inside [allowedRoot].
bool isSafeWidgetPngFile(String path, {String? allowedRoot}) {
  if (path.isEmpty) return false;
  if (FileSystemEntity.typeSync(path, followLinks: false) !=
      FileSystemEntityType.file) {
    return false;
  }
  final file = File(path);
  try {
    final resolved = file.resolveSymbolicLinksSync();
    if (allowedRoot != null) {
      final canonicalRoot = Directory(allowedRoot).resolveSymbolicLinksSync();
      if (!p.isWithin(canonicalRoot, resolved)) {
        return false;
      }
    }
    final stat = file.statSync();
    if (stat.type != FileSystemEntityType.file ||
        stat.size < 24 ||
        stat.size > widgetCatalogMaxPngBytes) {
      return false;
    }
    final raf = file.openSync();
    try {
      final header = raf.readSync(24);
      return _isValidPngHeader(header);
    } finally {
      raf.closeSync();
    }
  } on Object {
    return false;
  }
}

bool _isValidPngHeader(Uint8List header) {
  if (header.length < 24) return false;
  // PNG magic + IHDR chunk tag.
  const magic = <int>[137, 80, 78, 71, 13, 10, 26, 10];
  for (var i = 0; i < magic.length; i += 1) {
    if (header[i] != magic[i]) return false;
  }
  if (header[12] != 0x49 || // 'I'
      header[13] != 0x48 || // 'H'
      header[14] != 0x44 || // 'D'
      header[15] != 0x52) {
    return false;
  }
  final data = ByteData.sublistView(header);
  final width = data.getUint32(16, Endian.big);
  final height = data.getUint32(20, Endian.big);
  return width > 0 &&
      height > 0 &&
      width <= widgetCatalogMaxPngDimension &&
      height <= widgetCatalogMaxPngDimension;
}

class WidgetCatalogSnapshot {
  const WidgetCatalogSnapshot({
    required this.providers,
    required this.fingerprint,
  });

  final List<WidgetProviderDescriptor> providers;
  final String fingerprint;

  WidgetCatalogEntry? entryFor(String providerId, String kind) {
    for (final provider in providers) {
      if (provider.providerId != providerId) continue;
      for (final widget in provider.widgets) {
        if (widget.kind == kind) return widget;
      }
    }
    return null;
  }

  WidgetProviderDescriptor? providerFor(String providerId) {
    for (final provider in providers) {
      if (provider.providerId == providerId) return provider;
    }
    return null;
  }
}

class WidgetCatalogRepository {
  const WidgetCatalogRepository({
    required this.dataHome,
    required this.dataDirs,
    required this.cacheHome,
  });

  final String dataHome;
  final List<String> dataDirs;
  final String cacheHome;

  String get previewCacheRoot => p.join(cacheHome, 'denial', 'widget-previews');

  /// Returns a deterministic cached preview PNG path for [entry] at
  /// [width] x [height] logical px, or null if [entry.previewKey] is invalid.
  String? previewPathFor(WidgetCatalogEntry entry, int width, int height) {
    if (!isValidWidgetProviderId(entry.providerId) ||
        !isValidWidgetPreviewKey(entry.previewKey) ||
        width <= 0 ||
        height <= 0 ||
        width > widgetCatalogMaxPngDimension ||
        height > widgetCatalogMaxPngDimension) {
      return null;
    }
    return p.join(
      previewCacheRoot,
      entry.providerId,
      '${entry.previewKey}-${width}x$height.png',
    );
  }

  /// Returns the validated on-disk cached preview PNG path if it exists and
  /// passes regular-file, symlink-confinement, size, and PNG header checks.
  String? existingPreviewPathFor(
    WidgetCatalogEntry entry,
    int width,
    int height,
  ) {
    final candidate = previewPathFor(entry, width, height);
    if (candidate == null) return null;
    final providerCacheDir = p.join(previewCacheRoot, entry.providerId);
    return isSafeWidgetPngFile(candidate, allowedRoot: providerCacheDir)
        ? candidate
        : null;
  }

  /// Computes a cheap mtime/size fingerprint across provider directories and
  /// manifests so picker re-opens avoid redundant JSON parsing when nothing
  /// changed on disk.
  String computeFingerprint() {
    final roots = _providerRoots();
    final parts = <String>[];
    for (final root in roots) {
      final dir = Directory(root);
      if (!dir.existsSync()) continue;
      try {
        final dirStat = dir.statSync();
        parts.add(
          '$root:${dirStat.modified.microsecondsSinceEpoch}:${dirStat.size}',
        );
        final children = dir.listSync(followLinks: false);
        children.sort((a, b) => a.path.compareTo(b.path));
        for (final entity in children) {
          if (entity is! Directory) continue;
          final providerId = p.basename(entity.path);
          if (!isValidWidgetProviderId(providerId)) continue;
          for (final fileName in const <String>[
            'provider.json',
            'manifest.json',
          ]) {
            final filePath = p.join(entity.path, fileName);
            if (FileSystemEntity.typeSync(filePath, followLinks: false) ==
                FileSystemEntityType.file) {
              final st = File(filePath).statSync();
              parts.add(
                '$filePath:${st.modified.microsecondsSinceEpoch}:${st.size}',
              );
            }
          }
        }
      } on Object {
        // Ignore unreadable roots.
      }
    }
    return parts.join('|');
  }

  WidgetCatalogSnapshot loadCatalog() {
    final fingerprint = computeFingerprint();
    // 1. Read system provider.json launch targets ONLY from $XDG_DATA_DIRS.
    final launchByProvider = <String, DenialWidgetLaunchSpec>{};
    for (final dataDir in dataDirs) {
      final providersRoot = p.join(dataDir, 'denial', 'widget-providers');
      final dir = Directory(providersRoot);
      if (!dir.existsSync()) continue;
      for (final entity in _safeListDirectories(dir)) {
        final providerId = p.basename(entity.path);
        if (!isValidWidgetProviderId(providerId) ||
            launchByProvider.containsKey(providerId)) {
          continue;
        }
        final launch = _readSystemProviderLaunch(
          p.join(entity.path, 'provider.json'),
          providerId,
        );
        if (launch != null) {
          launchByProvider[providerId] = launch;
        }
      }
    }

    // 2. Read manifests from $XDG_DATA_HOME first (highest precedence), then
    // $XDG_DATA_DIRS.
    final providersById = <String, WidgetProviderDescriptor>{};
    for (final providersRoot in _providerRoots()) {
      final dir = Directory(providersRoot);
      if (!dir.existsSync()) continue;
      for (final entity in _safeListDirectories(dir)) {
        final providerId = p.basename(entity.path);
        if (!isValidWidgetProviderId(providerId) ||
            providersById.containsKey(providerId)) {
          continue;
        }
        final manifest = _readManifest(
          entity.path,
          providerId,
          launchByProvider[providerId],
        );
        if (manifest != null) {
          providersById[providerId] = manifest;
        }
      }
    }

    // Also surface system providers that declare a launch target even before
    // they have ever written a user manifest.
    for (final MapEntry(:key, :value) in launchByProvider.entries) {
      providersById.putIfAbsent(
        key,
        () => WidgetProviderDescriptor(
          providerId: key,
          generation: 0,
          launch: value,
          widgets: const <WidgetCatalogEntry>[],
        ),
      );
    }

    final sorted = providersById.values.toList(growable: false)
      ..sort((a, b) => a.providerId.compareTo(b.providerId));
    return WidgetCatalogSnapshot(
      providers: List<WidgetProviderDescriptor>.unmodifiable(sorted),
      fingerprint: fingerprint,
    );
  }

  /// Explicitly starts a stopped widget provider using its trusted system
  /// `provider.json` launch target. Never called automatically.
  Future<bool> launchProvider(DenialWidgetLaunchSpec launch) async {
    final client = DBusClient.session();
    try {
      if (launch.systemdUserUnit case final unit?) {
        if (!_systemdUnitPattern.hasMatch(unit)) return false;
        final manager = DBusRemoteObject(
          client,
          name: 'org.freedesktop.systemd1',
          path: DBusObjectPath('/org/freedesktop/systemd1'),
        );
        await manager.callMethod(
          'org.freedesktop.systemd1.Manager',
          'StartUnit',
          [DBusString(unit), const DBusString('replace')],
        );
        return true;
      }
      if (launch.dbusName case final name?) {
        if (!_dbusNamePattern.hasMatch(name)) return false;
        final dbus = DBusRemoteObject(
          client,
          name: 'org.freedesktop.DBus',
          path: DBusObjectPath('/org/freedesktop/DBus'),
        );
        await dbus.callMethod('org.freedesktop.DBus', 'StartServiceByName', [
          DBusString(name),
          const DBusUint32(0),
        ]);
        return true;
      }
      return false;
    } on Object {
      return false;
    } finally {
      await client.close();
    }
  }

  List<String> _providerRoots() {
    final seen = <String>{};
    final roots = <String>[];
    for (final candidate in <String>[
      p.join(dataHome, 'denial', 'widget-providers'),
      for (final dataDir in dataDirs)
        p.join(dataDir, 'denial', 'widget-providers'),
    ]) {
      if (candidate.isNotEmpty && seen.add(candidate)) {
        roots.add(candidate);
      }
    }
    return roots;
  }

  static List<Directory> _safeListDirectories(Directory root) {
    try {
      final dirs = <Directory>[];
      for (final entity in root.listSync(followLinks: false)) {
        if (entity is Directory) {
          dirs.add(entity);
        }
      }
      dirs.sort((a, b) => a.path.compareTo(b.path));
      return dirs;
    } on Object {
      return const <Directory>[];
    }
  }

  static DenialWidgetLaunchSpec? _readSystemProviderLaunch(
    String path,
    String providerId,
  ) {
    final decoded = _readJsonObject(
      path,
      maxBytes: widgetCatalogMaxProviderPolicyBytes,
    );
    if (decoded == null) return null;
    if (decoded['version'] != 1) return null;
    final declared = decoded['provider'];
    if (declared is String && declared != providerId) return null;
    final launch = decoded['launch'];
    if (launch is! Map) return null;
    final unit = launch['systemd_user_unit'];
    if (unit is String && _systemdUnitPattern.hasMatch(unit)) {
      return DenialWidgetLaunchSpec.systemdUserUnit(unit);
    }
    final dbusName = launch['dbus_name'];
    if (dbusName is String && _dbusNamePattern.hasMatch(dbusName)) {
      return DenialWidgetLaunchSpec.dbus(dbusName);
    }
    return null;
  }

  static WidgetProviderDescriptor? _readManifest(
    String providerDir,
    String providerId,
    DenialWidgetLaunchSpec? launch,
  ) {
    final decoded = _readJsonObject(
      p.join(providerDir, 'manifest.json'),
      maxBytes: widgetCatalogMaxManifestBytes,
    );
    if (decoded == null) return null;
    if (decoded['version'] != 1) return null;
    if (decoded['provider'] != providerId) return null;
    final generation = decoded['generation'] is int
        ? decoded['generation'] as int
        : 0;
    final rawWidgets = decoded['widgets'];
    if (rawWidgets is! List) return null;

    final entries = <WidgetCatalogEntry>[];
    final seenKinds = <String>{};
    for (final raw in rawWidgets) {
      if (raw is! Map) continue;
      final kind = raw['kind'];
      if (kind is! String ||
          kind.isEmpty ||
          kind.length > 256 ||
          kind.contains('\x00') ||
          !seenKinds.add(kind)) {
        continue;
      }
      final label = raw['label'];
      if (label is! String || label.isEmpty) continue;
      final appId = raw['app_id'] is String ? raw['app_id'] as String : '';
      final appName =
          raw['app_name'] is String && (raw['app_name'] as String).isNotEmpty
          ? raw['app_name'] as String
          : providerId;
      final description = raw['description'] is String
          ? raw['description'] as String
          : '';
      final iconPath = _resolveIconPath(providerDir, raw['icon_path']);
      final iconName =
          raw['icon_name'] is String && (raw['icon_name'] as String).isNotEmpty
          ? raw['icon_name'] as String
          : null;
      final inPicker = raw['in_picker'] is bool
          ? raw['in_picker'] as bool
          : true;
      final defaultWidth = _positiveInt(raw['default_width'], fallback: 240);
      final defaultHeight = _positiveInt(raw['default_height'], fallback: 120);
      final minWidth = _positiveInt(raw['min_width'], fallback: defaultWidth);
      final minHeight = _positiveInt(
        raw['min_height'],
        fallback: defaultHeight,
      );
      final maxWidth = _nonNegativeInt(raw['max_width']);
      final maxHeight = _nonNegativeInt(raw['max_height']);
      final targetCols = _nonNegativeInt(raw['target_cols']);
      final targetRows = _nonNegativeInt(raw['target_rows']);
      final resizeAxes = raw['resize_axes'] is int
          ? (raw['resize_axes'] as int) & 0x3
          : 0;
      final needsSetup = raw['needs_setup'] == true;
      final reconfigurable = raw['reconfigurable'] == true;
      final rawPreviewKey = raw['preview_key'];
      final previewKey =
          rawPreviewKey is String && isValidWidgetPreviewKey(rawPreviewKey)
          ? rawPreviewKey
          : '';
      entries.add(
        WidgetCatalogEntry(
          providerId: providerId,
          kind: kind,
          appId: appId,
          appName: appName,
          label: label,
          description: description,
          iconPath: iconPath,
          iconName: iconName,
          inPicker: inPicker,
          defaultWidth: defaultWidth,
          defaultHeight: defaultHeight,
          minWidth: minWidth,
          minHeight: minHeight,
          maxWidth: maxWidth,
          maxHeight: maxHeight,
          targetCols: targetCols,
          targetRows: targetRows,
          resizeAxes: resizeAxes,
          needsSetup: needsSetup,
          reconfigurable: reconfigurable,
          previewKey: previewKey,
        ),
      );
    }

    return WidgetProviderDescriptor(
      providerId: providerId,
      generation: generation,
      launch: launch,
      widgets: List<WidgetCatalogEntry>.unmodifiable(entries),
    );
  }

  static String? _resolveIconPath(String providerDir, Object? rawIconPath) {
    if (rawIconPath is! String || rawIconPath.isEmpty) return null;
    if (rawIconPath.startsWith('/') ||
        rawIconPath.contains('\x00') ||
        !rawIconPath.toLowerCase().endsWith('.png')) {
      return null;
    }
    final segments = p.split(rawIconPath);
    if (segments.any((segment) => segment == '..' || segment == '.')) {
      return null;
    }
    final candidate = p.join(providerDir, rawIconPath);
    return isSafeWidgetPngFile(candidate, allowedRoot: providerDir)
        ? candidate
        : null;
  }

  static Map<String, Object?>? _readJsonObject(
    String path, {
    required int maxBytes,
  }) {
    if (FileSystemEntity.typeSync(path, followLinks: false) !=
        FileSystemEntityType.file) {
      return null;
    }
    final file = File(path);
    try {
      final stat = file.statSync();
      if (stat.type != FileSystemEntityType.file ||
          stat.size <= 0 ||
          stat.size > maxBytes) {
        return null;
      }
      final decoded = jsonDecode(file.readAsStringSync());
      return decoded is Map<String, Object?> ? decoded : null;
    } on Object {
      return null;
    }
  }

  static int _positiveInt(Object? value, {required int fallback}) {
    if (value is int && value > 0 && value <= 16384) return value;
    return fallback;
  }

  static int _nonNegativeInt(Object? value) {
    if (value is int && value >= 0 && value <= 16384) return value;
    return 0;
  }
}
