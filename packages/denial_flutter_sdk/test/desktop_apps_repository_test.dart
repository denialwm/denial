import 'dart:convert';
import 'dart:io';
import 'dart:isolate';

import 'package:denial_flutter_sdk/src/launcher/repositories/desktop_apps_repository.dart';
import 'package:denial_flutter_sdk/src/launcher/runtime_paths.dart';
import 'package:path/path.dart' as p;
import 'package:test/test.dart';

final class _FsTrace {
  final List<String> directoryExistsSync = <String>[];
  final List<String> directoryListSync = <String>[];
  final List<String> fileReadAsLinesSync = <String>[];
  final List<String> fileStatSync = <String>[];

  int countDirectoryExists(String path) =>
      directoryExistsSync.where((entry) => entry == path).length;

  int countDirectoryList(String path) =>
      directoryListSync.where((entry) => entry == path).length;

  int countFileReadAsLinesSync(String path) =>
      fileReadAsLinesSync.where((entry) => entry == path).length;

  int countFileStatSync(String path) =>
      fileStatSync.where((entry) => entry == path).length;
}

final class _TracingDirectory implements Directory {
  _TracingDirectory(this._inner, this._trace);

  final Directory _inner;
  final _FsTrace _trace;

  @override
  String get path => _inner.path;

  @override
  Uri get uri => _inner.uri;

  @override
  bool existsSync() {
    _trace.directoryExistsSync.add(_inner.path);
    return _inner.existsSync();
  }

  @override
  Future<bool> exists() => _inner.exists();

  @override
  List<FileSystemEntity> listSync({
    bool recursive = false,
    bool followLinks = true,
  }) {
    _trace.directoryListSync.add(_inner.path);
    return _inner.listSync(recursive: recursive, followLinks: followLinks);
  }

