import 'package:denial_desktop/src/features/default_shell/panel_composition.dart';
import 'package:denial_desktop/src/widgets/shade/plugin_status_marks.dart';
import 'package:denial_desktop/src/widgets/shade/status_glyphs.dart';
import 'package:denial_flutter_sdk/status_bar.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

class _QuietFan extends Notifier<bool> {
  @override
  bool build() => false;

  void turnOn() => state = true;
}

final _quietFan = NotifierProvider<_QuietFan, bool>(_QuietFan.new);

class _QuietFanMark implements ShellStatusMark {
  const _QuietFanMark();

  @override
  String get id => 'test.quietFan';

  @override
  StatusMarkState? watch(BuildContext context, WidgetRef ref) =>
      ref.watch(_quietFan)
      ? const StatusMarkState(icon: IconData(0xe1b0), label: 'Quiet fan')
      : null;
}

class _RecordingMark implements ShellStatusMark {
  const _RecordingMark();

  @override
  String get id => 'test.recording';

  @override
  StatusMarkState? watch(BuildContext context, WidgetRef ref) =>
      const StatusMarkState(
        icon: IconData(0xe061),
        label: 'Recording',
        private: true,
      );
}

Widget _host(ProviderContainer container, {bool lockScreen = false}) =>
    UncontrolledProviderScope(
      container: container,
      child: Directionality(
        textDirection: TextDirection.ltr,
        child: Center(
          child: PluginStatusMarks(
            color: const Color(0xFFFFFFFF),
            lockScreen: lockScreen,
          ),
        ),
      ),
    );

void main() {
  testWidgets('a mark shows while its state is on, with the group gap', (
    tester,
  ) async {
    final semantics = tester.ensureSemantics();
    final container = ProviderContainer(
      overrides: [
        statusMarksProvider.overrideWithValue(const [_QuietFanMark()]),
      ],
    );
    addTearDown(container.dispose);
    await tester.pumpWidget(_host(container));
    expect(find.byType(Icon), findsNothing);

    container.read(_quietFan.notifier).turnOn();
    await tester.pump();
    expect(find.byType(Icon), findsOneWidget);
    expect(find.bySemanticsLabel('Quiet fan'), findsOneWidget);
    const metrics = StatusRowMetrics();
    expect(
      tester.getSize(find.byType(PluginStatusMarks)).width,
      metrics.iconHeight + metrics.groupGap,
    );
    semantics.dispose();
  });

  testWidgets('a private mark stays off the lock screen', (tester) async {
    final container = ProviderContainer(
      overrides: [
        statusMarksProvider.overrideWithValue(const [_RecordingMark()]),
      ],
    );
    addTearDown(container.dispose);
    await tester.pumpWidget(_host(container));
    expect(find.byType(Icon), findsOneWidget);
    await tester.pumpWidget(_host(container, lockScreen: true));
    expect(find.byType(Icon), findsNothing);
  });
}
