import 'package:flutter/widgets.dart';

/// The scrolling of a list in a sheet, held still while the finger pulls the
/// sheet. A list shorter than its room still takes the drag.
class SheetPullPhysics extends ClampingScrollPhysics {
  const SheetPullPhysics({required this.pulling, super.parent});

  final bool Function() pulling;

  @override
  SheetPullPhysics applyTo(ScrollPhysics? ancestor) =>
      SheetPullPhysics(pulling: pulling, parent: buildParent(ancestor));

  @override
  bool shouldAcceptUserOffset(ScrollMetrics position) => true;

  @override
  double applyPhysicsToUserOffset(ScrollMetrics position, double offset) =>
      pulling() ? 0 : super.applyPhysicsToUserOffset(position, offset);

  @override
  Simulation? createBallisticSimulation(
    ScrollMetrics position,
    double velocity,
  ) => pulling() ? null : super.createBallisticSimulation(position, velocity);
}
