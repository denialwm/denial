import 'dart:math' as math;

import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/motion.dart';

import '../home_drag_controller.dart';
import '../home_grid_geometry.dart';
import '../home_interactions.dart';
import 'home_item_icon.dart';
import 'home_tiles.dart';
import 'rect_follower.dart';

/// The tile lifted off home: it follows the finger, then settles into its
/// cell, or shrinks into the folder that takes it. Under its menu it only
/// leans toward the finger until the finger carries it off.
class HomeDragLayer extends StatefulWidget {
  const HomeDragLayer({super.key});

  @override
  State<HomeDragLayer> createState() => _HomeDragLayerState();
}

class _HomeDragLayerState extends State<HomeDragLayer>
    with TickerProviderStateMixin {
  /// A lifted icon grows by this much.
  static const double _liftScale = 1.12;

  late final _lift = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 150)),
  );
  late final _land = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 240)),
  )..addStatusListener(_landed);
  final _rect = ValueNotifier(Rect.zero);
  late final _opacity = _land.drive(
    Animatable<double>.fromCallback(
      (t) => _absorbed ? 1 - Curves.easeIn.transform(t) : 1,
    ),
  );

  /// Catches the tile up with where it should be after a jump: the finger
  /// carrying it off its menu, or leaving it to rest.
  late final _catchUp = MotionController(
    vsync: this,
    duration: Motion.scaled(const Duration(milliseconds: 200)),
    value: 1,
  );
  late HomeDragController _drag;
  bool _attached = false;
  HomeDrag? _shown;
  Rect _landFrom = Rect.zero;
  bool _absorbed = false;

  /// Where the tile's top left corner last drew, in global coordinates, and
  /// how far from its target it was when [_catchUp] started.
  Offset _drawnAt = Offset.zero;
  Offset _gap = Offset.zero;

  @override
  void initState() {
    super.initState();
    _lift.addListener(_place);
    _land.addListener(_place);
    _catchUp.addListener(_place);
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final drag = HomeInteractionScope.of(context).drag;
    if (_attached && identical(drag, _drag)) return;
    if (_attached) _detach();
    _drag = drag;
    _attached = true;
    _drag.drag.addListener(_dragChanged);
    _drag.pointer.addListener(_place);
    _dragChanged();
  }

  void _detach() {
    if (!_attached) return;
    _drag.drag.removeListener(_dragChanged);
    _drag.pointer.removeListener(_place);
  }

  @override
  void dispose() {
    _detach();
    _lift.dispose();
    _land.dispose();
    _catchUp.dispose();
    _rect.dispose();
    super.dispose();
  }

  void _dragChanged() {
    final drag = _drag.drag.value;
    final previous = _shown;
    if (drag == null) {
      if (previous != null) setState(() => _shown = null);
      return;
    }
    if (previous == null || previous.item.id != drag.item.id) {
      _land.value = 0;
      _catchUp.value = 1;
      _gap = Offset.zero;
      _lift.forward(from: 0);
      setState(() => _shown = drag);
    } else {
      _shown = drag;
      if (drag.landing == null &&
          (previous.held != drag.held || previous.resting != drag.resting)) {
        _gap = _drawnAt - _target(drag);
        _catchUp.forward(from: 0);
      }
    }
    final landing = drag.landing;
    if (landing != null && previous?.landing == null) {
      _landFrom = _liftedRect(drag);
      _absorbed = landing.absorbed;
      _land.forward(from: 0);
    }
    _place();
  }

  void _landed(AnimationStatus status) {
    if (status == AnimationStatus.completed && _drag.drag.value != null) {
      _drag.landed();
    }
  }

  /// Where the tile's top left corner belongs. A held tile keeps to its
  /// place on a rubber band, which gives less the further the finger pulls.
  Offset _target(HomeDrag drag) {
    final pointer = _drag.pointer.value;
    if (!drag.held) return pointer - drag.grip;
    if (drag.resting) return drag.anchor - drag.grip;
    final pull = pointer - drag.anchor;
    final distance = pull.distance;
    if (distance == 0) return drag.anchor - drag.grip;
    const reach = HomeDragController.engageDistance;
    final give = reach * (1 - math.exp(-distance / reach)) / distance;
    return drag.anchor + pull * give - drag.grip;
  }

  Rect _liftedRect(HomeDrag drag) {
    final settle = Motion.md3EmphasizedDecelerate.transform(_catchUp.value);
    _drawnAt = _target(drag) + _gap * (1 - settle);
    final rect = HomeDragController.visualRectFor(drag, _drawnAt + drag.grip);
    if (drag.item.resizable) return rect;
    final scale = 1 + (_liftScale - 1) * Motion.standard.transform(_lift.value);
    return Rect.fromCenter(
      center: rect.center,
      width: rect.width * scale,
      height: rect.height * scale,
    );
  }

  void _place() {
    final drag = _shown;
    final box = context.findRenderObject();
    if (drag == null || box is! RenderBox || !box.attached) return;
    final landing = drag.landing;
    final global = landing == null
        ? _liftedRect(drag)
        : Rect.lerp(
            _landFrom,
            landing.rect,
            Motion.md3Emphasized.transform(_land.value),
          )!;
    final origin = box.localToGlobal(Offset.zero);
    _rect.value = global.shift(-origin);
  }

  @override
  Widget build(BuildContext context) {
    final drag = _shown;
    if (drag == null) return const SizedBox.shrink();
    final item = drag.item;
    // Icons travel without their labels; a widget travels as it is.
    final size = item.resizable
        ? drag.size
        : const Size.square(HomeTileMetrics.icon);
    return IgnorePointer(
      child: RectFollower(
        rect: _rect,
        size: size,
        child: FadeTransition(
          opacity: _opacity,
          child: item.resizable
              ? HomeGridItemCard(item: item)
              : HomeItemIcon(item: item, rasterize: true),
        ),
      ),
    );
  }
}
