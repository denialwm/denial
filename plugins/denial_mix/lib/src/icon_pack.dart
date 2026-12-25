import 'dart:io';
import 'dart:isolate';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

/// Icon themes as Linux distributions package them, used as icon packs.
abstract final class IconPack {
  /// What the user can pick: the folder's name and what the theme calls itself.
  static Map<String, String> installed(BuildContext context) {
    final roots = ProviderScope.containerOf(
      context,
      listen: false,
    ).read(runtimePathsProvider).iconRoots();
    final packs = <String, String>{};
    for (final root in roots) {
      for (final MapEntry(:key, :value) in _inFolder('$root/icons').entries) {
        packs.putIfAbsent(key, () => value);
      }
    }
    return {for (final id in packs.keys.toList()..sort()) id: packs[id]!};
  }

  /// The folder is read again only when a theme came or went.
  static Map<String, String> _inFolder(String path) {
    final folder = Directory(path);
    final FileStat stat = folder.statSync();
    if (stat.type != FileSystemEntityType.directory) return const {};
    if (_read[path] case (final modified, final packs)
        when modified == stat.modified) {
      return packs;
    }
    final packs = <String, String>{};
    for (final entry in folder.listSync()) {
      final id = entry.path.substring(path.length + 1);
      if (_base.contains(id)) continue;
      final theme = _Index.read(entry.path);
      if (theme == null || theme.hidden || theme.folders.isEmpty) continue;
      packs[id] = theme.name ?? id;
    }
    _read[path] = (stat.modified, packs);
    return packs;
  }

  static final Map<String, (DateTime, Map<String, String>)> _read = {};

  /// Every program falls back on these, so they are not anyone's style.
  static const _base = {'hicolor', 'default', 'Adwaita', 'AdwaitaLegacy'};
}

/// The pictures a pack has, by application.
final iconPackProvider = FutureProvider.family<Map<String, String>, String>((
  ref,
  pack,
) {
  // Moving icons around is no reason to look again.
  ref.watch(
    homeGridControllerProvider.select(
      (home) => ([
        for (final item in home.value?.catalog ?? const <HomeGridItem>[])
          if (item.app case final app?) '${app.id} ${app.icon}',
      ]..sort()).join('\n'),
    ),
  );
  final apps = [
    for (final item
        in ref.read(homeGridControllerProvider).value?.catalog ??
            const <HomeGridItem>[])
      if (item.app case final app?) (id: app.id, names: _names(app)),
  ];
  final roots = ref.watch(runtimePathsProvider).iconRoots();
  return Isolate.run(() => _find(roots, pack, apps));
});

Map<String, String> _find(
  List<String> roots,
  String pack,
  List<({String id, List<String> names})> apps,
) {
  final wanted = {for (final app in apps) ...app.names};
  final files = <String, String>{};
  for (final theme in _withParents(roots, pack)) {
    for (final folder in theme.folders) {
      final directory = Directory('${theme.path}/$folder');
      if (!directory.existsSync()) continue;
      for (final entry in directory.listSync(followLinks: false)) {
        final file = entry.path.substring(entry.path.lastIndexOf('/') + 1);
        final dot = file.lastIndexOf('.');
        if (dot <= 0 || !const {'.svg', '.png'}.contains(file.substring(dot))) {
          continue;
        }
        final name = file.substring(0, dot).toLowerCase();
        if (wanted.contains(name)) files.putIfAbsent(name, () => entry.path);
      }
    }
  }
  final pictures = <String, String>{};
  for (final app in apps) {
    for (final name in app.names) {
      if (files[name] case final file? when File(file).existsSync()) {
        pictures[app.id] = file;
        break;
      }
    }
  }
  return pictures;
}

/// The theme and those it builds on, without the ones that are no one's style.
List<_Index> _withParents(List<String> roots, String pack) {
  final themes = <_Index>[];
  final seen = <String>{};
  final next = [pack];
  while (next.isNotEmpty) {
    final id = next.removeAt(0);
    if (IconPack._base.contains(id) || !seen.add(id)) continue;
    for (final root in roots) {
      final theme = _Index.read('$root/icons/$id');
      if (theme == null) continue;
      themes.add(theme);
      next.addAll(theme.parents);
      break;
    }
  }
  return themes;
}

