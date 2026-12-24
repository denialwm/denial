import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:ui';

import 'package:flutter/foundation.dart';
import 'package:flutter/painting.dart' show Alignment;
import 'package:flutter_riverpod/flutter_riverpod.dart';

import '../../launcher/launcher_providers.dart';
import '../../launcher/runtime_paths.dart';
import '../../settings/settings_controller.dart';
import '../../settings/shell_settings.dart';
import '../../state/display_layout.dart';
import '../../state/notifier_lifecycle.dart';
import '../providers/local_wallpaper_provider.dart';
import '../providers/wallhaven_wallpaper_provider.dart';
import '../lock_wallpaper.dart';
import '../wallpaper.dart';
import '../wallpaper_provider.dart';
import '../wallpaper_pagination.dart';
import 'wallpaper_depth.dart';

final localWallpaperSourceProvider = Provider<WallpaperProvider>((ref) {
  final paths = ref.watch(runtimePathsProvider);
  return LocalWallpaperProvider(directory: Directory(paths.wallpaperDirectory));
});

final wallhavenWallpaperSourceProvider = Provider<WallpaperProvider>((ref) {
  final paths = ref.watch(runtimePathsProvider);
  final provider = WallhavenWallpaperProvider(
    downloadDirectory: Directory(paths.wallpaperDirectory),
    apiKey: paths.environment['WALLHAVEN_API_KEY'] ?? '',
  );
  ref.onDispose(provider.dispose);
  return provider;
});

final wallpaperSourcesProvider = Provider<List<WallpaperProvider>>((ref) {
  return <WallpaperProvider>[
    ref.watch(localWallpaperSourceProvider),
    ref.watch(wallhavenWallpaperSourceProvider),
  ];
});

final wallpaperStoreProvider = Provider<WallpaperStore>((ref) {
  return WallpaperStore(ref.watch(runtimePathsProvider));
});

/// A persisted assignment resolved before the production widget tree mounts.
///
/// Tests and embedders which do not preload it retain the asynchronous restore
/// path. The stock shell overrides this so neither its scene nor its accent
/// extractor can observe the default wallpaper before a saved custom one.
final initialWallpaperAssignmentProvider = Provider<WallpaperAssignment?>(
  (ref) => null,
);

final wallpaperControllerProvider =
    NotifierProvider<WallpaperController, WallpaperExperienceState>(
      WallpaperController.new,
    );

/// The picture a phone's picker shows and moves, and its darkness: what the
/// lock screen shows with [WallpaperPlace.lock], else the wallpaper of the
/// picker's target.
final wallpaperPickerPictureProvider =
    Provider<({LockWallpaper picture, double darkness})>((ref) {
      final (assignment, target, place) = ref.watch(
        wallpaperControllerProvider.select(
          (state) => (state.assignment, state.target, state.place),
        ),
      );
      if (place == WallpaperPlace.lock) {
        final settings = ref.watch(
          shellSettingsProvider.select((settings) => settings.lockScreen),
        );
        return (
          picture: lockWallpaper(
            settings,
            assignment,
            ref.watch(
              displayLayoutProvider.select(
                (layout) => layout?.mainOutput?.name,
              ),
            ),
          ),
          darkness: settings.dimAmount,
        );
      }
      final alignment = assignment.alignmentForTarget(target);
      return (
        picture: (
          resource: assignment.forTarget(target),
          own: false,
          alignment: Alignment(alignment.x, alignment.y),
          zoom: assignment.zoomForTarget(target),
        ),
        darkness: assignment.darknessForTarget(target),
      );
    });

enum WallpaperImageServerAvailability {
  unknown,
  checking,
  available,
  unavailable,
}

@immutable
class WallpaperExperienceState {
  const WallpaperExperienceState({
    required this.assignment,
    required this.outgoingAssignment,
    required this.target,
    required this.transitionTarget,
    required this.revealOriginFraction,
    required this.transitionId,
    required this.selectorVisible,
    required this.targetPixelSize,
    required this.candidates,
    required this.query,
    required this.loading,
    required this.downloadingKey,
    required this.downloadProgress,
    required this.error,
    required this.imageServerAvailability,
    this.page = 1,
    this.lastPage,
    this.hasMore = false,
    this.place,
  });

