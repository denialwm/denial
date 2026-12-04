import 'dart:convert';

import 'package:denial_flutter_sdk/drops.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';

void main() {
  test('a uri-list names its files, without its comments', () {
    final drop = ApplicationDrop(
      'text/uri-list',
      Uint8List.fromList(
        utf8.encode('# one file\r\nfile:///home/me/a%20b.png\r\n'),
      ),
    );
    expect(drop.uris.map((uri) => uri.toFilePath()), ['/home/me/a b.png']);
  });
}
