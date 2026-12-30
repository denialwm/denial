import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';

import 'package:denial_flutter_sdk/applications.dart';

import 'home_drag_controller.dart';
import 'home_grid_geometry.dart';
import 'home_resize_controller.dart';
import 'home_undo.dart';

/// What home's tiles ask of the surface, and the state they present.
abstract interface class HomeInteractions {
  HomeDragController get drag;
  HomeResizeController get resize;
  HomeFolderController get folders;
  HomeUndoController get undo;

  /// Where [box] is on the screen when home is in its place, whatever moves
  /// home now.
  Offset restingPlace(RenderBox box);

  /// The items window transitions draw in home's place.
  ValueListenable<Set<String>> get hiddenItems;

  /// Opens [app] from its icon at [iconRect], in global coordinates.
  void launch(HomeGridItem app, Rect iconRect);

  void openFolder(HomeGridItem folder, Rect iconRect);

  /// Opens the clock app out of [from], in global coordinates.
  void openClock(Rect from);

  /// Runs [action], one of [app]'s own shortcuts, from its held icon.
  void launchAction(HomeGridItem app, DesktopAppAction action);

  /// Closes the held app's menu and puts the app back. [pointer] pressed
  /// outside the menu, and does nothing else.
  void dismissAppMenu(int pointer);

  /// Whether a swipe up opens the drawer: only then can an app leave home.
  bool get drawerEnabled;

  /// Opens Settings on the held [app], where it can be uninstalled; the app
  /// goes back to its place.
  void openAppInfo(HomeGridItem app);

  /// Takes the held [app] off home; the drawer keeps it.
  void removeFromHome(HomeGridItem app);

  /// Puts the app that just left home back where it was, while Undo is
  /// offered.
  void undoRemoval();

  /// Moves the held [app] out of its folder, onto the page.
  void removeFromFolder(HomeGridItem app);

  /// A long press on [item], anchored at [index] (or held in the folder
  /// at [index]), whose tile is at [tileRect] in global coordinates.
  void hold(
    HomeGridItem item,
    int index,
    Rect tileRect,
    Offset pointer, {
    bool inFolder = false,
  });

  /// Explicitly removes a grid widget or a clock from home.
  void removeWidget(HomeGridItem item);

  /// Requests reconfiguration of a grid widget.
  void reconfigureWidget(HomeGridItem item);
}

/// Provides [HomeInteractions] to the tiles below.
class HomeInteractionScope extends InheritedWidget {
  const HomeInteractionScope({
    super.key,
    required this.interactions,
    required super.child,
  });

  final HomeInteractions interactions;

  static HomeInteractions of(BuildContext context) => context
      .dependOnInheritedWidgetOfExactType<HomeInteractionScope>()!
      .interactions;

  @override
  bool updateShouldNotify(HomeInteractionScope oldWidget) =>
      interactions != oldWidget.interactions;
}

/// What the gesture controllers need from the surface.
abstract interface class HomeGridHost {
  /// The grid as last loaded, null while loading.
  HomeGridState? get grid;
  HomeGridController get gridController;

  /// The pager's layout, null before its first.
  HomeGridGeometry? get geometry;

  /// The size icons draw at.
  double get iconSize;

  Offset globalToGrid(Offset global);
  Rect gridToGlobal(Rect rect);

  /// Moves to the next page in [direction], when there is one.
  void turnPage(int direction);

  /// The name a new folder of [apps] starts with.
  String folderNameFor(List<HomeGridItem> apps);

  /// Takes the app with item id [id] off home, and offers Undo.
  void takeOffHome(String id);

  /// Called once when a widget resize handle is released.
  void onWidgetResizeCommitted(HomeGridItem item);

  HomeFolderController get folders;
}

/// The open folder.
@immutable
class HomeOpenFolder {
  const HomeOpenFolder({required this.id, required this.origin});

  final String id;

  /// The folder's icon on the grid, in global coordinates: the panel grows
  /// out of it and shrinks back into it.
  final Rect origin;
}

/// Where the open folder's panel draws its apps, in global coordinates.
abstract interface class HomeFolderLayout {
  Rect get bounds;

  /// The position under [global], clamped to the folder's apps.
  int positionAt(Offset global);
  Rect tileRect(int position);
}

class HomeFolderController {
  final open = ValueNotifier<HomeOpenFolder?>(null);

  /// The panel's layout while it is shown.
  HomeFolderLayout? layout;

  void show(String id, Rect origin) =>
      open.value = HomeOpenFolder(id: id, origin: origin);

  void close() => open.value = null;

  void dispose() => open.dispose();
}
