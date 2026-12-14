import 'dart:math' as math;
import 'dart:ui';

import 'input_deck_settings.dart';
export 'input_deck_settings.dart';

import 'package:flutter/foundation.dart';

import '../core/utf8_size.dart';
import '../models/display_layout.dart';
import '../models/notification_policy.dart';
import '../models/power_button_action.dart';
import '../models/shell_popup_placement.dart';
import '../models/suspend_mode.dart';
import '../state/desktop_window_close_effect.dart';

import 'package:denial_flutter_sdk/backdrop_blur_level.dart';

import '../theme/cursor_themes.dart';
import 'shell_scale.dart';

import 'package:denial_flutter_sdk/glass_configuration.dart';
import 'package:denial_flutter_sdk/tokens.dart';

enum ShellAccentSource { wallpaper, custom }

enum DesktopColorSchemePreference {
  preferDark,
  preferLight,
  noPreference;

  Brightness get effectiveBrightness => switch (this) {
    DesktopColorSchemePreference.preferLight => Brightness.light,
    DesktopColorSchemePreference.preferDark => Brightness.dark,
    DesktopColorSchemePreference.noPreference => denialDefaultBrightness,
  };

  int get portalValue => switch (this) {
    DesktopColorSchemePreference.noPreference => 0,
    DesktopColorSchemePreference.preferDark => 1,
    DesktopColorSchemePreference.preferLight => 2,
  };
}

const Brightness denialDefaultBrightness = Brightness.dark;

enum ShellOverlaySurface { launcher, dashboard, notifications, systemHud }

enum ClipboardTrayEdge { left, right, top, bottom }

enum MinimizedWindowPlacement { desktop, offscreen }

/// Compositor geometry policy for ordinary, non-transient desktop windows.
/// Each value maps to a Rust `WindowLayout` implementation.
enum DesktopWindowLayout { stacking, dwindle, scrolling }

enum ScrollingLayoutWheelUpDirection { left, right }

enum WorkspaceSwitchingOrientation { horizontal, vertical }

const int minimumWorkspaceCount = 2;
const int maximumWorkspaceCount = 9;
const int defaultWorkspaceCount = 4;
const double scrollingLayoutWheelSpeedMinimum = 0.25;
const double scrollingLayoutWheelSpeedMaximum = 4;
const double scrollingLayoutWheelSpeedDefault = 1;

const double clipboardTrayMinimumExtent = 100;
const double clipboardTrayMaximumExtent = 300;
const double clipboardTrayDefaultExtent = 160;
const double launcherOverlayMinimumHeight = 200;

enum ShellLocalePreference { system, english, simplifiedChinese }

enum ShellTemperatureUnit { celsius, fahrenheit }

enum ShellWeatherMode { off, auto, manual }

@immutable
class ShellWeatherSettings {
  const ShellWeatherSettings({
    this.mode = ShellWeatherMode.off,
    this.country = '',
    this.city = '',
  });

  final ShellWeatherMode mode;
  final String country;
  final String city;

  ShellWeatherSettings copyWith({
    ShellWeatherMode? mode,
    String? country,
    String? city,
  }) {
    return ShellWeatherSettings(
      mode: mode ?? this.mode,
      country: country ?? this.country,
      city: city ?? this.city,
    );
  }

  Map<String, Object> toJson() {
    return <String, Object>{
      'mode': mode.name,
      'country': country,
      'city': city,
    };
  }

  factory ShellWeatherSettings.fromJson(Object? raw) {
    const defaults = ShellWeatherSettings();
    final json = _map(raw);
    return ShellWeatherSettings(
      mode: _enumValue(ShellWeatherMode.values, json['mode'], defaults.mode),
      country: json['country'] is String
          ? (json['country'] as String).trim().toUpperCase()
          : defaults.country,
      city: json['city'] is String
          ? (json['city'] as String).trim()
          : defaults.city,
    );
  }

  @override
  bool operator ==(Object other) {
    return other is ShellWeatherSettings &&
        other.mode == mode &&
        other.country == country &&
        other.city == city;
  }

  @override
  int get hashCode => Object.hash(mode, country, city);
}

@immutable
class ShellLocalizationSettings {
  const ShellLocalizationSettings({
    this.locale = ShellLocalePreference.system,
    this.twentyFourHourClock = true,
    this.temperatureUnit = ShellTemperatureUnit.celsius,
  });

  final ShellLocalePreference locale;

  /// Clocks show 17:45; otherwise 5:45 PM, as the language writes it.
  final bool twentyFourHourClock;

  /// Display unit for weather temperatures (`°C` or `°F`).
  final ShellTemperatureUnit temperatureUnit;

  Locale? get localeOverride => switch (locale) {
    ShellLocalePreference.system => null,
    ShellLocalePreference.english => const Locale('en'),
    ShellLocalePreference.simplifiedChinese => const Locale('zh'),
  };

  ShellLocalizationSettings copyWith({
    ShellLocalePreference? locale,
    bool? twentyFourHourClock,
    ShellTemperatureUnit? temperatureUnit,
  }) {
    return ShellLocalizationSettings(
      locale: locale ?? this.locale,
      twentyFourHourClock: twentyFourHourClock ?? this.twentyFourHourClock,
      temperatureUnit: temperatureUnit ?? this.temperatureUnit,
    );
  }

  @override
  bool operator ==(Object other) {
    return other is ShellLocalizationSettings &&
        other.locale == locale &&
        other.twentyFourHourClock == twentyFourHourClock &&
        other.temperatureUnit == temperatureUnit;
  }

  @override
  int get hashCode => Object.hash(locale, twentyFourHourClock, temperatureUnit);
}

@immutable
class ShellAppearanceSettings {
  const ShellAppearanceSettings({
    this.colorSchemePreference = DesktopColorSchemePreference.preferDark,
    this.accentSource = ShellAccentSource.custom,
    this.customAccentColor = const Color(0xff6b3f73),
    this.fontFamily = '',
    this.windowCornerRadiusScale = 0.5,
    this.interfaceCornerRadiusScale = 1.2,
    this.panelOpacity = 0.5,
    this.cardOpacity = 0.4421052631578947,
    this.transparencyMode = ShellTransparencyMode.glass,
    this.backdropBlurLevel = ShellBackdropBlurLevel.good,
    this.backdropBlurOpacityThreshold = 0.19,
    this.glass = const ShellGlassConfiguration(),
    this.applicationThemingEnabled = true,
    this.liquidAnimations = true,
    this.hideGesturePills = false,
    this.appsRealGlass = true,
    this.windowTransparencyAccepted = false,
    this.homeLabelSize = defaultHomeLabelSize,
    this.focusedWindowBorderEnabled = true,
    this.focusedWindowOpacity = 1,
    this.unfocusedWindowOpacity = 1,
    this.cursorSize = shellCursorDefaultSize,
    this.cursorThemeId = 'bibata_modern_ice',
    this.allowClientCursorSurfaces = true,
    this.shellScales = const <String, double>{},
  });

  final DesktopColorSchemePreference colorSchemePreference;
  final ShellAccentSource accentSource;
  final Color customAccentColor;
  final String fontFamily;

  /// The corners of windows, on every screen, and the outermost corners of
  /// shell panels, so panels and windows share one shape.
  final double windowCornerRadiusScale;

  /// The corners of everything inside the shell's panels: cards, tiles,
  /// buttons, fields.
  final double interfaceCornerRadiusScale;
  final double panelOpacity;
  final double cardOpacity;
  final ShellTransparencyMode transparencyMode;
  final ShellBackdropBlurLevel backdropBlurLevel;
  final double backdropBlurOpacityThreshold;
  final ShellGlassConfiguration glass;
  final bool applicationThemingEnabled;

  /// Whether the shell's liquid controls move (`docs/LIQUID_MOTION.md`). Off,
  /// they settle at once, as with reduced motion.
  final bool liquidAnimations;

  /// Whether a phone hides the pills that mark its gesture areas: the home
  /// pill, the keyboard's swipe pill beside it, the open keyboard's pill
  /// that swipes it closed and the lock screen's swipe pill
  /// (`appearance.hideGesturePills`). The gestures stay where they are. Off
  /// by default.
  final bool hideGesturePills;

  /// Whether translucent apps on a phone, in front and in recents, show
  /// their glass or blur live over the scene, a moving wallpaper included,
  /// instead of over a frost taken once (`appearance.appsRealGlass`). On by
  /// default.
  final bool appsRealGlass;

  /// Whether the user accepted, in Settings, that translucent windows are heavy
  /// on a machine with little memory. Until then the window opacity does not
  /// apply there (`appearance.windowTransparencyAccepted`).
  final bool windowTransparencyAccepted;

  /// The text size of the names under a phone's home screen and drawer icons
  /// (`appearance.homeLabelSize`).
  final double homeLabelSize;

  static const double defaultHomeLabelSize = 13;
  final bool focusedWindowBorderEnabled;
  final double focusedWindowOpacity;
  final double unfocusedWindowOpacity;
  final double cursorSize;
  final String cursorThemeId;
  final bool allowClientCursorSurfaces;

  /// How much larger than its screen's scale the desktop shell draws itself
  /// on each screen, by output name: the system bar, panels, menus and window
  /// frames, not the windows. A screen missing here takes
  /// [ShellScale.automatic].
  final Map<String, double> shellScales;

  ShellAppearanceSettings copyWith({
    DesktopColorSchemePreference? colorSchemePreference,
    ShellAccentSource? accentSource,
    Color? customAccentColor,
    String? fontFamily,
    double? windowCornerRadiusScale,
    double? interfaceCornerRadiusScale,
    double? panelOpacity,
    double? cardOpacity,
    ShellTransparencyMode? transparencyMode,
    ShellBackdropBlurLevel? backdropBlurLevel,
    double? backdropBlurOpacityThreshold,
    ShellGlassConfiguration? glass,
    bool? applicationThemingEnabled,
    bool? liquidAnimations,
    bool? hideGesturePills,
    bool? appsRealGlass,
    bool? windowTransparencyAccepted,
    double? homeLabelSize,
    bool? focusedWindowBorderEnabled,
    double? focusedWindowOpacity,
    double? unfocusedWindowOpacity,
    double? cursorSize,
    String? cursorThemeId,
    bool? allowClientCursorSurfaces,
    Map<String, double>? shellScales,
  }) {
    return ShellAppearanceSettings(
      colorSchemePreference:
          colorSchemePreference ?? this.colorSchemePreference,
      accentSource: accentSource ?? this.accentSource,
      customAccentColor: customAccentColor ?? this.customAccentColor,
      fontFamily: fontFamily ?? this.fontFamily,
      windowCornerRadiusScale:
          windowCornerRadiusScale ?? this.windowCornerRadiusScale,
      interfaceCornerRadiusScale:
          interfaceCornerRadiusScale ?? this.interfaceCornerRadiusScale,
      panelOpacity: panelOpacity ?? this.panelOpacity,
      cardOpacity: cardOpacity ?? this.cardOpacity,
      transparencyMode: transparencyMode ?? this.transparencyMode,
      backdropBlurLevel: backdropBlurLevel ?? this.backdropBlurLevel,
      backdropBlurOpacityThreshold:
          backdropBlurOpacityThreshold ?? this.backdropBlurOpacityThreshold,
      glass: glass ?? this.glass,
      applicationThemingEnabled:
          applicationThemingEnabled ?? this.applicationThemingEnabled,
      liquidAnimations: liquidAnimations ?? this.liquidAnimations,
      hideGesturePills: hideGesturePills ?? this.hideGesturePills,
      appsRealGlass: appsRealGlass ?? this.appsRealGlass,
      windowTransparencyAccepted:
          windowTransparencyAccepted ?? this.windowTransparencyAccepted,
      homeLabelSize: homeLabelSize ?? this.homeLabelSize,
      focusedWindowBorderEnabled:
          focusedWindowBorderEnabled ?? this.focusedWindowBorderEnabled,
      focusedWindowOpacity: focusedWindowOpacity ?? this.focusedWindowOpacity,
      unfocusedWindowOpacity:
          unfocusedWindowOpacity ?? this.unfocusedWindowOpacity,
      cursorSize: cursorSize ?? this.cursorSize,
      cursorThemeId: cursorThemeId ?? this.cursorThemeId,
      allowClientCursorSurfaces:
          allowClientCursorSurfaces ?? this.allowClientCursorSurfaces,
      shellScales: shellScales ?? this.shellScales,
    );
  }

  @override
  bool operator ==(Object other) {
    return other is ShellAppearanceSettings &&
        other.colorSchemePreference == colorSchemePreference &&
        other.accentSource == accentSource &&
        other.customAccentColor == customAccentColor &&
        other.fontFamily == fontFamily &&
        other.windowCornerRadiusScale == windowCornerRadiusScale &&
        other.interfaceCornerRadiusScale == interfaceCornerRadiusScale &&
        other.panelOpacity == panelOpacity &&
        other.cardOpacity == cardOpacity &&
        other.transparencyMode == transparencyMode &&
        other.backdropBlurLevel == backdropBlurLevel &&
        other.backdropBlurOpacityThreshold == backdropBlurOpacityThreshold &&
        other.glass == glass &&
        other.applicationThemingEnabled == applicationThemingEnabled &&
        other.liquidAnimations == liquidAnimations &&
        other.hideGesturePills == hideGesturePills &&
        other.appsRealGlass == appsRealGlass &&
        other.windowTransparencyAccepted == windowTransparencyAccepted &&
        other.homeLabelSize == homeLabelSize &&
        other.focusedWindowBorderEnabled == focusedWindowBorderEnabled &&
        other.focusedWindowOpacity == focusedWindowOpacity &&
        other.unfocusedWindowOpacity == unfocusedWindowOpacity &&
        other.cursorSize == cursorSize &&
        other.cursorThemeId == cursorThemeId &&
        other.allowClientCursorSurfaces == allowClientCursorSurfaces &&
        mapEquals(other.shellScales, shellScales);
  }

