import 'package:material_ui/material_ui.dart';

/// Local vector artwork only. No captured desktops or remote images.
class DeviceArtwork extends StatelessWidget {
  const DeviceArtwork({super.key, required this.platform, this.width = 48});

  final String platform;
  final double width;

  @override
  Widget build(BuildContext context) {
    final os = platform.toLowerCase();
    final device = os.contains('android')
        ? _Device.phone
        : os.contains('windows')
        ? _Device.laptop
        : _Device.monitor;
    return CustomPaint(
      size: Size(width, width * .75),
      painter: _DevicePainter(device, Theme.of(context).brightness),
    );
  }
}

enum _Device { monitor, laptop, phone }

class _DevicePainter extends CustomPainter {
  const _DevicePainter(this.device, this.brightness);

  final _Device device;
  final Brightness brightness;

  @override
  void paint(Canvas canvas, Size size) {
    canvas.save();
    canvas.scale(size.width / 96, size.height / 72);
    final phone = device == _Device.phone;
    final laptop = device == _Device.laptop;
    final dark = brightness == Brightness.dark;
    final paint = Paint();
    const shell = Color(0xff101c31);
    final steel = dark ? const Color(0xffaac9e7) : const Color(0xff526783);
    final screen = switch (device) {
      _Device.monitor => const Rect.fromLTRB(5, 5, 91, 56),
      _Device.laptop => const Rect.fromLTRB(10, 10, 86, 59),
      _Device.phone => const Rect.fromLTRB(30, 2, 66, 70),
    };

    void rounded(Rect rect, double radius, Color color) {
      canvas.drawRRect(
        RRect.fromRectAndRadius(rect, Radius.circular(radius)),
        paint..color = color,
      );
    }

    if (!phone && !laptop) {
      rounded(const Rect.fromLTRB(42, 54, 54, 66), 1, steel);
      rounded(const Rect.fromLTRB(31, 64, 65, 68), 2, steel);
    }
    if (laptop) {
      rounded(const Rect.fromLTRB(2, 58, 94, 63), 3, steel);
      rounded(const Rect.fromLTRB(39, 58, 57, 60), 1, shell);
    }
    rounded(screen.inflate(1), phone ? 9 : 5, steel);
    rounded(screen, phone ? 8 : 4, shell);
    final glass = screen.deflate(3);
    canvas.clipRRect(
      RRect.fromRectAndRadius(glass, Radius.circular(phone ? 5 : 2)),
    );
    final colors = switch (device) {
      _Device.monitor => const [
        Color(0xff201559),
        Color(0xff844fe7),
        Color(0xffff9fc2),
      ],
      _Device.laptop => const [
        Color(0xff04236a),
        Color(0xff0079de),
        Color(0xff80f2ff),
      ],
      _Device.phone => const [
        Color(0xff064461),
        Color(0xff0bad9e),
        Color(0xffbbffd9),
      ],
    };
    canvas.drawRect(
      glass,
      Paint()
        ..shader = LinearGradient(
          begin: Alignment.topLeft,
          end: Alignment.bottomRight,
          colors: colors,
        ).createShader(glass),
    );
    canvas.translate(glass.left, glass.top);

    // Layered ridges stay legible even in a compact phone list.
    if (!laptop) {
      canvas.drawCircle(
        Offset(.71 * glass.width, .34 * glass.height),
        glass.shortestSide * .14,
        paint..color = const Color(0xffffe3c0),
      );
    }
    canvas.scale(glass.width, glass.height);
    final ridge = Path()
      ..moveTo(0, .62)
      ..cubicTo(.34, .1, .52, .96, 1, .26)
      ..lineTo(1, 1)
      ..lineTo(0, 1)
      ..close();
    canvas.drawPath(ridge, paint..color = colors.first.withValues(alpha: .63));
    final wave = Path()
      ..moveTo(0, .84)
      ..cubicTo(.37, 1, .58, .25, 1, .56)
      ..lineTo(1, 1)
      ..lineTo(0, 1)
      ..close();
    canvas.drawPath(wave, paint..color = colors.last);
    canvas.translate(0, .045);
    canvas.drawPath(wave, paint..color = colors.first);
    canvas.restore();
  }

  @override
  bool shouldRepaint(_DevicePainter oldDelegate) =>
      device != oldDelegate.device || brightness != oldDelegate.brightness;
}
