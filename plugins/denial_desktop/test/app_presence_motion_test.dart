import 'package:denial_desktop/src/state/app_presence_motion.dart';
import 'package:test/test.dart';

void main() {
  test('the wallpaper is at its own size on home and never smaller', () {
    expect(homeWallpaperScale(0), 1);
    expect(homeWallpaperScale(-0.3), 1);
    expect(homeWallpaperScale(1), 1 + homeWallpaperZoomAmount);
    expect(homeWallpaperScale(1.4), 1 + homeWallpaperZoomAmount);
  });

  test('a card grows from its icon to the screen', () {
    expect(cardGrowth(85, from: 85, full: 400), 0);
    expect(cardGrowth(60, from: 85, full: 400), 0);
    expect(cardGrowth(400, from: 85, full: 400), 1);
    expect(cardGrowth(242.5, from: 85, full: 400), closeTo(0.5, 1e-9));
    expect(cardGrowth(10, from: 0, full: 0), 1);
  });

  group('deckPresence', () {
    double at({double open = 0, double homeward = 0, double homeShare = 0}) =>
        deckPresence(
          open: open,
          card: 0.6,
          homeward: homeward,
          homeShare: homeShare,
        );

    test('goes from the app to its card with the finger', () {
      expect(at(), 1);
      expect(at(open: 0.5), closeTo(0.8, 1e-9));
      expect(at(open: 1), closeTo(0.6, 1e-9));
      expect(at(open: 1.2), closeTo(0.6, 1e-9));
    });

    test('is home once recents has slid out or home is in the middle', () {
      expect(at(open: 1, homeward: 0.5), closeTo(0.3, 1e-9));
      expect(at(open: 1, homeward: 1), 0);
      expect(at(homeShare: 0.25), 0.75);
      expect(at(homeShare: 1), 0);
    });
  });

  group('flightPresence', () {
    test('a launch from home follows its card', () {
      for (final grown in [0.0, 0.3, 1.0]) {
        expect(flightPresence(grown, at: 0, value: 0), grown);
      }
    });

    test('takes over where the last motion left and ends at both ends', () {
      double presence(double grown) =>
          flightPresence(grown, at: 0.6, value: 0.4);
      expect(presence(0.6), closeTo(0.4, 1e-9));
      expect(presence(0.6 + 1e-6), closeTo(0.4, 1e-5));
      expect(presence(0), 0);
      expect(presence(0.3), closeTo(0.2, 1e-9));
      expect(presence(1), 1);
    });

    test('takes over from an app that fills the screen', () {
      expect(flightPresence(1, at: 1, value: 1), 1);
      expect(flightPresence(0.5, at: 1, value: 1), 0.5);
    });

    test('an app opened over another stays as present', () {
      for (final grown in [0.0, 0.5, 1.0]) {
        expect(flightPresence(grown, at: 0, value: 1), 1);
      }
    });
  });
}
