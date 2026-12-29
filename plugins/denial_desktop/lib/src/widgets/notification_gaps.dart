import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/motion.dart';

/// The spaces dismissed notifications leave in a list. Each closes on its own,
/// so the rows after it slide into place instead of jumping.
class NotificationGaps {
  NotificationGaps({required this.vsync, required this.onChanged});

  final TickerProvider vsync;

  /// A gap has opened or closed: the list builds again.
  final VoidCallback onChanged;

  /// In list order.
  final _gaps = <NotificationGap>[];

  /// The rows that left since [among] last placed the gaps.
  final _left = <int>[];

  /// Leaves a gap of [height] where [row] was, an index into the rows last
  /// given to [among], as that row goes.
  void open(int row, double height) {
    final index = row - _left.where((left) => left < row).length;
    _left.add(row);
    final next = _gaps.indexWhere((gap) => gap._index > index);
    final at = next < 0 ? _gaps.length : next;
    for (final gap in _gaps.skip(at)) {
      gap._index--;
    }
    final controller = MotionController(
      vsync: vsync,
      duration: Motion.cardSettle,
    );
    final gap = NotificationGap._(index, height, controller);
    _gaps.insert(at, gap);
    // Never completes once disposed.
    controller.forward().then((_) {
      _gaps.remove(gap);
      controller.dispose();
      onChanged();
    });
    onChanged();
  }

  /// [rows] with the open gaps, each a [NotificationGap], in their places.
  List<Object> among(List<Object> rows) {
    _left.clear();
    if (_gaps.isEmpty) return rows;
    final items = <Object>[];
    var next = 0;
    for (final gap in _gaps) {
      while (next < gap._index && next < rows.length) {
        items.add(rows[next++]);
      }
      items.add(gap);
    }
    return items..addAll(rows.skip(next));
  }

  void dispose() {
    for (final gap in _gaps) {
      gap._controller.dispose();
    }
    _gaps.clear();
  }
}

/// Tells the glass of a list's cards that they moved: it is a slice of a frost
/// made once, and shows the part behind the card only when it paints again.
class NotificationMotion extends ChangeNotifier {
  void moved() => notifyListeners();
}

class NotificationGap {
  NotificationGap._(this._index, this._height, this._controller);

  /// The row it is before, among the rows still there.
  int _index;
  final double _height;
  final AnimationController _controller;
}

/// The closing space of [gap].
class NotificationGapSpace extends StatelessWidget {
  NotificationGapSpace(this.gap) : super(key: ObjectKey(gap));

  final NotificationGap gap;

  @override
  Widget build(BuildContext context) => AnimatedBuilder(
    animation: gap._controller,
    builder: (context, _) => SizedBox(
      height:
          gap._height *
          (1.0 - Motion.standard.transform(gap._controller.value)),
    ),
  );
}
