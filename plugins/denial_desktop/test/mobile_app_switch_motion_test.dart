import 'package:denial_desktop/src/features/mobile/mobile_app_switch_motion.dart';
import 'package:test/test.dart';

void main() {
  group('selectMobileAppSwitchStyle', () {
    test('uses handoff when switching between two live visible apps', () {
      expect(
        selectMobileAppSwitchStyle(
          wasVisible: true,
          isVisible: true,
          animationsDisabled: false,
          isTransientToggle: false,
          outgoingStillOpen: true,
        ),
        MobileAppSwitchStyle.handoff,
      );
    });

    test('uses reveal when the outgoing app already closed', () {
      expect(
        selectMobileAppSwitchStyle(
          wasVisible: true,
          isVisible: true,
          animationsDisabled: false,
          isTransientToggle: false,
          outgoingStillOpen: false,
        ),
        MobileAppSwitchStyle.reveal,
      );
    });

    test('skips animation when hidden by deck, disabled, or transient', () {
      expect(
        selectMobileAppSwitchStyle(
          wasVisible: false,
          isVisible: true,
          animationsDisabled: false,
          isTransientToggle: false,
          outgoingStillOpen: true,
        ),
        MobileAppSwitchStyle.none,
      );
      expect(
        selectMobileAppSwitchStyle(
          wasVisible: true,
          isVisible: false,
          animationsDisabled: false,
          isTransientToggle: false,
          outgoingStillOpen: true,
        ),
        MobileAppSwitchStyle.none,
      );
      expect(
        selectMobileAppSwitchStyle(
          wasVisible: true,
          isVisible: true,
          animationsDisabled: true,
          isTransientToggle: false,
          outgoingStillOpen: true,
        ),
        MobileAppSwitchStyle.none,
      );
      expect(
        selectMobileAppSwitchStyle(
          wasVisible: true,
          isVisible: true,
          animationsDisabled: false,
          isTransientToggle: true,
          outgoingStillOpen: true,
        ),
        MobileAppSwitchStyle.none,
      );
    });
  });

  group('sampleMobileAppSwitch', () {
    test('handoff separates layers in depth, dissolves outgoing early, and lands flush', () {
      final start = sampleMobileAppSwitch(
        MobileAppSwitchStyle.handoff,
        0.0,
        windowRadius: 24.0,
      );
      expect(start.outgoingScale, 1.0);
      expect(start.outgoingOffsetY, 0.0);
      expect(start.outgoingOpacity, 1.0);
      expect(start.outgoingRadius, 0.0);
      expect(start.incomingOpacity, 0.0);
      expect(start.incomingScale, lessThan(0.92));
      expect(start.incomingOffsetY, greaterThan(40.0));
      expect(start.incomingRadius, greaterThan(24.0));
      expect(start.incomingShadowAlpha, 0.0);

      final mid = sampleMobileAppSwitch(
        MobileAppSwitchStyle.handoff,
        0.45,
        windowRadius: 24.0,
      );
      expect(mid.outgoingScale, lessThan(0.96));
      expect(mid.outgoingOffsetY, lessThan(0.0));
      expect(mid.outgoingDimAlpha, greaterThan(0.0));
      expect(mid.incomingOpacity, 1.0);
      expect(mid.incomingShadowAlpha, greaterThan(0.0));

      final tail = sampleMobileAppSwitch(
        MobileAppSwitchStyle.handoff,
        0.9,
        windowRadius: 24.0,
      );
      expect(tail.outgoingOpacity, 0.0);

      final end = sampleMobileAppSwitch(
        MobileAppSwitchStyle.handoff,
        1.0,
        windowRadius: 24.0,
      );
      expect(end.outgoingOpacity, 0.0);
      expect(end.incomingScale, 1.0);
      expect(end.incomingOffsetY, 0.0);
      expect(end.incomingOpacity, 1.0);
      expect(end.incomingRadius, 0.0);
      expect(end.incomingShadowAlpha, 0.0);
    });

    test(
      'reveal steps incoming forward from depth without an outgoing layer',
      () {
        final start = sampleMobileAppSwitch(
          MobileAppSwitchStyle.reveal,
          0.0,
          windowRadius: 20.0,
        );
        expect(start.outgoingOpacity, 0.0);
        expect(start.incomingOffsetY, lessThan(0.0));
        expect(start.incomingScale, lessThan(0.95));
        expect(start.incomingOpacity, closeTo(0.76, 0.001));
        expect(start.incomingShadowAlpha, 0.0);

        final end = sampleMobileAppSwitch(
          MobileAppSwitchStyle.reveal,
          1.0,
          windowRadius: 20.0,
        );
        expect(end.incomingScale, 1.0);
        expect(end.incomingOffsetY, 0.0);
        expect(end.incomingOpacity, 1.0);
        expect(end.incomingRadius, 0.0);
      },
    );
  });
}
