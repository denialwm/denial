/// SIM presence is separate from modem discovery and WWAN policy.
enum MobileSimPresence { unknown, absent, present }

/// Interpret only ModemManager evidence; no SIM object reads/identifiers needed.
/// Sim identifies the *active* SIM, while SimSlots includes inactive cards.
/// During initialization an empty path is not a removal report. A SIM lock or
/// SIM_ERROR proves presence even if the SIM object cannot yet be exported.
MobileSimPresence mobileSimPresence({
  String? simPath,
  List<String>? simSlots,
  required int unlockRequired,
  required int state,
  required int failedReason,
  MobileSimPresence previous = MobileSimPresence.unknown,
}) {
  bool hasPath(String? path) => path != null && path.isNotEmpty && path != '/';
  if (hasPath(simPath) ||
      (simSlots?.any(hasPath) ?? false) ||
      (unlockRequired >= 2 && unlockRequired <= 5) ||
      (state == -1 && failedReason == 3)) {
    return MobileSimPresence.present;
  }
  // MM_MODEM_STATE_FAILED_REASON_SIM_MISSING = 2. Other failures (including
  // SIM_ERROR and eSIM-without-profiles) are not physical SIM absence.
  if ((state == -1 && failedReason == 2) ||
      (state >= 3 &&
          simSlots != null &&
          simSlots.isNotEmpty &&
          simSlots.every((path) => path == '/'))) {
    return MobileSimPresence.absent;
  }
  // Sim='/' alone describes no *active* SIM, not necessarily no inserted SIM.
  return previous == MobileSimPresence.present
      ? previous
      : MobileSimPresence.unknown;
}

/// A SIM that stays off the network until its PIN, or its PUK, is entered.
class MobileSimLock {
  const MobileSimLock({
    required this.simPath,
    required this.unlockRequired,
    this.slot,
    this.pinRetries,
  });

  final String simPath;

  /// ModemManager's lock code, see [MobileNetworkSnapshot.unlockRequired].
  final int unlockRequired;

  /// The SIM's slot while the phone uses two, to say which one it is.
  final int? slot;
  final int? pinRetries;

  bool get pinRequired => unlockRequired == 2;

  @override
  bool operator ==(Object other) =>
      other is MobileSimLock &&
      other.simPath == simPath &&
      other.unlockRequired == unlockRequired &&
      other.slot == slot &&
      other.pinRetries == pinRetries;

  @override
  int get hashCode => Object.hash(simPath, unlockRequired, slot, pinRetries);
}

/// The main SIM's status. Of a second one beside it only the lock is told.
class MobileNetworkSnapshot {
  const MobileNetworkSnapshot({
    this.modemPath,
    this.simPath,
    this.simSlot,
    this.secondSimLock,
    this.simPresence = MobileSimPresence.unknown,
    this.unlockRequired = 0,
    this.pinRetries,
    this.strength = 0,
    this.registered = false,
    this.connected = false,
    this.enabled = false,
    this.radioPowered = true,
    this.hardwareEnabled = false,
    this.managerAvailable = false,
    this.operatorName = '',
    this.technology = '',
  });

  final String? modemPath;
  final String? simPath;

  /// The slot of the main SIM, known while the phone uses two.
  final int? simSlot;

  /// The lock of the SIM beside the main one.
  final MobileSimLock? secondSimLock;
  final MobileSimPresence simPresence;
  final int unlockRequired;
  final int? pinRetries;
  final int strength;
  final bool registered;
  final bool connected;
  final bool enabled;
  final bool radioPowered;
  final bool hardwareEnabled;
  final bool managerAvailable;
  final String operatorName;

  /// The network generation: '2G' to '5G', empty when not registered.
  final String technology;

  /// Cellular shows once a modem has been seen or a SIM proven, and hides on
  /// a confirmed absent SIM. A device without a modem never shows it.
  bool get showCellular =>
      (modemPath != null || simPresence == MobileSimPresence.present) &&
      simPresence != MobileSimPresence.absent;
  bool get cellularWorking =>
      simPresence == MobileSimPresence.present &&
      !locked &&
      radioPowered &&
      registered &&
      connected &&
      managerAvailable &&
      enabled &&
      hardwareEnabled;

