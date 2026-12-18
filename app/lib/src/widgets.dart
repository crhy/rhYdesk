import 'package:material_ui/material_ui.dart';

/// The status word chip (design 01: status in words, accessible labels,
/// 4.5:1 contrast on the card). The word comes from rhydesk-status through
/// the backend; only the colour is chosen here. The dot in front (rd45, the
/// site's card design) makes the status readable at a glance.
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
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Container(
              width: 8,
              height: 8,
              decoration: BoxDecoration(
                color: color,
                shape: BoxShape.circle,
                boxShadow: [
                  BoxShadow(
                    color: color.withValues(alpha: 0.55),
                    blurRadius: 6,
                    spreadRadius: 1,
                  ),
                ],
              ),
            ),
            const SizedBox(width: 6),
            Text(
              status,
              style: TextStyle(
                color: color,
                fontSize: 12,
                fontWeight: FontWeight.w600,
              ),
            ),
          ],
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
    final accent = Theme.of(context).colorScheme.primary;
    return Container(
      width: 40,
      height: 40,
      decoration: BoxDecoration(
        color: accent.withValues(alpha: 0.14),
        borderRadius: BorderRadius.circular(12),
      ),
      child: Icon(icon, color: accent, size: 22),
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
/// The brand wordmark of the current theme (rd45): the Dark lettering on the
/// dark theme, the Light on the light theme. Rendered from
/// branding/artwork/ by app/scripts/render-brand-icons.py.
class BrandWordmark extends StatelessWidget {
  const BrandWordmark({super.key, this.height = 30});

  /// The rendered height; the width follows the 900:256 source ratio.
  final double height;

  @override
  Widget build(BuildContext context) {
    final dark = Theme.of(context).brightness == Brightness.dark;
    return Semantics(
      container: true,
      image: true,
      label: 'rhYdesk',
      child: Image.asset(
        dark
            ? 'assets/brand/wordmark-dark.png'
            : 'assets/brand/wordmark-light.png',
        height: height,
      ),
    );
  }
}

/// The connection mark alone (rd45): the sidebar and the session bar brand.
class BrandMark extends StatelessWidget {
  const BrandMark({super.key, this.size = 24});

  /// The rendered edge length.
  final double size;

  @override
  Widget build(BuildContext context) {
    return Semantics(
      container: true,
      image: true,
      label: 'rhYdesk',
      child: Image.asset(
        'assets/brand/mark.png',
        width: size,
        height: size,
      ),
    );
  }
}

/// The connection artwork, scaled down so it decorates rather than dominates
/// (rd45: the first-run card and the empty Computers state).
class BrandConnectionArt extends StatelessWidget {
  const BrandConnectionArt({super.key, this.height = 96});

  /// The rendered height; the width follows the source ratio.
  final double height;

  @override
  Widget build(BuildContext context) {
    return Semantics(
      container: true,
      image: true,
      label: 'Two computers joined by a connection',
      child: ClipRRect(
        borderRadius: BorderRadius.circular(12),
        child: Image.asset(
          'assets/brand/connection.webp',
          height: height,
          fit: BoxFit.fitHeight,
        ),
      ),
    );
  }
}
