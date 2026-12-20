import 'dart:io';

import 'package:flutter/widgets.dart';

/// Builds the view that takes the PIN while the encrypted home is locked.
/// It calls [unlocked] once the PIN has unlocked the session.
typedef EncryptedHomeUnlockView = Widget Function(VoidCallback unlocked);

/// The first unlock of an encrypted home after boot.
///
/// Until the PIN is typed the person's files cannot be read, so the shell
/// itself cannot start: Denial shows only the view a shell registers here.
/// Once the PIN unlocks the home, the shell starts in the same engine and
/// reads the files as it does on any start.
abstract final class EncryptedHome {
  /// The phone's encryption service keeps this file while the home is locked.
  static const String lockedMarker = '/run/phonewave-encryption/locked';

  static EncryptedHomeUnlockView? _unlockView;

  /// Registers the shell's unlock view, before the shell starts.
  static void useUnlockView(EncryptedHomeUnlockView view) {
    _unlockView = view;
  }

  /// The registered view when the home is locked now, else null.
  static EncryptedHomeUnlockView? get lockedView {
    final view = _unlockView;
    if (view == null || !File(lockedMarker).existsSync()) {
      return null;
    }
    return view;
  }
}