  @override
  Stream<FileSystemEntity> list({
    bool recursive = false,
    bool followLinks = true,
  }) {
    return _inner.list(recursive: recursive, followLinks: followLinks);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

final class _TracingFile implements File {
  _TracingFile(this._inner, this._trace);

  final File _inner;
  final _FsTrace _trace;

  @override
  String get path => _inner.path;

  @override
  Uri get uri => _inner.uri;

  @override
  bool existsSync() => _inner.existsSync();

  @override
  Future<bool> exists() => _inner.exists();

  @override
  Future<List<String>> readAsLines({Encoding encoding = utf8}) =>
      _inner.readAsLines(encoding: encoding);

  @override
  List<String> readAsLinesSync({Encoding encoding = utf8}) {
    _trace.fileReadAsLinesSync.add(_inner.path);
    return _inner.readAsLinesSync(encoding: encoding);
  }

  @override
  FileStat statSync() {
    _trace.fileStatSync.add(_inner.path);
    return _inner.statSync();
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

final class _TracingIOOverrides extends IOOverrides {
  _TracingIOOverrides(this.trace);

  final _FsTrace trace;

  @override
  Directory createDirectory(String path) =>
      _TracingDirectory(super.createDirectory(path), trace);

  @override
  File createFile(String path) => _TracingFile(super.createFile(path), trace);
}

T _traceSync<T>(T Function(_FsTrace trace) body) {
  final trace = _FsTrace();
  return IOOverrides.runWithIOOverrides(
    () => body(trace),
    _TracingIOOverrides(trace),
  );
}

Future<T> _traceAsync<T>(Future<T> Function(_FsTrace trace) body) {
  final trace = _FsTrace();
  return IOOverrides.runWithIOOverrides(
    () => body(trace),
    _TracingIOOverrides(trace),
  );
}

/// Hermetic [RuntimePaths] omitting the hardcoded host `/var/lib/flatpak` roots
/// while staying top-level and isolate-sendable for [Isolate.run].
final class _TestRuntimePaths extends RuntimePaths {
  _TestRuntimePaths({required super.environment});

  @override
  List<Directory> desktopApplicationDirs() {
    final paths = <String>[
      p.join(dataHome, 'applications'),
      for (final dir in dataDirs) p.join(dir, 'applications'),
      p.join(
        homeDir,
        '.local',
        'share',
        'flatpak',
        'exports',
        'share',
        'applications',
      ),
    ];
    return RuntimePaths.uniquePaths(paths)
        .map(Directory.new)
        .toList(growable: false);
  }

  @override
  List<String> iconRoots() {
    return RuntimePaths.uniquePaths(<String>[
      dataHome,
      ...dataDirs,
      p.join(homeDir, '.local', 'share', 'flatpak', 'exports', 'share'),
    ]);
  }
}

final class _TestEnv {
  _TestEnv._({
    required this.root,
    required this.home,
    required this.dataHome,
    required this.systemDataDir,
    required this.binDir,
    required this.repository,
  });

  factory _TestEnv.create({Map<String, String> extraEnv = const {}}) {
    final root = Directory.systemTemp.createTempSync(
      'denial-desktop-apps-repo-',
    );
    addTearDown(() {
      if (root.existsSync()) {
        root.deleteSync(recursive: true);
      }
    });
    final home = p.join(root.path, 'home');
    final dataHome = p.join(home, '.local', 'share');
    final systemDataDir = p.join(root.path, 'usr', 'share');
    final binDir = p.join(root.path, 'bin');
    Directory(binDir).createSync(recursive: true);

    final environment = <String, String>{
      'HOME': home,
      'XDG_DATA_HOME': dataHome,
      'XDG_DATA_DIRS': systemDataDir,
      'XDG_CURRENT_DESKTOP': 'Denial',
      'PATH': binDir,
      ...extraEnv,
    };
    return _TestEnv._(
      root: root,
      home: home,
      dataHome: dataHome,
      systemDataDir: systemDataDir,
      binDir: binDir,
      repository: DesktopAppsRepository(
        paths: _TestRuntimePaths(environment: environment),
      ),
    );
  }

  final Directory root;
  final String home;
  final String dataHome;
  final String systemDataDir;
  final String binDir;
  final DesktopAppsRepository repository;

  File writeIcon(String relativePath, {List<int> bytes = const [1, 2, 3, 4]}) {
    final file = File(p.join(root.path, relativePath));
    file.parent.createSync(recursive: true);
    file.writeAsBytesSync(bytes);
    return file;
  }

  File writeFile(String path, String contents) {
    final file = File(path);
    file.parent.createSync(recursive: true);
    file.writeAsStringSync(contents);
    return file;
  }

  File writeDesktop(String dataRoot, String relativeIdPath, String contents) {
    return writeFile(
      p.join(dataRoot, 'applications', relativeIdPath),
      contents,
    );
  }
}

void main() {
  group('root-first pixmaps vs icons precedence', () {
    test(
      'user icons beat system pixmaps while user pixmaps beat user icons',
      () async {
        final env = _TestEnv.create();

        // app-hicolor exists in user hicolor icons AND system pixmaps.
        final userHicolorIcon = env.writeIcon(
          p.join(
            'home',
            '.local',
            'share',
            'icons',
            'hicolor',
            'scalable',
            'apps',
            'app-hicolor.svg',
          ),
        );
        env.writeIcon(p.join('usr', 'share', 'pixmaps', 'app-hicolor.png'));

        // app-custom exists only in a discovered user theme AND system pixmaps.
        final userDiscoveredIcon = env.writeIcon(
          p.join(
            'home',
            '.local',
            'share',
            'icons',
            'CustomTheme',
            '16x16',
            'apps',
            'app-custom.svg',
          ),
        );
        env.writeIcon(p.join('usr', 'share', 'pixmaps', 'app-custom.png'));

        // app-user-pixmap exists in user pixmaps AND user hicolor icons.
        final userPixmapIcon = env.writeIcon(
          p.join('home', '.local', 'share', 'pixmaps', 'app-user-pixmap.svg'),
        );
        env.writeIcon(
          p.join(
            'home',
            '.local',
            'share',
            'icons',
            'hicolor',
            'scalable',
            'apps',
            'app-user-pixmap.png',
          ),
        );

        // app-system-pixmap exists only in system pixmaps and system hicolor.
        final systemPixmapIcon = env.writeIcon(
          p.join('usr', 'share', 'pixmaps', 'app-system-pixmap.png'),
        );
        env.writeIcon(
          p.join(
            'usr',
            'share',
            'icons',
            'hicolor',
            'scalable',
            'apps',
            'app-system-pixmap.png',
          ),
        );

        expect(
          env.repository.resolveIconPath('app-hicolor'),
          userHicolorIcon.path,
        );
        expect(
          env.repository.resolveIconPath('app-custom'),
          userDiscoveredIcon.path,
        );
        expect(
          env.repository.resolveIconPath('app-user-pixmap'),
          userPixmapIcon.path,
        );
        expect(
          env.repository.resolveIconPath('app-system-pixmap'),
          systemPixmapIcon.path,
        );

        // Verify identical root-first precedence through loadApplications() and
        // resolveNotificationIcon().
        env.writeDesktop(env.dataHome, 'hicolor-app.desktop', '''
[Desktop Entry]
Type=Application
Name=Hicolor App
Exec=hicolor-app
Icon=app-hicolor
''');
        env.writeDesktop(env.dataHome, 'custom-app.desktop', '''
[Desktop Entry]
Type=Application
Name=Custom App
Exec=custom-app
Icon=app-custom
''');

        final apps = await env.repository.loadApplications();
        final byId = <String, String?>{
          for (final app in apps) app.id: app.iconPath,
        };
        expect(byId['hicolor-app.desktop'], userHicolorIcon.path);
        expect(byId['custom-app.desktop'], userDiscoveredIcon.path);

        expect(
          env.repository.resolveNotificationIcon(
            appIcon: '',
            desktopEntry: 'custom-app',
            appName: '',
          ),
          userDiscoveredIcon.path,
        );
      },
    );

    test('preserves theme priority (hicolor, Adwaita, Tela, discovered) and extension priority', () {
      final env = _TestEnv.create();
      final icons = p.join('home', '.local', 'share', 'icons');

      final hicolor = env.writeIcon(
        p.join(icons, 'hicolor', '16x16', 'apps', 'prio-all.svg'),
      );
      final adwaita = env.writeIcon(
        p.join(icons, 'Adwaita', 'scalable', 'apps', 'prio-all.png'),
      );
      final tela = env.writeIcon(
        p.join(icons, 'Tela', 'scalable', 'apps', 'prio-all.png'),
      );
      final discovered = env.writeIcon(
        p.join(icons, 'ZebraTheme', 'scalable', 'apps', 'prio-all.png'),
      );

      expect(env.repository.resolveIconPath('prio-all'), hicolor.path);

      hicolor.deleteSync();
      expect(env.repository.resolveIconPath('prio-all'), adwaita.path);

      adwaita.deleteSync();
      expect(env.repository.resolveIconPath('prio-all'), tela.path);

      tela.deleteSync();
      expect(env.repository.resolveIconPath('prio-all'), discovered.path);

      // Extension priority: png > webp > jpg > jpeg > svg, even when requested
      // with a different supported extension.
      final dir = p.join(icons, 'hicolor', 'scalable', 'apps');
      final svg = env.writeIcon(p.join(dir, 'ext-order.svg'));
      final jpeg = env.writeIcon(p.join(dir, 'ext-order.jpeg'));
      final jpg = env.writeIcon(p.join(dir, 'ext-order.jpg'));
      final webp = env.writeIcon(p.join(dir, 'ext-order.webp'));
      final png = env.writeIcon(p.join(dir, 'ext-order.png'));

      expect(env.repository.resolveIconPath('ext-order.svg'), png.path);
      png.deleteSync();
      expect(env.repository.resolveIconPath('ext-order'), webp.path);
      webp.deleteSync();
      expect(env.repository.resolveIconPath('ext-order'), jpg.path);
      jpg.deleteSync();
      expect(env.repository.resolveIconPath('ext-order'), jpeg.path);
      jpeg.deleteSync();
      expect(env.repository.resolveIconPath('ext-order'), svg.path);
    });
  });

  group('lazy _IconSearchPlan population and caching', () {
    test('direct absolute path and file URI skip all icon directory scans', () {
      final env = _TestEnv.create();
      final direct = env.writeIcon(p.join('direct', 'icon.png'));
      env.writeIcon(
        p.join(
          'home',
          '.local',
          'share',
          'icons',
          'hicolor',
          'scalable',
          'apps',
          'other.png',
        ),
      );

      final directResult = _traceSync((trace) {
        final resolved = env.repository.resolveIconPath(direct.path);
        expect(trace.directoryExistsSync, isEmpty);
        expect(trace.directoryListSync, isEmpty);
        expect(trace.fileReadAsLinesSync, isEmpty);
        return resolved;
      });
      expect(directResult, direct.path);

      final uriResult = _traceSync((trace) {
        final resolved = env.repository.resolveNotificationIcon(
          appIcon: direct.uri.toString(),
          desktopEntry: 'ignored',
          appName: 'Ignored',
        );
        expect(trace.directoryExistsSync, isEmpty);
        expect(trace.directoryListSync, isEmpty);
        expect(trace.fileReadAsLinesSync, isEmpty);
        return resolved;
      });
      expect(uriResult, direct.path);
    });

    test('early hicolor match avoids listSync, index.theme reads, and later themes/roots', () {
      final env = _TestEnv.create();
      final userIcons = p.join(env.dataHome, 'icons');
      final hicolorDir = p.join(userIcons, 'hicolor');
      final adwaitaDir = p.join(userIcons, 'Adwaita');
      final customDir = p.join(userIcons, 'Custom');
      final hicolorIndex = env.writeFile(p.join(hicolorDir, 'index.theme'), '''
[Icon Theme]
Directories=custom/dir
''');
      final adwaitaIndex = env.writeFile(p.join(adwaitaDir, 'index.theme'), '''
[Icon Theme]
Directories=custom/dir
''');
      env.writeFile(p.join(customDir, 'index.theme'), '''
[Icon Theme]
Directories=custom/dir
''');
      final earlyIcon = env.writeIcon(
        p.join(
          'home',
          '.local',
          'share',
          'icons',
          'hicolor',
          'scalable',
          'apps',
          'early.png',
        ),
      );
      env.writeIcon(p.join('usr', 'share', 'pixmaps', 'early.png'));

      final resolved = _traceSync((trace) {
        final result = env.repository.resolveNotificationIcon(
          appIcon: 'early',
          desktopEntry: '',
          appName: '',
        );
        expect(trace.directoryListSync, isEmpty);
        expect(trace.countFileReadAsLinesSync(hicolorIndex.path), 0);
        expect(trace.countFileReadAsLinesSync(adwaitaIndex.path), 0);
        expect(trace.directoryExistsSync, isNot(contains(adwaitaDir)));
        expect(trace.directoryExistsSync, isNot(contains(customDir)));
        expect(
          trace.directoryExistsSync,
          isNot(contains(p.join(env.systemDataDir, 'pixmaps'))),
        );
        return result;
      });
      expect(resolved, earlyIcon.path);
    });

    test('loadApplications matching conventional dirs never reads index.theme or runs listSync', () async {
      final env = _TestEnv.create();
      final userIcons = p.join(env.dataHome, 'icons');
      final hicolorDir = p.join(userIcons, 'hicolor');
      final hicolorIndex = env.writeFile(p.join(hicolorDir, 'index.theme'), '''
[Icon Theme]
Directories=extra/unused
''');
      final icon1 = env.writeIcon(
        p.join(
          'home',
          '.local',
          'share',
          'icons',
          'hicolor',
          '48x48',
          'apps',
          'conv-one.png',
        ),
      );
      final icon2 = env.writeIcon(
        p.join(
          'home',
          '.local',
          'share',
          'icons',
          'hicolor',
          '48x48',
          'apps',
          'conv-two.png',
        ),
      );
      env.writeDesktop(env.dataHome, 'conv-1.desktop', '''
[Desktop Entry]
Type=Application
Name=Conv One
Exec=conv1
Icon=conv-one
''');
      env.writeDesktop(env.dataHome, 'conv-2.desktop', '''
[Desktop Entry]
Type=Application
Name=Conv Two
Exec=conv2
Icon=conv-two
''');

      final apps = await _traceAsync((trace) async {
        final loaded = await env.repository.loadApplications();
        expect(trace.directoryListSync, isEmpty);
        expect(trace.countFileReadAsLinesSync(hicolorIndex.path), 0);
        // 48x48/apps was probed once on conv-one and served from cache on conv-two.
        expect(
          trace.countDirectoryExists(p.join(hicolorDir, '48x48', 'apps')),
          1,
        );
        // Earlier nonexistent conventional directories were also probed only once.
        expect(
          trace.countDirectoryExists(p.join(hicolorDir, 'scalable', 'apps')),
          1,
        );
        // Later conventional directories past 48x48/apps were never probed at all.
        expect(
          trace.countDirectoryExists(p.join(hicolorDir, '16x16', 'apps')),
          0,
        );
        return loaded;
      });

      final byId = <String, String?>{
        for (final app in apps) app.id: app.iconPath,
      };
      expect(byId['conv-1.desktop'], icon1.path);
      expect(byId['conv-2.desktop'], icon2.path);
    });

    test('loadApplications reuses one lazy plan across many apps and skips missing dirs', () async {
      final env = _TestEnv.create();
      final userIcons = p.join(env.dataHome, 'icons');
      final hicolorDir = p.join(userIcons, 'hicolor');
      final customThemeDir = p.join(userIcons, 'BreezeCustom');

      final hicolorIndex = env.writeFile(p.join(hicolorDir, 'index.theme'), '''
[Icon Theme]
Name=Hicolor
Directories=scalable/apps,extra/custom,extra/custom
ScaledDirectories=extra@2x/custom,extra/custom
''');
      final customIndex = env.writeFile(
        p.join(customThemeDir, 'index.theme'),
        '''
[Icon Theme]
Name=BreezeCustom
Directories=custom/icons
''',
      );

      final extraIcon = env.writeIcon(
        p.join(
          'home',
          '.local',
          'share',
          'icons',
          'hicolor',
          'extra@2x',
          'custom',
          'scaled-app.png',
        ),
      );
      final discoveredIcon = env.writeIcon(
        p.join(
          'home',
          '.local',
          'share',
          'icons',
          'BreezeCustom',
          'custom',
          'icons',
          'discovered-app.svg',
        ),
      );

      for (final (id, name, icon) in [
        ('app-a.desktop', 'App A', 'missing-one'),
        ('app-b.desktop', 'App B', 'missing-two'),
        ('app-c.desktop', 'App C', 'missing-three'),
        ('app-d.desktop', 'App D', 'scaled-app'),
        ('app-e.desktop', 'App E', 'discovered-app'),
      ]) {
        env.writeDesktop(env.dataHome, id, '''
[Desktop Entry]
Type=Application
Name=$name
Exec=run-$name
Icon=$icon
''');
      }

      final apps = await _traceAsync((trace) async {
        final loaded = await env.repository.loadApplications();

        // iconsDir.listSync and each index.theme must execute at most once
        // across all 5 distinct icons.
        expect(trace.countDirectoryList(userIcons), 1);
        expect(trace.countFileReadAsLinesSync(hicolorIndex.path), 1);
        expect(trace.countFileReadAsLinesSync(customIndex.path), 1);

        // Nonexistent pixmaps/, Adwaita, Tela, and nonexistent conventional
        // subdirectories are checked once and never stat-probed for files.
        final missingPixmaps = p.join(env.dataHome, 'pixmaps');
        final missingAdwaita = p.join(userIcons, 'Adwaita');
        final missingSubdir = p.join(hicolorDir, '512x512', 'apps');
        expect(trace.countDirectoryExists(missingPixmaps), 1);
        expect(trace.countDirectoryExists(missingAdwaita), 1);
        expect(trace.countDirectoryExists(missingSubdir), 1);
        // Duplicate index.theme entries and conventional overlaps are probed once.
        expect(
          trace.countDirectoryExists(p.join(hicolorDir, 'scalable', 'apps')),
          1,
        );
        expect(
          trace.countDirectoryExists(p.join(hicolorDir, 'extra', 'custom')),
          1,
        );
        expect(
          trace.countDirectoryExists(p.join(hicolorDir, 'extra@2x', 'custom')),
          1,
        );

        expect(
          trace.fileStatSync.where((path) => path.startsWith(missingPixmaps)),
          isEmpty,
        );
        expect(
          trace.fileStatSync.where((path) => path.startsWith(missingAdwaita)),
          isEmpty,
        );
        expect(
          trace.fileStatSync.where((path) => path.startsWith(missingSubdir)),
          isEmpty,
        );
        return loaded;
      });

      final byId = <String, String?>{
        for (final app in apps) app.id: app.iconPath,
      };
      expect(byId['app-a.desktop'], isNull);
      expect(byId['app-b.desktop'], isNull);
      expect(byId['app-c.desktop'], isNull);
      expect(byId['app-d.desktop'], extraIcon.path);
      expect(byId['app-e.desktop'], discoveredIcon.path);
    });

    test('resolveNotificationIcon shares plan and iconCache across fallback desktop scans', () {
      final env = _TestEnv.create();
      final userIcons = p.join(env.dataHome, 'icons');
      final customDir = p.join(userIcons, 'FallbackTheme');
      final customIndex = env.writeFile(p.join(customDir, 'index.theme'), '''
[Icon Theme]
Directories=custom/notif
''');
      final targetIcon = env.writeIcon(
        p.join(
          'home',
          '.local',
          'share',
          'icons',
          'FallbackTheme',
          'custom',
          'notif',
          'chat-final.png',
        ),
      );

      // Direct desktopEntry also references the same missing icon as appIcon.
      env.writeDesktop(env.dataHome, 'chat-direct.desktop', '''
[Desktop Entry]
Type=Application
Name=Other
Exec=chat
Icon=missing-shared
''');
      // Multiple fallback desktop entries matching appName "ChatSuite" share
      // the same unresolvable icon before one resolves.
      env.writeDesktop(env.dataHome, 'a-chatsuite-1.desktop', '''
[Desktop Entry]
Type=Application
Name=ChatSuite
Exec=chat1
Icon=missing-shared
''');
      env.writeDesktop(env.dataHome, 'b-chatsuite-2.desktop', '''
[Desktop Entry]
Type=Application
Name=ChatSuite
Exec=chat2
Icon=missing-shared
''');
      env.writeDesktop(env.systemDataDir, 'c-chatsuite-3.desktop', '''
[Desktop Entry]
Type=Application
Name=ChatSuite
Exec=chat3
Icon=chat-final
''');

      final resolved = _traceSync((trace) {
        final result = env.repository.resolveNotificationIcon(
          appIcon: 'missing-shared',
          desktopEntry: 'chat-direct',
          appName: 'ChatSuite',
        );

        expect(trace.countDirectoryList(userIcons), 1);
        expect(trace.countFileReadAsLinesSync(customIndex.path), 1);
        // Because iconCache is shared across appIcon, desktopEntry, and the
        // fallback scan, missing-shared.png inside custom/notif is stat-probed
        // only once despite appearing 4 times.
        final missingProbePath = p.join(
          customDir,
          'custom',
          'notif',
          'missing-shared.png',
        );
        expect(trace.countFileStatSync(missingProbePath), 1);
        return result;
      });

      expect(resolved, targetIcon.path);
    });

    test('repository stays stateless and sees themes added between calls', () {
      final env = _TestEnv.create();
      expect(env.repository.resolveIconPath('late-arrival'), isNull);

      final added = env.writeIcon(
        p.join(
          'home',
          '.local',
          'share',
          'icons',
          'hicolor',
          'scalable',
          'apps',
          'late-arrival.png',
        ),
      );
      expect(env.repository.resolveIconPath('late-arrival'), added.path);
    });
  });

  group('symlinks, index.theme safety, and tray icons', () {
    test('follows symlinked pixmaps, icons, preferred theme, and subdirs without discovering symlinked non-preferred themes', () {
      final env = _TestEnv.create();

      final realPixmaps = Directory(p.join(env.root.path, 'real-pixmaps'))
        ..createSync(recursive: true);
      final pixmapIcon = env.writeIcon(
        p.join('real-pixmaps', 'linked-pix.png'),
      );
      Link(p.join(env.dataHome, 'pixmaps'))
          .createSync(realPixmaps.path, recursive: true);

      final realHicolor = Directory(p.join(env.root.path, 'real-hicolor'))
        ..createSync(recursive: true);
      final realAppsDir = Directory(p.join(env.root.path, 'real-apps'))
        ..createSync(recursive: true);
      final linkedSubdirIcon = env.writeIcon(
        p.join('real-apps', 'linked-sub.png'),
      );
      final realExtraDir = Directory(p.join(env.root.path, 'real-extra'))
        ..createSync(recursive: true);
      final linkedExtraIcon = env.writeIcon(
        p.join('real-extra', 'linked-extra.svg'),
      );

      Link(p.join(realHicolor.path, 'scalable', 'apps'))
          .createSync(realAppsDir.path, recursive: true);
      Link(p.join(realHicolor.path, 'extra-link'))
          .createSync(realExtraDir.path, recursive: true);
      env.writeFile(p.join(realHicolor.path, 'index.theme'), '''
[Icon Theme]
Directories=extra-link
''');

      final iconsDir = Directory(p.join(env.dataHome, 'icons'))
        ..createSync(recursive: true);
      Link(p.join(iconsDir.path, 'hicolor')).createSync(realHicolor.path);

      // Broken symlink for Adwaita must be skipped safely.
      Link(p.join(iconsDir.path, 'Adwaita'))
          .createSync(p.join(env.root.path, 'does-not-exist'));

      // Symlinked non-preferred theme is NOT discovered by listSync(followLinks: false).
      final realCustom = Directory(p.join(env.root.path, 'real-custom'))
        ..createSync(recursive: true);
      env.writeIcon(
        p.join('real-custom', 'scalable', 'apps', 'symlink-custom.png'),
      );
      Link(p.join(iconsDir.path, 'SymlinkCustom')).createSync(realCustom.path);

      // Symlinked icons/ root directory itself is also followed.
      final realSystemIcons = Directory(p.join(env.root.path, 'real-sys-icons'))
        ..createSync(recursive: true);
      final linkedSysIcon = env.writeIcon(
        p.join(
          'real-sys-icons',
          'hicolor',
          'scalable',
          'apps',
          'sys-linked.png',
        ),
      );
      Link(p.join(env.systemDataDir, 'icons'))
          .createSync(realSystemIcons.path, recursive: true);

      final resolvedPix = env.repository.resolveIconPath('linked-pix');
      expect(resolvedPix, p.join(env.dataHome, 'pixmaps', 'linked-pix.png'));
      expect(
        File(resolvedPix!).resolveSymbolicLinksSync(),
        pixmapIcon.resolveSymbolicLinksSync(),
      );

      final resolvedSub = env.repository.resolveIconPath('linked-sub');
      expect(
        resolvedSub,
        p.join(
          env.dataHome,
          'icons',
          'hicolor',
          'scalable',
          'apps',
          'linked-sub.png',
        ),
      );
      expect(
        File(resolvedSub!).resolveSymbolicLinksSync(),
        linkedSubdirIcon.resolveSymbolicLinksSync(),
      );

      final resolvedExtra = env.repository.resolveIconPath('linked-extra');
      expect(
        resolvedExtra,
        p.join(
          env.dataHome,
          'icons',
          'hicolor',
          'extra-link',
          'linked-extra.svg',
        ),
      );
      expect(
        File(resolvedExtra!).resolveSymbolicLinksSync(),
        linkedExtraIcon.resolveSymbolicLinksSync(),
      );

      final resolvedSys = env.repository.resolveIconPath('sys-linked');
      expect(
        resolvedSys,
        p.join(
          env.systemDataDir,
          'icons',
          'hicolor',
          'scalable',
          'apps',
          'sys-linked.png',
        ),
      );
      expect(
        File(resolvedSys!).resolveSymbolicLinksSync(),
        linkedSysIcon.resolveSymbolicLinksSync(),
      );

      expect(env.repository.resolveIconPath('symlink-custom'), isNull);
    });

    test('index.theme rejects unsafe relative directories and ignores other sections', () {
      final env = _TestEnv.create();
      final hicolorDir = p.join(env.dataHome, 'icons', 'hicolor');

      // Place icons in paths that unsafe Directories entries attempt to reach.
      env.writeIcon(p.join('home', '.local', 'share', 'icons', 'escape.png'));
      final absDir = Directory(p.join(env.root.path, 'abs-icons'))
        ..createSync(recursive: true);
      env.writeIcon(p.join('abs-icons', 'abs-escape.png'));
      env.writeIcon(
        p.join(
          'home',
          '.local',
          'share',
          'icons',
          'hicolor',
          'other-section',
          'ignored.png',
        ),
      );
      final safeIcon = env.writeIcon(
        p.join(
          'home',
          '.local',
          'share',
          'icons',
          'hicolor',
          'safe-dir',
          'ok.png',
        ),
      );

      env.writeFile(p.join(hicolorDir, 'index.theme'), '''
[Icon Theme]
Directories=..,../,${absDir.path},.,./safe-dir,safe-dir

[Other Section]
Directories=other-section
''');

      expect(env.repository.resolveIconPath('escape'), isNull);
      expect(env.repository.resolveIconPath('abs-escape'), isNull);
      expect(env.repository.resolveIconPath('ignored'), isNull);
      expect(env.repository.resolveIconPath('ok'), safeIcon.path);
    });

    test('resolveTrayIcon gates nonexistent directories and falls back to resolveIconPath', () {
      final env = _TestEnv.create();
      final trayRoot = p.join(env.root.path, 'tray-theme');
      final trayIcon = env.writeIcon(
        p.join('tray-theme', '48x48', 'status', 'tray-mail.png'),
      );
      final fallbackIcon = env.writeIcon(
        p.join(
          'home',
          '.local',
          'share',
          'icons',
          'hicolor',
          'scalable',
          'apps',
          'fallback-tray.svg',
        ),
      );
      final missingRoot = p.join(env.root.path, 'missing-tray');

      final found = _traceSync((trace) {
        final result = env.repository.resolveTrayIcon(
          iconName: 'tray-mail',
          iconThemePath: 'relative/path:$missingRoot:$trayRoot',
        );
        expect(
          trace.fileStatSync.where((path) => path.startsWith(missingRoot)),
          isEmpty,
        );
        expect(
          trace.fileStatSync.where(
            (path) => path.startsWith(p.join(trayRoot, 'scalable')),
          ),
          isEmpty,
        );
        return result;
      });
      expect(found, trayIcon.path);

      expect(
        env.repository.resolveTrayIcon(
          iconName: 'fallback-tray',
          iconThemePath: '$missingRoot:$trayRoot',
        ),
        fallbackIcon.path,
      );

      // Symlinked tray directory is followed.
      final linkedTrayRoot = p.join(env.root.path, 'linked-tray');
      Link(linkedTrayRoot).createSync(trayRoot);
      final linkedTrayResult = env.repository.resolveTrayIcon(
        iconName: 'tray-mail',
        iconThemePath: linkedTrayRoot,
      );
      expect(
        linkedTrayResult,
        p.join(linkedTrayRoot, '48x48', 'status', 'tray-mail.png'),
      );
      expect(
        File(linkedTrayResult!).resolveSymbolicLinksSync(),
        trayIcon.resolveSymbolicLinksSync(),
      );
    });
  });

  group('security and file-size boundaries', () {
    test(
      'enforces URI scheme, slash, regular-file, non-empty, and 8 MiB checks',
      () {
        final env = _TestEnv.create();
        final dir = p.join('home', '.local', 'share', 'pixmaps');

        // Non-file URI schemes and slashes in names are rejected.
        expect(
          env.repository.resolveIconPath('https://example.com/icon.png'),
          isNull,
        );
        expect(
          env.repository.resolveIconPath('data:image/png;base64,AA=='),
          isNull,
        );
        expect(env.repository.resolveIconPath('sub/icon'), isNull);
        expect(env.repository.resolveIconPath(r'sub\icon'), isNull);
        expect(env.repository.resolveIconPath('   '), isNull);

        // Empty (0-byte) icon file is rejected.
        env.writeIcon(p.join(dir, 'empty.png'), bytes: const <int>[]);
        expect(env.repository.resolveIconPath('empty'), isNull);

        // Directory masquerading as an icon file is rejected.
        Directory(p.join(env.root.path, dir, 'as-dir.png'))
            .createSync(recursive: true);
        expect(env.repository.resolveIconPath('as-dir'), isNull);

        // Unsupported direct path extension is rejected.
        final txt = env.writeFile(
          p.join(env.root.path, 'direct', 'note.txt'),
          'x',
        );
        expect(env.repository.resolveIconPath(txt.path), isNull);

        // Exact 8 MiB file is accepted; 8 MiB + 1 byte is rejected.
        const maxBytes = 8 * 1024 * 1024;
        final exactMax = File(p.join(env.root.path, dir, 'exact-max.png'));
        exactMax.parent.createSync(recursive: true);
        final exactRaf = exactMax.openSync(mode: FileMode.write);
        exactRaf.truncateSync(maxBytes);
        exactRaf.closeSync();
        expect(env.repository.resolveIconPath('exact-max'), exactMax.path);

        final tooBig = File(p.join(env.root.path, dir, 'too-big.png'));
        final bigRaf = tooBig.openSync(mode: FileMode.write);
        bigRaf.truncateSync(maxBytes + 1);
        bigRaf.closeSync();
        expect(env.repository.resolveIconPath('too-big'), isNull);

        // Unsafe desktopEntry values are rejected in loadApplication and
        // resolveNotificationIcon.
        expect(
          env.repository.resolveNotificationIcon(
            appIcon: '',
            desktopEntry: '../escape',
            appName: '',
          ),
          isNull,
        );
        expect(
          env.repository.resolveNotificationIcon(
            appIcon: '',
            desktopEntry: 'a/b',
            appName: '',
          ),
          isNull,
        );
      },
    );
  });

  group('shared [Desktop Entry] parsing and isolate sendability', () {
    test('async loadApplications/loadApplication and sync resolveNotificationIcon parse [Desktop Entry] identically', () async {
      final env = _TestEnv.create(extraEnv: {'LANG': 'fr_FR.UTF-8'});
      final icon = env.writeIcon(
        p.join(
          'home',
          '.local',
          'share',
          'icons',
          'hicolor',
          'scalable',
          'apps',
          'note-app.png',
        ),
      );

      env.writeDesktop(env.dataHome, p.join('vendor', 'notes.desktop'), r'''
# Leading comment before any section
Name=Ignored Outside Section
Icon=wrong-outside

[Other Section]
Name=Ignored Other
Icon=wrong-other

[Desktop Entry]
# Comment inside section
   
=missing-key
malformed-line-without-equals
Type=Application
Name=Notes App
Name[fr]=Notes\sApp\sFR
Exec=notes-bin --mode=edit --flag=a=b
Icon=note-app
Categories=Utility;Office;
GenericName=Text Editor
GenericName[fr]=Éditeur
Comment=Take\snotes
Keywords=write\;memo;draft\snote;
StartupWMClass=NotesMain

[Desktop Action new-window]
Name=New Window
Icon=wrong-action-icon
Exec=notes-bin --new
''');

      final apps = await env.repository.loadApplications();
      expect(apps, hasLength(1));
      final app = apps.single;
      expect(app.id, 'vendor-notes.desktop');
      expect(app.name, 'Notes App FR');
      expect(app.exec, 'notes-bin --mode=edit --flag=a=b');
      expect(app.icon, 'note-app');
      expect(app.iconPath, icon.path);
      expect(app.categories, ['Utility', 'Office']);
      expect(app.keywords, ['write;memo', 'draft note']);
      expect(app.description, 'Éditeur\nTake notes');
      expect(app.startupWmClass, 'NotesMain');
      // A [Desktop Action] group that `Actions` does not list is no action.
      expect(app.actions, isEmpty);

      // Direct desktopEntry in a subdirectory (vendor-notes) resolves via the
      // same [Desktop Entry] parser and ignores Icon= in other sections.
      expect(
        env.repository.resolveNotificationIcon(
          appIcon: '',
          desktopEntry: 'vendor-notes',
          appName: '',
        ),
        icon.path,
      );

      // Fallback appName match also uses the same [Desktop Entry] parser.
      expect(
        env.repository.resolveNotificationIcon(
          appIcon: '',
          desktopEntry: '',
          appName: 'NotesMain',
        ),
        icon.path,
      );

      // Standalone loadApplication parses a top-level .desktop file identically.
      env.writeDesktop(env.dataHome, 'single.desktop', '''
[Desktop Entry]
Type=Application
Name=Single
Exec=single-bin
Icon=note-app
[Desktop Action extra]
Name=Shadowed
Icon=bad
''');
      final single = await env.repository.loadApplication('single');
      expect(single, isNotNull);
      expect(single!.name, 'Single');
      expect(single.iconPath, icon.path);
    });

    test(
      'actions are the [Desktop Action] groups Actions lists, in its order',
      () async {
        final env = _TestEnv.create(extraEnv: {'LANG': 'fr_FR.UTF-8'});
        final icon = env.writeIcon(
          p.join(
            'home',
            '.local',
            'share',
            'icons',
            'hicolor',
            'scalable',
            'apps',
            'private-window.png',
          ),
        );
        env.writeDesktop(env.dataHome, 'browser.desktop', r'''
[Desktop Entry]
Type=Application
Name=Browser
Exec=browser %u
Icon=browser
Actions=private-window;new-window;missing;no-exec;new-window;

[Desktop Action new-window]
Name=New Window
Name[fr]=Nouvelle\sfenêtre
Exec=browser --new-window %u

[Desktop Action no-exec]
Name=Nothing to run

[Desktop Action private-window]
Name = New Private Window
Exec = browser --private-window %u
Icon=private-window

[Desktop Action private-window]
Name=Shadowed

[Desktop Action unlisted]
Name=Unlisted
Exec=browser --unlisted
''');

        final app = (await env.repository.loadApplications()).single;
        expect(app.actions.map((action) => action.id), [
          'private-window',
          'new-window',
        ]);
        final private = app.actions.first;
        expect(private.name, 'New Private Window');
        expect(private.exec, 'browser --private-window %u');
        expect(private.icon, 'private-window');
        expect(private.iconPath, icon.path);
        final window = app.actions.last;
        expect(window.name, 'Nouvelle fenêtre');
        expect(window.icon, isNull);
        expect(window.iconPath, isNull);
      },
    );

    test('const DesktopAppsRepository remains isolate-sendable', () async {
      final env = _TestEnv.create();
      final icon = env.writeIcon(
        p.join(
          'home',
          '.local',
          'share',
          'icons',
          'hicolor',
          'scalable',
          'apps',
          'iso-app.png',
        ),
      );
      env.writeDesktop(env.dataHome, 'iso.desktop', '''
[Desktop Entry]
Type=Application
Name=Isolate App
Exec=iso-app
Icon=iso-app
''');

      final repository = env.repository;
      final apps = await Isolate.run(repository.loadApplications);
      expect(apps, hasLength(1));
      expect(apps.single.iconPath, icon.path);

      final notifIcon = await Isolate.run(
        () => repository.resolveNotificationIcon(
          appIcon: '',
          desktopEntry: 'iso',
          appName: '',
        ),
      );
      expect(notifIcon, icon.path);
    });
  });
}