  @override
  int get hashCode => Object.hash(
    colorSchemePreference,
    accentSource,
    customAccentColor,
    fontFamily,
    windowCornerRadiusScale,
    interfaceCornerRadiusScale,
    panelOpacity,
    cardOpacity,
    transparencyMode,
    backdropBlurLevel,
    backdropBlurOpacityThreshold,
    glass,
    Object.hash(
      applicationThemingEnabled,
      liquidAnimations,
      hideGesturePills,
      appsRealGlass,
      windowTransparencyAccepted,
      homeLabelSize,
    ),
    focusedWindowBorderEnabled,
    focusedWindowOpacity,
    unfocusedWindowOpacity,
    cursorSize,
    cursorThemeId,
    allowClientCursorSurfaces,
    Object.hashAllUnordered(
      shellScales.entries.map((entry) => Object.hash(entry.key, entry.value)),
    ),
  );
}

/// How the phone's notification and quick settings shade comes down.
enum MobileShadeStyle {
  /// The shade's glass fades in over the whole screen while its contents
  /// slide a little.
  fade,

  /// One sheet of glass, holding the same contents, slides down under the
  /// finger until it covers the screen to the bottom.
  sheet,
}

@immutable
class ShellAnimationSettings {
  const ShellAnimationSettings({
    this.windowCloseEffect = DesktopWindowCloseEffect.implode,
    this.durationScale = 1,
    this.panelTravel = 32,
    this.animateLockScreen = true,
    this.shadeStyle = MobileShadeStyle.sheet,
  });

  final DesktopWindowCloseEffect windowCloseEffect;
  final double durationScale;
  final double panelTravel;
  final bool animateLockScreen;

  /// The phone shade's motion (`animations.shadeStyle`).
  final MobileShadeStyle shadeStyle;

  ShellAnimationSettings copyWith({
    DesktopWindowCloseEffect? windowCloseEffect,
    double? durationScale,
    double? panelTravel,
    bool? animateLockScreen,
    MobileShadeStyle? shadeStyle,
  }) {
    return ShellAnimationSettings(
      windowCloseEffect: windowCloseEffect ?? this.windowCloseEffect,
      durationScale: durationScale ?? this.durationScale,
      panelTravel: panelTravel ?? this.panelTravel,
      animateLockScreen: animateLockScreen ?? this.animateLockScreen,
      shadeStyle: shadeStyle ?? this.shadeStyle,
    );
  }

  @override
  bool operator ==(Object other) {
    return other is ShellAnimationSettings &&
        other.windowCloseEffect == windowCloseEffect &&
        other.durationScale == durationScale &&
        other.panelTravel == panelTravel &&
        other.animateLockScreen == animateLockScreen &&
        other.shadeStyle == shadeStyle;
  }

  @override
  int get hashCode => Object.hash(
    windowCloseEffect,
    durationScale,
    panelTravel,
    animateLockScreen,
    shadeStyle,
  );
}

@immutable
class ShellLayoutSettings {
  const ShellLayoutSettings({
    this.windowLayout = DesktopWindowLayout.stacking,
    this.windowFrames = false,
    this.keyboardResizeStep = '2%',
    this.scrollingLayoutPreserveSwapSizes = true,
    this.scrollingLayoutWheelSpeed = scrollingLayoutWheelSpeedDefault,
    this.scrollingLayoutWheelUpDirection = ScrollingLayoutWheelUpDirection.left,
    this.workspacesEnabled = true,
    this.workspaceCount = defaultWorkspaceCount,
    this.workspaceSwitchingOrientation =
        WorkspaceSwitchingOrientation.horizontal,
    this.systemBarSide = SystemBarSide.top,
    this.systemBarOutputNames = const <String>[],
    this.systemBarThickness = 33,
    this.maximizePadding = 8,
    this.minimizedWindowPlacement = MinimizedWindowPlacement.offscreen,
    this.clipboardTrayEdge = ClipboardTrayEdge.bottom,
    this.clipboardTrayExtent = clipboardTrayDefaultExtent,
  });

  final DesktopWindowLayout windowLayout;

  /// Whether the stacking layout draws Denial's own window frames, a title
  /// bar with caption buttons, around decorated windows. Other layouts and a
  /// window frame plugin ignore it.
  final bool windowFrames;

  /// Native-validated pixel or percentage amount, preserved across UI saves.
  final String keyboardResizeStep;
  final bool scrollingLayoutPreserveSwapSizes;
  final double scrollingLayoutWheelSpeed;
  final ScrollingLayoutWheelUpDirection scrollingLayoutWheelUpDirection;
  final bool workspacesEnabled;
  final int workspaceCount;
  final WorkspaceSwitchingOrientation workspaceSwitchingOrientation;
  final SystemBarSide? systemBarSide;
  final List<String> systemBarOutputNames;
  final double systemBarThickness;
  final double maximizePadding;
  final MinimizedWindowPlacement minimizedWindowPlacement;
  final ClipboardTrayEdge clipboardTrayEdge;
  final double clipboardTrayExtent;

  ShellLayoutSettings copyWith({
    DesktopWindowLayout? windowLayout,
    bool? windowFrames,
    String? keyboardResizeStep,
    bool? scrollingLayoutPreserveSwapSizes,
    double? scrollingLayoutWheelSpeed,
    ScrollingLayoutWheelUpDirection? scrollingLayoutWheelUpDirection,
    bool? workspacesEnabled,
    int? workspaceCount,
    WorkspaceSwitchingOrientation? workspaceSwitchingOrientation,
    SystemBarSide? systemBarSide,
    bool clearSystemBarSide = false,
    List<String>? systemBarOutputNames,
    double? systemBarThickness,
    double? maximizePadding,
    MinimizedWindowPlacement? minimizedWindowPlacement,
    ClipboardTrayEdge? clipboardTrayEdge,
    double? clipboardTrayExtent,
  }) {
    return ShellLayoutSettings(
      windowLayout: windowLayout ?? this.windowLayout,
      windowFrames: windowFrames ?? this.windowFrames,
      keyboardResizeStep: keyboardResizeStep ?? this.keyboardResizeStep,
      scrollingLayoutPreserveSwapSizes:
          scrollingLayoutPreserveSwapSizes ??
          this.scrollingLayoutPreserveSwapSizes,
      scrollingLayoutWheelSpeed:
          scrollingLayoutWheelSpeed ?? this.scrollingLayoutWheelSpeed,
      scrollingLayoutWheelUpDirection:
          scrollingLayoutWheelUpDirection ??
          this.scrollingLayoutWheelUpDirection,
      workspacesEnabled: workspacesEnabled ?? this.workspacesEnabled,
      workspaceCount: workspaceCount ?? this.workspaceCount,
      workspaceSwitchingOrientation:
          workspaceSwitchingOrientation ?? this.workspaceSwitchingOrientation,
      systemBarSide: clearSystemBarSide
          ? null
          : systemBarSide ?? this.systemBarSide,
      systemBarOutputNames: List<String>.unmodifiable(
        systemBarOutputNames ?? this.systemBarOutputNames,
      ),
      systemBarThickness: systemBarThickness ?? this.systemBarThickness,
      maximizePadding: maximizePadding ?? this.maximizePadding,
      minimizedWindowPlacement:
          minimizedWindowPlacement ?? this.minimizedWindowPlacement,
      clipboardTrayEdge: clipboardTrayEdge ?? this.clipboardTrayEdge,
      clipboardTrayExtent: clipboardTrayExtent ?? this.clipboardTrayExtent,
    );
  }

  @override
  bool operator ==(Object other) {
    return other is ShellLayoutSettings &&
        other.windowLayout == windowLayout &&
        other.windowFrames == windowFrames &&
        other.keyboardResizeStep == keyboardResizeStep &&
        other.scrollingLayoutPreserveSwapSizes ==
            scrollingLayoutPreserveSwapSizes &&
        other.scrollingLayoutWheelSpeed == scrollingLayoutWheelSpeed &&
        other.scrollingLayoutWheelUpDirection ==
            scrollingLayoutWheelUpDirection &&
        other.workspacesEnabled == workspacesEnabled &&
        other.workspaceCount == workspaceCount &&
        other.workspaceSwitchingOrientation == workspaceSwitchingOrientation &&
        other.systemBarSide == systemBarSide &&
        listEquals(other.systemBarOutputNames, systemBarOutputNames) &&
        other.systemBarThickness == systemBarThickness &&
        other.maximizePadding == maximizePadding &&
        other.minimizedWindowPlacement == minimizedWindowPlacement &&
        other.clipboardTrayEdge == clipboardTrayEdge &&
        other.clipboardTrayExtent == clipboardTrayExtent;
  }

  @override
  int get hashCode => Object.hash(
    windowLayout,
    windowFrames,
    keyboardResizeStep,
    scrollingLayoutPreserveSwapSizes,
    scrollingLayoutWheelSpeed,
    scrollingLayoutWheelUpDirection,
    workspacesEnabled,
    workspaceCount,
    workspaceSwitchingOrientation,
    systemBarSide,
    Object.hashAll(systemBarOutputNames),
    systemBarThickness,
    maximizePadding,
    minimizedWindowPlacement,
    clipboardTrayEdge,
    clipboardTrayExtent,
  );
}

@immutable
class ShellOverlaySettings {
  const ShellOverlaySettings({
    this.launcher = const ShellPopupPlacement(
      anchor: ShellPopupAnchor.center,
      width: 730,
      height: 200,
      margin: 8,
    ),
    this.dashboard = const ShellPopupPlacement(
      anchor: ShellPopupAnchor.bottomLeft,
      width: 420,
      height: 740,
      margin: 8,
    ),
    this.notifications = const ShellPopupPlacement(
      anchor: ShellPopupAnchor.bottomRight,
      width: 410,
      height: 640,
      margin: 10,
    ),
    this.systemHud = const ShellPopupPlacement(
      anchor: ShellPopupAnchor.bottomCenter,
      width: 350,
      height: 74,
      margin: 10,
    ),
  });

  final ShellPopupPlacement launcher;
  final ShellPopupPlacement dashboard;
  final ShellPopupPlacement notifications;
  final ShellPopupPlacement systemHud;

  ShellPopupPlacement placementFor(ShellOverlaySurface surface) {
    return switch (surface) {
      ShellOverlaySurface.launcher => launcher,
      ShellOverlaySurface.dashboard => dashboard,
      ShellOverlaySurface.notifications => notifications,
      ShellOverlaySurface.systemHud => systemHud,
    };
  }

  ShellOverlaySettings withPlacement(
    ShellOverlaySurface surface,
    ShellPopupPlacement placement,
  ) {
    return ShellOverlaySettings(
      launcher: surface == ShellOverlaySurface.launcher ? placement : launcher,
      dashboard: surface == ShellOverlaySurface.dashboard
          ? placement
          : dashboard,
      notifications: surface == ShellOverlaySurface.notifications
          ? placement
          : notifications,
      systemHud: surface == ShellOverlaySurface.systemHud
          ? placement
          : systemHud,
    );
  }

  @override
  bool operator ==(Object other) {
    return other is ShellOverlaySettings &&
        other.launcher == launcher &&
        other.dashboard == dashboard &&
        other.notifications == notifications &&
        other.systemHud == systemHud;
  }

  @override
  int get hashCode =>
      Object.hash(launcher, dashboard, notifications, systemHud);
}

/// Which side of a tablet's landscape lock screen keeps the PIN pad.
enum LockPadSide { left, right }

/// Visual layout for the lock screen clock.
enum LockClockStyle { classic, editorial, stacked, compact, mono }

@immutable
class ShellLockScreenSettings {
  const ShellLockScreenSettings({
    this.useSystemWallpaper = true,
    this.wallpaper = '',
    this.dimAmount = 0.24,
    this.blurRadius = 8,
    this.clockStyle = LockClockStyle.classic,
    this.clockScale = 1,
    this.showSystemStatus = true,
    this.fingerprintUnlock = true,
    this.callsApp = defaultCallsApp,
    this.tabletPadSide = LockPadSide.right,
    this.tabletClockX = 0.5,
    this.tabletClockY = defaultTabletClockY,
    this.tabletClockScale = defaultTabletClockScale,
  });

  static const defaultCallsApp = 'org.denialwm.Calls';

  /// Where a tablet's clock sits by default: a little above a third of the
  /// screen, as on a phone.
  static const double defaultTabletClockY = 0.27;
  static const double defaultTabletClockScale = 1.25;
  static const double minimumTabletClockScale = 0.6;
  static const double maximumTabletClockScale = 1.8;

