import 'dart:async';
import 'dart:convert';
import 'dart:ui' show Rect;

import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../models/output_configuration.dart';
import '../platform/authentication_protocol.dart';
import '../services/authentication_service.dart';
import 'notifier_lifecycle.dart';

final authenticationServiceProvider = Provider<AuthenticationService>((ref) {
  final service = NativeAuthenticationService();
  ref.onDispose(service.dispose);
  return service;
});

final authenticationProvider =
    NotifierProvider<AuthenticationController, AuthenticationState>(
      AuthenticationController.new,
    );

@immutable
class AuthenticationPrompt {
  const AuthenticationPrompt({
    required this.attemptId,
    required this.sequence,
    required this.style,
    required this.message,
  });

  final int attemptId;
  final int sequence;
  final AuthenticationPromptStyle style;
  final String message;

  bool get requiresResponse => style.requiresResponse;
  bool get obscure =>
      style == AuthenticationPromptStyle.echoOff ||
      style == AuthenticationPromptStyle.pin;
  bool get isPin => style == AuthenticationPromptStyle.pin;
}

@immutable
class AuthenticationState {
  const AuthenticationState({
    required this.synchronized,
    required this.locked,
    required this.available,
    required this.busy,
    required this.attemptId,
    required this.cooldown,
    required this.statusMessage,
    required this.prompt,
    required this.resultMessage,
    required this.resultIsError,
    this.fingerprintRejected = false,
    this.pinLength = 0,
    this.fingerprintReader = false,
    this.fingerprintAvailable = false,
    this.fingerprintScanning = false,
    this.fingerprintWanted = false,
    this.fingerprintAfterTyped = false,
    this.fingerprintExhausted = false,
    this.fingerprintPinRequests = 0,
    this.fingerprintSensor,
  });

  const AuthenticationState.initial()
    : synchronized = false,
      locked = false,
      available = false,
      busy = false,
      attemptId = 0,
      cooldown = Duration.zero,
      statusMessage = null,
      prompt = null,
      resultMessage = null,
      resultIsError = false,
      fingerprintRejected = false,
      pinLength = 0,
      fingerprintReader = false,
      fingerprintAvailable = false,
      fingerprintScanning = false,
      fingerprintWanted = false,
      fingerprintAfterTyped = false,
      fingerprintExhausted = false,
      fingerprintPinRequests = 0,
      fingerprintSensor = null;

  final bool synchronized;
  final bool locked;
  final bool available;
  final bool busy;
  final int attemptId;
  final Duration cooldown;
  final String? statusMessage;
  final AuthenticationPrompt? prompt;
  final String? resultMessage;
  final bool resultIsError;
  final bool fingerprintRejected;

  /// Digits in the configured lock PIN, or 0 when the password is the only
  /// typed credential. It sizes the PIN UI before deniald's prompt arrives;
  /// the prompt style stays authoritative for what is actually asked.
  final int pinLength;

  /// A reader with enrolled prints has armed since deniald started; the lock
  /// screen marks its sensor.
  final bool fingerprintReader;

  /// The reader is armed and a touch can unlock right now. False between
  /// scans while it re-arms.
  final bool fingerprintAvailable;

  /// A finger is present while the reader is processing a scan.
  final bool fingerprintScanning;

  /// The reader serves the lock screen or an application that asked for a
  /// fingerprint, so the shell marks the sensor.
  final bool fingerprintWanted;

  /// Fingerprint unlock is on but waits for the first PIN or password since
  /// Denial started, so the lock screen asks for the PIN.
  final bool fingerprintAfterTyped;

  /// After too many wrong fingers only a typed credential unlocks.
  final bool fingerprintExhausted;

  /// Counts the fingers that asked for the PIN: the one that was one too
  /// many, then each touch until a typed unlock. The lock screen opens its
  /// PIN entry each time.
  final int fingerprintPinRequests;

  /// Under-display sensor, as fractions of its output as the shell lays it
  /// out now: it follows the screen's rotation, so a mark drawn there stays
  /// on the sensor. Null for readers that sit outside the screen.
  final Rect? fingerprintSensor;

  bool get rateLimited => cooldown > Duration.zero;
  bool get pinConfigured => pinLength > 0;

