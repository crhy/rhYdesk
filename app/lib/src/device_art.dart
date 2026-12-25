import 'package:material_ui/material_ui.dart';

import 'system_logo.dart';

/// Local vector artwork only. No captured desktops or remote images.
///
/// A computer's screen carries the logo of the system it runs (issue #5): the
/// distribution from a fixed table, one family it derives from when the
/// distribution is unknown, Tux for an unknown Linux, and nothing at all for a
/// computer that says nothing - the plain monitor as before.
class DeviceArtwork extends StatelessWidget {
  const DeviceArtwork({
    super.key,
    required this.platform,
    this.system,
    this.width = 48,
  });

  final String platform;

  /// The `os:distro:like,like` word the computer's record carries (issue #5);
  /// `null` when it has not said what it runs.
  final String? system;

  final double width;

  @override
  Widget build(BuildContext context) {
    final info = SystemInfo.parse(system);
    final logo = SystemLogo.forSystem(info);
    final os = platform.toLowerCase();
    final device = info != null && info.isPhone
        ? _Device.phone
        : os.contains('android')
        ? _Device.phone
        : os.contains('windows')
        ? _Device.laptop
        : _Device.monitor;
    final height = width * .75;
    final name = SystemLogo.label(info, fallback: platform);
    return Semantics(
      image: true,
      label: name,
      child: Tooltip(
        message: name,
        child: SizedBox(
          width: width,
          height: height,
          child: Stack(
            children: [
              CustomPaint(
                size: Size(width, height),
                painter: _DevicePainter(device, Theme.of(context).brightness),
              ),
              if (logo != null)
                Positioned(
                  left: width * _logoLeft(device),
                  top: height * _logoTop(device),
                  width: width * _logoWidth(device),
                  height: height * _logoHeight(device),
                  child: _LogoMark(logo: logo),
                ),
            ],
          ),
        ),
      ),
    );
  }

  // The screen glass of each shape in the painter's 96x72 design space, with the
  // logo centred in it: monitor (8,8)-(88,53), laptop (13,13)-(83,56), phone
  // (33,5)-(63,67).
  static double _logoLeft(_Device device) => switch (device) {
        _Device.monitor => 33 / 96,
        _Device.laptop => 35 / 96,
        _Device.phone => 38 / 96,
      };

  static double _logoTop(_Device device) => switch (device) {
        _Device.monitor => 15.5 / 72,
        _Device.laptop => 21.5 / 72,
        _Device.phone => 26 / 72,
      };

  static double _logoWidth(_Device device) => switch (device) {
        _Device.monitor => 30 / 96,
        _Device.laptop => 26 / 96,
        _Device.phone => 20 / 96,
      };

  static double _logoHeight(_Device device) => switch (device) {
        _Device.monitor => 30 / 72,
        _Device.laptop => 26 / 72,
        _Device.phone => 20 / 72,
      };
}

/// The logo on a screen: the Spaced mark in its own colours, every other logo
/// tinted one colour that reads on the gradient in both themes.
class _LogoMark extends StatelessWidget {
  const _LogoMark({required this.logo});

  final LogoEntry logo;

  @override
  Widget build(BuildContext context) {
    final dark = Theme.of(context).brightness == Brightness.dark;
    final tint = dark ? const Color(0xfff4fbff) : const Color(0xff101c31);
    return Image.asset(
      'assets/logos/${logo.asset}.png',
      fit: BoxFit.contain,
      filterQuality: FilterQuality.high,
      color: logo.fullColour ? null : tint,
      colorBlendMode: logo.fullColour ? null : BlendMode.srcIn,
      errorBuilder: (_, _, _) => const SizedBox.shrink(),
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