  final bool useSystemWallpaper;

  /// Persisted wallpaper resource. Empty follows the desktop wallpaper.
  final String wallpaper;
  final double dimAmount;
  final double blurRadius;
  final LockClockStyle clockStyle;
  final double clockScale;
  final bool showSystemStatus;

  /// The lock screen offers the fingerprint reader; Denial reads this
  /// itself and keeps the reader unarmed when it is off.
  final bool fingerprintUnlock;

  /// The desktop entry of the calls app. While its call notification stands,
  /// this app's window shows over the lock screen and takes touch there.
  final String callsApp;

  /// A tablet in landscape keeps a third of its lock screen for the PIN pad,
  /// on this side; the clock and notifications use the other two thirds.
  final LockPadSide tabletPadSide;

  /// The centre of a tablet's clock, as fractions of the width beside the
  /// pad and of the screen's height. The lock screen keeps the clock inside.
  final double tabletClockX;
  final double tabletClockY;

  /// The size of a tablet's clock; phones use [clockScale].
  final double tabletClockScale;

  ShellLockScreenSettings copyWith({
    bool? useSystemWallpaper,
    String? wallpaper,
    double? dimAmount,
    double? blurRadius,
    LockClockStyle? clockStyle,
    double? clockScale,
    bool? showSystemStatus,
    bool? fingerprintUnlock,
    String? callsApp,
    LockPadSide? tabletPadSide,
    double? tabletClockX,
    double? tabletClockY,
    double? tabletClockScale,
  }) {
    return ShellLockScreenSettings(
      useSystemWallpaper: useSystemWallpaper ?? this.useSystemWallpaper,
      wallpaper: wallpaper ?? this.wallpaper,
      dimAmount: dimAmount ?? this.dimAmount,
      blurRadius: blurRadius ?? this.blurRadius,
      clockStyle: clockStyle ?? this.clockStyle,
      clockScale: clockScale ?? this.clockScale,
      showSystemStatus: showSystemStatus ?? this.showSystemStatus,
      fingerprintUnlock: fingerprintUnlock ?? this.fingerprintUnlock,
      callsApp: callsApp ?? this.callsApp,
      tabletPadSide: tabletPadSide ?? this.tabletPadSide,
      tabletClockX: tabletClockX ?? this.tabletClockX,
      tabletClockY: tabletClockY ?? this.tabletClockY,
      tabletClockScale: tabletClockScale ?? this.tabletClockScale,
    );
  }

  @override
  bool operator ==(Object other) {
    return other is ShellLockScreenSettings &&
        other.useSystemWallpaper == useSystemWallpaper &&
        other.wallpaper == wallpaper &&
        other.dimAmount == dimAmount &&
        other.blurRadius == blurRadius &&
        other.clockStyle == clockStyle &&
        other.clockScale == clockScale &&
        other.showSystemStatus == showSystemStatus &&
        other.fingerprintUnlock == fingerprintUnlock &&
        other.callsApp == callsApp &&
        other.tabletPadSide == tabletPadSide &&
        other.tabletClockX == tabletClockX &&
        other.tabletClockY == tabletClockY &&
        other.tabletClockScale == tabletClockScale;
  }

  @override
  int get hashCode => Object.hash(
    useSystemWallpaper,
    wallpaper,
    dimAmount,
    blurRadius,
    clockStyle,
    clockScale,
    showSystemStatus,
    fingerprintUnlock,
    callsApp,
    tabletPadSide,
    tabletClockX,
    tabletClockY,
    tabletClockScale,
  );
}

@immutable
class ShellPowerSettings {
  const ShellPowerSettings({
    this.powerButtonAction = PowerButtonAction.dpms,
    this.powerButtonLongPressAction = PowerButtonLongPressAction.powerMenu,
    this.idleLockEnabled = true,
    this.idleLockTimeoutSeconds = 16 * 60,
    this.idleDpmsEnabled = true,
    this.idleDpmsTimeoutSeconds = 15 * 60,
    this.idleSuspendEnabled = false,
    this.idleSuspendTimeoutSeconds = 30 * 60,
    this.suspendMode = SuspendMode.deep,
    this.idleSleep = IdleSleep.suspend,
    this.onBattery = const ShellBatteryIdleSettings(),
    this.screenOffLockDelaySeconds = 0,
  });

  /// Idle timeouts are whole seconds, from half a minute to two hours.
  static const int minimumIdleTimeoutSeconds = 30;
  static const int maximumIdleTimeoutSeconds = 2 * 60 * 60;

  /// The longest a dark screen may stay unlocked.
  static const int maximumScreenOffLockDelaySeconds = 60 * 60;

  final PowerButtonAction powerButtonAction;

  /// The desktop's long press; the mobile shell always opens the power menu.
  final PowerButtonLongPressAction powerButtonLongPressAction;
  final bool idleLockEnabled;
  final int idleLockTimeoutSeconds;
  final bool idleDpmsEnabled;
  final int idleDpmsTimeoutSeconds;
  final bool idleSuspendEnabled;
  final int idleSuspendTimeoutSeconds;
  final SuspendMode suspendMode;

  /// What the idle sleep timeout puts the system into.
  final IdleSleep idleSleep;

  /// Display-off and sleep while a computer with a battery runs on it. Each
  /// value left unset follows the plugged-in one.
  final ShellBatteryIdleSettings onBattery;

  /// On a phone, seconds a dark screen stays unlocked, by the power button
  /// or the idle timeout; 0 locks with the screen. `idleLockEnabled` turns
  /// locking on or off there, and the idle lock timeout has no say.
  final int screenOffLockDelaySeconds;

  ShellPowerSettings copyWith({
    PowerButtonAction? powerButtonAction,
    PowerButtonLongPressAction? powerButtonLongPressAction,
    bool? idleLockEnabled,
    int? idleLockTimeoutSeconds,
    bool? idleDpmsEnabled,
    int? idleDpmsTimeoutSeconds,
    bool? idleSuspendEnabled,
    int? idleSuspendTimeoutSeconds,
    SuspendMode? suspendMode,
    IdleSleep? idleSleep,
    ShellBatteryIdleSettings? onBattery,
    int? screenOffLockDelaySeconds,
  }) {
    return ShellPowerSettings(
      powerButtonAction: powerButtonAction ?? this.powerButtonAction,
      powerButtonLongPressAction:
          powerButtonLongPressAction ?? this.powerButtonLongPressAction,
      idleLockEnabled: idleLockEnabled ?? this.idleLockEnabled,
      idleLockTimeoutSeconds:
          idleLockTimeoutSeconds ?? this.idleLockTimeoutSeconds,
      idleDpmsEnabled: idleDpmsEnabled ?? this.idleDpmsEnabled,
      idleDpmsTimeoutSeconds:
          idleDpmsTimeoutSeconds ?? this.idleDpmsTimeoutSeconds,
      idleSuspendEnabled: idleSuspendEnabled ?? this.idleSuspendEnabled,
      idleSuspendTimeoutSeconds:
          idleSuspendTimeoutSeconds ?? this.idleSuspendTimeoutSeconds,
      suspendMode: suspendMode ?? this.suspendMode,
      idleSleep: idleSleep ?? this.idleSleep,
      onBattery: onBattery ?? this.onBattery,
      screenOffLockDelaySeconds:
          screenOffLockDelaySeconds ?? this.screenOffLockDelaySeconds,
    );
  }

  @override
  bool operator ==(Object other) {
    return other is ShellPowerSettings &&
        other.powerButtonAction == powerButtonAction &&
        other.powerButtonLongPressAction == powerButtonLongPressAction &&
        other.idleLockEnabled == idleLockEnabled &&
        other.idleLockTimeoutSeconds == idleLockTimeoutSeconds &&
        other.idleDpmsEnabled == idleDpmsEnabled &&
        other.idleDpmsTimeoutSeconds == idleDpmsTimeoutSeconds &&
        other.idleSuspendEnabled == idleSuspendEnabled &&
        other.idleSuspendTimeoutSeconds == idleSuspendTimeoutSeconds &&
        other.suspendMode == suspendMode &&
        other.idleSleep == idleSleep &&
        other.onBattery == onBattery &&
        other.screenOffLockDelaySeconds == screenOffLockDelaySeconds;
  }

  @override
  int get hashCode => Object.hash(
    powerButtonAction,
    powerButtonLongPressAction,
    idleLockEnabled,
    idleLockTimeoutSeconds,
    idleDpmsEnabled,
    idleDpmsTimeoutSeconds,
    idleSuspendEnabled,
    idleSuspendTimeoutSeconds,
    suspendMode,
    idleSleep,
    onBattery,
    screenOffLockDelaySeconds,
  );

  /// The idle timeouts that apply now: the battery ones while a computer
  /// with a battery runs on it, the plugged-in ones otherwise.
  ShellIdleTimeouts idleTimeouts({required bool onBattery}) {
    final battery = this.onBattery;
    final dpmsSeconds = onBattery
        ? battery.idleDpmsTimeoutSeconds ?? idleDpmsTimeoutSeconds
        : idleDpmsTimeoutSeconds;
    // Sleep never comes before the screen goes off, and the lock never
    // after the sleep, as for the plugged-in values.
    final suspendSeconds = math.max(
      onBattery
          ? battery.idleSuspendTimeoutSeconds ?? idleSuspendTimeoutSeconds
          : idleSuspendTimeoutSeconds,
      dpmsSeconds,
    );
    return ShellIdleTimeouts(
      dpmsEnabled: onBattery
          ? battery.idleDpmsEnabled ?? idleDpmsEnabled
          : idleDpmsEnabled,
      dpmsTimeoutSeconds: dpmsSeconds,
      suspendEnabled: onBattery
          ? battery.idleSuspendEnabled ?? idleSuspendEnabled
          : idleSuspendEnabled,
      suspendTimeoutSeconds: suspendSeconds,
      lockTimeoutSeconds: math.min(idleLockTimeoutSeconds, suspendSeconds),
    );
  }
}

/// Battery overrides for the idle display-off and sleep. A null value
/// follows the plugged-in setting, so nothing changes until one is set.
@immutable
class ShellBatteryIdleSettings {
  const ShellBatteryIdleSettings({
    this.idleDpmsEnabled,
    this.idleDpmsTimeoutSeconds,
    this.idleSuspendEnabled,
    this.idleSuspendTimeoutSeconds,
  });

  factory ShellBatteryIdleSettings.fromJson(Object? json) {
    final map = _map(json);
    int? seconds(Object? value) => value is int
        ? value
              .clamp(
                ShellPowerSettings.minimumIdleTimeoutSeconds,
                ShellPowerSettings.maximumIdleTimeoutSeconds,
              )
              .toInt()
        : null;
    return ShellBatteryIdleSettings(
      idleDpmsEnabled: map['idleDpmsEnabled'] is bool
          ? map['idleDpmsEnabled'] as bool
          : null,
      idleDpmsTimeoutSeconds: seconds(map['idleDpmsTimeoutSeconds']),
      idleSuspendEnabled: map['idleSuspendEnabled'] is bool
          ? map['idleSuspendEnabled'] as bool
          : null,
      idleSuspendTimeoutSeconds: seconds(map['idleSuspendTimeoutSeconds']),
    );
  }

  final bool? idleDpmsEnabled;
  final int? idleDpmsTimeoutSeconds;
  final bool? idleSuspendEnabled;
  final int? idleSuspendTimeoutSeconds;

  Map<String, Object> toJson() => <String, Object>{
    'idleDpmsEnabled': ?idleDpmsEnabled,
    'idleDpmsTimeoutSeconds': ?idleDpmsTimeoutSeconds,
    'idleSuspendEnabled': ?idleSuspendEnabled,
    'idleSuspendTimeoutSeconds': ?idleSuspendTimeoutSeconds,
  };

  @override
  bool operator ==(Object other) =>
      other is ShellBatteryIdleSettings &&
      other.idleDpmsEnabled == idleDpmsEnabled &&
      other.idleDpmsTimeoutSeconds == idleDpmsTimeoutSeconds &&
      other.idleSuspendEnabled == idleSuspendEnabled &&
      other.idleSuspendTimeoutSeconds == idleSuspendTimeoutSeconds;

  @override
  int get hashCode => Object.hash(
    idleDpmsEnabled,
    idleDpmsTimeoutSeconds,
    idleSuspendEnabled,
    idleSuspendTimeoutSeconds,
  );
}

/// The idle display-off, sleep and lock timeouts that apply now.
@immutable
class ShellIdleTimeouts {
  const ShellIdleTimeouts({
    required this.dpmsEnabled,
    required this.dpmsTimeoutSeconds,
    required this.suspendEnabled,
    required this.suspendTimeoutSeconds,
    required this.lockTimeoutSeconds,
  });

  final bool dpmsEnabled;
  final int dpmsTimeoutSeconds;
  final bool suspendEnabled;
  final int suspendTimeoutSeconds;
  final int lockTimeoutSeconds;
}

const int applicationEnvironmentMaximumNameBytes = 256;
const int applicationEnvironmentMaximumValueBytes = 16 * 1024;
const int applicationEnvironmentMaximumDesktopFileIdBytes = 4096;