/// What a theme's `index.theme` says about application icons.
final class _Index {
  const _Index({
    required this.path,
    required this.name,
    required this.hidden,
    required this.parents,
    required this.folders,
  });

  static _Index? read(String path) {
    final List<String> lines;
    try {
      lines = File('$path/index.theme').readAsLinesSync();
    } on FileSystemException {
      return null;
    }
    String? name;
    var hidden = false;
    var parents = const <String>[];
    final folders = <String, int>{};
    String section = '';
    var applications = false;
    var size = 0;
    void close() {
      // Folders for doubled screens hold the same files again.
      if (applications && !section.contains(RegExp('symbolic|@'))) {
        folders[section] = size;
      }
      applications = false;
      size = 0;
    }

    for (final line in lines) {
      if (line.startsWith('[') && line.endsWith(']')) {
        close();
        section = line.substring(1, line.length - 1);
        continue;
      }
      final equals = line.indexOf('=');
      if (equals < 0) continue;
      final value = line.substring(equals + 1).trim();
      switch (line.substring(0, equals).trim()) {
        case 'Name' when section == 'Icon Theme':
          name = value;
        case 'Hidden' when section == 'Icon Theme':
          hidden = value == 'true';
        case 'Inherits' when section == 'Icon Theme':
          parents = [for (final parent in value.split(',')) parent.trim()];
        case 'Context':
          applications = value == 'Applications';
        case 'Size':
          size = int.tryParse(value) ?? 0;
      }
    }
    close();
    return _Index(
      path: path,
      name: name,
      hidden: hidden,
      parents: parents,
      folders: folders.keys.toList()
        ..sort((a, b) => folders[b]!.compareTo(folders[a]!)),
    );
  }

  final String path;
  final String? name;
  final bool hidden;
  final List<String> parents;

  /// The folders with application icons, the largest icons first.
  final List<String> folders;
}

/// The names a pack may have [app] under, the surest first.
List<String> _names(DesktopApp app) {
  final id = app.id.toLowerCase().replaceFirst(RegExp(r'\.desktop$'), '');
  final icon = app.icon?.toLowerCase() ?? '';
  final windowClass = app.startupWmClass?.toLowerCase() ?? '';
  final name = app.name.toLowerCase();
  final last = id.substring(id.lastIndexOf('.') + 1);
  final names = <String>{
    if (!icon.contains('/')) icon.replaceFirst(RegExp(r'\.(svg|png|xpm)$'), ''),
    id,
    windowClass,
    name.replaceAll(' ', '-'),
    name.replaceAll(' ', ''),
    ...?_usual[name],
    last,
    ...?_usual[last],
  };
  return [
    for (final name in names)
      if (name.isNotEmpty) name,
  ];
}

/// The names icon themes usually have for what most systems have an application
/// for, in lower case.
const _usual = {
  'browser': ['web-browser'],
  'calculator': ['accessories-calculator'],
  'calendar': ['office-calendar'],
  'calls': _phone,
  'camera': ['accessories-camera', 'org.gnome.snapshot'],
  'clock': ['preferences-system-time'],
  'contacts': ['x-office-address-book'],
  'email': ['internet-mail'],
  'files': ['system-file-manager'],
  'gallery': ['multimedia-photo-viewer'],
  'mail': ['internet-mail'],
  'messages': ['internet-chat'],
  'music': ['multimedia-audio-player'],
  'notes': ['accessories-text-editor'],
  'packages': ['system-software-install'],
  'phone': _phone,
  'photos': ['multimedia-photo-viewer'],
  'sensors': ['utilities-system-monitor'],
  'settings': ['preferences-system'],
  'store': ['system-software-install'],
  'terminal': ['utilities-terminal'],
  'vector5': ['web-browser'],
};

const _phone = ['org.gnome.calls', 'plasma-mobile-phone'];
