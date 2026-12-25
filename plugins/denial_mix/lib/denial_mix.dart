@Plugin()
library;

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/plugin_settings.dart';
import 'package:denial_flutter_sdk/settings.dart' show shellSettingsProvider;
import 'package:denial_flutter_sdk/theme_engine.dart';
import 'package:denial_sdk/composition.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'src/app_icons.dart';
import 'src/app_motions.dart';
import 'src/battery.dart';
import 'src/home_arrivals.dart';
import 'src/island.dart';
import 'src/level.dart';
import 'src/lock_clock.dart';
import 'src/seek_bar.dart';
import 'src/unlock_motions.dart';

/// Denial's own theme engine. For each part of the shell the user picks
/// Denial's own or one of the [ShellComponent]s for it: those that come
/// with Mix, then those of the other plugins.
@Provides(ShellThemeEngine)
@Provides(ShellSettingsPage)
final class Mix extends ShellThemeEngine implements ShellSettingsPage {
  const Mix({this.components = const []});

  /// The other plugins' components.
  final List<ShellComponent> components;

  static const List<ShellComponent> _own = [
    ...ShapedAppIcon.all,
    SlimLevel(),
    DialClock(),
    RingBattery(),
    WaveSeekBar(),
    GlowSeekBar(),
    SlimSeekBar(),
    ...AppMotions.values,
    ...UnlockMotions.values,
    ...HomeArrivals.values,
  ];

  /// The choice that keeps Denial's own.
  static const String _original = 'denial';

  /// The components for each part, in the order the parts first come.
  Map<ThemePart, List<ShellComponent>> get _choices {
    final choices = <ThemePart, List<ShellComponent>>{};
    for (final component in [..._own, ...components]) {
      (choices[component.change.part] ??= []).add(component);
    }
    return choices;
  }

  static ChoiceOption _option(ThemePart part) =>
      ChoiceOption('denial_mix.${part.id}', initial: _original);

  @override
  ShellLook look(Ref ref) {
    final changes = <ThemePart, ShellChange>{};
    for (final MapEntry(key: part, value: components) in _choices.entries) {
      final chosen = ref.watch(
        shellSettingsProvider.select(_option(part).read),
      );
      var change = components
          .where((component) => component.id == chosen)
          .firstOrNull
          ?.change;
      if (part == ShellPieces.appIcon) change = AppIcons.change(ref, change);
      if (change != null) changes[part] = change;
    }
    if (ref.watch(islandOnProvider)) {
      changes[ShellPieces.topOverlay] ??= Island.change;
    }
    // Denial's lock screen pulls home up behind it. Home stays where it is when
    // what is on it comes to its places on its own.
    if (changes.containsKey(ShellMotions.homeArrival)) {
      changes[ShellMotions.unlock] ??= UnlockMotions.curtain.change;
    }
    return ShellLook(changes: [...changes.values]);
  }

  @override
  String get id => 'denial_mix.settings';

  @override
  String title(BuildContext context) => 'Mix';

  @override
  List<SettingsEntry> rows(BuildContext context) => [
    Island.page(context),
    for (final MapEntry(key: part, value: components) in _choices.entries) ...[
      SettingsRow(
        _option(part),
        label: part.title(context),
        description: switch (part) {
          ShellPieces.topOverlay ||
          ShellMotions.apps ||
          ShellMotions.unlock ||
          ShellMotions.homeArrival => context.l10n.themeOnHandhelds,
          _ => '',
        },
        choices: {
          // The island has a switch of its own.
          _original: part == ShellPieces.topOverlay
              ? title(context)
              : context.l10n.themeOriginal,
          for (final component in components)
            component.id: component.name(context),
        },
      ),
      if (part == ShellPieces.appIcon) ...AppIcons.rows(context),
    ],
  ];
}
