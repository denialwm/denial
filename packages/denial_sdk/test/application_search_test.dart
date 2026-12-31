import 'package:denial_sdk/applications.dart';
import 'package:test/test.dart';

typedef _App = ({String name, String metadata, String description});

_App _app(String name, {String metadata = '', String description = ''}) =>
    (name: name, metadata: metadata, description: description);

List<String> _find(List<_App> apps, String query) => [
  for (final app in searchApplications(
    apps,
    query,
    nameOf: (app) => app.name,
    metadataOf: (app) => app.metadata,
    descriptionOf: (app) => app.description,
  ))
    app.name,
];

void main() {
  test('names come before what else an entry says', () {
    final apps = [
      _app('AULA F75 Max', metadata: 'settings;hardwaresettings;'),
      _app('Droidloom', description: 'android settings and apps'),
      _app('Fcitx 5 Configuration', metadata: 'settings;'),
      _app('Presetter'),
      _app('Qt6 Settings', metadata: 'settings;qt;'),
      _app('Settings', metadata: 'settings;'),
      _app('Terminal', metadata: 'system;'),
    ];
    for (final query in ['sett', 'Sett', ' sett ']) {
      expect(_find(apps, query), [
        'Settings',
        'Qt6 Settings',
        'Presetter',
        'AULA F75 Max',
        'Fcitx 5 Configuration',
        'Droidloom',
      ]);
    }
  });

  test('equal answers keep their order and an empty search finds all', () {
    final apps = [_app('Files'), _app('Calculator'), _app('Firefox')];
    expect(_find(apps, 'fi'), ['Files', 'Firefox']);
    expect(_find(apps, ' '), ['Files', 'Calculator', 'Firefox']);
    expect(_find(apps, 'zz'), isEmpty);
  });
}
