import 'package:denial_flutter_sdk/input.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('child regions split by whether windows cover them', () {
    const bar = Rect.fromLTWH(0, 0, 400, 30);
    const menu = Rect.fromLTWH(20, 30, 160, 120);
    final snapshot = ShellInteractionSnapshot(<int, ShellInteractionSurface>{
      1: const ShellInteractionSurface(
        id: 1,
        debugLabel: 'bar',
        pointerPolicy: ShellPointerPolicy.childBounds,
        keyboardPolicy: ShellKeyboardPolicy.none,
        compositorPolicy: ShellCompositorPolicy.normal,
        bounds: bar,
        belowWindows: true,
      ),
      2: const ShellInteractionSurface(
        id: 2,
        debugLabel: 'menu',
        pointerPolicy: ShellPointerPolicy.childBounds,
        keyboardPolicy: ShellKeyboardPolicy.none,
        compositorPolicy: ShellCompositorPolicy.normal,
        bounds: menu,
      ),
      3: const ShellInteractionSurface(
        id: 3,
        debugLabel: 'dismissal',
        pointerPolicy: ShellPointerPolicy.none,
        keyboardPolicy: ShellKeyboardPolicy.capture,
        compositorPolicy: ShellCompositorPolicy.normal,
        observeClientPointerPresses: true,
      ),
    });

    expect(snapshot.childRegions, <Rect>[bar, menu]);
    expect(snapshot.childRegionsBelowWindows, <Rect>[bar]);
    expect(snapshot.childRegionsAboveWindows, <Rect>[menu]);
    expect(snapshot.observesClientPointerPresses, isTrue);
  });

  testWidgets('a bar is below windows and the flyout it opens is not', (
    tester,
  ) async {
    final container = ProviderContainer();
    addTearDown(container.dispose);
    final portal = OverlayPortalController()..show();
    await tester.pumpWidget(
      _Host(
        container: container,
        child: ShellInputBelowWindows(
          child: Align(
            alignment: Alignment.topLeft,
            child: OverlayPortal(
              controller: portal,
              overlayChildBuilder: (_) => const Positioned(
                left: 0,
                top: 100,
                child: ShellInputRegion(
                  debugLabel: 'flyout',
                  child: _Box(width: 50, height: 50),
                ),
              ),
              child: const ShellInputRegion(
                debugLabel: 'bar',
                child: SizedBox(width: 200, height: 20),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pump();

    final snapshot = container.read(shellInteractionRegistryProvider);
    expect(snapshot.childRegionsBelowWindows, <Rect>[
      const Rect.fromLTWH(0, 0, 200, 20),
    ]);
    expect(snapshot.childRegionsAboveWindows, <Rect>[
      const Rect.fromLTWH(0, 100, 50, 50),
    ]);
  });

  testWidgets('presses outside close the scope; presses inside do not', (
    tester,
  ) async {
    final container = ProviderContainer();
    addTearDown(container.dispose);
    final portal = OverlayPortalController()..show();
    var outside = 0;
    await tester.pumpWidget(
      _Host(
        container: container,
        child: Stack(
          children: [
            const Positioned.fill(
              child: ShellInputRegion(
                debugLabel: 'desktop',
                child: SizedBox.expand(),
              ),
            ),
            Positioned(
              left: 0,
              top: 0,
              child: ShellOutsidePressScope(
                debugLabel: 'flyout',
                onOutsidePress: () => outside += 1,
                child: OverlayPortal(
                  controller: portal,
                  // As a menu opened from inside: drawn in the overlay.
                  overlayChildBuilder: (_) => const Positioned(
                    left: 300,
                    top: 300,
                    child: ShellInputRegion(
                      debugLabel: 'menu',
                      child: _Box(width: 50, height: 50),
                    ),
                  ),
                  child: const ShellInputRegion(
                    debugLabel: 'toggle',
                    child: _Box(width: 40, height: 40),
                  ),
                ),
              ),
            ),
          ],
        ),
      ),
    );
    await tester.pump();

    expect(
      container
          .read(shellInteractionRegistryProvider)
          .observesClientPointerPresses,
      isTrue,
    );
    await tester.tapAt(const Offset(10, 10));
    await tester.tapAt(const Offset(320, 320));
    expect(outside, 0);

    await tester.tapAt(const Offset(200, 200));
    expect(outside, 1);

    container.read(shellClientPointerPressesProvider.notifier).notePress();
    await tester.pump();
    expect(outside, 2);
  });
}

/// Takes presses, as a button or a menu entry does.
class _Box extends StatelessWidget {
  const _Box({required this.width, required this.height});

  final double width;
  final double height;

  @override
  Widget build(BuildContext context) => ColoredBox(
    color: const Color(0xFF000000),
    child: SizedBox(width: width, height: height),
  );
}

class _Host extends StatelessWidget {
  const _Host({required this.container, required this.child});

  final ProviderContainer container;
  final Widget child;

  @override
  Widget build(BuildContext context) => UncontrolledProviderScope(
    container: container,
    child: Directionality(
      textDirection: TextDirection.ltr,
      child: Overlay(
        initialEntries: <OverlayEntry>[OverlayEntry(builder: (_) => child)],
      ),
    ),
  );
}
