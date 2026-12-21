import 'package:flutter/foundation.dart';

import 'denial_split_divider.dart';
import 'denial_widget.dart';
import 'denial_window.dart';

@immutable
class DenialWindowSnapshot {
  const DenialWindowSnapshot({
    required this.sequence,
    required this.windows,
    this.widgets = const <DenialWidget>[],
    this.splitDividers = const <DenialSplitDivider>[],
  });

  final int sequence;
  final List<DenialWindow> windows;
  final List<DenialWidget> widgets;
  final List<DenialSplitDivider> splitDividers;
}
