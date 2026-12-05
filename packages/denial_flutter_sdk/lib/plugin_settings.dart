/// A plugin's own options, kept in Denial's settings and shown in Settings.
library;

import 'package:denial_sdk/composition.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'settings.dart';

/// A page in Settings with a plugin's options. Settings draws it and the
/// user's choice reaches the running shell at once.
@ExtensionPoint(cardinality: ContributionCardinality.zeroOrMore)
abstract interface class ShellSettingsPage {
  /// Unique, package-qualified identity, e.g. `my_plugin.settings`.
  String get id;

  String title(BuildContext context);

  List<SettingsRow> rows(BuildContext context);
}

/// One option on a [ShellSettingsPage], in the user's language.
@immutable
final class SettingsRow {
  const SettingsRow(
    this.option, {
    required this.label,
    this.description = '',
    this.choices = const {},
  });

  final PluginOption<Object> option;
  final String label;
  final String description;

  /// A [ChoiceOption]'s values, in order, each with what Settings calls it.
  final Map<String, String> choices;
}

/// A value the user can change. Declare it once as a constant and read it
/// where it is used.
@immutable
sealed class PluginOption<T extends Object> {
  const PluginOption(this.id, {required this.initial});

  /// Unique, package-qualified identity, e.g. `my_plugin.showSeconds`.
  final String id;

  /// The value until the user picks one.
  final T initial;

  /// [value] if it is one this option can have, else null.
  T? accept(Object? value);

  T read(ShellSettings settings) =>
      accept(settings.plugins.values[id]) ?? initial;

  /// The value, rebuilding the widget when it changes.
  T watch(WidgetRef ref) => ref.watch(shellSettingsProvider.select(read));

  void save(WidgetRef ref, T value) =>
      ref.read(shellSettingsProvider.notifier).setPluginOption(id, value);
}

final class SwitchOption extends PluginOption<bool> {
  const SwitchOption(super.id, {super.initial = false});

  @override
  bool? accept(Object? value) => value is bool ? value : null;
}

final class SliderOption extends PluginOption<double> {
  const SliderOption(
    super.id, {
    required super.initial,
    required this.min,
    required this.max,
    this.step,
    this.unit = '',
  });

  final double min;
  final double max;

  /// The distance between two values the slider stops at.
  final double? step;

  /// Shown after the value, e.g. `%`.
  final String unit;

  @override
  double? accept(Object? value) =>
      value is num && value >= min && value <= max ? value.toDouble() : null;
}

final class ChoiceOption extends PluginOption<String> {
  const ChoiceOption(super.id, {required super.initial});

  @override
  String? accept(Object? value) => value is String ? value : null;
}

final class TextOption extends PluginOption<String> {
  const TextOption(super.id, {super.initial = ''});

  @override
  String? accept(Object? value) => value is String ? value : null;
}
