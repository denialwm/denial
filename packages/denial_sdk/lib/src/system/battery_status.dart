import 'package:meta/meta.dart';

/// Immutable snapshot of the device battery.
@immutable
class BatteryStatus {
  const BatteryStatus({
    required this.capacity,
    required this.charging,
    this.held = false,
  });

  static const BatteryStatus unknown = BatteryStatus(
    capacity: null,
    charging: false,
  );

  /// Percentage in `[0, 100]`, or null when unavailable.
  final int? capacity;
  final bool charging;

  /// Plugged in and not charging: the device runs from the charger and the
  /// battery keeps its charge, as bypass charging or a reached charge limit
  /// asks.
  final bool held;

  String get label {
    final percent = capacity == null ? '--' : '$capacity%';
    return charging ? '$percent in carica' : percent;
  }

  @override
  bool operator ==(Object other) =>
      other is BatteryStatus &&
      other.capacity == capacity &&
      other.charging == charging &&
      other.held == held;

  @override
  int get hashCode => Object.hash(capacity, charging, held);
}
