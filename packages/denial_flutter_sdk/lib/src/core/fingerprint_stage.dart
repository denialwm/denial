import 'package:flutter/widgets.dart';

import '../state/fingerprint_scene.dart';

/// Fingerprint pixels belong to the same Flutter scene and damage lifecycle
/// as the shell. Native never modifies the completed scanout buffer.
class FingerprintStage extends StatefulWidget {
  const FingerprintStage({
    super.key,
    required this.scene,
    required this.locked,
    required this.onLaidOut,
    required this.child,
  });
  final FingerprintScene scene;
  final bool locked;
  final ValueChanged<int> onLaidOut;
  final Widget child;
  @override
  State<FingerprintStage> createState() => _FingerprintStageState();
}

class _FingerprintStageState extends State<FingerprintStage> {
  bool _retainBlack = false;
  Rect _blackRect = Rect.zero;
  @override
  void initState() {
    super.initState();
    _update();
  }

  @override
  void didUpdateWidget(covariant FingerprintStage oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.scene.epoch != widget.scene.epoch ||
        oldWidget.locked != widget.locked) {
      _update();
    }
  }

  void _update() {
    final scene = widget.scene;
    if (scene.black) {
      _retainBlack = true;
      _blackRect = scene.output;
    }
    // A cancelled wake returns to the lock immediately; only successful
    // authentication reveals home with a fade.
    if (!scene.black && !scene.fading) _retainBlack = false;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && widget.scene.epoch == scene.epoch) {
        widget.onLaidOut(scene.epoch);
      }
    });
  }

  @override
  Widget build(BuildContext context) {
    final scene = widget.scene;
    return Stack(
      fit: StackFit.expand,
      children: [
        widget.child,
        // The black guard and target share one opacity animation, so home
        // is revealed as the fingerprint fades, without a blank interval.
        IgnorePointer(
          child: AnimatedOpacity(
            key: const ValueKey('fingerprint-reveal'),
            opacity: scene.fading && !widget.locked ? 0 : 1,
            duration:
                scene.fading &&
                    !widget.locked &&
                    !MediaQuery.disableAnimationsOf(context)
                ? const Duration(milliseconds: 220)
                : Duration.zero,
            onEnd: () {
              // Zero-duration animations can finish during widget update.
              // Retire the guard after that frame, and never retire a retry.
              WidgetsBinding.instance.addPostFrameCallback((_) {
                if (mounted &&
                    widget.scene.epoch == scene.epoch &&
                    !widget.scene.black &&
                    !widget.locked) {
                  setState(() => _retainBlack = false);
                }
              });
            },
            child: Stack(
              fit: StackFit.expand,
              children: [
                if (_retainBlack)
                  Positioned.fromRect(
                    rect: _blackRect,
                    child: const ColoredBox(color: Color(0xff000000)),
                  )
                else if (scene.dimAlpha > 0)
                  Positioned.fromRect(
                    rect: scene.output,
                    child: ColoredBox(
                      color: Color.fromRGBO(0, 0, 0, scene.dimAlpha),
                    ),
                  ),
                if (scene.texture case final texture?)
                  Positioned.fromRect(
                    rect: scene.target,
                    child: _NativeImage(
                      transform: scene.imageTransform,
                      size: scene.target.size,
                      child: Texture(
                        textureId: texture,
                        filterQuality: FilterQuality.none,
                      ),
                    ),
                  ),
              ],
            ),
          ),
        ),
      ],
    );
  }
}

/// The image in its native panel orientation, turned onto the target: a
/// quarter turn lays it out with its sides swapped.
class _NativeImage extends StatelessWidget {
  const _NativeImage({
    required this.transform,
    required this.size,
    required this.child,
  });
  final List<double> transform;
  final Size size;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    final [a, b, c, d] = transform;
    if (a == 1.0 && b == 0.0 && c == 0.0 && d == 1.0) return child;
    final native = a == 0.0 ? size.flipped : size;
    return OverflowBox(
      minWidth: native.width,
      maxWidth: native.width,
      minHeight: native.height,
      maxHeight: native.height,
      child: Transform(
        alignment: Alignment.center,
        transform: Matrix4(a, b, 0, 0, c, d, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1),
        child: child,
      ),
    );
  }
}
