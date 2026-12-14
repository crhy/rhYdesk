import 'package:material_ui/material_ui.dart';

import 'theme.dart';

/// The status word chip (design 01: status in words, accessible labels,
/// 4.5:1 contrast on the card). The word comes from rhydesk-status through
/// the backend; only the colour is chosen here.
class StatusChip extends StatelessWidget {
  const StatusChip({super.key, required this.status});

  /// The status word: Online, Unreachable, Checking, Identity changed.
  final String status;

  @override
  Widget build(BuildContext context) {
    final color = statusColor(context, status);
    return Semantics(
      label: 'Status: $status',
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 4),
        decoration: BoxDecoration(
          color: color.withValues(alpha: 0.14),
          borderRadius: BorderRadius.circular(8),
          border: Border.all(color: color.withValues(alpha: 0.5)),
        ),
        child: Text(
          status,
          style: TextStyle(
            color: color,
            fontSize: 12,
            fontWeight: FontWeight.w600,
          ),
        ),
      ),
    );
  }
}

/// The chip colour per status word, per theme.
Color statusColor(BuildContext context, String status) {
  final dark = Theme.of(context).brightness == Brightness.dark;
  switch (status) {
    case 'Online':
      return Color(dark ? 0xFF7BC67E : 0xFF1B5E20);
    case 'Unreachable':
      return Color(dark ? 0xFF90A4AE : 0xFF455A64);
    case 'Checking':
      return Color(dark ? 0xFFFFB74D : 0xFF8C6D00);
    default:
      // Identity changed: the record blocks reconnection (design 04).
      return Color(dark ? 0xFFE57373 : 0xFFB3261E);
  }
}

/// The device artwork: stock platform icons, never screenshots (design 01).
class DeviceArtwork extends StatelessWidget {
  const DeviceArtwork({super.key, required this.platform});

  /// The verified platform word from the directory.
  final String platform;

  @override
  Widget build(BuildContext context) {
    final icon = switch (platform.toLowerCase()) {
      'android' => Icons.smartphone,
      'windows' => Icons.laptop,
      _ => Icons.desktop_windows,
    };
    return Container(
      width: 40,
      height: 40,
      decoration: BoxDecoration(
        color: kPrimary.withValues(alpha: 0.12),
        borderRadius: BorderRadius.circular(8),
      ),
      child: Icon(icon, color: kPrimary, size: 22),
    );
  }
}

/// A 22 px semibold heading with the one-sentence direction line (design 01).
class SectionHeading extends StatelessWidget {
  const SectionHeading({super.key, required this.text, this.subtitle});

  /// The heading text.
  final String text;

  /// The direction sentence under the heading, when given.
  final String? subtitle;

  @override
  Widget build(BuildContext context) {
    final subtitle = this.subtitle;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          text,
          style: const TextStyle(fontSize: 22, fontWeight: FontWeight.w600),
        ),
        if (subtitle != null)
          Padding(
            padding: const EdgeInsets.only(top: 4),
            child: Text(subtitle, style: Theme.of(context).textTheme.bodyMedium),
          ),
      ],
    );
  }
}