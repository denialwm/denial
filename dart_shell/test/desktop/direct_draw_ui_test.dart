import 'dart:ui' as ui;

import 'package:denial_desktop/src/desktop/desktop_overview_preview_interaction.dart';
import 'package:denial_desktop/src/desktop/desktop_window_frame_painter.dart';
import 'package:denial_desktop/src/desktop/retained_animated_positioned.dart';
import 'package:denial_desktop/src/widgets/desktop_visibility_transition.dart';
import 'package:denial_desktop/src/widgets/desktop_window_close_animation.dart';
import 'package:denial_desktop/src/widgets/overview/overview_card_label.dart';
import 'package:denial_flutter_sdk/applications.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/shell_theme.dart';
import 'package:denial_flutter_sdk/state.dart' show DesktopWindowCloseEffect;
import 'package:denial_top_bar/src/desktop_system_bar.dart' show paintSparkline;
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

class _RecordedOp {
  const _RecordedOp(this.kind, {this.paint});

  final String kind;
  final Paint? paint;
}

class _RecordingCanvas implements Canvas {
  final List<_RecordedOp> ops = <_RecordedOp>[];

  @override
  void save() => ops.add(const _RecordedOp('save'));

  @override
  void restore() => ops.add(const _RecordedOp('restore'));

  @override
  void saveLayer(Rect? bounds, Paint paint) =>
      ops.add(_RecordedOp('saveLayer', paint: _clonePaint(paint)));

  @override
  void clipPath(Path path, {bool doAntiAlias = true}) =>
      ops.add(const _RecordedOp('clipPath'));

  @override
  void clipRect(
    Rect rect, {
    ui.ClipOp clipOp = ui.ClipOp.intersect,
    bool doAntiAlias = true,
  }) => ops.add(const _RecordedOp('clipRect'));

  @override
  void drawRect(Rect rect, Paint paint) =>
      ops.add(_RecordedOp('drawRect', paint: _clonePaint(paint)));

  @override
  void drawRRect(RRect rrect, Paint paint) =>
      ops.add(_RecordedOp('drawRRect', paint: _clonePaint(paint)));

  @override
  void drawDRRect(RRect outer, RRect inner, Paint paint) =>
      ops.add(_RecordedOp('drawDRRect', paint: _clonePaint(paint)));

  @override
  void drawPath(Path path, Paint paint) =>
      ops.add(_RecordedOp('drawPath', paint: _clonePaint(paint)));