bool isValidApplicationEnvironmentVariableName(String name) {
  if (name.isEmpty || name.length > applicationEnvironmentMaximumNameBytes) {
    return false;
  }
  final first = name.codeUnitAt(0);
  if (first != 0x5f &&
      !(first >= 0x41 && first <= 0x5a) &&
      !(first >= 0x61 && first <= 0x7a)) {
    return false;
  }
  for (var index = 1; index < name.length; index += 1) {
    final codeUnit = name.codeUnitAt(index);
    if (codeUnit != 0x5f &&
        !(codeUnit >= 0x30 && codeUnit <= 0x39) &&
        !(codeUnit >= 0x41 && codeUnit <= 0x5a) &&
        !(codeUnit >= 0x61 && codeUnit <= 0x7a)) {
      return false;
    }
  }
  return true;
}

bool isValidApplicationEnvironmentDesktopFileId(String desktopFileId) {
  return desktopFileId.isNotEmpty &&
      desktopFileId.endsWith('.desktop') &&
      !desktopFileId.contains('/') &&
      !desktopFileId.contains('\u0000') &&
      fitsUtf8ByteLimit(
        desktopFileId,
        applicationEnvironmentMaximumDesktopFileIdBytes,
      );
}

@immutable
class ShellNotificationSettings {
  const ShellNotificationSettings({
    this.doNotDisturb = false,
    this.lockPreview = NotificationPreviewMode.full,
    this.wakeScreen = false,
  });

  /// Holds back popups, sound and vibration; critical ones still show.
  final bool doNotDisturb;

  /// What the lock screen shows of them.
  final NotificationPreviewMode lockPreview;

  /// A notification that pops up also turns the screen on. Off by default.
  final bool wakeScreen;

  ShellNotificationSettings copyWith({
    bool? doNotDisturb,
    NotificationPreviewMode? lockPreview,
    bool? wakeScreen,
  }) {
    return ShellNotificationSettings(
      doNotDisturb: doNotDisturb ?? this.doNotDisturb,
      lockPreview: lockPreview ?? this.lockPreview,
      wakeScreen: wakeScreen ?? this.wakeScreen,
    );
  }

  Map<String, Object> toJson() => <String, Object>{
    'doNotDisturb': doNotDisturb,
    'lockPreview': lockPreview.name,
    'wakeScreen': wakeScreen,
  };

  factory ShellNotificationSettings.fromJson(Object? value) {
    final json = _map(value);
    const defaults = ShellNotificationSettings();
    return ShellNotificationSettings(
      doNotDisturb: json['doNotDisturb'] is bool
          ? json['doNotDisturb'] as bool
          : defaults.doNotDisturb,
      lockPreview: json.containsKey('lockPreview')
          ? NotificationPreviewMode.parse(json['lockPreview'])
          : defaults.lockPreview,
      wakeScreen: json['wakeScreen'] is bool
          ? json['wakeScreen'] as bool
          : defaults.wakeScreen,
    );
  }

  @override
  bool operator ==(Object other) {
    return other is ShellNotificationSettings &&
        other.doNotDisturb == doNotDisturb &&
        other.lockPreview == lockPreview &&
        other.wakeScreen == wakeScreen;
  }

  @override
  int get hashCode => Object.hash(doNotDisturb, lockPreview, wakeScreen);
}

const double vibrationStrengthMinimum = 0.25;
const double vibrationStrengthMaximum = 2;
const double vibrationStrengthDefault = 1;

@immutable
class ShellSoundSettings {
  const ShellSoundSettings({
    this.keyboardVibration = true,
    this.swipeVibration = false,
    this.vibration = true,
    this.vibrationStrength = vibrationStrengthDefault,
  });

  /// The on-screen keyboard's keys pulse the vibration motor.
  final bool keyboardVibration;

  /// A swipe across the on-screen keyboard pulses faintly at each key it
  /// crosses. Off unless the user turns it on.
  final bool swipeVibration;

  /// Denial vibrates at all: touches, keys, long presses and a rejected
  /// fingerprint.
  final bool vibration;

  /// How strongly, as a share of the phone's calibrated feel.
  final double vibrationStrength;

  ShellSoundSettings copyWith({
    bool? keyboardVibration,
    bool? swipeVibration,
    bool? vibration,
    double? vibrationStrength,
  }) {
    return ShellSoundSettings(
      keyboardVibration: keyboardVibration ?? this.keyboardVibration,
      swipeVibration: swipeVibration ?? this.swipeVibration,
      vibration: vibration ?? this.vibration,
      vibrationStrength: vibrationStrength ?? this.vibrationStrength,
    );
  }

  Map<String, Object> toJson() => <String, Object>{
    'keyboardVibration': keyboardVibration,
    'swipeVibration': swipeVibration,
    'vibration': vibration,
    'vibrationStrength': vibrationStrength,
  };

  factory ShellSoundSettings.fromJson(Object? value) {
    final json = _map(value);
    const defaults = ShellSoundSettings();
    return ShellSoundSettings(
      keyboardVibration: json['keyboardVibration'] is bool
          ? json['keyboardVibration'] as bool
          : defaults.keyboardVibration,
      swipeVibration: json['swipeVibration'] is bool
          ? json['swipeVibration'] as bool
          : defaults.swipeVibration,
      vibration: json['vibration'] is bool
          ? json['vibration'] as bool
          : defaults.vibration,
      vibrationStrength: _number(
        json['vibrationStrength'],
        defaults.vibrationStrength,
        vibrationStrengthMinimum,
        vibrationStrengthMaximum,
      ),
    );
  }

  @override
  bool operator ==(Object other) {
    return other is ShellSoundSettings &&
        other.keyboardVibration == keyboardVibration &&
        other.swipeVibration == swipeVibration &&
        other.vibration == vibration &&
        other.vibrationStrength == vibrationStrength;
  }

  @override
  int get hashCode => Object.hash(
    keyboardVibration,
    swipeVibration,
    vibration,
    vibrationStrength,
  );
}

@immutable
class ShellOskSettings {
  const ShellOskSettings({
    this.autocorrect = true,
    this.keyPopup = true,
    this.predictionLanguages = const <String>['en'],
    this.activePredictionLanguage,
    this.resizeApps = false,
  });

  final bool autocorrect;
  final bool keyPopup;

  /// deniald resizes the phone app the keyboard types into to the space
  /// above it, once per keyboard motion, instead of the keyboard covering it.
  final bool resizeApps;
  final List<String> predictionLanguages;
  final String? activePredictionLanguage;

  bool get canCyclePredictionLanguage => predictionLanguages.length > 1;

  String? get resolvedActivePredictionLanguage {
    if (!canCyclePredictionLanguage) return null;
    final active = activePredictionLanguage;
    if (active != null && predictionLanguages.contains(active)) {
      return active;
    }
    return null;
  }

  /// Spacebar label while cycling prediction languages: `IT + EN` for all
  /// enabled languages, or `IT` / `EN` when narrowed to one.
  String? get predictionLanguageLabel {
    if (!canCyclePredictionLanguage) return null;
    final active = resolvedActivePredictionLanguage;
    if (active != null) return active.toUpperCase();
    return predictionLanguages.map((code) => code.toUpperCase()).join(' + ');
  }

  /// Cycles from all enabled languages through each single language and back.
  ShellOskSettings cyclePredictionLanguage() {
    if (!canCyclePredictionLanguage) {
      return copyWith(clearActivePredictionLanguage: true);
    }
    final current = resolvedActivePredictionLanguage;
    if (current == null) {
      return copyWith(activePredictionLanguage: predictionLanguages.first);
    }
    final index = predictionLanguages.indexOf(current);
    if (index >= 0 && index + 1 < predictionLanguages.length) {
      return copyWith(activePredictionLanguage: predictionLanguages[index + 1]);
    }
    return copyWith(clearActivePredictionLanguage: true);
  }

  ShellOskSettings copyWith({
    bool? autocorrect,
    bool? keyPopup,
    List<String>? predictionLanguages,
    String? activePredictionLanguage,
    bool clearActivePredictionLanguage = false,
    bool? resizeApps,
  }) {
    return ShellOskSettings(
      autocorrect: autocorrect ?? this.autocorrect,
      keyPopup: keyPopup ?? this.keyPopup,
      predictionLanguages: predictionLanguages ?? this.predictionLanguages,
      activePredictionLanguage: clearActivePredictionLanguage
          ? null
          : activePredictionLanguage ?? this.activePredictionLanguage,
      resizeApps: resizeApps ?? this.resizeApps,
    );
  }

  Map<String, Object?> toJson() => <String, Object?>{
    'autocorrect': autocorrect,
    'keyPopup': keyPopup,
    'predictionLanguages': predictionLanguages,
    'activePredictionLanguage': activePredictionLanguage,
    'resizeApps': resizeApps,
  };

  factory ShellOskSettings.fromJson(Object? value) {
    final json = _map(value);
    const defaults = ShellOskSettings();
    final rawLanguages = json['predictionLanguages'];
    final List<String> predictionLanguages;
    if (rawLanguages is List) {
      final parsed = <String>[];
      for (final entry in rawLanguages) {
        if (entry is! String) continue;
        final code = entry.trim().toLowerCase();
        if (code.isNotEmpty && !parsed.contains(code)) {
          parsed.add(code);
          if (parsed.length >= 8) break;
        }
      }
      predictionLanguages = List<String>.unmodifiable(parsed);
    } else {
      predictionLanguages = defaults.predictionLanguages;
    }
    final rawActive = json['activePredictionLanguage'];
    String? activePredictionLanguage;
    if (rawActive is String) {
      final code = rawActive.trim().toLowerCase();
      if (predictionLanguages.length > 1 &&
          predictionLanguages.contains(code)) {
        activePredictionLanguage = code;
      }
    }
    return ShellOskSettings(
      autocorrect: json['autocorrect'] is bool
          ? json['autocorrect'] as bool
          : defaults.autocorrect,
      keyPopup: json['keyPopup'] is bool
          ? json['keyPopup'] as bool
          : defaults.keyPopup,
      predictionLanguages: predictionLanguages,
      activePredictionLanguage: activePredictionLanguage,
      resizeApps: json['resizeApps'] is bool
          ? json['resizeApps'] as bool
          : defaults.resizeApps,
    );
  }

  @override
  bool operator ==(Object other) {
    return other is ShellOskSettings &&
        other.autocorrect == autocorrect &&
        other.keyPopup == keyPopup &&
        listEquals(other.predictionLanguages, predictionLanguages) &&
        other.activePredictionLanguage == activePredictionLanguage &&
        other.resizeApps == resizeApps;
  }

  @override
  int get hashCode => Object.hash(
    autocorrect,
    keyPopup,
    Object.hashAll(predictionLanguages),
    activePredictionLanguage,
    resizeApps,
  );
}

@immutable
class ShellApplicationEnvironmentSettings {
  const ShellApplicationEnvironmentSettings({
    this.variables = const <String, String?>{},
    this.applications = const <String, Map<String, String?>>{},
  });

  /// Overrides applied to every application launched directly by Denial.
  final Map<String, String?> variables;
  final Map<String, Map<String, String?>> applications;

  Map<String, String?> variablesFor(String? desktopFileId) {
    if (desktopFileId == null) {
      return variables;
    }
    return applications[desktopFileId] ?? const <String, String?>{};
  }

  ShellApplicationEnvironmentSettings withOverride(
    String name,
    String? value, {
    String? desktopFileId,
  }) {
    if (!isValidApplicationEnvironmentVariableName(name)) {
      throw ArgumentError.value(name, 'name', 'invalid environment variable');
    }
    if (value != null &&
        !fitsUtf8ByteLimit(value, applicationEnvironmentMaximumValueBytes)) {
      throw ArgumentError.value(
        value,
        'value',
        'environment value is too long',
      );
    }
    if (desktopFileId != null &&
        !isValidApplicationEnvironmentDesktopFileId(desktopFileId)) {
      throw ArgumentError.value(
        desktopFileId,
        'desktopFileId',
        'invalid desktop-file ID',
      );
    }
    if (desktopFileId != null) {
      final scoped = <String, String?>{
        ...variablesFor(desktopFileId),
        name: value,
      };
      return ShellApplicationEnvironmentSettings(
        variables: variables,
        applications: _immutableApplicationEnvironmentMaps(
          <String, Map<String, String?>>{
            ...applications,
            desktopFileId: scoped,
          },
        ),
      );
    }
    return ShellApplicationEnvironmentSettings(
      variables: Map<String, String?>.unmodifiable(<String, String?>{
        ...variables,
        name: value,
      }),
      applications: applications,
    );
  }

  ShellApplicationEnvironmentSettings withoutOverride(
    String name, {
    String? desktopFileId,
  }) {
    final scoped = variablesFor(desktopFileId);
    if (!scoped.containsKey(name)) {
      return this;
    }
    final next = Map<String, String?>.of(scoped)..remove(name);
    if (desktopFileId != null) {
      final applicationMaps = <String, Map<String, String?>>{...applications};
      if (next.isEmpty) {
        applicationMaps.remove(desktopFileId);
      } else {
        applicationMaps[desktopFileId] = next;
      }
      return ShellApplicationEnvironmentSettings(
        variables: variables,
        applications: _immutableApplicationEnvironmentMaps(applicationMaps),
      );
    }
    return ShellApplicationEnvironmentSettings(
      variables: Map<String, String?>.unmodifiable(next),
      applications: applications,
    );
  }

