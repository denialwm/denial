import 'package:denial_desktop/src/state/reference_shell_controller.dart';
import 'package:denial_desktop/src/state/reference_shell_profile.dart';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/environment.dart';
import 'package:denial_flutter_sdk/system_services.dart';

/// Which SIM a lock is on: its path, and its slot while the phone uses two.
typedef SimKey = (String, int?);

SimKey _keyOf(MobileSimLock lock) => (lock.simPath, lock.slot);

/// "Later" on the SIM keypad: the lock screen stops asking for that SIM until
/// it leaves its locked state, so a modem restart that locks it again asks
/// again. Another locked SIM is still asked for.
final simPinDeferralProvider = NotifierProvider<SimPinDeferral, Set<SimKey>>(
  SimPinDeferral.new,
);

class SimPinDeferral extends Notifier<Set<SimKey>> {
  @override
  Set<SimKey> build() {
    ref.listen<AsyncValue<MobileNetworkSnapshot>>(mobileNetworkProvider, (
      _,
      network,
    ) {
      if (state.isEmpty) return;
      final locked = {...?network.value?.simLocks.map(_keyOf)};
      if (!locked.containsAll(state)) state = state.intersection(locked);
    });
    return const {};
  }

  void defer(MobileSimLock lock) => state = {...state, _keyOf(lock)};
}

/// The SIM whose PIN the mobile shell owes the modem: the session stays on the
/// lock screen, which shows its keypad before any device credential. With two
/// SIMs the other one's turn comes when this one is unlocked or deferred.
///
/// Setting `DENIAL_NO_SIM_PIN=1` (or starting Denial with `--no-sim-pin`)
/// suppresses the SIM PIN prompt and prevents `MobileSimLockGuard` from
/// locking the session on a locked SIM.
final pendingSimLockProvider = Provider<MobileSimLock?>((ref) {
  if (ref.watch(referenceShellProfileProvider) !=
      ReferenceShellProfile.mobile) {
    return null;
  }
  if (ref.watch(startupEnvironmentProvider).flag('DENIAL_NO_SIM_PIN')) {
    return null;
  }
  final deferred = ref.watch(simPinDeferralProvider);
  return ref
      .watch(mobileNetworkProvider)
      .value
      ?.simLocks
      .where((lock) => !deferred.contains(_keyOf(lock)))
      .firstOrNull;
});

/// Whether a SIM keypad is due, see [pendingSimLockProvider].
final simPinPendingProvider = Provider<bool>(
  (ref) => ref.watch(pendingSimLockProvider) != null,
);

/// Locks the session whenever a SIM PIN is pending, including after a native
/// fingerprint unlock: device authentication never answers or defers a SIM.
/// Unlocking the SIM never unlocks the session either.
class MobileSimLockGuard extends ConsumerStatefulWidget {
  const MobileSimLockGuard({super.key, required this.child});
  final Widget child;

  @override
  ConsumerState<MobileSimLockGuard> createState() => _MobileSimLockGuardState();
}

final _simLockDueProvider = Provider<bool>(
  (ref) =>
      ref.watch(simPinPendingProvider) &&
      !ref.watch(referenceShellProvider.select((state) => state.locked)),
);

class _MobileSimLockGuardState extends ConsumerState<MobileSimLockGuard> {
  @override
  void initState() {
    super.initState();
    ref.listenManual<bool>(_simLockDueProvider, (_, due) {
      if (due) ref.read(referenceShellProvider.notifier).lock();
    }, fireImmediately: true);
  }

  @override
  Widget build(BuildContext context) => widget.child;
}
