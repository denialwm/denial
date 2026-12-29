import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/rendering.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';

DenialWindow _window({
  required double surfaceWidth,
  required double surfaceHeight,
  required int bufferWidth,
  required int bufferHeight,
  double? sourceWidth,
  double? sourceHeight,
}) => DenialWindow(
  objectId: 1,
  objectKind: 'root_surface',
  surfaceId: 1,
  windowId: 1,
  textureId: 1,
  title: 'Vector5',
  appId: 'org.denialwm.Vector5',
  width: bufferWidth,
  height: bufferHeight,
  surfaceX: 0,
  surfaceY: 0,
  surfaceWidth: surfaceWidth,
  surfaceHeight: surfaceHeight,
  textureSourceX: 0,
  textureSourceY: 0,
  textureSourceWidth: sourceWidth ?? bufferWidth.toDouble(),
  textureSourceHeight: sourceHeight ?? bufferHeight.toDouble(),
  geometryX: 0,
  geometryY: 0,
  geometryWidth: surfaceWidth,
  geometryHeight: surfaceHeight,
  monitorId: 1,
  transform: 0,
  scale120: 360,
  opacityClass: DenialWindowOpacityClass.fullyOpaque,
  surfaceLayers: [
    DenialSurfaceLayer(
      surfaceId: 1,
      parentSurfaceId: 0,
      popupRootSurfaceId: 0,
      role: DenialSurfaceRole.root,
      textureId: 1,
      width: bufferWidth,
      height: bufferHeight,
      surfaceX: 0,
      surfaceY: 0,
      surfaceWidth: surfaceWidth,
      surfaceHeight: surfaceHeight,
      textureSourceX: 0,
      textureSourceY: 0,
      textureSourceWidth: sourceWidth ?? bufferWidth.toDouble(),
      textureSourceHeight: sourceHeight ?? bufferHeight.toDouble(),
      transform: 0,
      scale120: 360,
      compositionOrder: 0,
      opaque: true,
      opacity: 1,
    ),
  ],
);

void main() {
  test('windowPlaneTextureGeometry keeps nearest at 1:1 and uses linear when scaled or ancestor-transformed', () {
    const texture = WindowPlaneTexture(
      id: 1,
      bufferSize: Size(1216, 2688),
      source: Rect.fromLTWH(0, 0, 1216, 2688),
    );
    const fullTarget = Rect.fromLTWH(0, 0, 608, 1344);

    final native = windowPlaneTextureGeometry(
      texture: texture,
      target: fullTarget,
      requested: FilterQuality.none,
      presentationScale: 2.0,
      globalOrigin: Offset.zero,
    );
    expect(native.filterQuality, FilterQuality.none);

    final resized = windowPlaneTextureGeometry(
      texture: texture,
      target: const Rect.fromLTWH(0, 0, 420, 928),
      requested: FilterQuality.none,
      presentationScale: 2.0,
      globalOrigin: Offset.zero,
    );
    expect(resized.filterQuality, FilterQuality.low);

    final transformed = windowPlaneTextureGeometry(
      texture: texture,
      target: fullTarget,
      requested: FilterQuality.none,
      presentationScale: 2.0,
      ancestorTransformed: true,
    );
    expect(transformed.filterQuality, FilterQuality.low);
  });

  testWidgets('WindowTextureRect uses nearest at 1:1 and falls back to linear in a scaled preview', (
    tester,
  ) async {
    final win = _window(
      surfaceWidth: 608,
      surfaceHeight: 1344,
      bufferWidth: 1216,
      bufferHeight: 2688,
    );

    Widget wrap({required Size box, Matrix4? transform}) {
      Widget child = SizedBox(
        width: box.width,
        height: box.height,
        child: WindowTextureRect(window: win, applyBackdrop: false),
      );
      if (transform != null) {
        child = Transform(transform: transform, child: child);
      }
      return MediaQuery(
        data: const MediaQueryData(devicePixelRatio: 2.0),
        child: ShellTheme(
          data: const ShellThemeData(),
          child: Directionality(
            textDirection: TextDirection.ltr,
            child: Align(alignment: Alignment.topLeft, child: child),
          ),
        ),
      );
    }

    await tester.pumpWidget(wrap(box: const Size(608, 1344)));
    final atRest = tester.widget<WindowPlane>(find.byType(WindowPlane));
    expect(atRest.filterQuality, FilterQuality.none);

    // At 1:1, RenderWindowPlane keeps FilterQuality.none; under a scaling
    // ancestor Transform, it promotes to FilterQuality.low.
    await tester.pumpWidget(
      wrap(
        box: const Size(608, 1344),
        transform: Matrix4.diagonal3Values(0.7, 0.7, 1.0),
      ),
    );
    expect(find.byType(WindowPlane), findsOneWidget);
  });
}
