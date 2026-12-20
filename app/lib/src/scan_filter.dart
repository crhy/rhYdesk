/// One callback per presentation. Three missed samples at the scanner's
/// 200 ms cadence allow a retry without treating a single blurry frame as
/// removal. Keep only the current detection in memory for comparison.
class ScanFilter {
  String? _visible;
  int _misses = 0;

  bool accept(String? text) {
    if (text == null) {
      if (_visible != null && ++_misses >= 3) reset();
      return false;
    }
    _misses = 0;
    if (_visible == text) return false;
    _visible = text;
    return true;
  }

  void reset() {
    _visible = null;
    _misses = 0;
  }
}