  ShellApplicationEnvironmentSettings withoutApplication(String desktopFileId) {
    if (!applications.containsKey(desktopFileId)) {
      return this;
    }
    return ShellApplicationEnvironmentSettings(
      variables: variables,
      applications: _immutableApplicationEnvironmentMaps(
        <String, Map<String, String?>>{...applications}..remove(desktopFileId),
      ),
    );
  }

  factory ShellApplicationEnvironmentSettings.fromJson(Object? value) {
    final json = _map(value);
    if (json.values.every((value) => value == null || value is String)) {
      return ShellApplicationEnvironmentSettings(
        variables: _parseApplicationEnvironmentVariables(json),
      );
    }
    final variables = _parseApplicationEnvironmentVariables(json['default']);
    final applications = <String, Map<String, String?>>{};
    for (final entry in _map(json['applications']).entries) {
      if (!isValidApplicationEnvironmentDesktopFileId(entry.key)) {
        continue;
      }
      applications[entry.key] = _parseApplicationEnvironmentVariables(
        entry.value,
      );
    }
    return ShellApplicationEnvironmentSettings(
      variables: variables,
      applications: _immutableApplicationEnvironmentMaps(applications),
    );
  }

  Map<String, Object?> toJson() => <String, Object?>{
    'default': <String, Object?>{
      for (final entry in variables.entries) entry.key: entry.value,
    },
    'applications': <String, Object?>{
      for (final application in applications.entries)
        application.key: <String, Object?>{
          for (final entry in application.value.entries) entry.key: entry.value,
        },
    },
  };

  @override
  bool operator ==(Object other) {
    return other is ShellApplicationEnvironmentSettings &&
        mapEquals(other.variables, variables) &&
        _applicationEnvironmentMapsEqual(other.applications, applications);
  }

  @override
  int get hashCode {
    final defaultEntries = variables.entries.toList(growable: false)
      ..sort((first, second) => first.key.compareTo(second.key));
    final applicationEntries = applications.entries.toList(growable: false)
      ..sort((first, second) => first.key.compareTo(second.key));
    return Object.hash(
      Object.hashAll(
        defaultEntries.map((entry) => Object.hash(entry.key, entry.value)),
      ),
      Object.hashAll(
        applicationEntries.map((application) {
          final entries = application.value.entries.toList(growable: false)
            ..sort((first, second) => first.key.compareTo(second.key));
          return Object.hash(
            application.key,
            Object.hashAll(
              entries.map((entry) => Object.hash(entry.key, entry.value)),
            ),
          );
        }),
      ),
    );
  }
}

Map<String, String?> _parseApplicationEnvironmentVariables(Object? value) {
  final variables = <String, String?>{};
  for (final entry in _map(value).entries) {
    if (isValidApplicationEnvironmentVariableName(entry.key) &&
        (entry.value == null || entry.value is String)) {
      final stringValue = entry.value as String?;
      if (stringValue == null ||
          fitsUtf8ByteLimit(
            stringValue,
            applicationEnvironmentMaximumValueBytes,
          )) {
        variables[entry.key] = stringValue;
      }
    }
  }
  return Map<String, String?>.unmodifiable(variables);
}

Map<String, Map<String, String?>> _immutableApplicationEnvironmentMaps(
  Map<String, Map<String, String?>> applications,
) {
  return Map<String, Map<String, String?>>.unmodifiable(
    <String, Map<String, String?>>{
      for (final entry in applications.entries)
        entry.key: Map<String, String?>.unmodifiable(entry.value),
    },
  );
}

bool _applicationEnvironmentMapsEqual(
  Map<String, Map<String, String?>> first,
  Map<String, Map<String, String?>> second,
) {
  if (first.length != second.length) {
    return false;
  }
  for (final entry in first.entries) {
    if (!mapEquals(entry.value, second[entry.key])) {
      return false;
    }
  }
  return true;
}

@immutable
class ShellSettings {
  const ShellSettings({
    this.inputDeck = const InputDeckSettings(),
    this.localization = const ShellLocalizationSettings(),
    this.appearance = const ShellAppearanceSettings(),
    this.layout = const ShellLayoutSettings(),
    this.overlays = const ShellOverlaySettings(),
    this.animations = const ShellAnimationSettings(),
    this.lockScreen = const ShellLockScreenSettings(),
    this.power = const ShellPowerSettings(),
    this.notifications = const ShellNotificationSettings(),
    this.sound = const ShellSoundSettings(),
    this.osk = const ShellOskSettings(),
    this.applicationEnvironment = const ShellApplicationEnvironmentSettings(),
    this.phoneTriggers = const ShellPhoneTriggerSettings(),
    this.weather = const ShellWeatherSettings(),
    this.plugins = const ShellPluginSettings(),
  });

  // Blur levels are additive in schema 9. Keep emitting the derived legacy
  // sigma so older shells can read settings written by this version.
  static const int schemaVersion = 30;

  final InputDeckSettings inputDeck;
  final ShellLocalizationSettings localization;
  final ShellAppearanceSettings appearance;
  final ShellLayoutSettings layout;
  final ShellOverlaySettings overlays;
  final ShellAnimationSettings animations;
  final ShellLockScreenSettings lockScreen;
  final ShellPowerSettings power;
  final ShellNotificationSettings notifications;
  final ShellSoundSettings sound;
  final ShellOskSettings osk;
  final ShellApplicationEnvironmentSettings applicationEnvironment;
  final ShellPhoneTriggerSettings phoneTriggers;
  final ShellWeatherSettings weather;
  final ShellPluginSettings plugins;

  ShellSettings copyWith({
    InputDeckSettings? inputDeck,
    ShellLocalizationSettings? localization,
    ShellAppearanceSettings? appearance,
    ShellLayoutSettings? layout,
    ShellOverlaySettings? overlays,
    ShellAnimationSettings? animations,
    ShellLockScreenSettings? lockScreen,
    ShellPowerSettings? power,
    ShellNotificationSettings? notifications,
    ShellSoundSettings? sound,
    ShellOskSettings? osk,
    ShellApplicationEnvironmentSettings? applicationEnvironment,
    ShellPhoneTriggerSettings? phoneTriggers,
    ShellWeatherSettings? weather,
    ShellPluginSettings? plugins,
  }) {
    return ShellSettings(
      inputDeck: inputDeck ?? this.inputDeck,
      localization: localization ?? this.localization,
      appearance: appearance ?? this.appearance,
      layout: layout ?? this.layout,
      overlays: overlays ?? this.overlays,
      animations: animations ?? this.animations,
      lockScreen: lockScreen ?? this.lockScreen,
      power: power ?? this.power,
      notifications: notifications ?? this.notifications,
      sound: sound ?? this.sound,
      osk: osk ?? this.osk,
      applicationEnvironment:
          applicationEnvironment ?? this.applicationEnvironment,
      phoneTriggers: phoneTriggers ?? this.phoneTriggers,
      weather: weather ?? this.weather,
      plugins: plugins ?? this.plugins,
    );
  }

