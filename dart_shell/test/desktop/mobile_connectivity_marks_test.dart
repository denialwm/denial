import 'dart:async';

import 'package:denial_desktop/src/widgets/shade/status_glyphs.dart';
import 'package:denial_flutter_sdk/localization.dart';
import 'package:denial_flutter_sdk/state.dart';
import 'package:denial_flutter_sdk/system_services.dart';
import 'package:denial_sdk/system.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';

// No real network services, SIM reads, or device/UI events are used.
class _ConnectedWifi extends NetworkConnectivityController {
  @override
  NetworkConnectivityState build() =>
      NetworkConnectivityState.initial().copyWith(
        snapshot: NetworkSnapshot(
          serviceAvailable: true,
          wifiDeviceAvailable: true,
          wirelessHardwareEnabled: true,
          wirelessEnabled: true,
          status: NetworkConnectivityStatus.online,
          networks: [
            WifiNetwork(
              ssid: 'test',
              ssidBytes: [116, 101, 115, 116],
              security: WifiSecurity.open,
              strength: 80,
              frequency: 2400,
              devicePath: '/wifi/0',
              networkPath: '/ap/0',
              savedNetworkPath: null,
              connected: true,
              available: true,
            ),
          ],
          activeNetworkPath: '/ap/0',
          devicePath: '/wifi/0',
          lastScan: 0,
          radioPermission: NetworkPermission.allowed,
          controlPermission: NetworkPermission.allowed,
          modifyPermission: NetworkPermission.allowed,
        ),
      );
}