  /// Backend loss invalidates connectivity, never proves SIM removal. Do not
  /// retain actionable SIM paths or PIN state after discovery fails.
  MobileNetworkSnapshot unavailable() => MobileNetworkSnapshot(
    modemPath: modemPath,
    simPresence: simPresence == MobileSimPresence.present
        ? MobileSimPresence.present
        : MobileSimPresence.unknown,
    radioPowered: radioPowered,
  );

  bool get pinRequired => unlockRequired == 2 && simPath != null;
  // PIN2/PUK2 protect supplementary SIM functions, not normal modem use.
  // ModemManager permits initialization and registration with these locks.
  bool get locked =>
      unlockRequired > 1 && unlockRequired != 3 && unlockRequired != 5;

  /// Every SIM that waits for its PIN or PUK, the main one first.
  List<MobileSimLock> get simLocks => [
    if (simPath case final path? when locked)
      MobileSimLock(
        simPath: path,
        unlockRequired: unlockRequired,
        slot: simSlot,
        pinRetries: pinRetries,
      ),
    ?secondSimLock,
  ];
  bool get canToggle =>
      managerAvailable && hardwareEnabled && radioPowered && modemPath != null;

  @override
  bool operator ==(Object other) =>
      other is MobileNetworkSnapshot &&
      other.modemPath == modemPath &&
      other.simPath == simPath &&
      other.simSlot == simSlot &&
      other.secondSimLock == secondSimLock &&
      other.simPresence == simPresence &&
      other.unlockRequired == unlockRequired &&
      other.pinRetries == pinRetries &&
      other.strength == strength &&
      other.registered == registered &&
      other.connected == connected &&
      other.enabled == enabled &&
      other.radioPowered == radioPowered &&
      other.hardwareEnabled == hardwareEnabled &&
      other.managerAvailable == managerAvailable &&
      other.operatorName == operatorName &&
      other.technology == technology;

  @override
  int get hashCode => Object.hash(
    modemPath,
    simPath,
    simSlot,
    secondSimLock,
    simPresence,
    unlockRequired,
    pinRetries,
    strength,
    registered,
    connected,
    enabled,
    radioPowered,
    hardwareEnabled,
    managerAvailable,
    operatorName,
    technology,
  );
}

/// Pick one truthful status across modems: never hide a present/unknown SIM
/// because another modem has empty slots. Keep the existing locked-SIM priority.
MobileNetworkSnapshot selectMobileNetworkSnapshot(
  Iterable<MobileNetworkSnapshot> modems, {
  required MobileNetworkSnapshot previous,
}) {
  int rank(MobileNetworkSnapshot snapshot) {
    final presence = switch (snapshot.simPresence) {
      MobileSimPresence.present => 2,
      MobileSimPresence.unknown => 1,
      MobileSimPresence.absent => 0,
    };
    final status = snapshot.locked
        ? 3
        : snapshot.connected
        ? 2
        : snapshot.registered
        ? 1
        : 0;
    return presence * 4 + status;
  }

  final candidates = modems.toList();
  // Object removal can be a reprobe/slot switch. Absence on another modem
  // cannot confirm removal of the previously observed SIM.
  if (previous.simPresence == MobileSimPresence.present &&
      previous.modemPath != null &&
      !candidates.any((modem) => modem.modemPath == previous.modemPath)) {
    candidates.add(previous.unavailable());
  }
  final sorted = candidates
    ..sort((a, b) {
      final order = rank(b).compareTo(rank(a));
      return order != 0
          ? order
          : (a.modemPath ?? '').compareTo(b.modemPath ?? '');
    });
  // An empty export can be a service restart/reprobe, not SIM removal.
  return sorted.firstOrNull ?? previous.unavailable();
}