  /// Returns only the typed fields changed since [previous].
  ///
  /// The settings controller uses this patch while a debounced native write
  /// is pending, so a concurrent authoritative update can be merged without
  /// serializing and recursively comparing two complete documents per input
  /// event.
  Map<String, Object?> differenceFrom(ShellSettings previous) {
    final patch = <String, Object?>{};
    if (inputDeck != previous.inputDeck) {
      patch['inputDeck'] = inputDeck.toJson();
    }

    if (localization != previous.localization) {
      final section = <String, Object?>{};
      if (localization.locale != previous.localization.locale) {
        section['locale'] = localization.locale.name;
      }
      if (localization.twentyFourHourClock !=
          previous.localization.twentyFourHourClock) {
        section['twentyFourHourClock'] = localization.twentyFourHourClock;
      }
      if (localization.temperatureUnit !=
          previous.localization.temperatureUnit) {
        section['temperatureUnit'] = localization.temperatureUnit.name;
      }
      patch['localization'] = section;
    }

    if (appearance != previous.appearance) {
      final before = previous.appearance;
      final section = <String, Object?>{};
      if (appearance.colorSchemePreference != before.colorSchemePreference) {
        section['colorSchemePreference'] =
            appearance.colorSchemePreference.name;
      }
      if (appearance.accentSource != before.accentSource) {
        section['accentSource'] = appearance.accentSource.name;
      }
      if (appearance.customAccentColor != before.customAccentColor) {
        section['customAccentColor'] = appearance.customAccentColor.toARGB32();
      }
      if (appearance.fontFamily != before.fontFamily) {
        section['fontFamily'] = appearance.fontFamily;
      }
      if (appearance.windowCornerRadiusScale !=
          before.windowCornerRadiusScale) {
        section['windowCornerRadiusScale'] = appearance.windowCornerRadiusScale;
      }
      if (appearance.interfaceCornerRadiusScale !=
          before.interfaceCornerRadiusScale) {
        section['interfaceCornerRadiusScale'] =
            appearance.interfaceCornerRadiusScale;
      }
      if (appearance.panelOpacity != before.panelOpacity) {
        section['panelOpacity'] = appearance.panelOpacity;
      }
      if (appearance.cardOpacity != before.cardOpacity) {
        section['cardOpacity'] = appearance.cardOpacity;
      }
      if (appearance.transparencyMode != before.transparencyMode) {
        section['transparencyMode'] = appearance.transparencyMode.name;
      }
      if (appearance.backdropBlurLevel != before.backdropBlurLevel) {
        section['backdropBlurLevel'] = appearance.backdropBlurLevel.name;
        section['backdropBlurSigma'] = appearance.backdropBlurLevel.sigma;
      }
      if (appearance.backdropBlurOpacityThreshold !=
          before.backdropBlurOpacityThreshold) {
        section['backdropBlurPixelOpacityThreshold'] =
            appearance.backdropBlurOpacityThreshold;
      }
      if (appearance.applicationThemingEnabled !=
          before.applicationThemingEnabled) {
        section['applicationThemingEnabled'] =
            appearance.applicationThemingEnabled;
      }
      if (appearance.liquidAnimations != before.liquidAnimations) {
        section['liquidAnimations'] = appearance.liquidAnimations;
      }
      if (appearance.hideGesturePills != before.hideGesturePills) {
        section['hideGesturePills'] = appearance.hideGesturePills;
      }
      if (appearance.appsRealGlass != before.appsRealGlass) {
        section['appsRealGlass'] = appearance.appsRealGlass;
      }
      if (appearance.windowTransparencyAccepted !=
          before.windowTransparencyAccepted) {
        section['windowTransparencyAccepted'] =
            appearance.windowTransparencyAccepted;
      }
      if (appearance.homeLabelSize != before.homeLabelSize) {
        section['homeLabelSize'] = appearance.homeLabelSize;
      }
      if (appearance.glass != before.glass) {
        section['glass'] = appearance.glass.toJson();
      }
      if (appearance.focusedWindowBorderEnabled !=
          before.focusedWindowBorderEnabled) {
        section['focusedWindowBorderEnabled'] =
            appearance.focusedWindowBorderEnabled;
      }
      if (appearance.focusedWindowOpacity != before.focusedWindowOpacity) {
        section['focusedWindowOpacity'] = appearance.focusedWindowOpacity;
      }
      if (appearance.unfocusedWindowOpacity != before.unfocusedWindowOpacity) {
        section['unfocusedWindowOpacity'] = appearance.unfocusedWindowOpacity;
      }
      if (appearance.cursorSize != before.cursorSize) {
        section['cursorSize'] = appearance.cursorSize;
      }
      if (appearance.cursorThemeId != before.cursorThemeId) {
        section['cursorThemeId'] = appearance.cursorThemeId;
      }
      if (appearance.allowClientCursorSurfaces !=
          before.allowClientCursorSurfaces) {
        section['allowClientCursorSurfaces'] =
            appearance.allowClientCursorSurfaces;
      }
      if (!mapEquals(appearance.shellScales, before.shellScales)) {
        section['shellScales'] = appearance.shellScales;
      }
      patch['appearance'] = section;
    }

    if (layout != previous.layout) {
      final before = previous.layout;
      final section = <String, Object?>{};
      if (layout.keyboardResizeStep != before.keyboardResizeStep) {
        section['keyboardResizeStep'] = layout.keyboardResizeStep;
      }
      if (layout.windowLayout != before.windowLayout) {
        section['windowLayout'] = layout.windowLayout.name;
      }
      if (layout.windowFrames != before.windowFrames) {
        section['windowFrames'] = layout.windowFrames;
      }
      if (layout.scrollingLayoutPreserveSwapSizes !=
          before.scrollingLayoutPreserveSwapSizes) {
        section['scrollingLayoutPreserveSwapSizes'] =
            layout.scrollingLayoutPreserveSwapSizes;
      }
      if (layout.scrollingLayoutWheelSpeed !=
          before.scrollingLayoutWheelSpeed) {
        section['scrollingLayoutWheelSpeed'] = layout.scrollingLayoutWheelSpeed;
      }
      if (layout.scrollingLayoutWheelUpDirection !=
          before.scrollingLayoutWheelUpDirection) {
        section['scrollingLayoutWheelUpDirection'] =
            layout.scrollingLayoutWheelUpDirection.name;
      }
      if (layout.workspacesEnabled != before.workspacesEnabled) {
        section['workspacesEnabled'] = layout.workspacesEnabled;
      }
      if (layout.workspaceCount != before.workspaceCount) {
        section['workspaceCount'] = layout.workspaceCount;
      }
      if (layout.workspaceSwitchingOrientation !=
          before.workspaceSwitchingOrientation) {
        section['workspaceSwitchingOrientation'] =
            layout.workspaceSwitchingOrientation.name;
      }
      if (layout.systemBarSide != before.systemBarSide) {
        section['systemBarSide'] = layout.systemBarSide?.name;
      }
      if (!listEquals(
        layout.systemBarOutputNames,
        before.systemBarOutputNames,
      )) {
        section['systemBarOutputs'] = layout.systemBarOutputNames;
      }
      if (layout.systemBarThickness != before.systemBarThickness) {
        section['systemBarThickness'] = layout.systemBarThickness;
      }
      if (layout.maximizePadding != before.maximizePadding) {
        section['maximizePadding'] = layout.maximizePadding;
      }
      if (layout.minimizedWindowPlacement != before.minimizedWindowPlacement) {
        section['minimizedWindowPlacement'] =
            layout.minimizedWindowPlacement.name;
      }
      if (layout.clipboardTrayEdge != before.clipboardTrayEdge) {
        section['clipboardTrayEdge'] = layout.clipboardTrayEdge.name;
      }
      if (layout.clipboardTrayExtent != before.clipboardTrayExtent) {
        section['clipboardTrayExtent'] = layout.clipboardTrayExtent;
      }
      patch['layout'] = section;
    }

    if (overlays != previous.overlays) {
      final before = previous.overlays;
      final section = <String, Object?>{};
      if (overlays.launcher != before.launcher) {
        section['launcher'] = _placementToJson(overlays.launcher);
      }
      if (overlays.dashboard != before.dashboard) {
        section['dashboard'] = _placementToJson(overlays.dashboard);
      }
      if (overlays.notifications != before.notifications) {
        section['notifications'] = _placementToJson(overlays.notifications);
      }
      if (overlays.systemHud != before.systemHud) {
        section['systemHud'] = _placementToJson(overlays.systemHud);
      }
      patch['overlays'] = section;
    }

    if (animations != previous.animations) {
      final before = previous.animations;
      final section = <String, Object?>{};
      if (animations.windowCloseEffect != before.windowCloseEffect) {
        section['windowCloseEffect'] = animations.windowCloseEffect.name;
      }
      if (animations.durationScale != before.durationScale) {
        section['durationScale'] = animations.durationScale;
      }
      if (animations.panelTravel != before.panelTravel) {
        section['panelTravel'] = animations.panelTravel;
      }
      if (animations.animateLockScreen != before.animateLockScreen) {
        section['animateLockScreen'] = animations.animateLockScreen;
      }
      if (animations.shadeStyle != before.shadeStyle) {
        section['shadeStyle'] = animations.shadeStyle.name;
      }
      patch['animations'] = section;
    }

    if (lockScreen != previous.lockScreen) {
      final before = previous.lockScreen;
      final section = <String, Object?>{};
      if (lockScreen.useSystemWallpaper != before.useSystemWallpaper) {
        section['useSystemWallpaper'] = lockScreen.useSystemWallpaper;
      }
      if (lockScreen.wallpaper != before.wallpaper) {
        section['wallpaper'] = lockScreen.wallpaper;
      }
      if (lockScreen.dimAmount != before.dimAmount) {
        section['dimAmount'] = lockScreen.dimAmount;
      }
      if (lockScreen.blurRadius != before.blurRadius) {
        section['blurRadius'] = lockScreen.blurRadius;
      }
      if (lockScreen.clockStyle != before.clockStyle) {
        section['clockStyle'] = lockScreen.clockStyle.name;
      }
      if (lockScreen.clockScale != before.clockScale) {
        section['clockScale'] = lockScreen.clockScale;
      }
      if (lockScreen.showSystemStatus != before.showSystemStatus) {
        section['showSystemStatus'] = lockScreen.showSystemStatus;
      }
      if (lockScreen.fingerprintUnlock != before.fingerprintUnlock) {
        section['fingerprintUnlock'] = lockScreen.fingerprintUnlock;
      }
      if (lockScreen.callsApp != before.callsApp) {
        section['callsApp'] = lockScreen.callsApp;
      }
      if (lockScreen.tabletPadSide != before.tabletPadSide) {
        section['tabletPadSide'] = lockScreen.tabletPadSide.name;
      }
      if (lockScreen.tabletClockX != before.tabletClockX) {
        section['tabletClockX'] = lockScreen.tabletClockX;
      }
      if (lockScreen.tabletClockY != before.tabletClockY) {
        section['tabletClockY'] = lockScreen.tabletClockY;
      }
      if (lockScreen.tabletClockScale != before.tabletClockScale) {
        section['tabletClockScale'] = lockScreen.tabletClockScale;
      }
      patch['lockScreen'] = section;
    }

    if (power != previous.power) {
      final before = previous.power;
      final section = <String, Object?>{};
      if (power.powerButtonAction != before.powerButtonAction) {
        section['powerButtonAction'] = power.powerButtonAction.name;
      }
      if (power.powerButtonLongPressAction !=
          before.powerButtonLongPressAction) {
        section['powerButtonLongPressAction'] =
            power.powerButtonLongPressAction.name;
      }
      if (power.idleLockEnabled != before.idleLockEnabled) {
        section['idleLockEnabled'] = power.idleLockEnabled;
      }
      if (power.idleLockTimeoutSeconds != before.idleLockTimeoutSeconds) {
        section['idleLockTimeoutSeconds'] = power.idleLockTimeoutSeconds;
      }
      if (power.idleDpmsEnabled != before.idleDpmsEnabled) {
        section['idleDpmsEnabled'] = power.idleDpmsEnabled;
      }
      if (power.idleDpmsTimeoutSeconds != before.idleDpmsTimeoutSeconds) {
        section['idleDpmsTimeoutSeconds'] = power.idleDpmsTimeoutSeconds;
      }
      if (power.idleSuspendEnabled != before.idleSuspendEnabled) {
        section['idleSuspendEnabled'] = power.idleSuspendEnabled;
      }
      if (power.idleSuspendTimeoutSeconds != before.idleSuspendTimeoutSeconds) {
        section['idleSuspendTimeoutSeconds'] = power.idleSuspendTimeoutSeconds;
      }
      if (power.suspendMode != before.suspendMode) {
        section['suspendMode'] = power.suspendMode.name;
      }
      if (power.idleSleep != before.idleSleep) {
        section['idleSleep'] = power.idleSleep.name;
      }
      if (power.onBattery != before.onBattery) {
        section['onBattery'] = power.onBattery.toJson();
      }
      if (power.screenOffLockDelaySeconds != before.screenOffLockDelaySeconds) {
        section['screenOffLockDelaySeconds'] = power.screenOffLockDelaySeconds;
      }
      patch['power'] = section;
    }

    if (notifications != previous.notifications) {
      patch['notifications'] = notifications.toJson();
    }

    if (sound != previous.sound) {
      patch['sound'] = sound.toJson();
    }

    if (osk != previous.osk) {
      final section = <String, Object?>{};
      if (osk.autocorrect != previous.osk.autocorrect) {
        section['autocorrect'] = osk.autocorrect;
      }
      if (osk.keyPopup != previous.osk.keyPopup) {
        section['keyPopup'] = osk.keyPopup;
      }
      if (!listEquals(
        osk.predictionLanguages,
        previous.osk.predictionLanguages,
      )) {
        section['predictionLanguages'] = osk.predictionLanguages;
      }
      if (osk.activePredictionLanguage !=
          previous.osk.activePredictionLanguage) {
        section['activePredictionLanguage'] = osk.activePredictionLanguage;
      }
      patch['osk'] = section;
    }

    if (applicationEnvironment != previous.applicationEnvironment) {
      // This section is a complete desired map: absence means delete the
      // override, so it must never be recursively merged with an older map.
      patch['applicationEnvironment'] = applicationEnvironment.toJson();
    }

    if (phoneTriggers != previous.phoneTriggers) {
      patch['phoneTriggers'] = phoneTriggers.toJson();
    }

    if (weather != previous.weather) {
      patch['weather'] = weather.toJson();
    }

    if (plugins != previous.plugins) {
      patch['plugins'] = <String, Object>{
        for (final MapEntry(:key, :value) in plugins.values.entries)
          if (value != previous.plugins.values[key]) key: value,
      };
    }

    return patch;
  }

  Map<String, Object> toJson() {
    return <String, Object>{
      'version': schemaVersion,
      'localization': <String, Object>{
        'locale': localization.locale.name,
        'twentyFourHourClock': localization.twentyFourHourClock,
        'temperatureUnit': localization.temperatureUnit.name,
      },
      'appearance': <String, Object>{
        'colorSchemePreference': appearance.colorSchemePreference.name,
        'accentSource': appearance.accentSource.name,
        'customAccentColor': appearance.customAccentColor.toARGB32(),
        'fontFamily': appearance.fontFamily,
        'windowCornerRadiusScale': appearance.windowCornerRadiusScale,
        'interfaceCornerRadiusScale': appearance.interfaceCornerRadiusScale,
        'panelOpacity': appearance.panelOpacity,
        'cardOpacity': appearance.cardOpacity,
        'transparencyMode': appearance.transparencyMode.name,
        'backdropBlurLevel': appearance.backdropBlurLevel.name,
        'backdropBlurSigma': appearance.backdropBlurLevel.sigma,
        'backdropBlurPixelOpacityThreshold':
            appearance.backdropBlurOpacityThreshold,
        'glass': appearance.glass.toJson(),
        'applicationThemingEnabled': appearance.applicationThemingEnabled,
        'liquidAnimations': appearance.liquidAnimations,
        'hideGesturePills': appearance.hideGesturePills,
        'appsRealGlass': appearance.appsRealGlass,
        'windowTransparencyAccepted': appearance.windowTransparencyAccepted,
        'homeLabelSize': appearance.homeLabelSize,
        'focusedWindowBorderEnabled': appearance.focusedWindowBorderEnabled,
        'focusedWindowOpacity': appearance.focusedWindowOpacity,
        'unfocusedWindowOpacity': appearance.unfocusedWindowOpacity,
        'cursorSize': appearance.cursorSize,
        'cursorThemeId': appearance.cursorThemeId,
        'allowClientCursorSurfaces': appearance.allowClientCursorSurfaces,
        'shellScales': appearance.shellScales,
      },
      'layout': <String, Object?>{
        'windowLayout': layout.windowLayout.name,
        'windowFrames': layout.windowFrames,
        'keyboardResizeStep': layout.keyboardResizeStep,
        'scrollingLayoutPreserveSwapSizes':
            layout.scrollingLayoutPreserveSwapSizes,
        'scrollingLayoutWheelSpeed': layout.scrollingLayoutWheelSpeed,
        'scrollingLayoutWheelUpDirection':
            layout.scrollingLayoutWheelUpDirection.name,
        'workspacesEnabled': layout.workspacesEnabled,
        'workspaceCount': layout.workspaceCount,
        'workspaceSwitchingOrientation':
            layout.workspaceSwitchingOrientation.name,
        'systemBarSide': layout.systemBarSide?.name,
        'systemBarOutputs': layout.systemBarOutputNames,
        'systemBarThickness': layout.systemBarThickness,
        'maximizePadding': layout.maximizePadding,
        'minimizedWindowPlacement': layout.minimizedWindowPlacement.name,
        'clipboardTrayEdge': layout.clipboardTrayEdge.name,
        'clipboardTrayExtent': layout.clipboardTrayExtent,
      },
      'overlays': <String, Object>{
        'launcher': _placementToJson(overlays.launcher),
        'dashboard': _placementToJson(overlays.dashboard),
        'notifications': _placementToJson(overlays.notifications),
        'systemHud': _placementToJson(overlays.systemHud),
      },
      'animations': <String, Object>{
        'windowCloseEffect': animations.windowCloseEffect.name,
        'durationScale': animations.durationScale,
        'panelTravel': animations.panelTravel,
        'animateLockScreen': animations.animateLockScreen,
        'shadeStyle': animations.shadeStyle.name,
      },
      'lockScreen': <String, Object>{
        'useSystemWallpaper': lockScreen.useSystemWallpaper,
        'wallpaper': lockScreen.wallpaper,
        'dimAmount': lockScreen.dimAmount,
        'blurRadius': lockScreen.blurRadius,
        'clockStyle': lockScreen.clockStyle.name,
        'clockScale': lockScreen.clockScale,
        'showSystemStatus': lockScreen.showSystemStatus,
        'fingerprintUnlock': lockScreen.fingerprintUnlock,
        'callsApp': lockScreen.callsApp,
        'tabletPadSide': lockScreen.tabletPadSide.name,
        'tabletClockX': lockScreen.tabletClockX,
        'tabletClockY': lockScreen.tabletClockY,
        'tabletClockScale': lockScreen.tabletClockScale,
      },
      'power': <String, Object>{
        'powerButtonAction': power.powerButtonAction.name,
        'powerButtonLongPressAction': power.powerButtonLongPressAction.name,
        'idleLockEnabled': power.idleLockEnabled,
        'idleLockTimeoutSeconds': power.idleLockTimeoutSeconds,
        'idleDpmsEnabled': power.idleDpmsEnabled,
        'idleDpmsTimeoutSeconds': power.idleDpmsTimeoutSeconds,
        'idleSuspendEnabled': power.idleSuspendEnabled,
        'idleSuspendTimeoutSeconds': power.idleSuspendTimeoutSeconds,
        'suspendMode': power.suspendMode.name,
        'idleSleep': power.idleSleep.name,
        'onBattery': power.onBattery.toJson(),
        'screenOffLockDelaySeconds': power.screenOffLockDelaySeconds,
      },
      'notifications': notifications.toJson(),
      'sound': sound.toJson(),
      'osk': osk.toJson(),
      'inputDeck': inputDeck.toJson(),
      'applicationEnvironment': applicationEnvironment.toJson(),
      'phoneTriggers': phoneTriggers.toJson(),
      'weather': weather.toJson(),
      'plugins': <String, Object>{...plugins.values},
    };
  }

