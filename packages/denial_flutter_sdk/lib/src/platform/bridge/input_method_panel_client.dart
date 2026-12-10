import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';

import 'context.dart';

/// One input method of fcitx5's current group.
@immutable
class DenialInputMethod {
  const DenialInputMethod({
    required this.name,
    required this.label,
    this.short = '',
    this.layout = 'us',
    this.variant = '',
  });

  static DenialInputMethod? fromJson(Object? json) {
    if (json is! Map<String, dynamic>) return null;
    final name = json['name'];
    final label = json['label'];
    if (name is! String || name.isEmpty || label is! String) return null;
    String text(String key, String fallback) {
      final value = json[key];
      return value is String ? value : fallback;
    }

    return DenialInputMethod(
      name: name,
      label: label,
      short: text('short', ''),
      layout: text('layout', 'us'),
      variant: text('variant', ''),
    );
  }

  /// fcitx's name for it, such as `pinyin` or `keyboard-ru`.
  final String name;

  /// What the space bar shows: `拼音`, `English (US)`.
  final String label;

  /// fcitx's short label: `拼`, `en`.
  final String short;

  /// The XKB layout and variant its letters follow.
  final String layout;
  final String variant;

  @override
  bool operator ==(Object other) =>
      other is DenialInputMethod &&
      other.name == name &&
      other.label == label &&
      other.short == short &&
      other.layout == layout &&
      other.variant == variant;

  @override
  int get hashCode => Object.hash(name, label, short, layout, variant);
}

/// What an input method composes, for the keyboard's suggestion strip:
/// fcitx5's candidates and the text they come from, from `deniald`'s
/// `denial/input_method_panel_state` channel; and fcitx5's input methods,
/// for the keyboard's language key.
@immutable
class DenialInputMethodPanel {
  const DenialInputMethodPanel({
    this.candidates = const [],
    this.previous = false,
    this.next = false,
    this.cursor = -1,
    this.preedit = '',
    this.methods = const [],
    this.current = '',
  });

  static const empty = DenialInputMethodPanel();

  factory DenialInputMethodPanel.fromJson(Map<String, dynamic> json) {
    final candidates = json['candidates'];
    final cursor = json['cursor'];
    final preedit = json['preedit'];
    final methods = json['methods'];
    final current = json['current'];
    return DenialInputMethodPanel(
      candidates: candidates is List
          ? List<String>.unmodifiable(candidates.whereType<String>())
          : const [],
      previous: json['previous'] == true,
      next: json['next'] == true,
      cursor: cursor is int ? cursor : -1,
      preedit: preedit is String ? preedit : '',
      methods: methods is List
          ? List<DenialInputMethod>.unmodifiable(
              methods.map(DenialInputMethod.fromJson).nonNulls,
            )
          : const [],
      current: current is String ? current : '',
    );
  }

  /// The words to pick from; an index picks that one.
  final List<String> candidates;

  /// Earlier or later pages of candidates exist.
  final bool previous;
  final bool next;

  /// The candidate Space would pick, or -1.
  final int cursor;

  /// What the input method composes from, such as pinyin.
  final String preedit;

  /// fcitx's input methods, in its group's order, and the active one's name.
  final List<DenialInputMethod> methods;
  final String current;

  bool get composing => candidates.isNotEmpty || preedit.isNotEmpty;

  /// The active input method, when fcitx names one of its group.
  DenialInputMethod? get currentMethod {
    for (final method in methods) {
      if (method.name == current) return method;
    }
    return null;
  }

  /// The input method after the active one, wrapping around.
  DenialInputMethod? get nextMethod {
    if (methods.length < 2) return null;
    final index = methods.indexWhere((method) => method.name == current);
    return methods[(index + 1) % methods.length];
  }

  @override
  bool operator ==(Object other) =>
      other is DenialInputMethodPanel &&
      listEquals(other.candidates, candidates) &&
      other.previous == previous &&
      other.next == next &&
      other.cursor == cursor &&
      other.preedit == preedit &&
      listEquals(other.methods, methods) &&
      other.current == current;

  @override
  int get hashCode => Object.hash(
    Object.hashAll(candidates),
    previous,
    next,
    cursor,
    preedit,
    Object.hashAll(methods),
    current,
  );
}

final class BridgeInputMethodPanelClient {
  BridgeInputMethodPanelClient(this._context);

  static const String stateChannel = 'denial/input_method_panel_state';
  static const String _controlChannel = 'denial/input_method_panel';
  static final ByteData _previousPage = ByteData.sublistView(
    Uint8List.fromList(const [1]),
  );
  static final ByteData _nextPage = ByteData.sublistView(
    Uint8List.fromList(const [2]),
  );

  final BridgeContext _context;
  final _panels = StreamController<DenialInputMethodPanel>.broadcast(
    sync: true,
  );
  DenialInputMethodPanel _current = DenialInputMethodPanel.empty;

  DenialInputMethodPanel get current => _current;
  Stream<DenialInputMethodPanel> get panels => _panels.stream;

  Future<ByteData?> handleState(ByteData? packet) async {
    if (packet == null || _panels.isClosed) return null;
    try {
      final decoded = jsonDecode(
        utf8.decode(
          packet.buffer.asUint8List(packet.offsetInBytes, packet.lengthInBytes),
        ),
      );
      if (decoded is Map<String, dynamic>) {
        final next = DenialInputMethodPanel.fromJson(decoded);
        if (next != _current) {
          _current = next;
          _panels.add(next);
        }
      }
    } on Object {
      // A malformed packet never replaces the panel.
    }
    return null;
  }

  /// Picks the candidate at [index] of [DenialInputMethodPanel.candidates].
  void select(int index) {
    if (index < 0) return;
    final packet = ByteData(5)
      ..setUint8(0, 0)
      ..setInt32(1, index, Endian.little);
    _context.platform.send(_controlChannel, packet);
  }

  /// Makes fcitx's input method [name] the active one.
  void switchTo(String name) {
    final bytes = utf8.encode(name);
    if (bytes.isEmpty || bytes.length > 256) return;
    _context.platform.send(
      _controlChannel,
      ByteData.sublistView(Uint8List.fromList([3, ...bytes])),
    );
  }

  void turnPage({required bool forward}) {
    _context.platform.send(
      _controlChannel,
      forward ? _nextPage : _previousPage,
    );
  }

  void dispose() => unawaited(_panels.close());
}
