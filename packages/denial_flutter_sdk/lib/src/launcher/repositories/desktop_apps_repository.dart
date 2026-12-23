import 'dart:async';
import 'dart:io';

import 'package:path/path.dart' as p;

import '../runtime_paths.dart';
import '../models/desktop_app.dart';

class DesktopAppsRepository {
  const DesktopAppsRepository({required this._paths});

  final RuntimePaths _paths;

  /// Watches the XDG application directories for desktop-entry changes.
  ///
  /// Filesystem watching is best effort. A directory which does not exist yet
  /// is watched for through its nearest existing ancestor; one which cannot
  /// be watched is skipped, while the launcher's slower polling path remains
  /// available as a fallback.
  Future<DesktopAppsWatcher> watchApplications({
    required void Function() onChanged,
  }) async {
    final subscriptions = <StreamSubscription<FileSystemEvent>>[];
    final watcher = DesktopAppsWatcher._(subscriptions);
    // Directories that may appear later, as ~/.local/share/applications does
    // when Droidloom first exports its apps, by their nearest existing
    // ancestor.
    final missing = <String, List<String>>{};
    for (final directory in _paths.desktopApplicationDirs()) {
      try {
        if (!await directory.exists()) {
          final ancestor = await _nearestExistingAncestor(directory.path);
          if (ancestor == null) {
            watcher._complete = false;
          } else {
            missing.putIfAbsent(ancestor, () => []).add(directory.path);
          }
          continue;
        }
        subscriptions.add(
          directory.watch().listen(
            (event) {
              if (_isDesktopApplicationEvent(event)) {
                onChanged();
              }
            },
            onError: (_) {
              // A periodic rescan remains active if a mount or directory stops
              // supporting filesystem notifications during the session.
              watcher._complete = false;
            },
          ),
        );
      } on Object {
        // Some system and sandboxed application directories may be
        // inaccessible. Discovery still covers every readable directory.
        watcher._complete = false;
      }
    }
    for (final MapEntry(key: ancestor, value: directories) in missing.entries) {
      try {
        subscriptions.add(
          Directory(ancestor)
              .watch(events: FileSystemEvent.create | FileSystemEvent.move)
              .listen(
                (event) {
                  final created = event is FileSystemMoveEvent
                      ? event.destination ?? event.path
                      : event.path;
                  if (directories.any(
                    (dir) => p.equals(created, dir) || p.isWithin(created, dir),
                  )) {
                    // Nothing watches inside the new directory; the
                    // launcher's rescans cover it from now on.
                    watcher._complete = false;
                    onChanged();
                  }
                },
                onError: (_) {
                  watcher._complete = false;
                },
              ),
        );
      } on Object {
        watcher._complete = false;
      }
    }
    return watcher;
  }

  Future<List<DesktopApp>> loadApplications() async {
    final filesById = <String, File>{};
    for (final dir in _paths.desktopApplicationDirs()) {
      try {
        if (!await dir.exists()) {
          continue;
        }

        await for (final entity in dir.list(
          recursive: true,
          followLinks: false,
        )) {
          if (!entity.path.endsWith('.desktop')) {
            continue;
          }
          // Directory listings already identify regular files. Only symlinks
          // need another filesystem lookup to resolve their target type.
          if (entity is! File &&
              (entity is! Link ||
                  await FileSystemEntity.type(entity.path) !=
                      FileSystemEntityType.file)) {
            continue;
          }

          final relative = p.relative(entity.path, from: dir.path);
          final desktopFileId = p.split(relative).join('-');
          filesById.putIfAbsent(desktopFileId, () => File(entity.path));
        }
      } on FileSystemException {
        // Keep entries already discovered if a directory disappears or an
        // inaccessible subtree interrupts enumeration, then try the next root.
      }
    }

    final iconCache = <String, String?>{};
    final iconSearchPlan = _IconSearchPlan(_paths);
    final apps = <DesktopApp>[];
    for (final entry in filesById.entries) {
      try {
        final app = await _parseDesktopFile(
          entry.key,
          entry.value,
          iconCache,
          iconSearchPlan,
        );
        if (app != null) {
          apps.add(app);
        }
      } on FileSystemException {
        // Package installation/removal can race with the directory scan.
      } on FormatException {
        // One desktop entry with invalid text must not hide the other apps.
      }
    }

    apps.sort((a, b) {
      final byName = a.name.toLowerCase().compareTo(b.name.toLowerCase());
      if (byName != 0) {
        return byName;
      }
      return a.id.compareTo(b.id);
    });
    return apps;
  }