  factory ShellSettings.fromJson(Map<String, dynamic> json) {
    final defaults = const ShellSettings();
    final localizationJson = _map(json['localization']);
    final appearanceJson = _map(json['appearance']);
    final layoutJson = _map(json['layout']);
    final overlaysJson = _map(json['overlays']);
    final animationsJson = _map(json['animations']);
    final lockJson = _map(json['lockScreen']);
    final powerJson = _map(json['power']);
    final legacyHoverTriggersEnabled = overlaysJson['hoverTriggersEnabled'];
    final launcherFallback = legacyHoverTriggersEnabled is bool
        ? defaults.overlays.launcher.copyWith(
            hoverTriggerEnabled: legacyHoverTriggersEnabled,
          )
        : defaults.overlays.launcher;
    final dashboardFallback = legacyHoverTriggersEnabled is bool
        ? defaults.overlays.dashboard.copyWith(
            hoverTriggerEnabled: legacyHoverTriggersEnabled,
          )
        : defaults.overlays.dashboard;
    final outputNames = <String>[];
    for (final value in _list(layoutJson['systemBarOutputs'])) {
      if (value is! String) {
        continue;
      }
      final outputName = value.trim();
      if (outputName.isNotEmpty) {
        outputNames.add(outputName);
      }
    }
    final idleDpmsTimeoutSeconds = _integer(
      powerJson['idleDpmsTimeoutSeconds'],
      defaults.power.idleDpmsTimeoutSeconds,
      ShellPowerSettings.minimumIdleTimeoutSeconds,
      ShellPowerSettings.maximumIdleTimeoutSeconds,
    );
    final idleSuspendTimeoutSeconds =
        _integer(
              powerJson['idleSuspendTimeoutSeconds'],
              defaults.power.idleSuspendTimeoutSeconds,
              ShellPowerSettings.minimumIdleTimeoutSeconds,
              ShellPowerSettings.maximumIdleTimeoutSeconds,
            )
            .clamp(
              idleDpmsTimeoutSeconds,
              ShellPowerSettings.maximumIdleTimeoutSeconds,
            )
            .toInt();
    final idleLockTimeoutSeconds =
        _integer(
              powerJson['idleLockTimeoutSeconds'],
              defaults.power.idleLockTimeoutSeconds,
              ShellPowerSettings.minimumIdleTimeoutSeconds,
              ShellPowerSettings.maximumIdleTimeoutSeconds,
            )
            .clamp(
              ShellPowerSettings.minimumIdleTimeoutSeconds,
              idleSuspendTimeoutSeconds,
            )
            .toInt();
    final legacyTransparencyMode = appearanceJson['backdropBlurEnabled'] is bool
        ? (appearanceJson['backdropBlurEnabled'] as bool
              ? ShellTransparencyMode.blur
              : ShellTransparencyMode.off)
        : defaults.appearance.transparencyMode;
    return ShellSettings(
      localization: ShellLocalizationSettings(
        locale: _enumValue(
          ShellLocalePreference.values,
          localizationJson['locale'],
          defaults.localization.locale,
        ),
        twentyFourHourClock: localizationJson['twentyFourHourClock'] is bool
            ? localizationJson['twentyFourHourClock'] as bool
            : defaults.localization.twentyFourHourClock,
        temperatureUnit: _enumValue(
          ShellTemperatureUnit.values,
          localizationJson['temperatureUnit'],
          defaults.localization.temperatureUnit,
        ),
      ),
      appearance: ShellAppearanceSettings(
        colorSchemePreference: _enumValue(
          DesktopColorSchemePreference.values,
          appearanceJson['colorSchemePreference'],
          defaults.appearance.colorSchemePreference,
        ),
        accentSource: _enumValue(
          ShellAccentSource.values,
          appearanceJson['accentSource'],
          defaults.appearance.accentSource,
        ),
        customAccentColor: _color(
          appearanceJson['customAccentColor'],
          defaults.appearance.customAccentColor,
        ),
        fontFamily: _fontFamily(
          appearanceJson['fontFamily'],
          defaults.appearance.fontFamily,
        ),
        windowCornerRadiusScale: _number(
          appearanceJson['windowCornerRadiusScale'],
          defaults.appearance.windowCornerRadiusScale,
          ShellRoundness.minimum,
          ShellRoundness.maximum,
        ),
        interfaceCornerRadiusScale: _number(
          appearanceJson['interfaceCornerRadiusScale'],
          defaults.appearance.interfaceCornerRadiusScale,
          ShellRoundness.minimum,
          ShellRoundness.maximum,
        ),
        panelOpacity: _number(
          appearanceJson['panelOpacity'],
          defaults.appearance.panelOpacity,
          ShellOpacity.minimumPanel,
          1,
        ),
        cardOpacity: _number(
          appearanceJson['cardOpacity'],
          defaults.appearance.cardOpacity,
          ShellOpacity.minimumCard,
          1,
        ),
        transparencyMode: _enumValue(
          ShellTransparencyMode.values,
          appearanceJson['transparencyMode'],
          legacyTransparencyMode,
        ),
        backdropBlurLevel: _enumValue(
          ShellBackdropBlurLevel.values,
          appearanceJson['backdropBlurLevel'],
          defaults.appearance.backdropBlurLevel,
        ),
        backdropBlurOpacityThreshold: _number(
          appearanceJson['backdropBlurPixelOpacityThreshold'],
          defaults.appearance.backdropBlurOpacityThreshold,
          0,
          1,
        ),
        glass: ShellGlassConfiguration.fromJson(
          appearanceJson['glass'],
          defaults.appearance.glass,
        ),
        applicationThemingEnabled:
            appearanceJson['applicationThemingEnabled'] is bool
            ? appearanceJson['applicationThemingEnabled'] as bool
            : defaults.appearance.applicationThemingEnabled,
        liquidAnimations: appearanceJson['liquidAnimations'] is bool
            ? appearanceJson['liquidAnimations'] as bool
            : defaults.appearance.liquidAnimations,
        hideGesturePills: appearanceJson['hideGesturePills'] is bool
            ? appearanceJson['hideGesturePills'] as bool
            : defaults.appearance.hideGesturePills,
        appsRealGlass: appearanceJson['appsRealGlass'] is bool
            ? appearanceJson['appsRealGlass'] as bool
            : defaults.appearance.appsRealGlass,
        windowTransparencyAccepted:
            appearanceJson['windowTransparencyAccepted'] is bool
            ? appearanceJson['windowTransparencyAccepted'] as bool
            : defaults.appearance.windowTransparencyAccepted,
        homeLabelSize: _number(
          appearanceJson['homeLabelSize'],
          defaults.appearance.homeLabelSize,
          11,
          18,
        ),
        focusedWindowBorderEnabled:
            appearanceJson['focusedWindowBorderEnabled'] is bool
            ? appearanceJson['focusedWindowBorderEnabled'] as bool
            : defaults.appearance.focusedWindowBorderEnabled,
        focusedWindowOpacity: _number(
          appearanceJson['focusedWindowOpacity'],
          defaults.appearance.focusedWindowOpacity,
          0.35,
          1,
        ),
        unfocusedWindowOpacity: _number(
          appearanceJson['unfocusedWindowOpacity'],
          defaults.appearance.unfocusedWindowOpacity,
          0.2,
          1,
        ),
        cursorSize: _number(
          appearanceJson['cursorSize'],
          defaults.appearance.cursorSize,
          shellCursorMinimumSize,
          shellCursorMaximumSize,
        ),
        cursorThemeId: _cursorThemeId(
          appearanceJson['cursorThemeId'],
          defaults.appearance.cursorThemeId,
        ),
        allowClientCursorSurfaces:
            appearanceJson['allowClientCursorSurfaces'] is bool
            ? appearanceJson['allowClientCursorSurfaces'] as bool
            : defaults.appearance.allowClientCursorSurfaces,
        shellScales: _shellScales(appearanceJson['shellScales']),
      ),
      layout: ShellLayoutSettings(
        keyboardResizeStep: layoutJson['keyboardResizeStep'] is String
            ? layoutJson['keyboardResizeStep'] as String
            : defaults.layout.keyboardResizeStep,
        windowLayout: _enumValue(
          DesktopWindowLayout.values,
          layoutJson['windowLayout'],
          defaults.layout.windowLayout,
        ),
        windowFrames: layoutJson['windowFrames'] is bool
            ? layoutJson['windowFrames'] as bool
            : defaults.layout.windowFrames,
        scrollingLayoutWheelSpeed: _number(
          layoutJson['scrollingLayoutWheelSpeed'],
          defaults.layout.scrollingLayoutWheelSpeed,
          scrollingLayoutWheelSpeedMinimum,
          scrollingLayoutWheelSpeedMaximum,
        ),
        scrollingLayoutWheelUpDirection: _enumValue(
          ScrollingLayoutWheelUpDirection.values,
          layoutJson['scrollingLayoutWheelUpDirection'],
          defaults.layout.scrollingLayoutWheelUpDirection,
        ),
        scrollingLayoutPreserveSwapSizes:
            layoutJson['scrollingLayoutPreserveSwapSizes'] is bool
            ? layoutJson['scrollingLayoutPreserveSwapSizes'] as bool
            : defaults.layout.scrollingLayoutPreserveSwapSizes,
        workspacesEnabled: layoutJson['workspacesEnabled'] is bool
            ? layoutJson['workspacesEnabled'] as bool
            : defaults.layout.workspacesEnabled,
        workspaceCount: _integer(
          layoutJson['workspaceCount'],
          defaults.layout.workspaceCount,
          minimumWorkspaceCount,
          maximumWorkspaceCount,
        ),
        workspaceSwitchingOrientation: _enumValue(
          WorkspaceSwitchingOrientation.values,
          layoutJson['workspaceSwitchingOrientation'],
          defaults.layout.workspaceSwitchingOrientation,
        ),
        systemBarSide: layoutJson.isNotEmpty
            ? _nullableEnumValue(
                SystemBarSide.values,
                layoutJson['systemBarSide'],
              )
            : defaults.layout.systemBarSide,
        systemBarOutputNames: List<String>.unmodifiable(outputNames),
        systemBarThickness: _number(
          layoutJson['systemBarThickness'],
          defaults.layout.systemBarThickness,
          24,
          112,
        ),
        maximizePadding: _number(
          layoutJson['maximizePadding'],
          defaults.layout.maximizePadding,
          0,
          64,
        ),
        minimizedWindowPlacement: _enumValue(
          MinimizedWindowPlacement.values,
          layoutJson['minimizedWindowPlacement'],
          defaults.layout.minimizedWindowPlacement,
        ),
        clipboardTrayEdge: _enumValue(
          ClipboardTrayEdge.values,
          layoutJson['clipboardTrayEdge'],
          defaults.layout.clipboardTrayEdge,
        ),
        clipboardTrayExtent: _number(
          layoutJson['clipboardTrayExtent'],
          defaults.layout.clipboardTrayExtent,
          clipboardTrayMinimumExtent,
          clipboardTrayMaximumExtent,
        ),
      ),
      overlays: ShellOverlaySettings(
        launcher: _placement(
          overlaysJson['launcher'],
          launcherFallback,
          minWidth: 420,
          minHeight: launcherOverlayMinimumHeight,
        ),
        dashboard: _placement(
          overlaysJson['dashboard'],
          dashboardFallback,
          minWidth: 320,
          minHeight: 360,
        ),
        notifications: _placement(
          overlaysJson['notifications'],
          defaults.overlays.notifications,
          minWidth: 280,
          minHeight: 200,
        ),
        systemHud: _placement(
          overlaysJson['systemHud'],
          defaults.overlays.systemHud,
          minWidth: 220,
          minHeight: 64,
        ),
      ),
      animations: ShellAnimationSettings(
        windowCloseEffect: _enumValue(
          DesktopWindowCloseEffect.values,
          animationsJson['windowCloseEffect'],
          defaults.animations.windowCloseEffect,
        ),
        durationScale: _number(
          animationsJson['durationScale'],
          defaults.animations.durationScale,
          0.5,
          2,
        ),
        panelTravel: _number(
          animationsJson['panelTravel'],
          defaults.animations.panelTravel,
          0,
          96,
        ),
        animateLockScreen: animationsJson['animateLockScreen'] is bool
            ? animationsJson['animateLockScreen'] as bool
            : defaults.animations.animateLockScreen,
        shadeStyle: _enumValue(
          MobileShadeStyle.values,
          animationsJson['shadeStyle'],
          defaults.animations.shadeStyle,
        ),
      ),
      lockScreen: ShellLockScreenSettings(
        useSystemWallpaper: lockJson['useSystemWallpaper'] is bool
            ? lockJson['useSystemWallpaper'] as bool
            : defaults.lockScreen.useSystemWallpaper,
        wallpaper: lockJson['wallpaper'] is String
            ? lockJson['wallpaper'] as String
            : defaults.lockScreen.wallpaper,
        dimAmount: _number(
          lockJson['dimAmount'],
          defaults.lockScreen.dimAmount,
          0,
          0.85,
        ),
        blurRadius: _number(
          lockJson['blurRadius'],
          defaults.lockScreen.blurRadius,
          0,
          32,
        ),
        clockStyle: _enumValue(
          LockClockStyle.values,
          lockJson['clockStyle'],
          defaults.lockScreen.clockStyle,
        ),
        clockScale: _number(
          lockJson['clockScale'],
          defaults.lockScreen.clockScale,
          0.65,
          1.4,
        ),
        showSystemStatus: lockJson['showSystemStatus'] is bool
            ? lockJson['showSystemStatus'] as bool
            : defaults.lockScreen.showSystemStatus,
        fingerprintUnlock: lockJson['fingerprintUnlock'] is bool
            ? lockJson['fingerprintUnlock'] as bool
            : defaults.lockScreen.fingerprintUnlock,
        callsApp:
            lockJson['callsApp'] is String &&
                (lockJson['callsApp'] as String).isNotEmpty
            ? lockJson['callsApp'] as String
            : defaults.lockScreen.callsApp,
        tabletPadSide: _enumValue(
          LockPadSide.values,
          lockJson['tabletPadSide'],
          defaults.lockScreen.tabletPadSide,
        ),
        tabletClockX: _number(
          lockJson['tabletClockX'],
          defaults.lockScreen.tabletClockX,
          0,
          1,
        ),
        tabletClockY: _number(
          lockJson['tabletClockY'],
          defaults.lockScreen.tabletClockY,
          0,
          1,
        ),
        tabletClockScale: _number(
          lockJson['tabletClockScale'],
          defaults.lockScreen.tabletClockScale,
          ShellLockScreenSettings.minimumTabletClockScale,
          ShellLockScreenSettings.maximumTabletClockScale,
        ),
      ),
      power: ShellPowerSettings(
        powerButtonAction: _enumValue(
          PowerButtonAction.values,
          powerJson['powerButtonAction'],
          defaults.power.powerButtonAction,
        ),
        powerButtonLongPressAction: _enumValue(
          PowerButtonLongPressAction.values,
          powerJson['powerButtonLongPressAction'],
          defaults.power.powerButtonLongPressAction,
        ),
        idleLockEnabled: powerJson['idleLockEnabled'] is bool
            ? powerJson['idleLockEnabled'] as bool
            : defaults.power.idleLockEnabled,
        idleLockTimeoutSeconds: idleLockTimeoutSeconds,
        idleDpmsEnabled: powerJson['idleDpmsEnabled'] is bool
            ? powerJson['idleDpmsEnabled'] as bool
            : defaults.power.idleDpmsEnabled,
        idleDpmsTimeoutSeconds: idleDpmsTimeoutSeconds,
        idleSuspendEnabled: powerJson['idleSuspendEnabled'] is bool
            ? powerJson['idleSuspendEnabled'] as bool
            : defaults.power.idleSuspendEnabled,
        idleSuspendTimeoutSeconds: idleSuspendTimeoutSeconds,
        suspendMode: _enumValue(
          SuspendMode.values,
          powerJson['suspendMode'],
          defaults.power.suspendMode,
        ),
        idleSleep: _enumValue(
          IdleSleep.values,
          powerJson['idleSleep'],
          defaults.power.idleSleep,
        ),
        onBattery: ShellBatteryIdleSettings.fromJson(powerJson['onBattery']),
        screenOffLockDelaySeconds: _integer(
          powerJson['screenOffLockDelaySeconds'],
          defaults.power.screenOffLockDelaySeconds,
          0,
          ShellPowerSettings.maximumScreenOffLockDelaySeconds,
        ),
      ),
      notifications: ShellNotificationSettings.fromJson(json['notifications']),
      sound: ShellSoundSettings.fromJson(json['sound']),
      osk: ShellOskSettings.fromJson(json['osk']),
      inputDeck: InputDeckSettings.fromJson(json['inputDeck']),
      applicationEnvironment: ShellApplicationEnvironmentSettings.fromJson(
        json['applicationEnvironment'],
      ),
      phoneTriggers: ShellPhoneTriggerSettings.fromJson(json['phoneTriggers']),
      weather: ShellWeatherSettings.fromJson(json['weather']),
      plugins: ShellPluginSettings.fromJson(json['plugins']),
    );
  }

