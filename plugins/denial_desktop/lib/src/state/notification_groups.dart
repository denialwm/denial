import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/state.dart';

/// Stacked notification groups the user opened, by group key. The shade and
/// the notification center share it; a group that stops stacking folds.
final expandedNotificationGroupsProvider =
    NotifierProvider<ExpandedNotificationGroups, Set<String>>(
      ExpandedNotificationGroups.new,
    );

class ExpandedNotificationGroups extends Notifier<Set<String>> {
  @override
  Set<String> build() {
    ref.listen(desktopNotificationsProvider.select((state) => state.groups), (
      _,
      groups,
    ) {
      final stacked = {
        for (final group in groups)
          if (group.stacked) group.key,
      };
      if (!state.every(stacked.contains)) {
        state = Set.unmodifiable(state.where(stacked.contains));
      }
    });
    return const {};
  }

  void expand(String groupKey) =>
      state = Set.unmodifiable({...state, groupKey});

  void collapse(String groupKey) =>
      state = Set.unmodifiable({...state}..remove(groupKey));
}

/// The lock-open request for the playing media's app, beside group keys.
/// No notification group key contains a NUL after `media`.
const mediaPlayerOpenKey = 'media\u0000player';

const _appOpenPrefix = 'app\u0000';

/// The lock-open request for the app of a desktop entry, and that entry back
/// from it; null for every other request.
String lockOpenAppKey(String desktopEntry) => '$_appOpenPrefix$desktopEntry';
String? lockOpenApp(String? key) =>
    key != null && key.startsWith(_appOpenPrefix)
    ? key.substring(_appOpenPrefix.length)
    : null;

/// What the lock screen asked to open once the session unlocks: a group's
/// key, [mediaPlayerOpenKey] or [lockOpenAppKey].
final lockNotificationOpenProvider =
    NotifierProvider<LockNotificationOpen, String?>(LockNotificationOpen.new);

class LockNotificationOpen extends Notifier<String?> {
  @override
  String? build() => null;

  void request(String groupKey) => state = groupKey;

  void clear() => state = null;
}
