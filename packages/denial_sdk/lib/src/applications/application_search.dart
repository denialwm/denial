/// The [applications] a search for [query] finds, best answers first: those
/// whose name starts with it, then those with a word of the name that does,
/// then those with it anywhere in the name, then in [metadataOf], such as the
/// ID, categories and keywords, and last in [descriptionOf].
///
/// Equal answers keep the order of [applications], and an empty query finds
/// them all. The metadata and the description are already in lowercase.
List<T> searchApplications<T>(
  Iterable<T> applications,
  String query, {
  required String Function(T application) nameOf,
  required String Function(T application) metadataOf,
  required String Function(T application) descriptionOf,
}) {
  final wanted = query.trim().toLowerCase();
  if (wanted.isEmpty) return applications.toList(growable: false);
  final ranks = List.generate(5, (_) => <T>[]);
  for (final application in applications) {
    final name = nameOf(application).toLowerCase();
    final rank = name.startsWith(wanted)
        ? 0
        : name.contains(' $wanted')
        ? 1
        : name.contains(wanted)
        ? 2
        : metadataOf(application).contains(wanted)
        ? 3
        : descriptionOf(application).contains(wanted)
        ? 4
        : null;
    if (rank != null) ranks[rank].add(application);
  }
  return [for (final rank in ranks) ...rank];
}
