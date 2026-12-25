import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/theme_engine.dart';

/// Holds an application's icon in the shell. Everything that shows one uses
/// this, so a theme changes them all; symbols that are not an application's,
/// such as the system tray's, stay outside.
class AppIconSlot extends ConsumerWidget {
  const AppIconSlot({
    super.key,
    this.app,
    required this.path,
    this.symbol,
    required this.original,
  });

  /// Found by [path] where the place does not know it.
  final DesktopApp? app;
  final String? path;
  final IconData? symbol;
  final Widget original;

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    var app = this.app;
    final path = this.path;
    if (app == null &&
        path != null &&
        ShellPieceSlot.drawn(ref, ShellPieces.appIcon)) {
      app = ref.watch(appsByIconProvider.select((apps) => apps[path]));
    }
    return ShellPieceSlot(
      piece: ShellPieces.appIcon,
      facts: AppIconFacts(app: app, path: path, symbol: symbol),
      original: original,
    );
  }
}

/// The installed applications by their icon's file.
final appsByIconProvider = Provider<Map<String, DesktopApp>>((ref) {
  ref.watch(
    homeGridControllerProvider.select(
      (home) => (home.value?.slots, home.value?.offHome),
    ),
  );
  final apps = <String, DesktopApp>{};
  for (final item
      in ref.read(homeGridControllerProvider).value?.catalog ??
          const <HomeGridItem>[]) {
    if (item.app case final app? when app.iconPath != null) {
      apps.putIfAbsent(app.iconPath!, () => app);
    }
  }
  return apps;
});