  @override
  bool operator ==(Object other) {
    return other is ShellSettings &&
        other.inputDeck == inputDeck &&
        other.localization == localization &&
        other.appearance == appearance &&
        other.layout == layout &&
        other.overlays == overlays &&
        other.animations == animations &&
        other.lockScreen == lockScreen &&
        other.power == power &&
        other.notifications == notifications &&
        other.sound == sound &&
        other.osk == osk &&
        other.applicationEnvironment == applicationEnvironment &&
        other.phoneTriggers == phoneTriggers &&
        other.weather == weather &&
        other.plugins == plugins;
  }

  @override
  int get hashCode => Object.hash(
    inputDeck,
    localization,
    appearance,
    layout,
    overlays,
    animations,
    lockScreen,
    power,
    notifications,
    sound,
    osk,
    applicationEnvironment,
    phoneTriggers,
    weather,
    plugins,
  );
}

/// What the user picked in the plugins' settings pages, by option id.
@immutable
class ShellPluginSettings {
  const ShellPluginSettings({this.values = const {}});

  final Map<String, Object> values;

  factory ShellPluginSettings.fromJson(Object? json) {
    if (json is! Map) return const ShellPluginSettings();
    return ShellPluginSettings(
      values: Map<String, Object>.unmodifiable({
        for (final MapEntry(:key, :value) in json.entries)
          if (key is String &&
              (value is bool || value is num || value is String))
            key: value as Object,
      }),
    );
  }

  @override
  bool operator ==(Object other) =>
      other is ShellPluginSettings && mapEquals(other.values, values);

  @override
  int get hashCode => Object.hashAllUnordered(
    values.entries.map((entry) => Object.hash(entry.key, entry.value)),
  );
}

/// Where a phone's shoulder triggers touch, per app id. deniald reads it
/// when a trigger is pressed: each spot is a fraction of the phone's screen
/// in its current orientation, `null` where the trigger touches nothing.
@immutable
class ShellPhoneTriggerSettings {
  const ShellPhoneTriggerSettings({this.apps = const {}});

  final Map<String, ShellTriggerPoints> apps;

  ShellTriggerPoints pointsFor(String appId) =>
      apps[appId] ?? const ShellTriggerPoints();

  ShellPhoneTriggerSettings withPoints(
    String appId,
    ShellTriggerPoints points,
  ) => ShellPhoneTriggerSettings(
    apps: Map<String, ShellTriggerPoints>.unmodifiable({
      ...apps,
      appId: points,
    }),
  );

  /// Every app is written, cleared ones with `null` sides: the document is
  /// merged, so a missing side would keep its old spot.
  Map<String, Object?> toJson() => <String, Object?>{
    for (final entry in apps.entries) entry.key: entry.value.toJson(),
  };

  factory ShellPhoneTriggerSettings.fromJson(Object? json) {
    if (json is! Map) return const ShellPhoneTriggerSettings();
    return ShellPhoneTriggerSettings(
      apps: Map<String, ShellTriggerPoints>.unmodifiable({
        for (final entry in json.entries)
          if (entry.key is String && (entry.key as String).isNotEmpty)
            entry.key as String: ShellTriggerPoints.fromJson(entry.value),
      }),
    );
  }

  @override
  bool operator ==(Object other) =>
      other is ShellPhoneTriggerSettings && mapEquals(other.apps, apps);

  @override
  int get hashCode => Object.hashAllUnordered(
    apps.entries.map((entry) => Object.hash(entry.key, entry.value)),
  );
}

/// The left and right trigger's spots for one app, as screen fractions.
@immutable
class ShellTriggerPoints {
  const ShellTriggerPoints({this.left, this.right});

  final Offset? left;
  final Offset? right;

  bool get isEmpty => left == null && right == null;

  Map<String, Object?> toJson() => <String, Object?>{
    'left': _encode(left),
    'right': _encode(right),
  };

  factory ShellTriggerPoints.fromJson(Object? json) {
    if (json is! Map) return const ShellTriggerPoints();
    return ShellTriggerPoints(
      left: _decode(json['left']),
      right: _decode(json['right']),
    );
  }

  static List<double>? _encode(Offset? point) =>
      point == null ? null : <double>[point.dx, point.dy];

  static Offset? _decode(Object? value) {
    if (value is! List || value.length != 2) return null;
    final [x, y] = value;
    if (x is! num || y is! num) return null;
    if (x < 0 || x > 1 || y < 0 || y > 1) return null;
    return Offset(x.toDouble(), y.toDouble());
  }

  @override
  bool operator ==(Object other) =>
      other is ShellTriggerPoints && other.left == left && other.right == right;

  @override
  int get hashCode => Object.hash(left, right);
}

String _fontFamily(Object? value, String fallback) {
  if (value is! String) {
    return fallback;
  }
  final family = value.trim();
  if (family.length > maximumShellFontFamilyLength ||
      family.runes.any((rune) => rune < 0x20 || rune == 0x7f)) {
    return fallback;
  }
  return family;
}

Map<String, Object> _placementToJson(ShellPopupPlacement placement) {
  return <String, Object>{
    'anchor': placement.anchor.name,
    'width': placement.width,
    'height': placement.height,
    'margin': placement.margin,
    'hoverTriggerEnabled': placement.hoverTriggerEnabled,
  };
}

ShellPopupPlacement _placement(
  Object? value,
  ShellPopupPlacement fallback, {
  required double minWidth,
  required double minHeight,
}) {
  final json = _map(value);
  return ShellPopupPlacement(
    anchor: _enumValue(
      ShellPopupAnchor.values,
      json['anchor'],
      fallback.anchor,
    ),
    width: _number(json['width'], fallback.width, minWidth, 1400),
    height: _number(json['height'], fallback.height, minHeight, 1200),
    margin: _number(json['margin'], fallback.margin, 0, 96),
    hoverTriggerEnabled: json['hoverTriggerEnabled'] is bool
        ? json['hoverTriggerEnabled'] as bool
        : fallback.hoverTriggerEnabled,
  );
}

Map<String, dynamic> _map(Object? value) {
  return value is Map<String, dynamic> ? value : const <String, dynamic>{};
}

List<Object?> _list(Object? value) {
  return value is List ? value.cast<Object?>() : const <Object?>[];
}

T _enumValue<T extends Enum>(List<T> values, Object? value, T fallback) {
  return _nullableEnumValue(values, value) ?? fallback;
}

T? _nullableEnumValue<T extends Enum>(List<T> values, Object? value) {
  if (value is! String) {
    return null;
  }
  for (final candidate in values) {
    if (candidate.name == value) {
      return candidate;
    }
  }
  return null;
}

Color _color(Object? value, Color fallback) {
  if (value is! num) {
    return fallback;
  }
  final argb = value.toInt();
  if (argb < 0 || argb > 0xffffffff) {
    return fallback;
  }
  return Color(argb).withAlpha(0xff);
}

double _number(Object? value, double fallback, double minimum, double maximum) {
  if (value is! num) {
    return fallback;
  }
  final result = value.toDouble();
  if (!result.isFinite) {
    return fallback;
  }
  return result.clamp(minimum, maximum).toDouble();
}

Map<String, double> _shellScales(Object? value) {
  if (value is! Map) {
    return const <String, double>{};
  }
  final scales = <String, double>{};
  for (final entry in value.entries) {
    final name = entry.key;
    final scale = entry.value;
    if (name is String &&
        name.isNotEmpty &&
        scale is num &&
        scale.isFinite &&
        scale >= ShellScale.minimum &&
        scale <= ShellScale.maximum) {
      scales[name] = scale.toDouble();
    }
  }
  return Map<String, double>.unmodifiable(scales);
}

int _integer(Object? value, int fallback, int minimum, int maximum) {
  if (value is! num || !value.isFinite) {
    return fallback;
  }
  return value.round().clamp(minimum, maximum).toInt();
}

String _cursorThemeId(Object? value, String fallback) {
  if (value is! String) {
    return fallback;
  }
  final id = value.trim();
  if (id.isEmpty || id.length > 128 || id.contains('\u0000')) {
    return fallback;
  }
  return id;
}