  factory WallpaperExperienceState.initial({WallpaperAssignment? assignment}) {
    return WallpaperExperienceState(
      assignment: assignment ?? WallpaperAssignment.initial(),
      outgoingAssignment: null,
      target: const WallpaperTarget.all(),
      transitionTarget: const WallpaperTarget.all(),
      revealOriginFraction: const Offset(0.5, 0.5),
      transitionId: 0,
      selectorVisible: false,
      targetPixelSize: Size.zero,
      candidates: <WallpaperCandidate>[],
      query: '',
      loading: false,
      downloadingKey: null,
      downloadProgress: 0.0,
      error: null,
      imageServerAvailability: WallpaperImageServerAvailability.unknown,
    );
  }

  final WallpaperAssignment assignment;
  final WallpaperAssignment? outgoingAssignment;
  final WallpaperTarget target;
  final WallpaperTarget transitionTarget;
  final Offset revealOriginFraction;
  final int transitionId;
  final bool selectorVisible;
  final Size targetPixelSize;
  final List<WallpaperCandidate> candidates;
  final String query;
  final int page;
  final int? lastPage;
  final bool hasMore;
  final bool loading;
  final String? downloadingKey;
  final double downloadProgress;
  final String? error;
  final WallpaperImageServerAvailability imageServerAvailability;

  /// Where a phone's picker sets the picture it is given. Null in a picker
  /// that offers no places: it sets the wallpaper, and the lock screen stays
  /// as it is.
  final WallpaperPlace? place;

  WallpaperResource get current => assignment.forTarget(target);

  WallpaperResource? get outgoing {
    return outgoingAssignment?.forTarget(transitionTarget);
  }

  WallpaperExperienceState copyWith({
    WallpaperAssignment? assignment,
    WallpaperAssignment? outgoingAssignment,
    bool clearOutgoing = false,
    WallpaperTarget? target,
    WallpaperTarget? transitionTarget,
    Offset? revealOriginFraction,
    int? transitionId,
    bool? selectorVisible,
    Size? targetPixelSize,
    List<WallpaperCandidate>? candidates,
    String? query,
    int? page,
    int? lastPage,
    bool clearLastPage = false,
    bool? hasMore,
    bool? loading,
    String? downloadingKey,
    bool clearDownloadingKey = false,
    double? downloadProgress,
    String? error,
    bool clearError = false,
    WallpaperImageServerAvailability? imageServerAvailability,
    WallpaperPlace? place,
    bool clearPlace = false,
  }) {
    return WallpaperExperienceState(
      assignment: assignment ?? this.assignment,
      outgoingAssignment: clearOutgoing
          ? null
          : outgoingAssignment ?? this.outgoingAssignment,
      target: target ?? this.target,
      transitionTarget: transitionTarget ?? this.transitionTarget,
      revealOriginFraction: revealOriginFraction ?? this.revealOriginFraction,
      transitionId: transitionId ?? this.transitionId,
      selectorVisible: selectorVisible ?? this.selectorVisible,
      targetPixelSize: targetPixelSize ?? this.targetPixelSize,
      candidates: candidates ?? this.candidates,
      query: query ?? this.query,
      page: page ?? this.page,
      lastPage: clearLastPage ? null : lastPage ?? this.lastPage,
      hasMore: hasMore ?? this.hasMore,
      loading: loading ?? this.loading,
      downloadingKey: clearDownloadingKey
          ? null
          : downloadingKey ?? this.downloadingKey,
      downloadProgress: downloadProgress ?? this.downloadProgress,
      error: clearError ? null : error ?? this.error,
      imageServerAvailability:
          imageServerAvailability ?? this.imageServerAvailability,
      place: clearPlace ? null : place ?? this.place,
    );
  }
}

