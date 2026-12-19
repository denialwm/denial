import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/settings.dart' show shellSettingsProvider;

import 'phone_desk.dart';
import 'reference_shell_profile.dart';

/// Whether a keyboard wide enough for it splits in two halves
/// ([ReferenceShellMetrics.oskSplit]). The mobile shell follows the user's
/// `osk.split`; the desktop's keyboard always splits, the input deck's
/// touchpad standing between its halves.
final oskSplitProvider = Provider<bool>((ref) {
  if (ref.watch(effectiveShellPresentationProvider) ==
      ReferenceShellProfile.desktop) {
    return true;
  }
  return ref.watch(
    shellSettingsProvider.select((settings) => settings.osk.split),
  );
});