  AuthenticationState copyWith({
    bool? synchronized,
    bool? locked,
    bool? available,
    bool? busy,
    int? attemptId,
    Duration? cooldown,
    String? statusMessage,
    bool clearStatusMessage = false,
    AuthenticationPrompt? prompt,
    bool clearPrompt = false,
    String? resultMessage,
    bool clearResultMessage = false,
    bool? resultIsError,
    bool? fingerprintRejected,
    int? pinLength,
    bool? fingerprintReader,
    bool? fingerprintAvailable,
    bool? fingerprintScanning,
    bool? fingerprintWanted,
    bool? fingerprintAfterTyped,
    bool? fingerprintExhausted,
    int? fingerprintPinRequests,
    Rect? fingerprintSensor,
    bool clearFingerprintSensor = false,
  }) {
    return AuthenticationState(
      synchronized: synchronized ?? this.synchronized,
      locked: locked ?? this.locked,
      available: available ?? this.available,
      busy: busy ?? this.busy,
      attemptId: attemptId ?? this.attemptId,
      cooldown: cooldown ?? this.cooldown,
      statusMessage: clearStatusMessage
          ? null
          : (statusMessage ?? this.statusMessage),
      prompt: clearPrompt ? null : (prompt ?? this.prompt),
      resultMessage: clearResultMessage
          ? null
          : (resultMessage ?? this.resultMessage),
      resultIsError: resultIsError ?? this.resultIsError,
      fingerprintRejected: fingerprintRejected ?? this.fingerprintRejected,
      pinLength: pinLength ?? this.pinLength,
      fingerprintReader: fingerprintReader ?? this.fingerprintReader,
      fingerprintAvailable: fingerprintAvailable ?? this.fingerprintAvailable,
      fingerprintScanning: fingerprintScanning ?? this.fingerprintScanning,
      fingerprintWanted: fingerprintWanted ?? this.fingerprintWanted,
      fingerprintAfterTyped:
          fingerprintAfterTyped ?? this.fingerprintAfterTyped,
      fingerprintExhausted: fingerprintExhausted ?? this.fingerprintExhausted,
      fingerprintPinRequests:
          fingerprintPinRequests ?? this.fingerprintPinRequests,
      fingerprintSensor: clearFingerprintSensor
          ? null
          : (fingerprintSensor ?? this.fingerprintSensor),
    );
  }
}

