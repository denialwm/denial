import 'package:flutter/widgets.dart';

/// Pure grapheme-safe truncation helper used by [TrimmedEllipsisText].
///
/// Returns [data] unchanged when [fits] accepts it. Otherwise finds the longest
/// grapheme-cluster prefix whose right-trimmed text plus [ellipsis] satisfies
/// [fits], eliminating the trailing space SkParagraph leaves before an ellipsis
/// at word boundaries. Returns `null` when even [ellipsis] alone does not fit.
String? trimEllipsisText(
  String data,
  bool Function(String candidate) fits, {
  String ellipsis = '…',
}) {
  if (data.isEmpty || fits(data)) {
    return data;
  }
  if (!fits(ellipsis)) {
    return null;
  }
  final clusterEnds = _clusterEndOffsets(data);
  var low = 0;
  var high = clusterEnds.length - 2;
  String format(int clusterCount) {
    final prefix = data.substring(0, clusterEnds[clusterCount]).trimRight();
    return prefix.isEmpty ? ellipsis : '$prefix$ellipsis';
  }

  while (low < high) {
    final mid = (low + high + 1) >> 1;
    if (fits(format(mid))) {
      low = mid;
    } else {
      high = mid - 1;
    }
  }
  return format(low);
}

List<int> _clusterEndOffsets(String data) {
  final ends = <int>[0];
  var offset = 0;
  for (final cluster in data.characters) {
    offset += cluster.length;
    ends.add(offset);
  }
  return ends;
}

/// A styled segment for [TrimmedEllipsisText.spans].
final class TrimmedEllipsisSpan {
  const TrimmedEllipsisSpan(this.text, {this.style});

  final String text;
  final TextStyle? style;
}

/// Like [Text] with [TextOverflow.ellipsis], but strips trailing whitespace
/// before the ellipsis so truncated lines read `"word…"` instead of `"word …"`.
class TrimmedEllipsisText extends StatelessWidget {
  const TrimmedEllipsisText(
    String data, {
    super.key,
    this.style,
    this.maxLines,
    this.textAlign,
    this.textDirection,
    this.semanticsLabel,
    this.ellipsis = '…',
  }) : _data = data,
       _spans = null;

  const TrimmedEllipsisText.spans(
    List<TrimmedEllipsisSpan> spans, {
    super.key,
    this.style,
    this.maxLines,
    this.textAlign,
    this.textDirection,
    this.semanticsLabel,
    this.ellipsis = '…',
  }) : _data = null,
       _spans = spans;

  final String? _data;
  final List<TrimmedEllipsisSpan>? _spans;
  final TextStyle? style;
  final int? maxLines;
  final TextAlign? textAlign;
  final TextDirection? textDirection;
  final String? semanticsLabel;
  final String ellipsis;

  String get _plainText =>
      _data ?? [for (final span in _spans!) span.text].join();

  TextSpan _buildFullSpan(TextStyle? baseStyle) {
    if (_data != null) {
      return TextSpan(text: _data, style: baseStyle);
    }
    return TextSpan(
      style: baseStyle,
      children: [
        for (final span in _spans!)
          TextSpan(text: span.text, style: span.style),
      ],
    );
  }

  TextSpan _buildTruncatedSpan(int codeUnitLimit, TextStyle? baseStyle) {
    if (_data != null) {
      final prefix = _data.substring(0, codeUnitLimit).trimRight();
      return TextSpan(
        text: prefix.isEmpty ? ellipsis : '$prefix$ellipsis',
        style: baseStyle,
      );
    }
    final kept = <({String text, TextStyle? style})>[];
    var remaining = codeUnitLimit;
    for (final span in _spans!) {
      if (remaining <= 0) {
        break;
      }
      final take = span.text.length < remaining ? span.text.length : remaining;
      kept.add((text: span.text.substring(0, take), style: span.style));
      remaining -= take;
    }
    // Trim trailing whitespace across span boundaries before appending ellipsis.
    while (kept.isNotEmpty) {
      final last = kept.removeLast();
      final trimmed = last.text.trimRight();
      if (trimmed.isNotEmpty) {
        kept.add((text: trimmed, style: last.style));
        break;
      }
    }
    if (kept.isEmpty) {
      return TextSpan(text: ellipsis, style: baseStyle);
    }
    return TextSpan(
      style: baseStyle,
      children: [
        for (var i = 0; i < kept.length; i += 1)
          TextSpan(
            text: i == kept.length - 1
                ? '${kept[i].text}$ellipsis'
                : kept[i].text,
            style: kept[i].style,
          ),
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    final limit = maxLines;
    final plain = _plainText;
    if (limit == null || plain.isEmpty) {
      return Text.rich(
        _buildFullSpan(style),
        maxLines: limit,
        textAlign: textAlign,
        textDirection: textDirection,
        semanticsLabel: semanticsLabel,
      );
    }
    return LayoutBuilder(
      builder: (context, constraints) {
        if (!constraints.hasBoundedWidth || constraints.maxWidth <= 0) {
          return Text.rich(
            _buildFullSpan(style),
            maxLines: limit,
            overflow: TextOverflow.ellipsis,
            textAlign: textAlign,
            textDirection: textDirection,
            semanticsLabel: semanticsLabel,
          );
        }
        final defaultStyle = DefaultTextStyle.of(context);
        final effectiveStyle = defaultStyle.style.merge(style);
        final direction = textDirection ?? Directionality.of(context);
        final align = textAlign ?? defaultStyle.textAlign ?? TextAlign.start;
        final textScaler = MediaQuery.textScalerOf(context);
        final locale = Localizations.maybeLocaleOf(context);

        final painter = TextPainter(
          textDirection: direction,
          textAlign: align,
          maxLines: limit,
          textScaler: textScaler,
          locale: locale,
        );
        try {
          bool spanFits(TextSpan span) {
            painter.text = span;
            painter.layout(maxWidth: constraints.maxWidth);
            return !painter.didExceedMaxLines &&
                painter.width <= constraints.maxWidth + 0.01;
          }

          if (spanFits(_buildFullSpan(effectiveStyle))) {
            return Text.rich(
              _buildFullSpan(style),
              maxLines: limit,
              textAlign: textAlign,
              textDirection: textDirection,
              semanticsLabel: semanticsLabel,
            );
          }

          if (!spanFits(TextSpan(text: ellipsis, style: effectiveStyle))) {
            return Text.rich(
              _buildFullSpan(style),
              maxLines: limit,
              overflow: TextOverflow.ellipsis,
              textAlign: textAlign,
              textDirection: textDirection,
              semanticsLabel: semanticsLabel,
            );
          }

          final clusterEnds = _clusterEndOffsets(plain);
          var low = 0;
          var high = clusterEnds.length - 2;
          while (low < high) {
            final mid = (low + high + 1) >> 1;
            if (spanFits(
              _buildTruncatedSpan(clusterEnds[mid], effectiveStyle),
            )) {
              low = mid;
            } else {
              high = mid - 1;
            }
          }
          return Text.rich(
            _buildTruncatedSpan(clusterEnds[low], style),
            maxLines: limit,
            overflow: TextOverflow.ellipsis,
            textAlign: textAlign,
            textDirection: textDirection,
            semanticsLabel: semanticsLabel ?? plain,
          );
        } finally {
          painter.dispose();
        }
      },
    );
  }
}
