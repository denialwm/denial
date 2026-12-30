import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/painting.dart';

import 'package:denial_flutter_sdk/applications.dart';

/// Undo for the app that just left home: offered for a few seconds, until
/// something else changes home or home is left.
class HomeUndoController {
  static const Duration shownFor = Duration(seconds: 5);

  final offer = ValueNotifier<HomeGridRemoval?>(null);

  /// Where the Undo pill is, in global coordinates, while it is laid out.
  Rect? Function()? pill;

  Timer? _timer;

  void show(HomeGridRemoval removal) {
    _timer?.cancel();
    _timer = Timer(shownFor, end);
    offer.value = removal;
  }

  void end() {
    _timer?.cancel();
    _timer = null;
    offer.value = null;
  }

  /// Home shows [slots] now: other ones than the removal left end the offer.
  void slotsChanged(List<HomeGridItem?>? slots) {
    final removal = offer.value;
    if (removal != null && !identical(slots, removal.after)) end();
  }

  /// Whether a press at [global] is the pill's.
  bool takes(Offset global) => pill?.call()?.contains(global) ?? false;

  void dispose() {
    _timer?.cancel();
    offer.dispose();
  }
}