class WallpaperController extends Notifier<WallpaperExperienceState>
    with NotifierLifecycle<WallpaperExperienceState> {
  @override
  WallpaperExperienceState build() {
    _sources = List<WallpaperProvider>.unmodifiable(
      ref.watch(wallpaperSourcesProvider),
    );
    _store = ref.watch(wallpaperStoreProvider);
    _sourceResults.clear();
    _pagination = WallpaperPagination(_sources.map((source) => source.id));
    _requestedSearch = null;
    _searchTimer?.cancel();
    _searchTimer = null;
    _storeEventTimer?.cancel();
    unawaited(_storeSubscription?.cancel());
    _storeEventTimer = null;
    _storeSubscription = null;
    _searchGeneration = 0;
    _imageServerCheckGeneration = 0;
    _assignmentGeneration = 0;
    _buildGeneration = beginBuildGeneration();
    final initialAssignment = ref.watch(initialWallpaperAssignmentProvider);
    final generation = _buildGeneration;
    ref.onDispose(() {
      _searchTimer?.cancel();
      _searchTimer = null;
      _storeEventTimer?.cancel();
      _storeEventTimer = null;
      unawaited(_storeSubscription?.cancel());
      _storeSubscription = null;
    });
    scheduleMicrotask(() {
      if (isBuildGenerationActive(generation)) {
        if (initialAssignment == null) {
          unawaited(_restore(generation));
        }
        unawaited(_watchStore(generation));
      }
    });
    return WallpaperExperienceState.initial(assignment: initialAssignment);
  }

  static const Duration _searchDebounce = Duration(milliseconds: 360);

  late List<WallpaperProvider> _sources;
  late WallpaperStore _store;
  late WallpaperPagination _pagination;
  ({String text, int page, Size target})? _requestedSearch;
  late int _buildGeneration;
  final Map<String, List<WallpaperCandidate>> _sourceResults =
      <String, List<WallpaperCandidate>>{};
  Timer? _searchTimer;
  Timer? _storeEventTimer;
  StreamSubscription<FileSystemEvent>? _storeSubscription;
  int _searchGeneration = 0;
  int _imageServerCheckGeneration = 0;
  int _assignmentGeneration = 0;

  /// [offerPlaces] is a phone's picker: it sets home, the lock screen or
  /// both, starting with both while the lock screen follows home.
  void openSelector({required Size targetPixelSize, bool offerPlaces = false}) {
    _searchTimer?.cancel();
    state = state.copyWith(
      selectorVisible: true,
      place: !offerPlaces
          ? null
          : _lockPicture.own
          ? WallpaperPlace.home
          : WallpaperPlace.both,
      clearPlace: !offerPlaces,
      target: const WallpaperTarget.all(),
      targetPixelSize: targetPixelSize,
      query: '',
      clearError: true,
    );
    _resetPagination();
    unawaited(_search(''));
    unawaited(_checkImageServers());
  }

  void selectPlace(WallpaperPlace place) {
    if (place != state.place) {
      state = state.copyWith(place: place, clearError: true);
    }
  }

  LockWallpaper get _lockPicture => lockWallpaper(
    ref.read(shellSettingsProvider).lockScreen,
    state.assignment,
    ref.read(displayLayoutProvider)?.mainOutput?.name,
  );

  void _setLockPicture(
    String wallpaper, [
    LockWallpaperPlacement placement = const LockWallpaperPlacement(),
  ]) {
    ref
        .read(shellSettingsProvider.notifier)
        .setLockScreen(wallpaper: wallpaper, wallpaperPlacement: placement);
  }

  /// Before home changes to [next]: gives a lock screen that follows it the
  /// picture it shows now as its own, in the same place, so that a change to
  /// home leaves it alone.
  void _keepLockPicture(WallpaperAssignment next) {
    final picture = _lockPicture;
    if (!picture.own &&
        lockWallpaper(
              ref.read(shellSettingsProvider).lockScreen,
              next,
              ref.read(displayLayoutProvider)?.mainOutput?.name,
            ) !=
            picture) {
      _setLockPicture(
        picture.resource.persistenceValue,
        LockWallpaperPlacement(
          x: picture.alignment.x,
          y: picture.alignment.y,
          zoom: picture.zoom,
        ),
      );
    }
  }

  void _homeChanges(WallpaperPlace? place, WallpaperAssignment next) {
    switch (place) {
      case WallpaperPlace.home:
        _keepLockPicture(next);
      case WallpaperPlace.both:
        _setLockPicture('');
      case WallpaperPlace.lock || null:
    }
  }

  void selectTarget({
    required WallpaperTarget target,
    required Size targetPixelSize,
  }) {
    if (target == state.target && targetPixelSize == state.targetPixelSize) {
      return;
    }
    _searchTimer?.cancel();
    state = state.copyWith(
      target: target,
      targetPixelSize: targetPixelSize,
      clearError: true,
    );
    _resetPagination();
    unawaited(_search(state.query));
  }

  void setSpanAlignment(WallpaperSpanAlignment alignment) {
    if (state.assignment.alignmentForTarget(state.target) == alignment) {
      return;
    }
    previewSpanAlignment(alignment);
    unawaited(_store.write(state.assignment));
  }

  /// Moves the picture of the picker's [WallpaperExperienceState.place]:
  /// home's, and the lock screen's with it while that follows home, or the
  /// lock screen's own.
  void previewSpanAlignment(WallpaperSpanAlignment alignment) {
    if (state.place == WallpaperPlace.lock) {
      final picture = _lockPicture;
      if (picture.alignment == Alignment(alignment.x, alignment.y)) {
        return;
      }
      _setLockPicture(
        picture.resource.persistenceValue,
        LockWallpaperPlacement(
          x: alignment.x,
          y: alignment.y,
          zoom: picture.zoom,
        ),
      );
      return;
    }
    final assignment = state.assignment.withAlignment(state.target, alignment);
    if (assignment == state.assignment) {
      return;
    }
    _homeChanges(state.place, assignment);
    _assignmentGeneration += 1;
    state = state.copyWith(assignment: assignment, clearOutgoing: true);
  }

  void commitSpanAlignment(WallpaperSpanAlignment alignment) {
    previewSpanAlignment(alignment);
    if (state.place == WallpaperPlace.lock) {
      return;
    }
    unawaited(_store.write(state.assignment));
  }

  /// The picker's darkness: the wallpaper's, or on the lock screen its own
  /// (`lockScreen.dimAmount`).
  void setDarkness(double darkness) {
    if (state.place == WallpaperPlace.lock) {
      ref
          .read(shellSettingsProvider.notifier)
          .setLockScreen(dimAmount: darkness);
      return;
    }
    final assignment = state.assignment.withDarkness(state.target, darkness);
    if (assignment == state.assignment) {
      return;
    }
    _assignmentGeneration += 1;
    state = state.copyWith(assignment: assignment, clearOutgoing: true);
  }

  void commitDarkness(double darkness) {
    setDarkness(darkness);
    if (state.place == WallpaperPlace.lock) {
      return;
    }
    unawaited(_store.write(state.assignment));
  }

  void closeSelector() {
    if (!state.selectorVisible) {
      return;
    }
    _searchTimer?.cancel();
    _searchGeneration += 1;
    _requestedSearch = null;
    state = state.copyWith(
      selectorVisible: false,
      loading: false,
      clearError: true,
    );
    ref.read(wallpaperDepthProvider.notifier).pickerClosed();
  }

  void setQuery(String query) {
    if (query == state.query) {
      return;
    }
    state = state.copyWith(query: query, clearError: true);
    // Invalidate in-flight results immediately, not when debounce expires.
    _resetPagination();
    final generation = _buildGeneration;
    _searchTimer = Timer(_searchDebounce, () {
      if (isBuildGenerationActive(generation)) {
        unawaited(_search(query));
      }
    });
  }

  void submitQuery() {
    _searchTimer?.cancel();
    unawaited(_search(state.query));
  }

  void retryOnlineWallpapers() {
    _searchTimer?.cancel();
    unawaited(_search(state.query, force: !state.loading));
    unawaited(_checkImageServers());
  }

  void previousPage() => _selectPage(state.page - 1);

  void nextPage() {
    if (state.hasMore && state.error == null) _selectPage(state.page + 1);
  }

  void _selectPage(int page) {
    if (!state.selectorVisible ||
        state.loading ||
        page < 1 ||
        page == state.page ||
        (state.lastPage != null && page > state.lastPage!)) {
      return;
    }
    _searchTimer?.cancel();
    unawaited(_search(state.query, page: page));
  }

  void _resetPagination() {
    _searchTimer?.cancel();
    _searchTimer = null;
    _searchGeneration += 1;
    _requestedSearch = null;
    _pagination.reset();
    _sourceResults.clear();
    state = state.copyWith(
      page: 1,
      clearLastPage: true,
      hasMore: false,
      loading: true,
      candidates: const <WallpaperCandidate>[],
      clearError: true,
    );
  }

  void reportError(String message) {
    state = state.copyWith(error: message);
  }

  Future<WallpaperResource?> resolveCandidate(
    WallpaperCandidate candidate,
  ) async {
    if (state.downloadingKey != null) {
      return null;
    }
    WallpaperProvider? source;
    for (final candidateSource in _sources) {
      if (candidateSource.id == candidate.providerId) {
        source = candidateSource;
        break;
      }
    }
    if (source == null) {
      state = state.copyWith(error: 'Wallpaper source is unavailable');
      return null;
    }

    final buildGeneration = _buildGeneration;
    state = state.copyWith(
      downloadingKey: candidate.key,
      downloadProgress: candidate.resource == null ? 0.0 : 1.0,
      clearError: true,
    );
    try {
      final resource = await source.materialize(
        candidate,
        onProgress: (progress) {
          if (isBuildGenerationActive(buildGeneration) &&
              state.downloadingKey == candidate.key) {
            state = state.copyWith(downloadProgress: progress);
          }
        },
      );
      if (!isBuildGenerationActive(buildGeneration) ||
          state.downloadingKey != candidate.key) {
        return null;
      }
      _rememberMaterialized(candidate, resource);
      state = state.copyWith(clearDownloadingKey: true, downloadProgress: 0.0);
      return resource;
    } on Object catch (error) {
      if (isBuildGenerationActive(buildGeneration)) {
        state = state.copyWith(
          clearDownloadingKey: true,
          downloadProgress: 0.0,
          error: _friendlyError(error),
        );
      }
      return null;
    }
  }

  /// Sets [resource] in [place]; without one, as the wallpaper alone.
  void commitCandidate(
    WallpaperCandidate candidate,
    WallpaperResource resource, {
    required Offset revealOriginFraction,
    WallpaperTarget? target,
    WallpaperPlace? place,
  }) {
    if (place == WallpaperPlace.lock) {
      _rememberMaterialized(candidate, resource);
      final picture = _lockPicture;
      if (!picture.own || picture.resource != resource) {
        _setLockPicture(resource.persistenceValue);
      }
      return;
    }
    final committedTarget = target ?? state.target;
    final assignment = state.assignment.apply(committedTarget, resource);
    _homeChanges(place, assignment);
    if (assignment == state.assignment) {
      return;
    }
    _rememberMaterialized(candidate, resource);
    final outgoingAssignment = state.assignment;
    _assignmentGeneration += 1;
    state = state.copyWith(
      assignment: assignment,
      outgoingAssignment: outgoingAssignment,
      transitionTarget: committedTarget,
      revealOriginFraction: revealOriginFraction,
      transitionId: state.transitionId + 1,
      clearError: true,
    );
    unawaited(_store.write(assignment));
  }

  void completeTransition(int transitionId) {
    if (transitionId != state.transitionId || state.outgoing == null) {
      return;
    }
    state = state.copyWith(clearOutgoing: true);
  }

  Future<void> _restore(int buildGeneration) async {
    final assignmentGeneration = _assignmentGeneration;
    final restored = await _store.read();
    if (!isBuildGenerationActive(buildGeneration) ||
        assignmentGeneration != _assignmentGeneration ||
        restored == null ||
        restored == state.assignment) {
      return;
    }
    state = state.copyWith(assignment: restored);
  }

  Future<void> _watchStore(int buildGeneration) async {
    try {
      final events = await _store.watch();
      if (!isBuildGenerationActive(buildGeneration)) {
        return;
      }
      _storeSubscription = events.listen((_) {
        if (!isBuildGenerationActive(buildGeneration)) {
          return;
        }
        _storeEventTimer?.cancel();
        _storeEventTimer = Timer(const Duration(milliseconds: 24), () {
          if (isBuildGenerationActive(buildGeneration)) {
            unawaited(_restore(buildGeneration));
          }
        });
      });
    } on FileSystemException {
      // The wallpaper remains usable if this filesystem cannot be watched.
    }
  }

  Future<void> _search(
    String rawQuery, {
    int? page,
    bool force = false,
    bool allowPageCorrection = true,
  }) async {
    final requestedPage = page ?? state.page;
    final request = (
      text: rawQuery.trim(),
      page: requestedPage,
      target: state.targetPixelSize,
    );
    if (!force && request == _requestedSearch) return;
    _searchTimer?.cancel();
    _searchTimer = null;
    _requestedSearch = request;
    final buildGeneration = _buildGeneration;
    final searchGeneration = ++_searchGeneration;
    _sourceResults.clear();
    state = state.copyWith(
      page: requestedPage,
      loading: true,
      hasMore: false,
      candidates: const <WallpaperCandidate>[],
      clearError: true,
    );
    if (_sources.isEmpty) {
      state = state.copyWith(
        loading: false,
        error: 'No wallpaper sources are available',
      );
      return;
    }

    final sources = _sources
        .where((source) => _pagination.shouldRequest(source.id, requestedPage))
        .toList(growable: false);
    var pending = sources.length;
    final errors = <Object>[];
    final query = WallpaperQuery(
      text: request.text,
      page: requestedPage,
      limit: 24,
      targetPixelSize: request.target,
    );
    void publish() {
      if (!isBuildGenerationActive(buildGeneration) ||
          searchGeneration != _searchGeneration) {
        return;
      }
      final combined = <WallpaperCandidate>[
        for (final orderedSource in _sources)
          ...?_sourceResults[orderedSource.id],
      ];
      final lastPage = _pagination.lastPage;
      // A library/listing can shrink between requests. Correct once only,
      // after every source has completed; never fetch all intervening pages.
      if (pending == 0 &&
          errors.isEmpty &&
          lastPage != null &&
          requestedPage > lastPage) {
        if (allowPageCorrection) {
          unawaited(
            _search(
              rawQuery,
              page: lastPage,
              force: true,
              allowPageCorrection: false,
            ),
          );
        } else {
          // If the listing shrinks again, stop automatic requests. Retry is
          // explicit and targets the newly valid page, never "page 5 of 1".
          state = state.copyWith(
            page: lastPage,
            lastPage: lastPage,
            loading: false,
            hasMore: false,
            candidates: const <WallpaperCandidate>[],
            error: 'The wallpaper listing changed; please retry',
          );
        }
        return;
      }
      state = state.copyWith(
        candidates: List<WallpaperCandidate>.unmodifiable(combined),
        loading: pending > 0,
        lastPage: lastPage,
        clearLastPage: lastPage == null,
        hasMore: pending == 0 && _pagination.hasMore(requestedPage),
        // A failed online page must stay retryable even when local items load.
        error: pending == 0 && errors.isNotEmpty
            ? _friendlyError(errors.last)
            : null,
        clearError: !(pending == 0 && errors.isNotEmpty),
      );
    }

    if (sources.isEmpty) publish();
    for (final source in sources) {
      unawaited(() async {
        try {
          final result = await source.search(query);
          if (!isBuildGenerationActive(buildGeneration) ||
              searchGeneration != _searchGeneration) {
            return;
          }
          if (result.page != requestedPage) {
            throw const FormatException('Unexpected wallpaper page');
          }
          _sourceResults[source.id] = result.items;
          _pagination.record(
            source.id,
            WallpaperPageInfo(
              page: result.page,
              hasMore: result.hasMore,
              lastPage: result.lastPage,
            ),
          );
        } on Object catch (error) {
          errors.add(error);
        } finally {
          if (isBuildGenerationActive(buildGeneration) &&
              searchGeneration == _searchGeneration) {
            pending -= 1;
            publish();
          }
        }
      }());
    }
  }

  Future<void> _checkImageServers() async {
    final sources = _sources.whereType<WallpaperImageServerProvider>().toList(
      growable: false,
    );
    if (sources.isEmpty) {
      state = state.copyWith(
        imageServerAvailability: WallpaperImageServerAvailability.unknown,
      );
      return;
    }
    final buildGeneration = _buildGeneration;
    final checkGeneration = ++_imageServerCheckGeneration;
    if (state.imageServerAvailability !=
        WallpaperImageServerAvailability.unavailable) {
      state = state.copyWith(
        imageServerAvailability: WallpaperImageServerAvailability.checking,
      );
    }
    final results = await Future.wait(
      sources.map((source) async {
        try {
          await source.checkImageServerAvailability();
          return true;
        } on Object {
          return false;
        }
      }),
    );
    if (!isBuildGenerationActive(buildGeneration) ||
        checkGeneration != _imageServerCheckGeneration) {
      return;
    }
    state = state.copyWith(
      imageServerAvailability: results.any((available) => available)
          ? WallpaperImageServerAvailability.available
          : WallpaperImageServerAvailability.unavailable,
    );
  }

  void _rememberMaterialized(
    WallpaperCandidate candidate,
    WallpaperResource resource,
  ) {
    final updated = state.candidates
        .map(
          (item) => item.key == candidate.key
              ? item.copyWith(resource: resource)
              : item,
        )
        .toList(growable: false);
    final sourceItems = _sourceResults[candidate.providerId];
    if (sourceItems != null) {
      _sourceResults[candidate.providerId] = sourceItems
          .map(
            (item) => item.key == candidate.key
                ? item.copyWith(resource: resource)
                : item,
          )
          .toList(growable: false);
    }
    state = state.copyWith(candidates: updated);
  }

  String _friendlyError(Object error) {
    if (error is SocketException) {
      return 'Wallhaven is unreachable';
    }
    if (error is TimeoutException) {
      return 'The wallpaper request timed out';
    }
    if (error is HttpException || error is FormatException) {
      return error.toString().replaceFirst(RegExp('^[^:]+: '), '');
    }
    return 'Could not load this wallpaper';
  }
}

