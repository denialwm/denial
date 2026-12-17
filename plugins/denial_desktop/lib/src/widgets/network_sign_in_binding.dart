import 'dart:async';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart';

/// Opens the sign-in page of the captive portal that holds the connected
/// network in the default browser, then checks internet access again every
/// few seconds while the user signs in. False when no portal asks for it or
/// the browser could not start.
bool openNetworkSignIn(WidgetRef ref) {
  final uri = ref.read(networkConnectivityProvider).snapshot.signInUri;
  if (uri == null) return false;
  // The portal answers the plain HTTP check address with its own page, so
  // the browser lands on the sign-in form.
  final started = ref.read(denialBridgeProvider).launchApplication(<String>[
    'gio',
    'open',
    uri,
  ]);
  if (started) {
    ref.read(networkConnectivityProvider.notifier).watchSignIn();
  }
  return started;
}

/// Shows one notification while a captive portal holds the connected
/// network, and takes it away once the network reaches the internet. A tap
/// opens the sign-in page. Swiped away, it stays away until the portal is
/// gone, so a network that still holds the user does not keep asking.
class NetworkSignInNotificationBinding extends ConsumerStatefulWidget {
  const NetworkSignInNotificationBinding({required this.child, super.key});

  final Widget child;

  @override
  ConsumerState<NetworkSignInNotificationBinding> createState() =>
      _NetworkSignInNotificationBindingState();
}

class _NetworkSignInNotificationBindingState
    extends ConsumerState<NetworkSignInNotificationBinding> {
  late final NetworkSignInNotificationSink _sink;
  late final StreamSubscription<void> _signInRequests;
  late final StreamSubscription<void> _closedByUser;
  String? _shownBody;
  bool _dismissedByUser = false;

  @override
  void initState() {
    super.initState();
    _sink = ref.read(networkSignInNotificationSinkProvider);
    _signInRequests = _sink.signInRequests.listen((_) {
      if (mounted) openNetworkSignIn(ref);
    });
    _closedByUser = _sink.closedByUser.listen((_) {
      _shownBody = null;
      _dismissedByUser = true;
    });
  }

  @override
  Widget build(BuildContext context) {
    ref.listen<NetworkConnectivityState>(
      networkConnectivityProvider,
      (_, state) => _update(state.snapshot, context.l10n),
    );
    return widget.child;
  }

  void _update(NetworkSnapshot snapshot, AppLocalizations l10n) {
    final portal =
        snapshot.status == NetworkConnectivityStatus.captivePortal &&
        snapshot.signInUri != null;
    if (!portal) {
      _dismissedByUser = false;
      if (_shownBody != null) {
        _shownBody = null;
        unawaited(_report(_sink.dismiss()));
      }
      return;
    }
    if (_dismissedByUser) return;
    final name = snapshot.connectedNetwork?.ssid;
    final body = name == null || name.isEmpty
        ? l10n.wifiSignInNotificationBodyUnnamed
        : l10n.wifiSignInNotificationBody(name);
    if (body == _shownBody) return;
    _shownBody = body;
    unawaited(
      _report(
        _sink.show(
          NetworkSignInNotification(
            summary: l10n.wifiSignInNotificationTitle,
            body: body,
            actionLabel: l10n.wifiSignIn,
          ),
        ),
      ),
    );
  }

  Future<void> _report(Future<void> operation) async {
    try {
      await operation;
    } on Object catch (error) {
      debugPrint('Could not update the network sign-in notification: $error');
    }
  }

  @override
  void dispose() {
    unawaited(_signInRequests.cancel());
    unawaited(_closedByUser.cancel());
    super.dispose();
  }
}
