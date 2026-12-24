import 'package:denial_flutter_sdk/src/settings/shell_settings.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('the home wallpaper zoom defaults on and survives a save', () {
    final settings = ShellSettings.fromJson(<String, dynamic>{});
    expect(settings.animations.homeWallpaperZoom, isTrue);

    final off = settings.copyWith(
      animations: settings.animations.copyWith(homeWallpaperZoom: false),
    );
    expect(off, isNot(settings));
    expect(off.differenceFrom(settings), <String, Object?>{
      'animations': <String, Object?>{'homeWallpaperZoom': false},
    });
    final loaded = ShellSettings.fromJson(<String, dynamic>{
      'animations': <String, dynamic>{'homeWallpaperZoom': false},
    });
    expect(loaded.animations.homeWallpaperZoom, isFalse);
  });
}