/// ModemManager's AccessTechnologies flags as a network generation.
String mobileTechnologyFromModemManager(int flags) {
  bool any(List<int> bits) => bits.any((bit) => flags & (1 << bit) != 0);
  // MM_MODEM_ACCESS_TECHNOLOGY bit numbers.
  if (any([15])) return '5G';
  if (any([14, 16, 17])) return '4G'; // LTE, LTE Cat-M, NB-IoT
  if (any([5, 6, 7, 8, 9, 11, 12, 13])) return '3G'; // UMTS to HSPA+, EV-DO
  if (any([1, 2, 3, 4, 10])) return '2G'; // GSM to EDGE, 1xRTT
  return '';
}

/// dmail's single modem and SIM both live at this path.
const dmailPath = '/org/dmail';

/// dmail's name for a SIM's lock as ModemManager's code, which the rest of the
/// shell reads: 1 none, 2 SIM PIN, 4 SIM PUK. dmail reports a blocked PIN as no
/// retries left.
int _dmailUnlockRequired(String state, int pinRetries) => state != 'locked'
    ? 1
    : pinRetries == 0
    ? 4
    : 2;

/// A SIM as dmail's Sims1 lists it.
typedef DmailSim = ({int slot, bool main, String state, int pinRetries});

/// The main SIM's slot and the other SIM's lock, while [sims] has two in use.
({int? mainSlot, MobileSimLock? secondLock}) dmailSecondSim(
  Iterable<DmailSim> sims,
) {
  final used = sims.where(
    (sim) => sim.state != 'disabled' && sim.state != 'no-sim',
  );
  final main = used.where((sim) => sim.main).firstOrNull;
  final second = used.where((sim) => !sim.main).firstOrNull;
  if (second == null) return (mainSlot: null, secondLock: null);
  return (
    mainSlot: main?.slot,
    secondLock: second.state != 'locked'
        ? null
        : MobileSimLock(
            simPath: dmailPath,
            unlockRequired: _dmailUnlockRequired(
              second.state,
              second.pinRetries,
            ),
            slot: second.slot,
            pinRetries: second.pinRetries,
          ),
  );
}

/// A snapshot from dmail's Modem1, Data1 and Sims1 properties. dmail owns the SIM,
/// registration and the data session, so it answers for NetworkManager's WWAN
/// switches too.
MobileNetworkSnapshot dmailNetworkSnapshot({
  required String state,
  required String technology,
  required int signal,
  required String operatorName,
  required int pinRetries,
  required bool dataEnabled,
  required String dataState,
  Iterable<DmailSim> sims = const [],
  bool radioPowered = true,
  MobileSimPresence previous = MobileSimPresence.unknown,
}) {
  final effectiveRadio = radioPowered && state != 'off';
  final simPresence = switch (state) {
    'locked' || 'searching' || 'registered' => MobileSimPresence.present,
    'no-sim' => MobileSimPresence.absent,
    // Starting, off, or failed: no evidence either way.
    _ =>
      previous == MobileSimPresence.present
          ? previous
          : MobileSimPresence.unknown,
  };
  final locked = state == 'locked';
  final (:mainSlot, :secondLock) = dmailSecondSim(sims);
  return MobileNetworkSnapshot(
    modemPath: state == 'failed' ? null : dmailPath,
    simPath: simPresence == MobileSimPresence.present ? dmailPath : null,
    simPresence: simPresence,
    simSlot: mainSlot,
    secondSimLock: secondLock,
    unlockRequired: _dmailUnlockRequired(state, pinRetries),
    pinRetries: locked ? pinRetries : null,
    strength: effectiveRadio ? signal.clamp(0, 100) : 0,
    registered: effectiveRadio && state == 'registered',
    connected: effectiveRadio && dataState == 'connected',
    enabled: dataEnabled,
    radioPowered: effectiveRadio,
    hardwareEnabled: true,
    managerAvailable: true,
    operatorName: effectiveRadio ? operatorName : '',
    technology: !effectiveRadio || technology == 'none'
        ? ''
        : technology.toUpperCase(),
  );
}
