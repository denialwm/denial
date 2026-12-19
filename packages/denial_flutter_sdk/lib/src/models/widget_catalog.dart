import 'package:meta/meta.dart';

/// Structured on-demand launch target from system `$XDG_DATA_DIRS`
/// `provider.json`. Raw command lines are never accepted.
@immutable
class DenialWidgetLaunchSpec {
  const DenialWidgetLaunchSpec.dbus(String this.dbusName)
    : systemdUserUnit = null;

  const DenialWidgetLaunchSpec.systemdUserUnit(String this.systemdUserUnit)
    : dbusName = null;

  final String? dbusName;
  final String? systemdUserUnit;

  @override
  bool operator ==(Object other) =>
      other is DenialWidgetLaunchSpec &&
      other.dbusName == dbusName &&
      other.systemdUserUnit == systemdUserUnit;

  @override
  int get hashCode => Object.hash(dbusName, systemdUserUnit);
}

@immutable
class WidgetCatalogEntry {
  const WidgetCatalogEntry({
    required this.providerId,
    required this.kind,
    required this.appId,
    required this.appName,
    required this.label,
    required this.description,
    required this.defaultWidth,
    required this.defaultHeight,
    required this.minWidth,
    required this.minHeight,
    required this.maxWidth,
    required this.maxHeight,
    required this.targetCols,
    required this.targetRows,
    required this.resizeAxes,
    required this.needsSetup,
    required this.reconfigurable,
    required this.previewKey,
    this.inPicker = true,
    this.iconPath,
    this.iconName,
  });

  static const int resizeHorizontal = 1 << 0;
  static const int resizeVertical = 1 << 1;

  final String providerId;
  final String kind;
  final String appId;
  final String appName;
  final String label;
  final String description;
  final String? iconPath;
  final String? iconName;
  final bool inPicker;
  final int defaultWidth;
  final int defaultHeight;
  final int minWidth;
  final int minHeight;
  final int maxWidth;
  final int maxHeight;
  final int targetCols;
  final int targetRows;
  final int resizeAxes;
  final bool needsSetup;
  final bool reconfigurable;
  final String previewKey;

  bool get resizableHorizontal => (resizeAxes & resizeHorizontal) != 0;
  bool get resizableVertical => (resizeAxes & resizeVertical) != 0;
  bool get resizable => resizableHorizontal || resizableVertical;

  String get catalogKey => '$providerId/$kind';

  @override
  bool operator ==(Object other) =>
      other is WidgetCatalogEntry &&
      other.providerId == providerId &&
      other.kind == kind &&
      other.appId == appId &&
      other.appName == appName &&
      other.label == label &&
      other.description == description &&
      other.iconPath == iconPath &&
      other.iconName == iconName &&
      other.inPicker == inPicker &&
      other.defaultWidth == defaultWidth &&
      other.defaultHeight == defaultHeight &&
      other.minWidth == minWidth &&
      other.minHeight == minHeight &&
      other.maxWidth == maxWidth &&
      other.maxHeight == maxHeight &&
      other.targetCols == targetCols &&
      other.targetRows == targetRows &&
      other.resizeAxes == resizeAxes &&
      other.needsSetup == needsSetup &&
      other.reconfigurable == reconfigurable &&
      other.previewKey == previewKey;

  @override
  int get hashCode => Object.hashAll(<Object?>[
    providerId,
    kind,
    appId,
    appName,
    label,
    description,
    iconPath,
    iconName,
    inPicker,
    defaultWidth,
    defaultHeight,
    minWidth,
    minHeight,
    maxWidth,
    maxHeight,
    targetCols,
    targetRows,
    resizeAxes,
    needsSetup,
    reconfigurable,
    previewKey,
  ]);
}

@immutable
class WidgetProviderDescriptor {
  const WidgetProviderDescriptor({
    required this.providerId,
    required this.generation,
    required this.widgets,
    this.launch,
  });

  final String providerId;
  final int generation;
  final DenialWidgetLaunchSpec? launch;
  final List<WidgetCatalogEntry> widgets;

  @override
  bool operator ==(Object other) {
    if (identical(this, other)) return true;
    if (other is! WidgetProviderDescriptor ||
        other.providerId != providerId ||
        other.generation != generation ||
        other.launch != launch ||
        other.widgets.length != widgets.length) {
      return false;
    }
    for (var i = 0; i < widgets.length; i += 1) {
      if (other.widgets[i] != widgets[i]) return false;
    }
    return true;
  }

  @override
  int get hashCode =>
      Object.hash(providerId, generation, launch, Object.hashAll(widgets));
}
