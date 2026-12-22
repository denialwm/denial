/// Keeps palms off the touchpad while the keyboard is in use: a touch that
/// lands on it right after a key does nothing until the keys have rested.
class InputDeckTyping {
  static const rest = Duration(milliseconds: 300);

  final _clock = Stopwatch()..start();
  Duration? _last;

  Duration get now => _clock.elapsed;

  /// A key typed. Modifiers alone, and shortcuts, are not typing: Ctrl may be
  /// held for a click.
  void typed() => _last = now;

  bool get active {
    final last = _last;
    return last != null && now - last < rest;
  }

  /// Whether a touch that landed at [landed], during typing, may go on as an
  /// ordinary one: no key followed it, and the keys have rested.
  bool releases(Duration landed) => !active && _last! < landed;
}
