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
import 'src/battery.dart';
import 'src/level.dart';
import 'src/lock_clock.dart';
import 'src/seek_bar.dart';

/// Denial's own theme engine. For each piece of the shell the user picks
/// Denial's drawing or one of the [ShellComponent]s for it: those that come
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
  ];

  /// The choice that keeps Denial's drawing.
  static const String _original = 'denial';

  /// The components for each piece, in the order the pieces first come.
  Map<ShellPiece, List<ShellComponent>> get _choices {
    final choices = <ShellPiece, List<ShellComponent>>{};
    for (final component in [..._own, ...components]) {
      (choices[component.drawing.piece] ??= []).add(component);
    }
    return choices;
  }

  static ChoiceOption _option(ShellPiece piece) =>
      ChoiceOption('denial_mix.${piece.id}', initial: _original);

  @override
  ShellLook look(Ref ref) {
    final pieces = <ShellPieceDrawing>[];
    for (final MapEntry(key: piece, value: components) in _choices.entries) {
      final chosen = ref.watch(
        shellSettingsProvider.select(_option(piece).read),
      );
      var drawing = components
          .where((component) => component.id == chosen)
          .firstOrNull
          ?.drawing;
      if (piece == ShellPieces.appIcon) {
        drawing = AppIcons.drawing(ref, drawing);
      }
      if (drawing != null) pieces.add(drawing);
    }
    return ShellLook(pieces: pieces);
  }

  @override
  String get id => 'denial_mix.settings';

  @override
  String title(BuildContext context) => 'Mix';

  @override
  List<SettingsRow> rows(BuildContext context) => [
    for (final MapEntry(key: piece, value: components) in _choices.entries) ...[
      SettingsRow(
        _option(piece),
        label: piece.title(context),
        choices: {
          _original: context.l10n.themeOriginal,
          for (final component in components)
            component.id: component.name(context),
        },
      ),
      if (piece == ShellPieces.appIcon) ...AppIcons.rows(context),
    ],
  ];
}