class AuthenticationController extends Notifier<AuthenticationState>
    with NotifierLifecycle<AuthenticationState> {
  @override
  AuthenticationState build() {
    _service = ref.watch(authenticationServiceProvider);
    _cooldownTimer = null;
    _fingerprintFeedbackTimer = null;
    _buildGeneration = beginBuildGeneration();
    final generation = _buildGeneration;
    final subscription = _service.events.listen(
      (packet) => _handleEvent(packet, generation),
    );
    cancelOnDispose(subscription);
    ref.onDispose(() {
      _cooldownTimer?.cancel();
      _cooldownTimer = null;
      _fingerprintFeedbackTimer?.cancel();
      _fingerprintFeedbackTimer = null;
    });
    scheduleMicrotask(() {
      if (isBuildGenerationActive(generation)) {
        _service.synchronize();
      }
    });
    return const AuthenticationState.initial();
  }

  late AuthenticationService _service;
  late int _buildGeneration;
  Timer? _cooldownTimer;
  Timer? _fingerprintFeedbackTimer;

  void lock() => _service.lock();

  void begin({bool password = false}) {
    if (!state.locked || !state.available || state.busy || state.rateLimited) {
      return;
    }
    state = state.copyWith(clearResultMessage: true);
    _service.begin(password: password);
  }

  void respond(String response) {
    final prompt = state.prompt;
    if (prompt == null || !prompt.requiresResponse || !state.busy) {
      return;
    }
    state = state.copyWith(clearResultMessage: true);
    _service.respond(
      attemptId: prompt.attemptId,
      promptSequence: prompt.sequence,
      response: response,
    );
  }

  void cancel() {
    if (!state.busy || state.attemptId == 0) {
      return;
    }
    _service.cancel(attemptId: state.attemptId);
  }

  /// The lock screen shows its fingerprint face; false while it asks for a
  /// PIN, password or SIM PIN.
  void offerFingerprint(bool offered) => _service.offerFingerprint(offered);

  void clearResult() {
    state = state.copyWith(clearResultMessage: true);
  }

  void _handleEvent(AuthenticationPacket packet, int generation) {
    if (!isBuildGenerationActive(generation)) {
      return;
    }
    if (packet.kind == AuthenticationPacketKind.fingerprintFeedback) {
      // Feedback is advisory: never alter lock state, PAM prompts or cooldowns.
      final pinRequired = packet.payload == 'pin-required';
      if (state.locked &&
          packet.locked &&
          (pinRequired || packet.payload == 'no-match')) {
        _fingerprintFeedbackTimer?.cancel();
        state = state.copyWith(
          fingerprintRejected: true,
          fingerprintPinRequests:
              state.fingerprintPinRequests + (pinRequired ? 1 : 0),
        );
        _fingerprintFeedbackTimer = Timer(const Duration(seconds: 4), () {
          if (isBuildGenerationActive(generation)) {
            state = state.copyWith(fingerprintRejected: false);
          }
        });
      }
      return;
    }
    if (packet.kind == AuthenticationPacketKind.credential) {
      final fingerprint = _credentialFingerprint(packet.payload);
      state = state.copyWith(
        pinLength: packet.argument,
        fingerprintReader: fingerprint != null,
        fingerprintAvailable: fingerprint?.ready ?? false,
        fingerprintScanning: fingerprint?.scanning ?? false,
        fingerprintWanted: fingerprint?.wanted ?? false,
        fingerprintAfterTyped: _credentialFlag(
          packet.payload,
          'fingerprint_after_typed',
        ),
        fingerprintExhausted: _credentialFlag(
          packet.payload,
          'fingerprint_exhausted',
        ),
        fingerprintSensor: fingerprint?.sensor,
        clearFingerprintSensor: fingerprint?.sensor == null,
      );
      return;
    }
    if (!packet.locked) {
      _fingerprintFeedbackTimer?.cancel();
      _fingerprintFeedbackTimer = null;
    }
    final cooldown = Duration(
      milliseconds: packet.kind == AuthenticationPacketKind.prompt
          ? 0
          : packet.argument,
    );
    AuthenticationPrompt? prompt = state.prompt;
    var clearPrompt = !packet.busy || packet.attemptId != state.attemptId;
    String? resultMessage = state.resultMessage;
    var clearResult = false;
    var resultIsError = state.resultIsError;

    if (packet.kind == AuthenticationPacketKind.prompt) {
      prompt = AuthenticationPrompt(
        attemptId: packet.attemptId,
        sequence: packet.argument,
        style: packet.promptStyle!,
        message: packet.payload,
      );
      clearPrompt = false;
      if (packet.promptStyle == AuthenticationPromptStyle.error) {
        resultMessage = packet.payload;
        resultIsError = true;
      }
    } else if (packet.kind == AuthenticationPacketKind.result) {
      clearPrompt = true;
      resultMessage = packet.cancelled ? null : packet.payload;
      clearResult = packet.cancelled || packet.success;
      resultIsError = !packet.success && !packet.cancelled;
    }

    state = state.copyWith(
      synchronized: true,
      fingerprintRejected: packet.locked && state.fingerprintRejected,
      locked: packet.locked,
      available: packet.available,
      busy: packet.busy,
      attemptId: packet.attemptId,
      cooldown: cooldown,
      statusMessage:
          packet.payload.isNotEmpty &&
              packet.kind == AuthenticationPacketKind.state
          ? packet.payload
          : null,
      clearStatusMessage:
          packet.kind != AuthenticationPacketKind.state ||
          packet.payload.isEmpty,
      prompt: prompt,
      clearPrompt: clearPrompt,
      resultMessage: resultMessage,
      clearResultMessage: clearResult,
      resultIsError: resultIsError,
    );
    _scheduleCooldownSync(cooldown);
  }

  /// Whether deniald says why fingerprints wait for a typed unlock.
  static bool _credentialFlag(String payload, String name) {
    if (payload.isEmpty) return false;
    try {
      return (jsonDecode(payload) as Map)[name] == true;
    } on Object {
      return false;
    }
  }

  /// Null without a reader; deniald sends an empty payload then. A payload
  /// without `ready` comes from a deniald that reported only armed readers.
  static ({Rect? sensor, bool ready, bool scanning, bool wanted})?
  _credentialFingerprint(String payload) {
    if (payload.isEmpty) return null;
    try {
      final fingerprint = (jsonDecode(payload) as Map)['fingerprint'];
      if (fingerprint is! Map) return null;
      final ready = fingerprint['ready'] != false;
      final scanning = fingerprint['scanning'] == true;
      final wanted = fingerprint['wanted'] == true;
      final sensor = fingerprint['sensor'];
      if (sensor is! Map) {
        return (sensor: null, ready: ready, scanning: scanning, wanted: wanted);
      }
      final values = [
        for (final key in const ['x', 'y', 'width', 'height'])
          (sensor[key] as num?)?.toDouble(),
      ];
      if (values.any((value) => value == null || !value.isFinite)) {
        return (sensor: null, ready: ready, scanning: scanning, wanted: wanted);
      }
      final rect = Rect.fromLTWH(
        values[0]!,
        values[1]!,
        values[2]!,
        values[3]!,
      );
      final valid =
          rect.width > 0 &&
          rect.height > 0 &&
          rect.left >= 0 &&
          rect.top >= 0 &&
          rect.right <= 1 &&
          rect.bottom <= 1;
      // deniald sends the panel's native fractions and the output's
      // current transform; older ones send no transform.
      final transform = switch (sensor['transform']) {
        final String wire => DenialOutputTransform.fromWire(wire),
        _ => DenialOutputTransform.normal,
      };
      return (
        sensor: valid ? transform.nativeRectToLogical(rect) : null,
        ready: ready,
        scanning: scanning,
        wanted: wanted,
      );
    } on Object {
      return null;
    }
  }

  void _scheduleCooldownSync(Duration cooldown) {
    _cooldownTimer?.cancel();
    _cooldownTimer = null;
    if (cooldown <= Duration.zero) {
      return;
    }
    final generation = _buildGeneration;
    _cooldownTimer = Timer(cooldown + const Duration(milliseconds: 20), () {
      if (isBuildGenerationActive(generation)) {
        _service.synchronize();
      }
    });
  }
}
