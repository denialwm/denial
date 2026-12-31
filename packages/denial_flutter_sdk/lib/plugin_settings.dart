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

  List<SettingsEntry> rows(BuildContext context);
}

/// One row on a [ShellSettingsPage], in the user's language.
@immutable
sealed class SettingsEntry {
  const SettingsEntry({required this.label, this.description = ''});

  final String label;
  final String description;
}

/// A row that opens a page of its own, for options that belong together.
final class SettingsSubpage extends SettingsEntry {
  const SettingsSubpage(
    this.id, {
    required super.label,
    super.description,
    this.on,
    required this.rows,
  });

  /// Unique, package-qualified identity, as [ShellSettingsPage.id].
  final String id;

  /// Turns what the page is about on and off. It comes first on the page, the
  /// row that opens the page says how it is, and [rows] show while it is on.
  final SwitchOption? on;

  final List<SettingsRow> rows;
}

/// A row with one option.
final class SettingsRow extends SettingsEntry {
  const SettingsRow(
    this.option, {
    required super.label,
    super.description,
    this.choices = const {},
    this.noColor = '',
  });

  final PluginOption<Object?> option;

  /// A [ChoiceOption]'s values, in order, each with what Settings calls it.
  final Map<String, String> choices;

  /// What Settings calls a [ColorOption] without a color, such as "Accent
  /// color". The user can go back to it.
  final String noColor;
}

/// A value the user can change. Declare it once as a constant and read it
/// where it is used.
@immutable
sealed class PluginOption<T extends Object?> {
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
      ref.read(shellSettingsProvider.notifier).setPluginOption(id, keep(value));

  /// [value] as the settings document has it.
  Object keep(T value) => value!;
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

/// A color the user picks on a wheel, or black, or white; null while they have
/// picked none. The plugin then uses one of its own, and names it in
/// [SettingsRow.noColor].
final class ColorOption extends PluginOption<Color?> {
  const ColorOption(super.id) : super(initial: null);

  static final RegExp _hex = RegExp(r'^#[0-9a-fA-F]{6}$');

  @override
  Color? accept(Object? value) => value is String && _hex.hasMatch(value)
      ? Color(0xFF000000 | int.parse(value.substring(1), radix: 16))
      : null;

  @override
  Object keep(Color? value) => value == null
      ? ''
      : '#${(value.toARGB32() & 0xFFFFFF).toRadixString(16).padLeft(6, '0')}';
}
