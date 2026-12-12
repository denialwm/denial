import 'package:denial_flutter_sdk/settings.dart';
import 'package:flutter/foundation.dart' show immutable;
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'mobile_quick_tile_layout.dart';

/// Persisted quick-tile layout from `settings.json`, or null before the user
/// customizes the tiles.
final mobileQuickTileSavedLayoutProvider = Provider<MobileQuickTileLayout?>(
  (ref) => ref.watch(
    shellSettingsProvider.select(
      (settings) => MobileQuickTileLayout.decode(
        settings.plugins.values[MobileQuickTileLayout.settingsOptionId],
      ),
    ),
  ),
);

@immutable
class MobileQuickTileEditState {
  const MobileQuickTileEditState({
    this.editing = false,
    this.visible = const <String>[],
    this.hidden = const <String>[],
  });

  final bool editing;
  final List<String> visible;
  final List<String> hidden;
}

/// Active quick-tile editing session for the mobile shade.
final mobileQuickTileEditProvider =
    NotifierProvider<MobileQuickTileEditController, MobileQuickTileEditState>(
      MobileQuickTileEditController.new,
    );

class MobileQuickTileEditController extends Notifier<MobileQuickTileEditState> {
  @override
  MobileQuickTileEditState build() => const MobileQuickTileEditState();

  void begin(MobileQuickTileLayout layout) {
    state = MobileQuickTileEditState(
      editing: true,
      visible: List<String>.unmodifiable(layout.visible),
      hidden: List<String>.unmodifiable(layout.hidden),
    );
  }

  /// Moves [id] into the visible or hidden list at [toIndex].
  ///
  /// [availableIds] ensures any tile that appeared while editing is present in
  /// the draft before moving.
  void move(
    String id, {
    required bool toVisible,
    required int toIndex,
    required List<String> availableIds,
  }) {
    if (!state.editing) return;
    final resolved = MobileQuickTileLayout.resolve(
      saved: MobileQuickTileLayout(
        visible: state.visible,
        hidden: state.hidden,
      ),
      availableIds: availableIds,
      defaultHiddenIds: MobileQuickTileIds.defaultHidden,
    );
    final visible = List<String>.of(resolved.visible);
    final hidden = List<String>.of(resolved.hidden);
    final wasVisible = visible.indexOf(id);
    final wasHidden = hidden.indexOf(id);
    if (wasVisible < 0 && wasHidden < 0) return;

    if (wasVisible >= 0) {
      visible.removeAt(wasVisible);
    } else {
      hidden.removeAt(wasHidden);
    }
    final target = toVisible ? visible : hidden;
    final clampedIndex = toIndex.clamp(0, target.length);
    target.insert(clampedIndex, id);

    if (toVisible && wasVisible == clampedIndex && wasHidden < 0) return;
    if (!toVisible && wasHidden == clampedIndex && wasVisible < 0) return;

    state = MobileQuickTileEditState(
      editing: true,
      visible: List<String>.unmodifiable(visible),
      hidden: List<String>.unmodifiable(hidden),
    );
  }

  /// Persists the current draft to `settings.json` via `shellSettingsProvider`
  /// and leaves edit mode.
  void save({
    required List<String> availableIds,
    required Set<String> registeredIds,
  }) {
    if (!state.editing) return;
    final resolvedDraft = MobileQuickTileLayout.resolve(
      saved: MobileQuickTileLayout(
        visible: state.visible,
        hidden: state.hidden,
      ),
      availableIds: availableIds,
      defaultHiddenIds: MobileQuickTileIds.defaultHidden,
    );
    final saved = ref.read(mobileQuickTileSavedLayoutProvider);
    final merged = MobileQuickTileLayout.mergeForSave(
      saved: saved,
      draftVisible: resolvedDraft.visible,
      draftHidden: resolvedDraft.hidden,
      registeredIds: registeredIds,
    );
    ref
        .read(shellSettingsProvider.notifier)
        .setPluginOption(
          MobileQuickTileLayout.settingsOptionId,
          merged.encode(),
        );
    state = const MobileQuickTileEditState();
  }

  void cancel() {
    if (!state.editing) return;
    state = const MobileQuickTileEditState();
  }
}