class WallpaperStore {
  WallpaperStore(this._paths);

  final RuntimePaths _paths;
  Future<void> _writeQueue = Future<void>.value();

  Future<WallpaperAssignment?> read() async {
    try {
      final file = await _paths.wallpaperStateFile();
      if (!await file.exists()) {
        return null;
      }
      final value = (await file.readAsString()).trim();
      if (value.isEmpty) {
        return null;
      }
      if (!value.startsWith('{')) {
        final legacy = WallpaperResource.fromPersistenceValue(value);
        return await _validResource(legacy)
            ? WallpaperAssignment(all: legacy!)
            : null;
      }
      final decoded = jsonDecode(value);
      if (decoded is! Map<String, dynamic>) {
        return null;
      }
      final parsedAll = WallpaperResource.fromPersistenceValue(
        decoded['all'] is String ? decoded['all'] as String : '',
      );
      final all = await _validResource(parsedAll)
          ? parsedAll!
          : WallpaperResource.defaultWallpaper;
      final legacyAlignment = WallpaperSpanAlignment(
        horizontal: _horizontalAlignment(decoded['horizontalAlignment']),
        vertical: _verticalAlignment(decoded['verticalAlignment']),
      );
      final alignment = WallpaperSpanAlignment.precise(
        x: _alignmentPosition(decoded['alignmentX']) ?? legacyAlignment.x,
        y: _alignmentPosition(decoded['alignmentY']) ?? legacyAlignment.y,
      );
      final allDarkness = _darkness(decoded['darkness']) ?? 0.0;
      final overrides = <String, WallpaperResource>{};
      final rawOverrides = decoded['outputs'];
      if (rawOverrides is Map) {
        for (final entry in rawOverrides.entries) {
          final name = entry.key;
          final value = entry.value;
          if (name is! String || name.isEmpty || value is! String) {
            continue;
          }
          final resource = WallpaperResource.fromPersistenceValue(value);
          if (await _validResource(resource) && resource != all) {
            overrides[name] = resource!;
          }
        }
      }
      final darknessOverrides = <String, double>{};
      final rawDarknessOverrides = decoded['outputDarkness'];
      if (rawDarknessOverrides is Map) {
        for (final entry in rawDarknessOverrides.entries) {
          final name = entry.key;
          final darkness = _darkness(entry.value);
          if (name is! String ||
              name.isEmpty ||
              darkness == null ||
              darkness == allDarkness) {
            continue;
          }
          darknessOverrides[name] = darkness;
        }
      }
      final alignmentOverrides = <String, WallpaperSpanAlignment>{};
      final rawAlignmentOverrides = decoded['outputAlignments'];
      if (rawAlignmentOverrides is Map) {
        for (final entry in rawAlignmentOverrides.entries) {
          final name = entry.key;
          final value = entry.value;
          if (name is! String || name.isEmpty || value is! Map) {
            continue;
          }
          final x = _alignmentPosition(value['x']);
          final y = _alignmentPosition(value['y']);
          if (x == null || y == null) {
            continue;
          }
          alignmentOverrides[name] = WallpaperSpanAlignment.precise(x: x, y: y);
        }
      }
      final zoomOverrides = <String, double>{};
      final rawZoomOverrides = decoded['outputZooms'];
      if (rawZoomOverrides is Map) {
        for (final entry in rawZoomOverrides.entries) {
          final name = entry.key;
          final zoom = _zoom(entry.value);
          if (name is String && name.isNotEmpty && zoom != null) {
            zoomOverrides[name] = zoom;
          }
        }
      }
      return WallpaperAssignment(
        all: all,
        spanAlignment: alignment,
        zoom: _zoom(decoded['zoom']) ?? 1.0,
        allDarkness: allDarkness,
        outputOverrides: overrides,
        outputAlignmentOverrides: alignmentOverrides,
        outputDarknessOverrides: darknessOverrides,
        outputZoomOverrides: zoomOverrides,
      );
    } on FileSystemException catch (_) {
      return null;
    } on FormatException catch (_) {
      return null;
    }
  }

