/// What a computer runs, from the `os:distro:like,like` word the bridge sends
/// (issue #5). The fields are bounded and cleaned when they were stored, so they
/// carry no separator and no path.
class SystemInfo {
  const SystemInfo({
    required this.os,
    required this.distro,
    required this.like,
  });

  /// The family: linux, windows, macos, android or other.
  final String os;

  /// The distribution ID: spaced, debian, ubuntu, linuxmint, fedora, arch, ...
  final String distro;

  /// The families it derives from, closest first (ID_LIKE).
  final List<String> like;

  /// Parse the word a computer's record carries; `null` when it has not said
  /// what it runs, which is every computer from before issue #5.
  static SystemInfo? parse(String? word) {
    if (word == null || word.isEmpty) {
      return null;
    }
    final parts = word.split(':');
    if (parts.length < 2 || parts[0].isEmpty) {
      return null;
    }
    return SystemInfo(
      os: parts[0],
      distro: parts[1],
      like: parts.length > 2 && parts[2].isNotEmpty
          ? parts[2].split(',')
          : const <String>[],
    );
  }

  /// Whether this computer is a phone: the shape the list draws for it.
  bool get isPhone => os == 'android';
}

/// One entry of the logo table: the asset drawn on the screen and the name the
/// tooltip and the screen reader say.
class LogoEntry {
  const LogoEntry(this.asset, this.name);

  /// The asset name under `assets/logos/`.
  final String asset;

  /// The human name, e.g. "Spaced Linux".
  final String name;

  /// Whether the mark keeps its own colours (the Spaced logo) instead of being
  /// tinted one colour for the theme.
  bool get fullColour => asset == 'spaced';
}

/// The fixed table that turns what a computer says about itself into a logo
/// (issue #5): the value never becomes a file name, and a computer that says
/// nothing usable gets Tux when it is Linux and nothing at all otherwise.
class SystemLogo {
  const SystemLogo._();

  static const Map<String, LogoEntry> distros = <String, LogoEntry>{
    'spaced': LogoEntry('spaced', 'Spaced Linux'),
    'debian': LogoEntry('debian', 'Debian'),
    'ubuntu': LogoEntry('ubuntu', 'Ubuntu'),
    'linuxmint': LogoEntry('linuxmint', 'Linux Mint'),
    'fedora': LogoEntry('fedora', 'Fedora'),
    'arch': LogoEntry('archlinux', 'Arch Linux'),
    'manjaro': LogoEntry('manjaro', 'Manjaro'),
    'opensuse': LogoEntry('opensuse', 'openSUSE'),
    'gentoo': LogoEntry('gentoo', 'Gentoo'),
    'devuan': LogoEntry('devuan', 'Devuan'),
    'windows': LogoEntry('windows', 'Windows'),
    'macos': LogoEntry('apple', 'macOS'),
    'android': LogoEntry('android', 'Android'),
  };

  /// An unknown Linux is Tux; the entry has no name of its own.
  static const LogoEntry tux = LogoEntry('linux', 'Linux');

  /// The logo for [info]: its distribution first, then each family it derives
  /// from in order, then Tux for any Linux, and nothing for anything else.
  static LogoEntry? forSystem(SystemInfo? info) {
    if (info == null) {
      return null;
    }
    final direct = distros[info.distro];
    if (direct != null) {
      return direct;
    }
    for (final family in info.like) {
      final entry = distros[family];
      if (entry != null) {
        return entry;
      }
    }
    if (info.os == 'linux') {
      return tux;
    }
    return null;
  }

  /// The name to say for [info]: the logo's name, the family when there is no
  /// logo, or [fallback] (the platform word) when nothing is known.
  static String label(SystemInfo? info, {required String fallback}) {
    final entry = forSystem(info);
    if (entry != null) {
      return entry.name;
    }
    return switch (info?.os) {
      'linux' => 'Linux',
      'windows' => 'Windows',
      'macos' => 'macOS',
      'android' => 'Android',
      _ => fallback,
    };
  }
}