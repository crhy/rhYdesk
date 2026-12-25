import 'package:material_ui/material_ui.dart';

import 'device_art.dart';
import 'native/flows.dart';

/// The big red warning (issue #40), one look for the host's own window and for
/// the running session: a bold title over separate lines for who, from where,
/// from what place, when and why, with the folded attempts counted. It sits on
/// top and takes no focus, so a running session keeps its keys.
class WarningBanner extends StatelessWidget {
  const WarningBanner({
    super.key,
    required this.warning,
    required this.onDismiss,
    this.action,
  });

  final WarningInfo warning;
  final VoidCallback onDismiss;

  /// The owner's answer below the lines (revoke or block); none in a session.
  final Widget? action;

  /// The height without an [action]: the title row plus six lines. The
  /// session's bar sits below the banner, so the two must agree.
  static const double height = 196;

  @override
  Widget build(BuildContext context) {
    // Every mesh device arrives as the same loopback sentinel, so that address
    // tells the reader nothing: the place names the mesh.
    final where = [
      if (!warning.mesh) warning.address,
      if (warning.place.isNotEmpty)
        warning.place
      else if (warning.mesh)
        'over your mesh',
    ];
    final lines = [
      warning.who,
      ...where,
      warningTimeText(warning.time),
      warning.reason,
      if (warning.more > 0)
        'and ${warning.more} more ${warning.more == 1 ? 'attempt' : 'attempts'}',
    ];
    return MediaQuery.withNoTextScaling(
      child: Container(
        height: action == null ? height : null,
        width: double.infinity,
        color: const Color(0xFFC62828),
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                const Icon(Icons.report, size: 24, color: Colors.white),
                const SizedBox(width: 8),
                const Expanded(
                  // A narrow phone shrinks the title instead of wrapping it.
                  child: FittedBox(
                    fit: BoxFit.scaleDown,
                    alignment: Alignment.centerLeft,
                    child: Text(
                      'Someone else is trying to connect',
                      style: TextStyle(
                        color: Colors.white,
                        fontSize: 22,
                        fontWeight: FontWeight.bold,
                      ),
                    ),
                  ),
                ),
                TextButton(
                  onPressed: onDismiss,
                  style: warningButtonStyle,
                  child: const Text('Dismiss'),
                ),
              ],
            ),
            const SizedBox(height: 4),
            for (final line in lines)
              Text(
                line,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(color: Colors.white, fontSize: 14),
              ),
            if (action != null) ...[const SizedBox(height: 8), action!],
          ],
        ),
      ),
    );
  }
}

/// The calm "wants to connect too" line (task qr4c step 2): one of the
/// owner's own devices, with a live grant, is trying to connect while another
/// session runs. A calm blue line, not the red warning: "Let it in" ends the
/// running session and serves the newcomer, "Dismiss" keeps it.
class ReplaceBanner extends StatelessWidget {
  const ReplaceBanner({
    super.key,
    required this.replace,
    this.platform = 'Linux',
    this.system,
    required this.onLetItIn,
    required this.onDismiss,
  });

  final ReplacePrompt replace;

  /// What the newcomer runs (issue #5): the platforms and distribution words
  /// from its stored record, so the banner draws its logo.
  final String platform;
  final String? system;

  final VoidCallback onLetItIn;
  final VoidCallback onDismiss;

  @override
  Widget build(BuildContext context) {
    return MediaQuery.withNoTextScaling(
      child: Container(
        width: double.infinity,
        color: const Color(0xFF1565C0),
        padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
        child: Row(
          children: [
            DeviceArtwork(platform: platform, system: system, width: 28),
            const SizedBox(width: 8),
            Expanded(
              child: Text(
                '${replace.name} wants to connect too',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(color: Colors.white, fontSize: 16),
              ),
            ),
            TextButton(
              onPressed: onLetItIn,
              style: warningButtonStyle,
              child: const Text('Let it in'),
            ),
            TextButton(
              onPressed: onDismiss,
              style: warningButtonStyle,
              child: const Text('Dismiss'),
            ),
          ],
        ),
      ),
    );
  }
}

/// The banner's buttons: white on red.
final ButtonStyle warningButtonStyle = TextButton.styleFrom(
  foregroundColor: Colors.white,
  minimumSize: const Size(0, 32),
  padding: const EdgeInsets.symmetric(horizontal: 12),
  visualDensity: VisualDensity.compact,
);

/// The attempt's time as people read it: the machine's local time, "today at
/// 5:05 p.m." for today and "Dec 23 at 5:05 p.m." for another day.
String warningTimeText(BigInt unixSeconds) {
  final moment = DateTime.fromMillisecondsSinceEpoch(unixSeconds.toInt() * 1000);
  final now = DateTime.now();
  const months = [
    'Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun',
    'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec',
  ];
  final hour = moment.hour % 12 == 0 ? 12 : moment.hour % 12;
  final clock = '$hour:${moment.minute.toString().padLeft(2, '0')} '
      '${moment.hour < 12 ? 'a.m.' : 'p.m.'}';
  if (moment.year == now.year && moment.month == now.month && moment.day == now.day) {
    return 'today at $clock';
  }
  final day = '${months[moment.month - 1]} ${moment.day}';
  return moment.year == now.year ? '$day at $clock' : '$day, ${moment.year} at $clock';
}