  Future<Stream<FileSystemEvent>> watch() async {
    final file = await _paths.wallpaperStateFile();
    final watchedPath = file.absolute.path;
    final temporaryPath = '$watchedPath.tmp';
    return file.parent
        .watch(
          events:
              FileSystemEvent.create |
              FileSystemEvent.modify |
              FileSystemEvent.move,
        )
        .where((event) {
          final eventPath = File(event.path).absolute.path;
          if (eventPath == watchedPath || eventPath == temporaryPath) {
            return true;
          }
          return event is FileSystemMoveEvent &&
              event.destination != null &&
              File(event.destination!).absolute.path == watchedPath;
        });
  }

  Future<void> write(WallpaperAssignment assignment) async {
    final write = _writeQueue.then((_) => _write(assignment));
    _writeQueue = write;
    await write;
  }

  Future<void> _write(WallpaperAssignment assignment) async {
    try {
      final file = await _paths.wallpaperStateFile();
      final temporary = File('${file.path}.tmp');
      final payload = jsonEncode(<String, Object>{
        'version': 5,
        'all': assignment.all.persistenceValue,
        'horizontalAlignment': assignment.spanAlignment.horizontal.name,
        'verticalAlignment': assignment.spanAlignment.vertical.name,
        'alignmentX': assignment.spanAlignment.x,
        'alignmentY': assignment.spanAlignment.y,
        'zoom': assignment.zoom,
        'darkness': assignment.allDarkness,
        'outputs': <String, String>{
          for (final entry in assignment.outputOverrides.entries)
            entry.key: entry.value.persistenceValue,
        },
        'outputAlignments': <String, Map<String, double>>{
          for (final entry in assignment.outputAlignmentOverrides.entries)
            entry.key: <String, double>{'x': entry.value.x, 'y': entry.value.y},
        },
        'outputDarkness': assignment.outputDarknessOverrides,
        'outputZooms': assignment.outputZoomOverrides,
      });
      await temporary.writeAsString('$payload\n', flush: true);
      await temporary.rename(file.path);
    } on FileSystemException {
      // Persistence is best-effort; the committed wallpaper remains visible.
    }
  }