void main() {
  for (final scale in [1.0, 2.0]) {
    testWidgets('SIM controls icon, gap and semantics at scale $scale', (
      tester,
    ) async {
      final semantics = tester.ensureSemantics();
      final updates = StreamController<MobileNetworkSnapshot>();
      addTearDown(updates.close);
      final l10n = AppLocalizationsEn();
      final metrics = StatusRowMetrics(scale);
      final withSignal =
          metrics.signalWidth + metrics.wifiWidth + metrics.groupGap * 2;
      await tester.pumpWidget(
        ProviderScope(
          overrides: [
            networkConnectivityProvider.overrideWith(_ConnectedWifi.new),
            mobileNetworkProvider.overrideWith((ref) => updates.stream),
          ],
          child: DenialLocalizationScope(
            locale: const Locale('en'),
            child: Directionality(
              textDirection: TextDirection.ltr,
              child: Center(child: MobileConnectivityMarks(scale: scale)),
            ),
          ),
        ),
      );
      await tester.pump();

      void unavailable({
        bool disconnected = false,
        CellularMark mark = CellularMark.unavailable,
      }) {
        expect(find.byType(SignalGlyph), findsOneWidget);
        expect(tester.widget<SignalGlyph>(find.byType(SignalGlyph)).mark, mark);
        expect(
          find.bySemanticsLabel(
            mark == CellularMark.locked
                ? l10n.simLocked
                : disconnected
                ? l10n.mobileDisconnected
                : l10n.mobileUnavailable,
          ),
          findsOneWidget,
        );
        expect(find.bySemanticsLabel(l10n.mobileConnected), findsNothing);
        expect(
          tester.getSize(find.byType(MobileConnectivityMarks)).width,
          closeTo(withSignal, 0.001),
        );
        // Wi-Fi never turns an unavailable cellular icon into a working one.
        expect(tester.widget<WifiGlyph>(find.byType(WifiGlyph)).active, isTrue);
      }

      Future<void> emit(MobileNetworkSnapshot snapshot) async {
        updates.add(snapshot);
        await tester.pump();
        await tester.pump();
      }

      void hidden() {
        expect(find.byType(SignalGlyph), findsNothing);
        expect(find.bySemanticsLabel(l10n.mobileDisconnected), findsNothing);
        expect(find.bySemanticsLabel(l10n.mobileConnected), findsNothing);
        expect(find.bySemanticsLabel(l10n.mobileUnavailable), findsNothing);
        expect(
          tester.getSize(find.byType(MobileConnectivityMarks)).width,
          closeTo(metrics.wifiWidth + metrics.groupGap, 0.001),
        ); // No cellular gap remains.
        expect(find.byType(WifiGlyph), findsOneWidget);
      }

      // Cellular shows only once a modem has been seen or a SIM proven.
      hidden();
      updates.addError(StateError('Discovery unavailable'));
      await tester.pump();
      await tester.pump();
      hidden();
      await emit(
        const MobileNetworkSnapshot(simPresence: MobileSimPresence.absent),
      );
      hidden();

      for (final snapshot in const [
        MobileNetworkSnapshot(
          modemPath: '/modem/0',
          simPresence: MobileSimPresence.unknown,
        ),
        MobileNetworkSnapshot(
          simPresence: MobileSimPresence.present,
          unlockRequired: 2,
        ),
        MobileNetworkSnapshot(simPresence: MobileSimPresence.present),
        // Searching, or no service.
        MobileNetworkSnapshot(
          modemPath: '/modem/0',
          simPresence: MobileSimPresence.present,
          managerAvailable: true,
        ),
      ]) {
        await emit(snapshot);
        unavailable(
          disconnected: snapshot.managerAvailable,
          mark: snapshot.locked
              ? CellularMark.locked
              : snapshot.managerAvailable
              ? CellularMark.noService
              : CellularMark.unavailable,
        );
      }

      // A registered SIM shows its signal without mobile data; only the
      // label and the missing technology say data is down.
      for (final snapshot in const [
        MobileNetworkSnapshot(
          simPresence: MobileSimPresence.present,
          registered: true,
          connected: true,
          managerAvailable: true,
          enabled: false,
          hardwareEnabled: true,
          strength: 50,
          technology: '4G',
        ),
        MobileNetworkSnapshot(
          simPresence: MobileSimPresence.present,
          registered: true,
          connected: true,
          managerAvailable: false,
          strength: 50,
        ),
      ]) {
        await emit(snapshot);
        expect(
          tester.widget<SignalGlyph>(find.byType(SignalGlyph)).mark,
          CellularMark.bars,
        );
        expect(find.text('4G'), findsNothing);
        expect(
          find.bySemanticsLabel(
            snapshot.managerAvailable
                ? l10n.mobileDisconnected
                : l10n.mobileUnavailable,
          ),
          findsOneWidget,
        );
        expect(find.bySemanticsLabel(l10n.mobileConnected), findsNothing);
        expect(
          tester.getSize(find.byType(MobileConnectivityMarks)).width,
          closeTo(withSignal, 0.001),
        );
      }

      const working = MobileNetworkSnapshot(
        modemPath: '/modem/0',
        simPresence: MobileSimPresence.present,
        registered: true,
        connected: true,
        managerAvailable: true,
        enabled: true,
        hardwareEnabled: true,
        strength: 75,
      );
      void connected() {
        expect(find.byType(SignalGlyph), findsOneWidget);
        expect(
          tester.widget<SignalGlyph>(find.byType(SignalGlyph)).mark,
          CellularMark.bars,
        );
        expect(find.bySemanticsLabel(l10n.mobileConnected), findsOneWidget);
        expect(find.bySemanticsLabel(l10n.mobileDisconnected), findsNothing);
        expect(find.bySemanticsLabel(l10n.mobileUnavailable), findsNothing);
        expect(
          tester.getSize(find.byType(MobileConnectivityMarks)).width,
          closeTo(withSignal, 0.001),
        );
      }

      await emit(working);
      connected();
      updates.addError(StateError('Backend lost after working'));
      await tester.pump();
      await tester.pump();
      unavailable();
      await emit(working);
      connected();
      await emit(working.unavailable());
      unavailable();
      await emit(working);
      connected();

      // The technology shows beside the bars while data runs over it.
      expect(find.text('4G'), findsNothing);
      await emit(
        const MobileNetworkSnapshot(
          modemPath: '/modem/0',
          simPresence: MobileSimPresence.present,
          registered: true,
          connected: true,
          managerAvailable: true,
          enabled: true,
          hardwareEnabled: true,
          strength: 75,
          technology: '4G',
        ),
      );
      expect(find.text('4G'), findsOneWidget);
      expect(find.bySemanticsLabel(l10n.mobileConnected), findsOneWidget);
      // The tester checks for live handles before tear-down runs.
      semantics.dispose();
    });
  }

  // Issue 409: every mark and label shares one centre line, labels by their
  // capitals rather than their line boxes, with one gap between groups.
  testWidgets('status cluster shares one centre line and even gaps', (
    tester,
  ) async {
    const metrics = StatusRowMetrics();
    await tester.pumpWidget(
      ProviderScope(
        overrides: [
          networkConnectivityProvider.overrideWith(_ConnectedWifi.new),
          mobileNetworkProvider.overrideWith(
            (ref) => Stream.value(
              const MobileNetworkSnapshot(
                modemPath: '/modem/0',
                simPresence: MobileSimPresence.present,
                registered: true,
                connected: true,
                managerAvailable: true,
                enabled: true,
                hardwareEnabled: true,
                strength: 75,
                technology: '5G',
              ),
            ),
          ),
        ],
        child: DenialLocalizationScope(
          locale: const Locale('en'),
          child: const Directionality(
            textDirection: TextDirection.ltr,
            child: Center(
              child: StatusCluster(
                battery: BatteryStatus(capacity: 52, charging: false),
              ),
            ),
          ),
        ),
      ),
    );
    await tester.pump();
    await tester.pump();

    final centre = tester.getCenter(find.byType(StatusCluster)).dy;
    final marks = [
      find.byType(SignalGlyph),
      find.byType(WifiGlyph),
      find.descendant(
        of: find.byType(BatteryMark),
        matching: find.byType(CustomPaint),
      ),
    ];
    for (final mark in marks) {
      final rect = tester.getRect(mark);
      expect(rect.height, closeTo(metrics.iconHeight, 0.001));
      expect(rect.center.dy, closeTo(centre, 0.001));
    }
    for (final label in ['5G', '52%']) {
      final paragraph = tester.renderObject<RenderParagraph>(find.text(label));
      final baseline = paragraph.getDryBaseline(
        paragraph.constraints,
        TextBaseline.alphabetic,
      )!;
      final capTop =
          paragraph.localToGlobal(Offset.zero).dy +
          baseline.roundToDouble() -
          metrics.labelSize * statusCapHeightRatio;
      expect(
        capTop + metrics.labelSize * statusCapHeightRatio / 2,
        closeTo(centre, 0.001),
      );
    }
    double gap(Finder left, Finder right) =>
        tester.getRect(right).left - tester.getRect(left).right;
    expect(
      gap(find.byType(SignalGlyph), find.byType(WifiGlyph)),
      closeTo(metrics.groupGap, 0.001),
    );
    expect(
      gap(find.byType(WifiGlyph), find.byType(BatteryMark)),
      closeTo(metrics.groupGap, 0.001),
    );
  });
}