  static Paint _clonePaint(Paint source) => Paint()
    ..color = source.color
    ..style = source.style
    ..strokeWidth = source.strokeWidth
    ..shader = source.shader
    ..maskFilter = source.maskFilter
    ..isAntiAlias = source.isAntiAlias;

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

Widget _shellTestHarness(Widget child) {
  return ProviderScope(
    overrides: [
      localFlutterApplicationRegistryProvider.overrideWithValue(
        LocalFlutterApplicationRegistry(const <LocalFlutterApplication>[]),
      ),
    ],
    child: MediaQuery(
      data: const MediaQueryData(size: Size(800, 600)),
      child: Directionality(
        textDirection: TextDirection.ltr,
        child: Localizations(
          locale: const Locale('en'),
          delegates: AppLocalizations.localizationsDelegates,
          child: ShellTheme(data: const ShellThemeData(), child: child),
        ),
      ),
    ),
  );
}

DenialWindow _window(int id, String title) => DenialWindow(
  objectId: id,
  objectKind: 'window',
  surfaceId: id,
  windowId: id,
  textureId: id,
  title: title,
  appId: 'org.denial.test$id',
  width: 300,
  height: 200,
  surfaceX: 0,
  surfaceY: 0,
  surfaceWidth: 300,
  surfaceHeight: 200,
  textureSourceX: 0,
  textureSourceY: 0,
  textureSourceWidth: 300,
  textureSourceHeight: 200,
  geometryX: 0,
  geometryY: 0,
  geometryWidth: 300,
  geometryHeight: 200,
  monitorId: 1,
  transform: 0,
  scale120: 120,
);

void main() {
  group('direct-draw sparkline painter', () {
    test('uses only clipPath + gradient drawRect + solid filled drawPath', () {
      final canvas = _RecordingCanvas();
      paintSparkline(
        canvas,
        const Size(38, 14),
        history: const <double>[0.15, 0.4, 0.8, 0.35, 0.6],
        accent: const Color(0xFF4DA3FF),
      );

      final pathDraws = canvas.ops.where((op) => op.kind == 'drawPath');
      expect(pathDraws, hasLength(1));
      final strokePaint = pathDraws.single.paint!;
      expect(strokePaint.style, PaintingStyle.fill);
      expect(strokePaint.shader, isNull);
      expect(strokePaint.maskFilter, isNull);

      final rectDraws = canvas.ops.where((op) => op.kind == 'drawRect');
      expect(rectDraws, hasLength(1));
      expect(rectDraws.single.paint!.shader, isNotNull);
      expect(canvas.ops.where((op) => op.kind == 'clipPath'), hasLength(1));
      expect(canvas.ops.where((op) => op.kind == 'saveLayer'), isEmpty);
    });

    test('skips gradient fill clip when history lies flat on baseline', () {
      final canvas = _RecordingCanvas();
      paintSparkline(
        canvas,
        const Size(38, 14),
        history: const <double>[0.0, 0.0, 0.0],
        accent: const Color(0xFF4DA3FF),
      );

      expect(canvas.ops.where((op) => op.kind == 'clipPath'), isEmpty);
      expect(canvas.ops.where((op) => op.kind == 'drawRect'), isEmpty);
      final pathDraws = canvas.ops.where((op) => op.kind == 'drawPath');
      expect(pathDraws, hasLength(1));
      expect(pathDraws.single.paint!.style, PaintingStyle.fill);
    });
  });

  group('direct-draw overview and window decorations (no saveLayer-overlap)', () {
    testWidgets(
      'DesktopOverviewPreviewInteraction fades selection ring without Opacity',
      (tester) async {
        Widget buildPreview({required bool selected}) => _shellTestHarness(
          SizedBox(
            width: 300,
            height: 200,
            child: DesktopOverviewPreviewInteraction(
              compositorRoutesInput: false,
              overviewActive: true,
              overview: true,
              desktopWidget: false,
              dragging: false,
              selected: selected,
              label: 'Test Window',
              onTap: () {},
              onClose: () {},
              onDragStart: () {},
              onDragUpdate: (_) {},
              onDragEnd: () {},
              onDragCancel: () {},
              child: const SizedBox.expand(),
            ),
          ),
        );

        await tester.pumpWidget(buildPreview(selected: false));
        await tester.pumpWidget(buildPreview(selected: true));
        await tester.pump(const Duration(milliseconds: 60));

        expect(find.byType(Opacity), findsNothing);
        expect(find.byType(AnimatedOpacity), findsNothing);
        expect(find.byType(FadeTransition), findsNothing);
      },
    );

    test(
      'DesktopWindowShadowPainter fades color alpha directly and skips 0',
      () {
        final hidden = _RecordingCanvas();
        const DesktopWindowShadowPainter(
          windowId: 1,
          radius: 12,
          shadowColor: Color(0x80000000),
          opacity: 0.0,
        ).paint(hidden, const Size(400, 300));
        expect(hidden.ops, isEmpty);

        final half = _RecordingCanvas();
        const DesktopWindowShadowPainter(
          windowId: 1,
          radius: 12,
          shadowColor: Color(0x80000000),
          opacity: 0.5,
          holeOutset: 2.0,
          devicePixelRatio: 1.0,
        ).paint(half, const Size(400, 300));
        final rrectDraws = half.ops.where((op) => op.kind == 'drawRRect');
        expect(rrectDraws.length, 8);
        expect(half.ops.where((op) => op.kind == 'clipPath').length, 4);
        expect(half.ops.where((op) => op.kind == 'saveLayer'), isEmpty);
        for (final draw in rrectDraws) {
          expect(draw.paint!.color.a, closeTo(0.25, 0.02));
        }
      },
    );

    testWidgets(
      'DesktopWindowFrameLayers fades shadow and border without Opacity',
      (tester) async {
        await tester.pumpWidget(
          _shellTestHarness(
            const SizedBox(
              width: 300,
              height: 200,
              child: DesktopPresentationOpacity(
                opacity: 0.4,
                child: DesktopWindowFrameLayers(
                  windowId: 1,
                  devicePixelRatio: 1.0,
                  radius: 12,
                  frameColor: Color(0xFF202020),
                  borderColor: Color(0xFF4DA3FF),
                  borderWidth: 2.0,
                  shadowHoleOutset: 2.0,
                  child: SizedBox.expand(),
                ),
              ),
            ),
          ),
        );

        expect(find.byType(Opacity), findsNothing);
        expect(find.byType(DesktopVisibilityFade), findsNothing);
        final stack = tester.widget<Stack>(
          find.descendant(
            of: find.byType(DesktopWindowFrameLayers),
            matching: find.byType(Stack),
          ),
        );
        expect(stack.children.length, 3);
        expect(stack.children[0], isA<SizedBox>());
        expect(stack.children[1], isA<DesktopWindowRepaintBoundary>());
      },
    );

    testWidgets(
      'OverviewCardLabel fades split label without a shared outer Opacity',
      (tester) async {
        final controller = AnimationController(
          vsync: const TestVSync(),
          value: 0.5,
        );
        addTearDown(controller.dispose);
        final first = _window(1, 'Terminal');
        final second = _window(2, 'Files');

        await tester.pumpWidget(
          _shellTestHarness(
            SizedBox(
              width: 320,
              height: OverviewCardLabel.height,
              child: OverviewCardLabel(
                window: first,
                splitWindows: <DenialWindow>[first, second],
                opacity: controller,
              ),
            ),
          ),
        );

        // No Opacity or FadeTransition wraps the outer Stack or Row.
        final outerRow = find.byType(Row);
        expect(outerRow, findsOneWidget);
        expect(
          find.ancestor(of: outerRow, matching: find.byType(Opacity)),
          findsNothing,
        );
        expect(
          find.ancestor(of: outerRow, matching: find.byType(FadeTransition)),
          findsNothing,
        );
      },
    );
  });

  group('direct-draw axis-aligned transforms (no clipRect-xform)', () {
    test('desktopWindowCloseTransform stays strictly positive scale', () {
      for (final effect in DesktopWindowCloseEffect.values) {
        for (var step = 0; step <= 20; step += 1) {
          final progress = step / 20.0;
          final result = desktopWindowCloseTransform(effect, progress);
          expect(result.scale, greaterThan(0.0));
          expect(result.opacity, inInclusiveRange(0.0, 1.0));
        }
      }
    });

    testWidgets('DesktopWindowCloseAnimation emits no rotation transform', (
      tester,
    ) async {
      for (final effect in <DesktopWindowCloseEffect>[
        DesktopWindowCloseEffect.implode,
        DesktopWindowCloseEffect.fade,
        DesktopWindowCloseEffect.explosion,
      ]) {
        await tester.pumpWidget(
          _shellTestHarness(
            SizedBox(
              width: 300,
              height: 200,
              child: DesktopWindowCloseAnimation(
                effect: effect,
                seed: 7,
                onCompleted: () {},
                child: const SizedBox.expand(),
              ),
            ),
          ),
        );
        await tester.pump(const Duration(milliseconds: 120));

        for (final element in find.byType(Transform).evaluate()) {
          final matrix = (element.widget as Transform).transform;
          // Translation + positive scale only: off-diagonal XY entries are 0.
          expect(matrix.entry(0, 1), closeTo(0.0, 1e-9));
          expect(matrix.entry(1, 0), closeTo(0.0, 1e-9));
          expect(matrix.entry(0, 0), greaterThan(0.0));
          expect(matrix.entry(1, 1), greaterThan(0.0));
        }
      }
    });

    testWidgets(
      'RetainedAnimatedPositioned skips painting empty visual rectangles',
      (tester) async {
        var childPainted = false;
        await tester.pumpWidget(
          MediaQuery(
            data: const MediaQueryData(size: Size(400, 300)),
            child: Directionality(
              textDirection: TextDirection.ltr,
              child: Stack(
                children: [
                  RetainedAnimatedPositioned(
                    duration: Duration.zero,
                    rect: Rect.zero,
                    layoutRect: const Rect.fromLTWH(0, 0, 200, 150),
                    child: CustomPaint(
                      painter: _ProbePainter(() => childPainted = true),
                    ),
                  ),
                ],
              ),
            ),
          ),
        );

        expect(childPainted, isFalse);
      },
    );
  });
}

class _ProbePainter extends CustomPainter {
  const _ProbePainter(this.onPaint);

  final VoidCallback onPaint;

  @override
  void paint(Canvas canvas, Size size) => onPaint();

  @override
  bool shouldRepaint(covariant _ProbePainter oldDelegate) => false;
}
