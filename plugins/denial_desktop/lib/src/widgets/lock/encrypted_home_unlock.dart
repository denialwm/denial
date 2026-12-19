import 'dart:async' show Timer;
import 'dart:io' show File;

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/shell.dart' show EncryptedHome;
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/tokens.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'lock_screen_layer.dart' show PinKeypad;

/// The first unlock after boot on a phone whose home is encrypted: the time
/// and the PIN pad on black, and nothing that reads the home. The shell
/// starts once the PIN has unlocked it.
///
/// Digits stay here until the PIN is complete, then reach deniald as one
/// response, as on the lock screen.
class EncryptedHomeUnlock extends ConsumerStatefulWidget {
  const EncryptedHomeUnlock({required this.unlocked, super.key});

  /// The PIN unlocked the session and the home with it.
  final VoidCallback unlocked;

  @override
  ConsumerState<EncryptedHomeUnlock> createState() =>
      _EncryptedHomeUnlockState();
}

class _EncryptedHomeUnlockState extends ConsumerState<EncryptedHomeUnlock> {
  /// Without the record in the home, the length comes from the encryption
  /// service; six is a new PIN's length while it has not answered.
  static const int _defaultLength = 6;

  String _digits = '';
  String? _pending;

  /// A prompt was asked for and has not come yet. `begin` replaces the
  /// state, which reaches the listener at once: without this the listener
  /// would ask again, and again.
  bool _beginning = false;
  bool _done = false;
  DateTime _now = DateTime.now();
  Timer? _clock;

  @override
  void initState() {
    super.initState();
    _clock = Timer.periodic(const Duration(seconds: 1), (_) {
      final now = DateTime.now();
      if (now.minute != _now.minute || now.hour != _now.hour) {
        setState(() => _now = now);
      }
    });
  }

  @override
  void dispose() {
    _clock?.cancel();
    super.dispose();
  }

  /// Answers deniald's PIN prompt with the typed PIN, asking for a prompt
  /// first when none waits; hands over once the session is unlocked.
  void _drive(AuthenticationState authentication) {
    if (_done) {
      return;
    }
    // The home is open once the session is and the encryption service has
    // dropped its marker; a session not yet locked at start is not enough.
    if (authentication.synchronized &&
        !authentication.locked &&
        !File(EncryptedHome.lockedMarker).existsSync()) {
      _done = true;
      widget.unlocked();
      return;
    }
    final pending = _pending;
    if (pending == null) {
      return;
    }
    final controller = ref.read(authenticationProvider.notifier);
    final prompt = authentication.prompt;
    if (authentication.busy && prompt != null && prompt.isPin) {
      _pending = null;
      _beginning = false;
      controller.respond(pending);
    } else if (!authentication.busy && !_beginning) {
      _beginning = true;
      controller.begin();
    }
  }

  void _digit(int digit, int length) {
    final authentication = ref.read(authenticationProvider);
    if (_pending != null ||
        authentication.rateLimited ||
        _digits.length >= length) {
      return;
    }
    if (_digits.isEmpty) {
      _beginning = false;
      ref.read(authenticationProvider.notifier).clearResult();
    }
    setState(() => _digits += '$digit');
    if (_digits.length == length) {
      _pending = _digits;
      _drive(authentication);
    }
  }

  @override
  Widget build(BuildContext context) {
    ref.listen<AuthenticationState>(authenticationProvider, (previous, next) {
      final failed =
          next.resultIsError &&
          next.resultMessage != null &&
          previous?.resultMessage != next.resultMessage;
      if (failed) {
        _pending = null;
        _beginning = false;
        setState(() => _digits = '');
      }
      _drive(next);
    });
    final authentication = ref.watch(authenticationProvider);
    final length = authentication.pinLength > 0
        ? authentication.pinLength
        : _defaultLength;
    return DenialLocalizationScope(
      child: Builder(
        builder: (context) {
          final l10n = context.l10n;
          final cooldown = authentication.cooldown.inSeconds;
          final failed =
              authentication.resultIsError &&
              authentication.resultMessage != null;
          final (message, color) = authentication.rateLimited
              ? (
                  l10n.lockRetryInSeconds(cooldown < 1 ? 1 : cooldown),
                  ShellTelemetryColors.danger,
                )
              : failed && _digits.isEmpty
              ? (l10n.lockWrongPin, ShellTelemetryColors.danger)
              : (l10n.lockPinAfterRestart, ShellMediaColors.lightForeground);
          return ColoredBox(
            color: const Color(0xff000000),
            child: Padding(
              padding:
                  (MediaQuery.maybePaddingOf(context) ?? EdgeInsets.zero) +
                  const EdgeInsets.symmetric(horizontal: 24),
              child: Column(
                children: [
                  const Spacer(flex: 2),
                  Text(
                    localizedTime(context, _now),
                    style: ShellText.base.copyWith(
                      fontSize: 64,
                      fontWeight: FontWeight.w300,
                      color: ShellMediaColors.lightForeground,
                    ),
                  ),
                  const SizedBox(height: 4),
                  Text(
                    localizedLongDate(context, _now),
                    style: ShellText.base.copyWith(
                      fontSize: 16,
                      color: ShellMediaColors.lightForegroundSecondary,
                    ),
                  ),
                  const Spacer(),
                  Text(
                    message,
                    textAlign: TextAlign.center,
                    style: ShellText.base.copyWith(
                      fontSize: 16,
                      fontWeight: FontWeight.w600,
                      color: color,
                    ),
                  ),
                  const SizedBox(height: 24),
                  Flexible(
                    flex: 8,
                    child: PinKeypad(
                      length: length,
                      filled: _digits.length,
                      ink: ShellMediaColors.lightForeground,
                      deleteLabel: l10n.lockPinDelete,
                      error: failed && _digits.isEmpty,
                      enabled: _pending == null && !authentication.rateLimited,
                      onDigit: (digit) => _digit(digit, length),
                      onDelete: () {
                        if (_pending == null && _digits.isNotEmpty) {
                          setState(
                            () => _digits = _digits.substring(
                              0,
                              _digits.length - 1,
                            ),
                          );
                        }
                      },
                      onClear: () {
                        if (_pending == null) {
                          setState(() => _digits = '');
                        }
                      },
                    ),
                  ),
                  const Spacer(),
                ],
              ),
            ),
          );
        },
      ),
    );
  }
}
