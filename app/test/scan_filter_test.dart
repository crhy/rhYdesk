import 'package:flutter_test/flutter_test.dart';
import 'package:rhydesk/src/scan_filter.dart';

void main() {
  test('a rejected code held in view triggers only one attempt', () {
    final filter = ScanFilter();
    expect(List.filled(10, 'a').where(filter.accept), hasLength(1));
  });

  test('brief gaps do not rearm until three consecutive missed samples', () {
    final filter = ScanFilter();
    expect(filter.accept('a'), isTrue);
    for (final sample in [null, null, 'a', null, null, null]) {
      expect(filter.accept(sample), isFalse);
    }
    expect(filter.accept('a'), isTrue);
  });

  test('a different code and an explicit restart allow immediate attempts', () {
    final filter = ScanFilter();
    expect(filter.accept('a'), isTrue);
    expect(filter.accept('b'), isTrue);
    expect(filter.accept('b'), isFalse);
    filter.reset();
    expect(filter.accept('b'), isTrue);
  });
}