  /// The application a desktop file ID names, such as a notification's
  /// `desktop-entry` hint; the `.desktop` suffix is optional.
  Future<DesktopApp?> loadApplication(String desktopEntry) async {
    final entry = desktopEntry.trim();
    if (entry.isEmpty ||
        entry.contains('/') ||
        entry.contains(r'\') ||
        entry == '.' ||
        entry == '..') {
      return null;
    }
    final id = entry.endsWith('.desktop') ? entry : '$entry.desktop';
    for (final directory in _paths.desktopApplicationDirs()) {
      final file = File(p.join(directory.path, id));
      try {
        if (await file.exists()) {
          return await _parseDesktopFile(
            id,
            file,
            <String, String?>{},
            _IconSearchPlan(_paths),
          );
        }
      } on FileSystemException {
        // A directory that disappears does not hide the next one.
      } on FormatException {
        return null;
      }
    }
    return null;
  }

  Future<DesktopApp?> _parseDesktopFile(
    String id,
    File file,
    Map<String, String?> iconCache,
    _IconSearchPlan iconSearchPlan,
  ) async {
    final lines = await file.readAsLines();
    final fields = _parseDesktopEntryLines(lines);

    if ((fields['Type'] ?? 'Application') != 'Application') {
      return null;
    }
    if (_desktopBool(fields['Hidden']) || _desktopBool(fields['NoDisplay'])) {
      return null;
    }
    if (_desktopBool(fields['Terminal'])) {
      return null;
    }
    if (!_matchesCurrentDesktop(fields)) {
      return null;
    }

    final tryExec = fields['TryExec'];
    if (tryExec != null && tryExec.isNotEmpty && !_binaryAvailable(tryExec)) {
      return null;
    }

    final name = _localizedDesktopValue(fields, 'Name');
    final exec = fields['Exec'];
    if (name == null || name.trim().isEmpty || exec == null || exec.isEmpty) {
      return null;
    }

    final icon = fields['Icon']?.trim();
    final iconPath = icon == null || icon.isEmpty
        ? null
        : iconCache.putIfAbsent(
            icon,
            () => _resolveIconPath(icon, plan: iconSearchPlan),
          );
    final categories = (fields['Categories'] ?? '')
        .split(';')
        .map((category) => category.trim())
        .where((category) => category.isNotEmpty)
        .toList(growable: false);
    final keywords = _desktopStringList(
      _localizedDesktopValue(fields, 'Keywords'),
    );
    final description = [
      for (final key in const ['GenericName', 'Comment'])
        if (_localizedDesktopValue(fields, key)?.trim() case final text?
            when text.isNotEmpty)
          _unescapeDesktopValue(text),
    ].join('\n');

    return DesktopApp(
      id: id,
      name: _unescapeDesktopValue(name.trim()),
      exec: exec,
      desktopPath: file.path,
      categories: categories,
      keywords: keywords,
      description: description.isEmpty ? null : description,
      icon: icon,
      iconPath: iconPath,
      startupWmClass: fields['StartupWMClass']?.trim(),
      actions: _desktopActions(
        lines,
        _desktopStringList(fields['Actions']),
        (icon) => iconCache.putIfAbsent(
          icon,
          () => _resolveIconPath(icon, plan: iconSearchPlan),
        ),
      ),
    );
  }

  /// The `[Desktop Action id]` groups [ids] name, in their order. An action
  /// without a name or a command is left out: it has nothing to show or run.
  List<DesktopAppAction> _desktopActions(
    List<String> lines,
    List<String> ids,
    String? Function(String icon) resolveIcon,
  ) {
    if (ids.isEmpty) {
      return const <DesktopAppAction>[];
    }
    final groups = _parseDesktopActionGroups(lines, ids.toSet());
    final actions = <DesktopAppAction>[];
    final seen = <String>{};
    for (final id in ids) {
      final fields = groups[id];
      if (fields == null || !seen.add(id)) {
        continue;
      }
      final name = _localizedDesktopValue(fields, 'Name')?.trim();
      final exec = fields['Exec']?.trim();
      if (name == null || name.isEmpty || exec == null || exec.isEmpty) {
        continue;
      }
      final icon = fields['Icon']?.trim();
      actions.add(
        DesktopAppAction(
          id: id,
          name: _unescapeDesktopValue(name),
          exec: exec,
          icon: icon == null || icon.isEmpty ? null : icon,
          iconPath: icon == null || icon.isEmpty ? null : resolveIcon(icon),
        ),
      );
    }
    return List<DesktopAppAction>.unmodifiable(actions);
  }

  String? _localizedDesktopValue(Map<String, String> fields, String key) {
    final locale = _paths.environment['LANG'] ?? '';
    final localeBase = locale.split('.').first;
    final language = localeBase.split('_').first;
    return fields['$key[$localeBase]'] ??
        fields['$key[$language]'] ??
        fields[key];
  }

  bool _matchesCurrentDesktop(Map<String, String> fields) {
    final current = (_paths.environment['XDG_CURRENT_DESKTOP'] ?? 'Denial')
        .split(':')
        .where((item) => item.isNotEmpty)
        .toSet();
    if (current.isEmpty) {
      current.add('Denial');
    }

    final onlyShowIn = _desktopList(fields['OnlyShowIn']);
    if (onlyShowIn.isNotEmpty && onlyShowIn.intersection(current).isEmpty) {
      return false;
    }

    final notShowIn = _desktopList(fields['NotShowIn']);
    if (notShowIn.intersection(current).isNotEmpty) {
      return false;
    }

    return true;
  }

  bool _binaryAvailable(String command) {
    final trimmed = command.trim();
    if (trimmed.isEmpty) {
      return false;
    }
    if (p.isAbsolute(trimmed)) {
      return File(trimmed).existsSync();
    }

    final path =
        _paths.environment['PATH'] ??
        '/usr/local/sbin:/usr/local/bin:/usr/bin:/bin';
    for (final dir in path.split(':')) {
      if (dir.isEmpty) {
        continue;
      }
      if (File(p.join(dir, trimmed)).existsSync()) {
        return true;
      }
    }
    return false;
  }

  /// Resolves a freedesktop icon name, absolute image path, or file URI.
  ///
  /// Callers displaying external events should run this filesystem search off
  /// the UI isolate and cache its result.
  String? resolveIconPath(String icon) {
    return _resolveIconPath(icon, plan: _IconSearchPlan(_paths));
  }

  String? _resolveIconPath(String icon, {required _IconSearchPlan plan}) {
    final requested = icon.trim();
    final directPath = _localIconPath(requested);
    if (directPath != null) {
      return _isSafeIconFile(directPath) ? directPath : null;
    }
    final uri = Uri.tryParse(requested);
    if (uri != null && uri.hasScheme) {
      return null;
    }

    final name = _stripSupportedExtension(requested);
    if (name.isEmpty || name.contains('/') || name.contains(r'\')) {
      return null;
    }

    for (final root in plan.roots) {
      final pixmapsPath = root.pixmapsPath;
      if (pixmapsPath != null) {
        final pixmap = _findSafeIconInDirectory(pixmapsPath, name);
        if (pixmap != null) {
          return pixmap;
        }
      }

      for (final theme in root.themes) {
        for (final directory in theme.existingDirectories) {
          final path = _findSafeIconInDirectory(directory, name);
          if (path != null) {
            return path;
          }
        }
      }
    }

    return null;
  }

  String? resolveTrayIcon({
    required String iconName,
    required String iconThemePath,
  }) {
    final requested = iconName.trim();
    if (requested.isEmpty) {
      return null;
    }
    final name = _stripSupportedExtension(requested);
    for (final root in RuntimePaths.uniquePaths(iconThemePath.split(':'))) {
      if (!p.isAbsolute(root) || !Directory(root).existsSync()) {
        continue;
      }
      final direct = _findSafeIconInDirectory(root, name);
      if (direct != null) {
        return direct;
      }
      for (final size in _trayIconSizes) {
        final sizeDir = p.join(root, size);
        if (!Directory(sizeDir).existsSync()) {
          continue;
        }
        for (final context in _trayIconContexts) {
          final contextDir = p.join(sizeDir, context);
          if (!Directory(contextDir).existsSync()) {
            continue;
          }
          final candidate = _findSafeIconInDirectory(contextDir, name);
          if (candidate != null) {
            return candidate;
          }
        }
      }
    }
    return resolveIconPath(requested);
  }

  String? resolveNotificationIcon({
    required String appIcon,
    required String desktopEntry,
    required String appName,
  }) {
    final iconSearchPlan = _IconSearchPlan(_paths);
    final iconCache = <String, String?>{};
    String? resolveCachedIcon(String icon) {
      return iconCache.putIfAbsent(
        icon,
        () => _resolveIconPath(icon, plan: iconSearchPlan),
      );
    }

    final trimmedAppIcon = appIcon.trim();
    if (trimmedAppIcon.isNotEmpty) {
      final direct = resolveCachedIcon(trimmedAppIcon);
      if (direct != null) {
        return direct;
      }
    }

    final desktopIcon = _resolveDesktopEntryIcon(
      desktopEntry,
      resolveIcon: resolveCachedIcon,
    );
    if (desktopIcon != null) {
      return desktopIcon;
    }

    final requestedName = _normalizedDesktopIdentity(appName);
    if (requestedName.isEmpty) {
      return null;
    }

    for (final directory in _paths.desktopApplicationDirs()) {
      try {
        if (!directory.existsSync()) {
          continue;
        }
        for (final entity in directory.listSync(
          recursive: true,
          followLinks: false,
        )) {
          if (!entity.path.endsWith('.desktop') ||
              FileSystemEntity.typeSync(entity.path, followLinks: true) !=
                  FileSystemEntityType.file) {
            continue;
          }
          final fields = _readDesktopEntryFields(File(entity.path));
          if (!_desktopEntryMatchesAppName(
            fields,
            file: entity.path,
            directory: directory.path,
            requestedName: requestedName,
          )) {
            continue;
          }
          final icon = fields['Icon']?.trim() ?? '';
          if (icon.isNotEmpty) {
            final resolved = resolveCachedIcon(icon);
            if (resolved != null) {
              return resolved;
            }
          }
        }
      } on FileSystemException {
        continue;
      }
    }
    return null;
  }

  String? _resolveDesktopEntryIcon(
    String desktopEntry, {
    required String? Function(String icon) resolveIcon,
  }) {
    final requestedEntry = desktopEntry.trim();
    if (requestedEntry.isEmpty ||
        requestedEntry.contains('/') ||
        requestedEntry.contains(r'\') ||
        requestedEntry == '.' ||
        requestedEntry == '..') {
      return null;
    }
    final normalizedEntry = requestedEntry.endsWith('.desktop')
        ? requestedEntry
        : '$requestedEntry.desktop';

    for (final directory in _paths.desktopApplicationDirs()) {
      try {
        final direct = File(p.join(directory.path, normalizedEntry));
        if (direct.existsSync()) {
          final icon = _readDesktopEntryFields(direct)['Icon']?.trim() ?? '';
          if (icon.isNotEmpty) {
            final resolved = resolveIcon(icon);
            if (resolved != null) {
              return resolved;
            }
          }
        }
        if (!directory.existsSync()) {
          continue;
        }
        for (final entity in directory.listSync(
          recursive: true,
          followLinks: false,
        )) {
          if (!entity.path.endsWith('.desktop') ||
              FileSystemEntity.typeSync(entity.path, followLinks: true) !=
                  FileSystemEntityType.file) {
            continue;
          }
          final relative = p.relative(entity.path, from: directory.path);
          final desktopFileId = p.split(relative).join('-');
          if (desktopFileId != normalizedEntry) {
            continue;
          }
          final icon =
              _readDesktopEntryFields(File(entity.path))['Icon']?.trim() ?? '';
          if (icon.isNotEmpty) {
            final resolved = resolveIcon(icon);
            if (resolved != null) {
              return resolved;
            }
          }
        }
      } on FileSystemException {
        continue;
      }
    }
    return null;
  }
}

Future<String?> _nearestExistingAncestor(String path) async {
  var current = p.dirname(path);
  while (!await Directory(current).exists()) {
    final parent = p.dirname(current);
    if (parent == current) {
      return null;
    }
    current = parent;
  }
  return current;
}

class DesktopAppsWatcher {
  DesktopAppsWatcher._(this._subscriptions);

  final List<StreamSubscription<FileSystemEvent>> _subscriptions;
  bool _disposed = false;
  bool _complete = true;

  /// Every existing application directory is watched, none has failed and
  /// none of the missing ones has appeared. Changes below a subdirectory or
  /// in a directory created later still need the launcher's periodic rescan.
  bool get complete => _complete && !_disposed;

  Future<void> dispose() async {
    if (_disposed) {
      return;
    }
    _disposed = true;
    await Future.wait(
      _subscriptions.map((subscription) => subscription.cancel()),
    );
  }
}

bool _isDesktopApplicationEvent(FileSystemEvent event) {
  if (event.path.endsWith('.desktop')) {
    return true;
  }
  return event is FileSystemMoveEvent &&
      (event.destination?.endsWith('.desktop') ?? false);
}

const List<String> _iconExtensions = <String>[
  'png',
  'webp',
  'jpg',
  'jpeg',
  'svg',
];

const List<String> _supportedIconExtensions = <String>[
  '.png',
  '.webp',
  '.jpg',
  '.jpeg',
  '.svg',
];

const List<String> _preferredIconThemeNames = <String>[
  'hicolor',
  'Adwaita',
  'Tela',
];

const List<String> _trayIconSizes = <String>[
  'scalable',
  '128x128',
  '96x96',
  '64x64',
  '48x48',
  '32x32',
  '24x24',
  '22x22',
  '16x16',
];

const List<String> _trayIconContexts = <String>[
  'status',
  'apps',
  'devices',
  'actions',
];

const List<String> _preferredIconSizes = <String>[
  'scalable',
  '512x512',
  '256x256',
  '192x192',
  '128x128',
  '96x96',
  '64x64',
  '48x48',
  '36x36',
  '32x32',
  '24x24',
  '22x22',
  '16x16',
];

const List<String> _preferredIconContexts = <String>[
  'apps',
  'status',
  'actions',
  'devices',
  'categories',
  'places',
  'mimetypes',
  'legacy',
  'panel',
  'ui',
];

final List<String> _conventionalIconThemeDirectories =
    List<String>.unmodifiable(<String>[
      for (final size in _preferredIconSizes)
        for (final context in _preferredIconContexts) p.join(size, context),
      for (final context in _preferredIconContexts) p.join('symbolic', context),
    ]);

final Set<String> _conventionalIconThemeDirectorySet = Set<String>.unmodifiable(
  _conventionalIconThemeDirectories,
);

/// Ephemeral, lazily populated per-call cache of existing icon directories.
///
/// Roots are traversed strictly root-first (each root's `pixmaps/` followed by
/// its `icons/` themes before moving to the next root) so higher-priority roots
/// such as `~/.local/share/icons` are never shadowed by `/usr/share/pixmaps`.
final class _IconSearchPlan {
  _IconSearchPlan(this._paths);

  final RuntimePaths _paths;
  List<_IconRootSearchPlan>? _roots;

  List<_IconRootSearchPlan> get roots => _roots ??= _paths
      .iconRoots()
      .map(_IconRootSearchPlan.new)
      .toList(growable: false);
}

final class _IconRootSearchPlan {
  _IconRootSearchPlan(this.root);

  final String root;
  bool _pixmapsChecked = false;
  String? _pixmapsPath;
  bool _iconsChecked = false;
  String? _iconsPath;
  List<_IconThemeSearchPlan>? _preferredThemes;
  List<_IconThemeSearchPlan>? _discoveredThemes;

  String? get pixmapsPath {
    if (!_pixmapsChecked) {
      _pixmapsChecked = true;
      final candidate = p.join(root, 'pixmaps');
      if (Directory(candidate).existsSync()) {
        _pixmapsPath = candidate;
      }
    }
    return _pixmapsPath;
  }

  Iterable<_IconThemeSearchPlan> get themes sync* {
    if (!_iconsChecked) {
      _iconsChecked = true;
      final candidate = p.join(root, 'icons');
      if (Directory(candidate).existsSync()) {
        _iconsPath = candidate;
      }
    }
    final iconsPath = _iconsPath;
    if (iconsPath == null) {
      return;
    }

    final preferred = _preferredThemes ??= <_IconThemeSearchPlan>[
      for (final name in _preferredIconThemeNames)
        _IconThemeSearchPlan(p.join(iconsPath, name)),
    ];
    for (final theme in preferred) {
      if (theme.exists) {
        yield theme;
      }
    }

    final discovered = _discoveredThemes ??= _discoverThemes(
      iconsPath,
      preferred,
    );
    for (final theme in discovered) {
      if (theme.exists) {
        yield theme;
      }
    }
  }

  static List<_IconThemeSearchPlan> _discoverThemes(
    String iconsPath,
    List<_IconThemeSearchPlan> preferred,
  ) {
    final seen = <String>{for (final theme in preferred) theme.path};
    final discovered = <_IconThemeSearchPlan>[];
    try {
      for (final entity in Directory(iconsPath).listSync(followLinks: false)) {
        if (entity is Directory &&
            entity.path.isNotEmpty &&
            seen.add(entity.path)) {
          discovered.add(_IconThemeSearchPlan(entity.path, knownExists: true));
        }
      }
    } on FileSystemException {
      // Unreadable icon roots contribute no additional discovered themes.
    }
    return discovered;
  }
}

final class _IconThemeSearchPlan {
  _IconThemeSearchPlan(this.path, {bool? knownExists}) : _exists = knownExists;

  final String path;
  bool? _exists;
  final List<String> _existingDirectories = <String>[];
  int _nextConventionalIndex = 0;
  List<String>? _indexDirectories;
  int _nextIndexDirectory = 0;

  bool get exists => _exists ??= Directory(path).existsSync();

  Iterable<String> get existingDirectories sync* {
    if (!exists) {
      return;
    }

    final cachedCount = _existingDirectories.length;
    for (var i = 0; i < cachedCount; i += 1) {
      yield _existingDirectories[i];
    }

    while (_nextConventionalIndex < _conventionalIconThemeDirectories.length) {
      final relative =
          _conventionalIconThemeDirectories[_nextConventionalIndex++];
      final candidate = p.join(path, relative);
      if (Directory(candidate).existsSync()) {
        _existingDirectories.add(candidate);
        yield candidate;
      }
    }

    final indexDirectories = _indexDirectories ??=
        _readExtraIconThemeDirectories(path);
    while (_nextIndexDirectory < indexDirectories.length) {
      final relative = indexDirectories[_nextIndexDirectory++];
      final candidate = p.join(path, relative);
      if (Directory(candidate).existsSync()) {
        _existingDirectories.add(candidate);
        yield candidate;
      }
    }
  }
}

String? _findSafeIconInDirectory(String directory, String name) {
  for (final extension in _iconExtensions) {
    final path = p.join(directory, '$name.$extension');
    if (_isSafeIconFile(path)) {
      return path;
    }
  }
  return null;
}

List<String> _readExtraIconThemeDirectories(String theme) {
  final index = File(p.join(theme, 'index.theme'));
  final seen = <String>{..._conventionalIconThemeDirectorySet};
  final directories = <String>[];
  try {
    var inIconTheme = false;
    for (final rawLine in index.readAsLinesSync()) {
      final line = rawLine.trim();
      if (line.startsWith('[') && line.endsWith(']')) {
        inIconTheme = line == '[Icon Theme]';
        continue;
      }
      if (!inIconTheme) {
        continue;
      }
      final equals = line.indexOf('=');
      if (equals <= 0) {
        continue;
      }
      final key = line.substring(0, equals);
      if (key != 'Directories' && key != 'ScaledDirectories') {
        continue;
      }
      for (final value in line.substring(equals + 1).split(',')) {
        final directory = value.trim();
        if (_isSafeRelativeIconDirectory(directory) && seen.add(directory)) {
          directories.add(directory);
        }
      }
    }
  } on FileSystemException {
    // Themes without an index still get the conventional lookup paths above.
  }
  return directories;
}

bool _isSafeRelativeIconDirectory(String value) {
  if (value.isEmpty || p.isAbsolute(value)) {
    return false;
  }
  return !p
      .split(value)
      .any(
        (component) =>
            component.isEmpty || component == '.' || component == '..',
      );
}

String? _localIconPath(String value) {
  if (p.isAbsolute(value)) {
    return value;
  }
  final uri = Uri.tryParse(value);
  if (uri == null || uri.scheme != 'file') {
    return null;
  }
  try {
    return uri.toFilePath();
  } on FormatException {
    return null;
  } on UnsupportedError {
    return null;
  }
}

Map<String, String> _parseDesktopEntryLines(Iterable<String> lines) {
  final fields = <String, String>{};
  var inDesktopEntry = false;
  for (final rawLine in lines) {
    final line = rawLine.trim();
    if (line.isEmpty || line.startsWith('#')) {
      continue;
    }
    if (line.startsWith('[') && line.endsWith(']')) {
      inDesktopEntry = line == '[Desktop Entry]';
      continue;
    }
    if (!inDesktopEntry) {
      continue;
    }
    final equals = line.indexOf('=');
    if (equals <= 0) {
      continue;
    }
    fields[line.substring(0, equals)] = line.substring(equals + 1);
  }
  return fields;
}

/// The fields of each `[Desktop Action id]` group whose id is in [ids]. A
/// group that repeats keeps its first fields.
Map<String, Map<String, String>> _parseDesktopActionGroups(
  Iterable<String> lines,
  Set<String> ids,
) {
  const prefix = '[Desktop Action ';
  final groups = <String, Map<String, String>>{};
  Map<String, String>? fields;
  for (final rawLine in lines) {
    final line = rawLine.trim();
    if (line.isEmpty || line.startsWith('#')) {
      continue;
    }
    if (line.startsWith('[') && line.endsWith(']')) {
      fields = null;
      if (line.startsWith(prefix)) {
        final id = line.substring(prefix.length, line.length - 1);
        if (ids.contains(id) && !groups.containsKey(id)) {
          fields = groups[id] = <String, String>{};
        }
      }
      continue;
    }
    final current = fields;
    if (current == null) {
      continue;
    }
    final equals = line.indexOf('=');
    if (equals <= 0) {
      continue;
    }
    current[line.substring(0, equals).trimRight()] = line
        .substring(equals + 1)
        .trimLeft();
  }
  return groups;
}

Map<String, String> _readDesktopEntryFields(File file) {
  return _parseDesktopEntryLines(file.readAsLinesSync());
}

bool _desktopEntryMatchesAppName(
  Map<String, String> fields, {
  required String file,
  required String directory,
  required String requestedName,
}) {
  final relative = p.relative(file, from: directory);
  final desktopFileId = p.split(relative).join('-');
  final identities = <String>[
    desktopFileId.substring(0, desktopFileId.length - '.desktop'.length),
    fields['Name'] ?? '',
    fields['GenericName'] ?? '',
    fields['StartupWMClass'] ?? '',
    fields['X-GNOME-FullName'] ?? '',
    for (final entry in fields.entries)
      if (entry.key.startsWith('Name[')) entry.value,
  ];
  for (final identity in identities) {
    final normalized = _normalizedDesktopIdentity(identity);
    if (normalized == requestedName ||
        (requestedName.length >= 4 && normalized.endsWith(requestedName)) ||
        (normalized.length >= 4 && requestedName.endsWith(normalized))) {
      return true;
    }
  }
  return false;
}

String _normalizedDesktopIdentity(String value) {
  return value.toLowerCase().replaceAll(_desktopIdentityNoise, '');
}

final RegExp _desktopIdentityNoise = RegExp('[^a-z0-9]');

bool _desktopBool(String? value) {
  return value != null && value.toLowerCase() == 'true';
}

Set<String> _desktopList(String? value) {
  if (value == null || value.isEmpty) {
    return const {};
  }
  return value
      .split(';')
      .map((item) => item.trim())
      .where((item) => item.isNotEmpty)
      .toSet();
}

List<String> _desktopStringList(String? value) {
  if (value == null || value.isEmpty) {
    return const <String>[];
  }

  final values = <String>[];
  var current = StringBuffer();

  void addCurrent() {
    final item = current.toString().trim();
    if (item.isNotEmpty) {
      values.add(item);
    }
    current = StringBuffer();
  }

  for (var index = 0; index < value.length; index += 1) {
    final character = value[index];
    if (character == ';') {
      addCurrent();
      continue;
    }
    if (character != r'\' || index + 1 >= value.length) {
      current.write(character);
      continue;
    }

    final escaped = value[++index];
    current.write(switch (escaped) {
      's' => ' ',
      'n' => '\n',
      't' => '\t',
      'r' => '\r',
      r'\' => r'\',
      ';' => ';',
      _ => '${r'\'}$escaped',
    });
  }
  addCurrent();
  return List<String>.unmodifiable(values);
}

String _stripSupportedExtension(String icon) {
  final lower = icon.toLowerCase();
  for (final extension in _supportedIconExtensions) {
    if (lower.endsWith(extension)) {
      return icon.substring(0, icon.length - extension.length);
    }
  }
  return icon;
}

bool _isSupportedIconPath(String path) {
  final lower = path.toLowerCase();
  return lower.endsWith('.png') ||
      lower.endsWith('.webp') ||
      lower.endsWith('.jpg') ||
      lower.endsWith('.jpeg') ||
      lower.endsWith('.svg');
}

bool _isSafeIconFile(String path) {
  if (!_isSupportedIconPath(path)) {
    return false;
  }
  try {
    final stat = File(path).statSync();
    return stat.type == FileSystemEntityType.file &&
        stat.size > 0 &&
        stat.size <= 8 * 1024 * 1024;
  } on FileSystemException {
    return false;
  }
}

String _unescapeDesktopValue(String value) {
  return value
      .replaceAll(r'\s', ' ')
      .replaceAll(r'\n', '\n')
      .replaceAll(r'\t', '\t')
      .replaceAll(r'\\', r'\');
}