  Future<bool> _validResource(WallpaperResource? resource) async {
    if (resource == null) {
      return false;
    }
    if (resource.kind == WallpaperResourceKind.asset) {
      return true;
    }
    return File(resource.path).exists();
  }

  WallpaperHorizontalAlignment _horizontalAlignment(Object? value) {
    for (final alignment in WallpaperHorizontalAlignment.values) {
      if (alignment.name == value) {
        return alignment;
      }
    }
    return WallpaperHorizontalAlignment.center;
  }

  WallpaperVerticalAlignment _verticalAlignment(Object? value) {
    for (final alignment in WallpaperVerticalAlignment.values) {
      if (alignment.name == value) {
        return alignment;
      }
    }
    return WallpaperVerticalAlignment.center;
  }

  double? _darkness(Object? value) {
    if (value is! num) {
      return null;
    }
    final darkness = value.toDouble();
    if (!darkness.isFinite) {
      return null;
    }
    return darkness.clamp(0.0, 1.0).toDouble();
  }

  double? _zoom(Object? value) {
    if (value is! num) {
      return null;
    }
    final zoom = value.toDouble();
    if (!zoom.isFinite) {
      return null;
    }
    return zoom.clamp(1.0, WallpaperAssignment.maxZoom).toDouble();
  }

  double? _alignmentPosition(Object? value) {
    if (value is! num) {
      return null;
    }
    final position = value.toDouble();
    if (!position.isFinite) {
      return null;
    }
    return position.clamp(-1.0, 1.0).toDouble();
  }
}
