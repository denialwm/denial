import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/settings.dart' show shellSettingsProvider;

import 'phone_desk.dart';
import 'reference_shell_metrics.dart';
import 'reference_shell_profile.dart';

/// What the keyboard's size follows beside the view. The mobile shell follows
/// the user's `osk.split`; the desktop's keyboard always splits, the input
/// deck's touchpad standing between its halves. `osk.height` holds for both;
/// the input deck has a height of its own.
final oskShapeProvider = Provider<OskShape>((ref) {
  final (split, height) = ref.watch(
    shellSettingsProvider.select(
      (settings) => (settings.osk.split, settings.osk.height),
    ),
  );
  final desktop =
      ref.watch(effectiveShellPresentationProvider) ==
      ReferenceShellProfile.desktop;
  return (split: desktop || split, height: height);
});
