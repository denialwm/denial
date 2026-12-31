import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/settings.dart' show shellSettingsProvider;

import 'reference_shell_metrics.dart';

/// What the keyboard's size follows beside the view: the user's `osk.split`
/// and `osk.height`, on the phone and in desktop mode alike. The input deck
/// never splits and has a height of its own.
final oskShapeProvider = Provider<OskShape>(
  (ref) => ref.watch(
    shellSettingsProvider.select(
      (settings) => (split: settings.osk.split, height: settings.osk.height),
    ),
  ),
);
