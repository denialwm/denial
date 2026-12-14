/// Canonical power-profile identifiers.
abstract final class PowerProfile {
  static const String powerSave = 'power-save';
  static const String balanced = 'balanced';
  static const String performance = 'performance';

  /// The cycle order, from the least power to the most.
  static const List<String> _cycle = [powerSave, balanced, performance];

  /// Cycles power-save -> balanced -> performance -> power-save, skipping
  /// the profiles a service does not offer. [available] is the service's
  /// offer in canonical identifiers; empty means unknown, so every profile
  /// takes its turn. A service offering only [current] keeps it.
  static String next(
    String current, [
    Iterable<String> available = const <String>[],
  ]) {
    final offered = available.toSet();
    final index = _cycle.indexOf(current);
    for (var step = 1; step <= _cycle.length; step++) {
      final candidate = _cycle[(index + step) % _cycle.length];
      if (offered.isEmpty || offered.contains(candidate)) {
        return candidate;
      }
    }
    return current;
  }

  static String? normalize(String? value) => switch ((value ?? '').trim()) {
    'power-save' || 'power-saver' || 'powersave' || 'power_save' => powerSave,
    'performance' => performance,
    'balanced' => balanced,
    _ => null,
  };
}
