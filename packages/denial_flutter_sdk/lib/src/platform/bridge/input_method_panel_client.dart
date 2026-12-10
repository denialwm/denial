import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';

import 'context.dart';

/// What an input method composes, for the keyboard's suggestion strip:
/// fcitx5's candidates and the text they come from, from `deniald`'s
/// `denial/input_method_panel_state` channel.
@immutable
class DenialInputMethodPanel {
  const DenialInputMethodPanel({
    this.candidates = const [],
    this.previous = false,
    this.next = false,
    this.cursor = -1,
    this.preedit = '',
  });

  static const empty = DenialInputMethodPanel();

  factory DenialInputMethodPanel.fromJson(Map<String, dynamic> json) {
    final candidates = json['candidates'];
    final cursor = json['cursor'];
    final preedit = json['preedit'];
    return DenialInputMethodPanel(
      candidates: candidates is List
          ? List<String>.unmodifiable(candidates.whereType<String>())
          : const [],
      previous: json['previous'] == true,
      next: json['next'] == true,
      cursor: cursor is int ? cursor : -1,
      preedit: preedit is String ? preedit : '',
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

  bool get composing => candidates.isNotEmpty || preedit.isNotEmpty;

  @override
  bool operator ==(Object other) =>
      other is DenialInputMethodPanel &&
      listEquals(other.candidates, candidates) &&
      other.previous == previous &&
      other.next == next &&
      other.cursor == cursor &&
      other.preedit == preedit;

  @override
  int get hashCode =>
      Object.hash(Object.hashAll(candidates), previous, next, cursor, preedit);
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

  void turnPage({required bool forward}) {
    _context.platform.send(
      _controlChannel,
      forward ? _nextPage : _previousPage,
    );
  }

  void dispose() => unawaited(_panels.close());
}
