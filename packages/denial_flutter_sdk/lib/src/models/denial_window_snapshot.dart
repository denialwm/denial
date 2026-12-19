import 'package:flutter/foundation.dart';

import 'denial_widget.dart';
import 'denial_window.dart';

@immutable
class DenialWindowSnapshot {
  const DenialWindowSnapshot({
    required this.sequence,
    required this.windows,
    this.widgets = const <DenialWidget>[],
  });

  final int sequence;
  final List<DenialWindow> windows;
  final List<DenialWidget> widgets;
}
