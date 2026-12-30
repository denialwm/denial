import 'dart:convert';
import 'dart:ui';

import 'package:denial_flutter_sdk/backdrop_blur_level.dart';
import 'package:denial_flutter_sdk/glass_configuration.dart';
import 'package:denial_flutter_sdk/models.dart';
import 'package:denial_flutter_sdk/settings.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('section toJson methods return mutable maps with expected types', () {
    const settings = ShellSettings();
    final document = settings.toJson();

    final localization = document['localization']! as Map<String, Object>;
    final appearance = document['appearance']! as Map<String, Object?>;
    final layout = document['layout']! as Map<String, Object?>;
    final overlays = document['overlays']! as Map<String, Object>;
    final animations = document['animations']! as Map<String, Object>;
    final lockScreen = document['lockScreen']! as Map<String, Object>;
    final power = document['power']! as Map<String, Object>;
    final plugins = document['plugins']! as Map<String, Object>;

    expect(localization, settings.localization.toJson());
    expect(appearance, settings.appearance.toJson());
    expect(layout, settings.layout.toJson());
    expect(overlays, settings.overlays.toJson());
    expect(animations, settings.animations.toJson());
    expect(lockScreen, settings.lockScreen.toJson());
    expect(power, settings.power.toJson());
    expect(plugins, settings.plugins.toJson());

    // Confirm mutability and nullable reset support for in-place patching.
    localization['twentyFourHourClock'] = false;
    appearance['panelOpacity'] = 0.75;
    layout['systemBarSide'] = null;
    overlays['launcher'] = <String, Object>{'width': 600.0};
    animations['durationScale'] = 1.5;
    lockScreen['blurRadius'] = 4.0;
    power['idleLockEnabled'] = false;
    plugins['example.option'] = true;

    expect(layout['systemBarSide'], isNull);
    expect(appearance['panelOpacity'], 0.75);
  });

  test('appearance diff preserves paired backdropBlurSigma and omits empty color quantizations', () {
    const base = ShellSettings(
      appearance: ShellAppearanceSettings(
        backdropBlurLevel: ShellBackdropBlurLevel.good,
      ),
    );

    // good and fast both use sigma 6; switching between them must still emit
    // backdropBlurSigma alongside backdropBlurLevel.
    final sameSigma = base.copyWith(
      appearance: base.appearance.copyWith(
        backdropBlurLevel: ShellBackdropBlurLevel.fast,
      ),
    );
    expect(sameSigma.differenceFrom(base), <String, Object?>{
      'appearance': <String, Object?>{
        'backdropBlurLevel': 'fast',
        'backdropBlurSigma': ShellBackdropBlurLevel.fast.sigma,
      },
    });

    // Changing an unrelated appearance field must not emit backdropBlurSigma.
    final opacityOnly = base.copyWith(
      appearance: base.appearance.copyWith(panelOpacity: 0.75),
    );
    expect(opacityOnly.differenceFrom(base), <String, Object?>{
      'appearance': <String, Object?>{'panelOpacity': 0.75},
    });

    // Two distinct float Color values that quantize to the same ARGB32 int
    // must not produce an empty appearance section in the patch.
    const c1 = Color.from(alpha: 1, red: 0.5, green: 0.5, blue: 0.5);
    const c2 = Color.from(alpha: 1, red: 0.5 + 1e-6, green: 0.5, blue: 0.5);
    expect(c1 == c2, isFalse);
    expect(c1.toARGB32(), c2.toARGB32());

    final beforeColor = base.copyWith(
      appearance: base.appearance.copyWith(customAccentColor: c1),
    );
    final afterColor = base.copyWith(
      appearance: base.appearance.copyWith(customAccentColor: c2),
    );
    expect(afterColor.appearance != beforeColor.appearance, isTrue);
    expect(afterColor.differenceFrom(beforeColor), isEmpty);
  });

  test('key-diffed sections handle nested collections and null resets', () {
    const base = ShellSettings(
      appearance: ShellAppearanceSettings(
        shellScales: <String, double>{'DP-1': 1.25},
      ),
      layout: ShellLayoutSettings(
        systemBarSide: SystemBarSide.top,
        systemBarOutputNames: <String>['DP-1'],
      ),
      power: ShellPowerSettings(
        onBattery: ShellBatteryIdleSettings(idleDpmsEnabled: false),
      ),
    );

    final next = base.copyWith(
      localization: base.localization.copyWith(twentyFourHourClock: false),
      appearance: base.appearance.copyWith(
        glass: base.appearance.glass.copyWith(opacity: 0.6),
        shellScales: <String, double>{'DP-1': 1.25, 'HDMI-A-1': 1.5},
      ),
      layout: base.layout.copyWith(
        clearSystemBarSide: true,
        systemBarOutputNames: <String>['DP-1', 'HDMI-A-1'],
      ),
      overlays: base.overlays.withPlacement(
        ShellOverlaySurface.launcher,
        base.overlays.launcher.copyWith(width: 800),
      ),
      animations: base.animations.copyWith(animateLockScreen: false),
      lockScreen: base.lockScreen.copyWith(fingerprintUnlock: false),
      power: base.power.copyWith(
        onBattery: const ShellBatteryIdleSettings(),
        screenOffLockDelaySeconds: 15,
      ),
      osk: base.osk.copyWith(resizeApps: true),
    );

    final diff = next.differenceFrom(base);
    expect(diff, <String, Object?>{
      'localization': <String, Object?>{'twentyFourHourClock': false},
      'appearance': <String, Object?>{
        'glass': next.appearance.glass.toJson(),
        'shellScales': <String, double>{'DP-1': 1.25, 'HDMI-A-1': 1.5},
      },
      'layout': <String, Object?>{
        'systemBarSide': null,
        'systemBarOutputs': <String>['DP-1', 'HDMI-A-1'],
      },
      'overlays': <String, Object?>{
        'launcher': <String, Object>{
          'anchor': next.overlays.launcher.anchor.name,
          'width': 800.0,
          'height': next.overlays.launcher.height,
          'margin': next.overlays.launcher.margin,
          'hoverTriggerEnabled': next.overlays.launcher.hoverTriggerEnabled,
        },
      },
      'animations': <String, Object?>{'animateLockScreen': false},
      'lockScreen': <String, Object?>{'fingerprintUnlock': false},
      'power': <String, Object?>{
        'onBattery': const <String, Object>{},
        'screenOffLockDelaySeconds': 15,
      },
      'osk': <String, Object?>{'resizeApps': true},
    });

    // Equal-contents collection values in glass and shellScales should be
    // omitted when another field in the section changes.
    final sameCollections = base.copyWith(
      appearance: base.appearance.copyWith(
        panelOpacity: 0.8,
        glass: const ShellGlassConfiguration(),
        shellScales: <String, double>{'DP-1': 1.25},
      ),
      layout: base.layout.copyWith(
        maximizePadding: 12,
        systemBarOutputNames: <String>['DP-1'],
      ),
    );
    expect(sameCollections.differenceFrom(base), <String, Object?>{
      'appearance': <String, Object?>{'panelOpacity': 0.8},
      'layout': <String, Object?>{'maximizePadding': 12.0},
    });
  });

  test('full-section replacements and plugins entry diff are preserved', () {
    const base = ShellSettings(
      plugins: ShellPluginSettings(
        values: <String, Object>{'unchanged': 1, 'updated': 'old'},
      ),
    );

    final next = base.copyWith(
      inputDeck: base.inputDeck.copyWith(enabled: true),
      notifications: base.notifications.copyWith(doNotDisturb: true),
      sound: base.sound.copyWith(swipeVibration: true, silent: true),
      applicationEnvironment: base.applicationEnvironment.withOverride(
        'FOO',
        'bar',
      ),
      phoneTriggers: base.phoneTriggers.withPoints(
        'org.example.Game',
        const ShellTriggerPoints(left: Offset(0.2, 0.3)),
      ),
      weather: const ShellWeatherSettings(
        mode: ShellWeatherMode.manual,
        country: 'IT',
        city: 'Rome',
      ),
      plugins: const ShellPluginSettings(
        values: <String, Object>{
          'unchanged': 1,
          'updated': 'new',
          'added': true,
        },
      ),
    );

    expect(next.differenceFrom(base), <String, Object?>{
      'inputDeck': next.inputDeck.toJson(),
      'notifications': next.notifications.toJson(),
      'sound': next.sound.toJson(),
      'applicationEnvironment': next.applicationEnvironment.toJson(),
      'phoneTriggers': next.phoneTriggers.toJson(),
      'weather': next.weather.toJson(),
      'plugins': <String, Object>{'updated': 'new', 'added': true},
    });
  });

  test('the lock screen look is absent until chosen and round trips', () {
    const defaults = ShellSettings();
    final document = defaults.toJson();
    expect(
      (document['lockScreen']! as Map).containsKey('alwaysOnContent'),
      isFalse,
    );
    expect(ShellSettings.fromJson(const {}).lockScreen.alwaysOnContent, isNull);

    final chosen = defaults.copyWith(
      appearance: defaults.appearance.copyWith(
        liveWallpaperOn: LiveWallpaperPlaces.lock,
      ),
      lockScreen: defaults.lockScreen.copyWith(
        wallpaper: 'file:/lock.png',
        wallpaperPlacement: const LockWallpaperPlacement(
          x: -0.5,
          y: 0.25,
          zoom: 2,
        ),
        alwaysOnContent: AlwaysOnContent.app,
        alwaysOnApp: 'org.example.Pet',
      ),
    );
    expect(chosen.differenceFrom(defaults), <String, Object?>{
      'appearance': <String, Object?>{'liveWallpaperOn': 'lock'},
      'lockScreen': <String, Object?>{
        'wallpaper': 'file:/lock.png',
        'wallpaperPlacement': <String, Object?>{
          'x': -0.5,
          'y': 0.25,
          'zoom': 2.0,
        },
        'alwaysOnContent': 'app',
        'alwaysOnApp': 'org.example.Pet',
      },
    });
    final read = ShellSettings.fromJson(
      jsonDecode(jsonEncode(chosen.toJson())) as Map<String, dynamic>,
    );
    expect(read.lockScreen, chosen.lockScreen);
    expect(read.appearance.liveWallpaperOn, LiveWallpaperPlaces.lock);
  });

  test('a lock-screen look out of range or unknown falls back', () {
    final read = ShellSettings.fromJson(const <String, dynamic>{
      'appearance': {'liveWallpaperOn': 'ceiling'},
      'lockScreen': {
        'alwaysOnContent': 'hologram',
        'alwaysOnApp': 4,
        'wallpaperPlacement': {'x': -7, 'y': 'up', 'zoom': 9},
      },
    });
    expect(read.appearance.liveWallpaperOn, LiveWallpaperPlaces.both);
    expect(read.lockScreen.alwaysOnContent, isNull);
    expect(read.lockScreen.alwaysOnApp, '');
    expect(
      read.lockScreen.wallpaperPlacement,
      const LockWallpaperPlacement(x: -1, zoom: 4),
    );
  });
}
