import '../../local_apps/local_flutter_application.dart';
import 'desktop_app.dart';

enum HomeGridItemType { clock, app, folder, widget }

/// Home keeps one layout for each orientation, so arranging one never
/// rearranges the other.
enum HomeOrientation { portrait, landscape }

/// The cells of one home page. A slot list only means something together with
/// the columns it was laid out for.
typedef HomeGridSize = ({int columns, int rows});

/// One saved grid slot. A folder lists its applications in [children]. A
/// widget carries its shared [instanceId], [providerId], and [widgetKind].
class HomeLayoutSlot {
  const HomeLayoutSlot({
    required this.id,
    this.colSpan,
    this.rowSpan,
    this.name,
    this.children,
    this.instanceId,
    this.providerId,
    this.widgetKind,
  });

  /// The saved form of [item].
  factory HomeLayoutSlot.of(HomeGridItem item) => switch (item.type) {
    HomeGridItemType.app => HomeLayoutSlot(id: item.id),
    HomeGridItemType.clock => HomeLayoutSlot(
      id: item.id,
      colSpan: item.colSpan,
      rowSpan: item.rowSpan,
    ),
    HomeGridItemType.folder => HomeLayoutSlot(
      id: item.id,
      name: item.folderName,
      children: [for (final app in item.folderApps) app.id],
    ),
    HomeGridItemType.widget => HomeLayoutSlot(
      id: item.id,
      colSpan: item.colSpan,
      rowSpan: item.rowSpan,
      instanceId: item.widgetInstanceId,
      providerId: item.widgetProviderId,
      widgetKind: item.widgetKind,
    ),
  };

  final String id;
  final int? colSpan;
  final int? rowSpan;
  final String? name;
  final List<String>? children;
  final String? instanceId;
  final String? providerId;
  final String? widgetKind;
}

class HomeGridItem {
  const HomeGridItem._({
    required this.type,
    required this.id,
    required this.colSpan,
    required this.rowSpan,
    this.app,
    this.localApp,
    this.folderName,
    this.folderApps = const <HomeGridItem>[],
    this.widgetInstanceId,
    this.widgetProviderId,
    this.widgetKind,
    this.widgetMinColSpan = 1,
    this.widgetMaxColSpan = largestColSpan,
    this.widgetMinRowSpan = 1,
    this.widgetMaxRowSpan = largestRowSpan,
  });

  factory HomeGridItem.clock({
    int colSpan = defaultClockColSpan,
    int rowSpan = defaultClockRowSpan,
  }) {
    return HomeGridItem._(
      type: HomeGridItemType.clock,
      id: clockId,
      colSpan: colSpan.clamp(clockMinColSpan, clockMaxColSpan).toInt(),
      rowSpan: rowSpan.clamp(clockMinRowSpan, clockMaxRowSpan).toInt(),
    );
  }

  factory HomeGridItem.app(DesktopApp desktopApp) {
    return HomeGridItem._(
      type: HomeGridItemType.app,
      id: 'app:${desktopApp.id}',
      colSpan: 1,
      rowSpan: 1,
      app: desktopApp,
    );
  }

  factory HomeGridItem.localApp(LocalFlutterApplication localApp) {
    return HomeGridItem._(
      type: HomeGridItemType.app,
      id: 'local:${localApp.id}',
      colSpan: 1,
      rowSpan: 1,
      localApp: localApp,
    );
  }

  /// A folder of applications. Folders hold apps only, never widgets or
  /// other folders.
  factory HomeGridItem.folder({
    required String id,
    required String name,
    required List<HomeGridItem> apps,
  }) {
    assert(apps.every((item) => item.isApp));
    return HomeGridItem._(
      type: HomeGridItemType.folder,
      id: id,
      colSpan: 1,
      rowSpan: 1,
      folderName: name,
      folderApps: List<HomeGridItem>.unmodifiable(apps),
    );
  }

  factory HomeGridItem.widget({
    required String instanceId,
    required String providerId,
    required String kind,
    int colSpan = 2,
    int rowSpan = 1,
    int minColSpan = 1,
    int maxColSpan = largestColSpan,
    int minRowSpan = 1,
    int maxRowSpan = largestRowSpan,
  }) {
    final safeMinCol = minColSpan.clamp(1, largestColSpan).toInt();
    final safeMaxCol = maxColSpan.clamp(safeMinCol, largestColSpan).toInt();
    final safeMinRow = minRowSpan.clamp(1, largestRowSpan).toInt();
    final safeMaxRow = maxRowSpan.clamp(safeMinRow, largestRowSpan).toInt();
    return HomeGridItem._(
      type: HomeGridItemType.widget,
      id: '$widgetIdPrefix$instanceId',
      colSpan: colSpan.clamp(safeMinCol, safeMaxCol).toInt(),
      rowSpan: rowSpan.clamp(safeMinRow, safeMaxRow).toInt(),
      widgetInstanceId: instanceId,
      widgetProviderId: providerId,
      widgetKind: kind,
      widgetMinColSpan: safeMinCol,
      widgetMaxColSpan: safeMaxCol,
      widgetMinRowSpan: safeMinRow,
      widgetMaxRowSpan: safeMaxRow,
    );
  }

