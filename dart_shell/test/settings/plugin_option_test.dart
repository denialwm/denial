import 'package:denial_flutter_sdk/plugin_settings.dart';
import 'package:denial_flutter_sdk/src/settings/settings_controller.dart';
import 'package:denial_flutter_sdk/src/settings/settings_store.dart';
import 'package:denial_flutter_sdk/src/settings/shell_settings.dart';
import 'package:flutter/painting.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

const _first = SwitchOption('example.first');
const _second = SwitchOption('example.second');

final class _Store implements SettingsStore {
  ShellSettings saved = ShellSettings.fromJson(<String, dynamic>{
    'plugins': <String, dynamic>{_first.id: false},
  });

  @override
  Future<ShellSettings?> read() async => saved;

  @override
  Future<void> write(ShellSettings settings) async => saved = settings;
}

void main() {
  test('plugin options save, also when they change again at once', () async {
    final store = _Store();
    final container = ProviderContainer(
      overrides: [settingsStoreProvider.overrideWithValue(store)],
    );
    addTearDown(container.dispose);
    final controller = container.read(shellSettingsProvider.notifier);

    // One before the saved settings arrive, then two before they are written.
    controller.setPluginOption(_second.id, true);
    await controller.flush();
    controller.setPluginOption(_first.id, true);
    controller.setPluginOption(_second.id, false);
    await controller.flush();

    expect(_first.read(store.saved), isTrue);
    expect(_second.read(store.saved), isFalse);
    expect(container.read(shellSettingsProvider).plugins, store.saved.plugins);
  });

  test('a color option is a color, or none until one is picked', () {
    const option = ColorOption('example.color');
    Color? read(Object value) => option.read(
      ShellSettings.fromJson(<String, dynamic>{
        'plugins': <String, dynamic>{option.id: value},
      }),
    );

    expect(option.read(const ShellSettings()), isNull);
    for (final hex in ['#000000', '#ffffff', '#0a4fe1']) {
      expect(option.keep(read(hex)), hex);
    }
    expect(read('#0a4fe1'), const Color(0xFF0A4FE1));
    expect(read(option.keep(null)), isNull);
    for (final wrong in ['0a4fe1', '#0a4f', '#0a4fzz', 7, true]) {
      expect(read(wrong), isNull);
    }
  });
}
