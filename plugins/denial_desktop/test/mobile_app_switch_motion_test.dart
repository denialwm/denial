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
    test('handoff starts clean, dissolves outgoing early, and lands flush', () {
      final start = sampleMobileAppSwitch(
        MobileAppSwitchStyle.handoff,
        0.0,
        windowRadius: 24.0,
      );
      expect(start.outgoingScale, 1.0);
      expect(start.outgoingOpacity, 1.0);
      expect(start.outgoingRadius, 0.0);
      expect(start.incomingOpacity, 0.0);
      expect(start.incomingScale, lessThan(1.0));
      expect(start.incomingOffsetY, greaterThan(0.0));
      expect(start.incomingRadius, 24.0);

      final mid = sampleMobileAppSwitch(
        MobileAppSwitchStyle.handoff,
        0.5,
        windowRadius: 24.0,
      );
      expect(mid.outgoingScale, lessThan(1.0));
      expect(mid.outgoingDimAlpha, greaterThan(0.0));
      expect(mid.incomingOpacity, greaterThan(0.9));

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
    });

    test(
      'reveal never paints an outgoing layer and steps incoming forward',
      () {
        final start = sampleMobileAppSwitch(
          MobileAppSwitchStyle.reveal,
          0.0,
          windowRadius: 20.0,
        );
        expect(start.outgoingOpacity, 0.0);
        expect(start.incomingOffsetY, 0.0);
        expect(start.incomingScale, lessThan(1.0));
        expect(start.incomingOpacity, closeTo(0.85, 0.001));

        final end = sampleMobileAppSwitch(
          MobileAppSwitchStyle.reveal,
          1.0,
          windowRadius: 20.0,
        );
        expect(end.incomingScale, 1.0);
        expect(end.incomingOpacity, 1.0);
        expect(end.incomingRadius, 0.0);
      },
    );
  });
}
