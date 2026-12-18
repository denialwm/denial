import 'package:path/path.dart' as p;

import '../../models/denial_window.dart';
import '../../platform/denial_bridge.dart';
import '../models/desktop_app.dart';
import 'desktop_exec_parser.dart';

class AppLauncher {
  const AppLauncher({
    required this._bridge,
    this._execParser = const DesktopExecParser(),
  });

  final DenialBridge _bridge;
  final DesktopExecParser _execParser;

  static const Set<String> _genericIconNames = <String>{
    'application-default',
    'applications-system-symbolic',
    'network-wired',
  };

  List<String> expectedWindowAppIds(DesktopApp app) {
    final candidates = <String>{};

    void add(String? value) {
      final candidate = value?.trim();
      if (candidate != null && candidate.isNotEmpty) {
        candidates.add(candidate);
      }
    }

    add(app.id);
    if (app.id.toLowerCase().endsWith('.desktop')) {
      add(app.id.substring(0, app.id.length - '.desktop'.length));
    }
    add(app.startupWmClass);

    final icon = app.icon;
    if (icon != null && !_genericIconNames.contains(icon.toLowerCase())) {
      add(icon);
    }

    final argv = _execParser.parse(app.exec, app);
    final executable = _executableFrom(argv);
    if (executable != null) {
      add(p.basename(executable));
    }

    return List<String>.unmodifiable(candidates);
  }

  DenialWindow? findOpenWindow(DesktopApp app, Iterable<DenialWindow> windows) {
    final expected = expectedWindowAppIds(app).map(_normalizeIdentity).toSet();
    for (final window in windows) {
      if (window.isUserApp &&
          expected.contains(_normalizeIdentity(window.appId))) {
        return window;
      }
    }
    return null;
  }

  bool usesLegacyTextInput(DesktopApp app) {
    return app.categories.any(
      (category) => category.toLowerCase() == 'terminalemulator',
    );
  }

  Future<bool> launch(DesktopApp app, {int? launchRequestId}) async {
    final argv = _execParser.parse(app.exec, app);
    if (argv.isEmpty) {
      return false;
    }

    return _bridge.launchDesktopApplication(
      app.id,
      argv,
      launchRequestId: launchRequestId,
    );
  }

  /// Runs one of [app]'s own shortcuts. Its command takes the field codes
  /// the entry's own `Exec` takes, and its windows count as [app]'s.
  Future<bool> launchAction(
    DesktopApp app,
    DesktopAppAction action, {
    int? launchRequestId,
  }) async {
    final argv = _execParser.parse(action.exec, app);
    if (argv.isEmpty) {
      return false;
    }

    return _bridge.launchDesktopApplication(
      app.id,
      argv,
      launchRequestId: launchRequestId,
    );
  }

  String? _executableFrom(List<String> argv) {
    if (argv.isEmpty) {
      return null;
    }
    var index = 0;
    final first = p.basename(argv.first);
    if (first == 'env') {
      index = 1;
      while (index < argv.length) {
        final value = argv[index];
        if (!value.startsWith('-') && !value.contains('=')) {
          break;
        }
        index += 1;
      }
    }
    return index < argv.length ? argv[index] : null;
  }

  String _normalizeIdentity(String value) => value.trim().toLowerCase();
}
