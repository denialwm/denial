import 'package:denial_flutter_sdk/state.dart';

/// One row of notification history: a notification, a stacked group, or the
/// header above an opened group's members.
sealed class NotificationHistoryRow {
  const NotificationHistoryRow();

  /// Stable across rebuilds, for the row's widget key.
  Object get key;
}

final class NotificationRow extends NotificationHistoryRow {
  const NotificationRow(this.record, {this.group});

  final DesktopNotificationRecord record;

  /// The opened group it is in.
  final DesktopNotificationGroup? group;

  @override
  Object get key => record.notification.id;
}

final class NotificationGroupRow extends NotificationHistoryRow {
  const NotificationGroupRow(this.group);

  final DesktopNotificationGroup group;

  /// Its newest notification's: opened, the group's card becomes that one.
  @override
  Object get key => group.newest.notification.id;
}

final class NotificationGroupHeaderRow extends NotificationHistoryRow {
  const NotificationGroupHeaderRow(this.group);

  final DesktopNotificationGroup group;

  @override
  Object get key => 'header\u0000${group.key}';
}

/// History rows, newest first. A stacked group shows as one card unless its
/// key is in [expanded]. One in [moving] is on its way open or closed, and has
/// the rows of both, though of its members no more than [reach]: the others
/// are out of sight meanwhile.
List<NotificationHistoryRow> notificationHistoryRows(
  List<DesktopNotificationGroup> groups,
  Set<String> expanded, {
  Iterable<String> moving = const [],
  int reach = 0,
}) {
  return [
    for (final group in groups)
      if (!group.stacked)
        NotificationRow(group.newest)
      else if (moving.contains(group.key)) ...[
        NotificationGroupHeaderRow(group),
        expanded.contains(group.key)
            ? NotificationRow(group.newest, group: group)
            : NotificationGroupRow(group),
        for (final record in group.members.skip(1).take(reach))
          NotificationRow(record, group: group),
      ] else if (!expanded.contains(group.key))
        NotificationGroupRow(group)
      else ...[
        NotificationGroupHeaderRow(group),
        for (final record in group.members)
          NotificationRow(record, group: group),
      ],
  ];
}