  static const String clockId = 'widget:clock';
  static const String folderIdPrefix = 'folder:';
  static const String widgetIdPrefix = 'extwidget:';

  static const int defaultClockColSpan = 2;
  static const int defaultClockRowSpan = 1;
  static const int clockMinColSpan = 2;
  static const int clockMaxColSpan = 4;
  static const int clockMinRowSpan = 1;
  static const int clockMaxRowSpan = 3;

  /// The largest span of any item. Cell lookups search no further back.
  static const int largestColSpan = 14;
  static const int largestRowSpan = 16;

  final HomeGridItemType type;
  final String id;
  final int colSpan;
  final int rowSpan;
  final DesktopApp? app;
  final LocalFlutterApplication? localApp;
  final String? folderName;
  final List<HomeGridItem> folderApps;
  final String? widgetInstanceId;
  final String? widgetProviderId;
  final String? widgetKind;
  final int widgetMinColSpan;
  final int widgetMaxColSpan;
  final int widgetMinRowSpan;
  final int widgetMaxRowSpan;

  bool get isApp => type == HomeGridItemType.app;
  bool get isFolder => type == HomeGridItemType.folder;
  bool get isWidget => type == HomeGridItemType.widget;
  bool get resizable =>
      type == HomeGridItemType.clock || type == HomeGridItemType.widget;

  /// The applications this item launches: itself, or a folder's contents.
  Iterable<HomeGridItem> get apps => switch (type) {
    HomeGridItemType.app => <HomeGridItem>[this],
    HomeGridItemType.folder => folderApps,
    HomeGridItemType.clock || HomeGridItemType.widget => const <HomeGridItem>[],
  };

  int get minColSpan => switch (type) {
    HomeGridItemType.clock => clockMinColSpan,
    HomeGridItemType.widget => widgetMinColSpan,
    HomeGridItemType.app || HomeGridItemType.folder => 1,
  };
  int get maxColSpan => switch (type) {
    HomeGridItemType.clock => clockMaxColSpan,
    HomeGridItemType.widget => widgetMaxColSpan,
    HomeGridItemType.app || HomeGridItemType.folder => 1,
  };
  int get minRowSpan => switch (type) {
    HomeGridItemType.clock => clockMinRowSpan,
    HomeGridItemType.widget => widgetMinRowSpan,
    HomeGridItemType.app || HomeGridItemType.folder => 1,
  };
  int get maxRowSpan => switch (type) {
    HomeGridItemType.clock => clockMaxRowSpan,
    HomeGridItemType.widget => widgetMaxRowSpan,
    HomeGridItemType.app || HomeGridItemType.folder => 1,
  };

  HomeGridItem resize({required int colSpan, required int rowSpan}) {
    if (!resizable) {
      return this;
    }
    if (type == HomeGridItemType.widget) {
      return HomeGridItem.widget(
        instanceId: widgetInstanceId!,
        providerId: widgetProviderId!,
        kind: widgetKind!,
        colSpan: colSpan,
        rowSpan: rowSpan,
        minColSpan: widgetMinColSpan,
        maxColSpan: widgetMaxColSpan,
        minRowSpan: widgetMinRowSpan,
        maxRowSpan: widgetMaxRowSpan,
      );
    }
    return HomeGridItem.clock(colSpan: colSpan, rowSpan: rowSpan);
  }

  HomeGridItem withWidgetSpanBounds({
    required int minColSpan,
    required int maxColSpan,
    required int minRowSpan,
    required int maxRowSpan,
  }) {
    assert(isWidget);
    return HomeGridItem.widget(
      instanceId: widgetInstanceId!,
      providerId: widgetProviderId!,
      kind: widgetKind!,
      colSpan: colSpan,
      rowSpan: rowSpan,
      minColSpan: minColSpan,
      maxColSpan: maxColSpan,
      minRowSpan: minRowSpan,
      maxRowSpan: maxRowSpan,
    );
  }

  HomeGridItem withFolder({String? name, List<HomeGridItem>? apps}) {
    assert(isFolder);
    return HomeGridItem.folder(
      id: id,
      name: name ?? folderName!,
      apps: apps ?? folderApps,
    );
  }
}
