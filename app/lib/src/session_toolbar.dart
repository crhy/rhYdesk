import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';

import 'native/session.dart';
import 'widgets.dart';

// The bar's timings (rd45): the top-edge dwell keeps a remote app's own top
// menu usable on a quick pass, the bar slides down in 200 ms, hides 1 s after
// the pointer leaves it, and the phone's bar hides after 3 s without a touch
// on it.
const Duration topEdgeDwell = Duration(milliseconds: 300);
const Duration barSlide = Duration(milliseconds: 200);
const Duration barHideDelay = Duration(seconds: 1);
const Duration phoneIdle = Duration(seconds: 3);

/// The toast shown for a few seconds on entering full screen (rd45): where the
/// controls went and how to leave.
class FullscreenToast extends StatelessWidget {
  const FullscreenToast({super.key});

  @override
  Widget build(BuildContext context) {
    return DecoratedBox(
      decoration: BoxDecoration(
        color: Colors.black.withValues(alpha: 0.75),
        borderRadius: BorderRadius.circular(8),
      ),
      child: const Padding(
        padding: EdgeInsets.symmetric(horizontal: 16, vertical: 10),
        child: Text(
          'Move to the top edge for controls - F11 leaves full screen',
          style: TextStyle(color: Colors.white, fontSize: 14),
        ),
      ),
    );
  }
}

/// The one continuous session bar (rd45): the site's navy glass, full window
/// width, 48 px (52 px in full screen). Everything lives on one surface — the
/// brand mark, the peer and its mode chip on the left, the segmented control
/// pill in the middle, and the single red disconnect at 75% of the width.
/// Nothing floats on its own; the pill folds into a More menu on narrow
/// widths and the bar never wraps to two rows.
class SessionBar extends StatelessWidget {
  const SessionBar({
    super.key,
    required this.name,
    required this.session,
    required this.clipboardOn,
    required this.clipboardGranted,
    required this.onToggleClipboard,
    required this.live,
    required this.actualSize,
    required this.keyboardOpen,
    required this.controlling,
    required this.fullscreen,
    required this.overlay,
    required this.phone,
    required this.pinned,
    required this.onFit,
    required this.onActualSize,
    required this.onKeyboard,
    required this.onCtrlAltDel,
    required this.onToggleFullscreen,
    required this.onTogglePin,
    required this.onDisconnect,
    this.updateNote,
  });

  final String name;
  final SessionState session;
  final bool clipboardOn;
  /// Whether the host's grant for this session includes clipboard text
  /// (issue #39): false means the chip offers to turn it on.
  final bool clipboardGranted;
  final VoidCallback onToggleClipboard;
  final bool live;
  final bool actualSize;
  final bool keyboardOpen;
  final bool controlling;
  final bool fullscreen;
  final bool overlay;
  final bool phone;
  final bool pinned;
  final VoidCallback onFit;
  final VoidCallback onActualSize;
  final VoidCallback onKeyboard;
  final VoidCallback onCtrlAltDel;
  final VoidCallback onToggleFullscreen;
  final VoidCallback onTogglePin;
  final VoidCallback onDisconnect;

  /// The one line for a replaced binary (task rk9 step 3): the app still runs
  /// the code it started with, so it asks for a restart. Null hides it.
  final String? updateNote;

  // The bar's geometry (rd45): an 8 px grid, one 20 px icon family. The pill
  // folds into a More menu below 700 px, the mode chip shortens below 480 px,
  // and the brand mark and stream dot give way below 320 px, so the bar never
  // wraps and the red disconnect never overlaps.
  static const double _segmentWidth = 36;
  static const double _segmentGap = 4;
  static const double _pillPadding = 2;
  static const double _disconnectDiameter = 44;

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, box) {
        final width = box.maxWidth;
        final height = fullscreen ? 52.0 : 48.0;
        final folded = width < 700;
        final compactChip = width < 480;
        final narrow = width < 320;
        final segments = (folded ? 2 : 5) + (fullscreen ? 1 : 0);
        // The pill's exact width: its padding, one 36 px segment per control
        // and the 4 px gaps between them.
        final pillWidth =
            2 * _pillPadding +
            segments * _segmentWidth +
            (segments - 1) * _segmentGap;
        final groupHalf = pillWidth / 2;
        // The disconnect sits at 75% of the width. When the centred pill
        // would collide with it, the button is nudged right to the nearest
        // free slot (rd45), so it never overlaps another control.
        var disconnectCenter = 0.75 * width;
        final nearestFree = width / 2 + groupHalf + 8 + _disconnectDiameter / 2;
        if (disconnectCenter < nearestFree) disconnectCenter = nearestFree;
        final rightMost = width - _disconnectDiameter / 2;
        if (disconnectCenter > rightMost) disconnectCenter = rightMost;
        final leftMax = math.max(0.0, width / 2 - groupHalf - 8 - 12);

        // The folded pill's More menu is an InkWell, which needs a Material
        // to draw its splash on; the bar is its own glass surface, so the
        // Material is transparent and paints nothing.
        return Material(
          type: MaterialType.transparency,
          child: SizedBox(
            key: const Key('session-bar'),
            height: height,
            child: Stack(
              children: [
                // The frosted navy glass: one continuous surface, a titanium
                // hairline along the bottom edge and a soft shadow; rounded
                // bottom corners where it overlays the frame.
                Positioned.fill(
                  child: DecoratedBox(
                    decoration: BoxDecoration(
                      gradient: const LinearGradient(
                        begin: Alignment.topCenter,
                        end: Alignment.bottomCenter,
                        colors: [Color(0xD90c1626), Color(0xD9060c18)],
                      ),
                      borderRadius: overlay
                          ? const BorderRadius.vertical(
                              bottom: Radius.circular(14),
                            )
                          : null,
                      border: Border(
                        bottom: BorderSide(
                          color: overlay
                              ? const Color(0x1FFFFFFF)
                              : Theme.of(context).dividerColor,
                          width: 1,
                        ),
                      ),
                      boxShadow: const [
                        BoxShadow(
                          color: Color(0x59000000),
                          blurRadius: 12,
                          offset: Offset(0, 2),
                        ),
                      ],
                    ),
                  ),
                ),
                // LEFT: the brand, the peer, the mode chip and the stream dot.
                Positioned(
                  left: 12,
                  top: 0,
                  bottom: 0,
                  child: Center(
                    child: ConstrainedBox(
                      constraints: BoxConstraints(maxWidth: leftMax),
                      child: Row(
                        mainAxisSize: MainAxisSize.min,
                        children: [
                          if (!compactChip) ...[
                            const BrandMark(size: 20),
                            const SizedBox(width: 8),
                          ],
                          // Issue #5: the peer's own logo on its screen, from
                          // the system word the session carries; a peer before
                          // that field shows the plain monitor. Below 320 px the
                          // bar is down to the name and the mode chip, so the
                          // logo gives way there; the folded bar tightens its
                          // gaps to keep the logo on the one row.
                          if (!narrow) ...[
                            DeviceArtwork(
                              platform: 'Linux',
                              system: session.system,
                              width: compactChip ? 20 : 28,
                            ),
                            SizedBox(width: compactChip ? 6 : 8),
                          ],
                          Flexible(
                            child: Text(
                              name,
                              overflow: TextOverflow.ellipsis,
                              style: const TextStyle(
                                fontSize: 14,
                                fontWeight: FontWeight.w600,
                                color: Colors.white,
                              ),
                            ),
                          ),
                          SizedBox(width: compactChip ? 6 : 8),
                          ModeChip(
                            session: session,
                            controlling: controlling,
                            compact: compactChip,
                          ),
                          // Task dp1 step 6: the way the session runs, once it
                          // has settled — "Direct (UDP)" or "Direct (TCP)". The
                          // compact bar (below 480 px) has no room for it, as
                          // it has none for the logo below 320 px.
                          if (!compactChip && session.way != null) ...[
                            const SizedBox(width: 8),
                            WayChip(way: session.way!),
                          ],
                          if (!narrow) ...[
                            SizedBox(width: compactChip ? 4 : 6),
                            ClipboardChip(
                              on: clipboardOn,
                              controlling: controlling,
                              granted: clipboardGranted,
                              onTap: onToggleClipboard,
                            ),
                            if (session.clipboardNote != null) ...[
                              const SizedBox(width: 6),
                              ClipboardNote(note: session.clipboardNote!),
                            ],
                            if (updateNote != null) ...[
                              const SizedBox(width: 6),
                              Flexible(child: UpdateNote(note: updateNote!)),
                            ],
                            SizedBox(width: compactChip ? 4 : 6),
                            StreamDot(live: live),
                          ],
                        ],
                      ),
                    ),
                  ),
                ),
                // CENTRE: the segmented pill, or its folded More menu with the
                // full-screen toggle, which stays visible longest.
                Positioned(
                  left: width / 2 - groupHalf,
                  top: 0,
                  bottom: 0,
                  child: SessionPill(
                    folded: folded,
                    actualSize: actualSize,
                    keyboardOpen: keyboardOpen,
                    fullscreen: fullscreen,
                    pinned: pinned,
                    onFit: onFit,
                    onActualSize: onActualSize,
                    onKeyboard: onKeyboard,
                    onCtrlAltDel: onCtrlAltDel,
                    onToggleFullscreen: onToggleFullscreen,
                    onTogglePin: onTogglePin,
                  ),
                ),
                // AT 75%: the one disconnect — a red circle with a bold white
                // X, joined to the bar, the only way out of the session.
                Positioned(
                  left: disconnectCenter - _disconnectDiameter / 2,
                  top: (height - _disconnectDiameter) / 2,
                  child: DisconnectButton(onPressed: onDisconnect),
                ),
              ],
            ),
          ),
        );
      },
    );
  }
}

/// The segmented control pill (rd45): neutral glass segments, one 20 px icon
/// family, each with a tooltip — clearly not the red disconnect. On narrow
/// widths it folds into a More menu; the full-screen toggle stays visible
/// longest, and the pin (full screen only) sits at its end.
class SessionPill extends StatelessWidget {
  const SessionPill({
    super.key,
    required this.folded,
    required this.actualSize,
    required this.keyboardOpen,
    required this.fullscreen,
    required this.pinned,
    required this.onFit,
    required this.onActualSize,
    required this.onKeyboard,
    required this.onCtrlAltDel,
    required this.onToggleFullscreen,
    required this.onTogglePin,
  });

  final bool folded;
  final bool actualSize;
  final bool keyboardOpen;
  final bool fullscreen;
  final bool pinned;
  final VoidCallback onFit;
  final VoidCallback onActualSize;
  final VoidCallback onKeyboard;
  final VoidCallback onCtrlAltDel;
  final VoidCallback onToggleFullscreen;
  final VoidCallback onTogglePin;

  @override
  Widget build(BuildContext context) {
    return Container(
      key: const Key('session-pill'),
      padding: const EdgeInsets.all(2),
      decoration: BoxDecoration(
        color: Colors.white.withValues(alpha: 0.08),
        borderRadius: BorderRadius.circular(18),
        border: Border.all(color: const Color(0x1FFFFFFF)),
      ),
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          if (folded) ...[
            PopupMenuButton<String>(
              tooltip: 'More',
              onSelected: (value) {
                switch (value) {
                  case 'fit':
                    onFit();
                  case 'actual':
                    onActualSize();
                  case 'keyboard':
                    onKeyboard();
                  case 'cad':
                    onCtrlAltDel();
                }
              },
              itemBuilder: (context) => const [
                PopupMenuItem(value: 'fit', child: Text('Fit')),
                PopupMenuItem(
                  value: 'actual',
                  child: Text('Actual size (1:1)'),
                ),
                PopupMenuItem(value: 'keyboard', child: Text('Keyboard')),
                PopupMenuItem(value: 'cad', child: Text('Ctrl+Alt+Del')),
              ],
              child: const SizedBox(
                width: 36,
                height: 32,
                child: Center(
                  child: Icon(
                    Icons.more_horiz,
                    size: 20,
                    color: Colors.white70,
                  ),
                ),
              ),
            ),
            PillSegment(
              icon: fullscreen ? Icons.fullscreen_exit : Icons.fullscreen,
              tooltip: fullscreen
                  ? 'Exit full screen (F11)'
                  : 'Enter full screen (F11)',
              selected: fullscreen,
              onPressed: onToggleFullscreen,
            ),
          ] else ...[
            PillSegment(
              icon: Icons.fit_screen,
              tooltip: 'Fit to window',
              selected: !actualSize,
              onPressed: onFit,
            ),
            PillSegment(
              icon: Icons.aspect_ratio,
              tooltip: 'Actual size (1:1)',
              selected: actualSize,
              onPressed: onActualSize,
            ),
            PillSegment(
              icon: Icons.keyboard,
              tooltip: 'Keyboard',
              selected: keyboardOpen,
              onPressed: onKeyboard,
            ),
            PillSegment(
              icon: Icons.delete_outline,
              tooltip: 'Ctrl+Alt+Del',
              onPressed: onCtrlAltDel,
            ),
            PillSegment(
              icon: fullscreen ? Icons.fullscreen_exit : Icons.fullscreen,
              tooltip: fullscreen
                  ? 'Exit full screen (F11)'
                  : 'Enter full screen (F11)',
              selected: fullscreen,
              onPressed: onToggleFullscreen,
            ),
          ],
          if (fullscreen)
            PillSegment(
              icon: Icons.push_pin,
              tooltip: pinned ? 'Unpin controls' : 'Keep controls shown',
              selected: pinned,
              onPressed: onTogglePin,
            ),
        ],
      ),
    );
  }
}

/// One segment of the control pill: a 36x32 glass tile with a 20 px icon.
class PillSegment extends StatelessWidget {
  const PillSegment({
    super.key,
    required this.icon,
    required this.tooltip,
    required this.onPressed,
    this.selected = false,
  });

  final IconData icon;
  final String tooltip;
  final VoidCallback onPressed;
  final bool selected;

  @override
  Widget build(BuildContext context) {
    return Tooltip(
      message: tooltip,
      child: Semantics(
        button: true,
        selected: selected,
        label: tooltip,
        child: GestureDetector(
          onTap: onPressed,
          child: MouseRegion(
            cursor: SystemMouseCursors.click,
            child: AnimatedContainer(
              duration: const Duration(milliseconds: 120),
              width: 36,
              height: 32,
              decoration: BoxDecoration(
                color: selected
                    ? Colors.white.withValues(alpha: 0.18)
                    : Colors.transparent,
                borderRadius: BorderRadius.circular(10),
              ),
              child: Icon(
                icon,
                size: 20,
                color: selected ? Colors.white : Colors.white70,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// The mode chip (rd45): what this session is, colour-coded — it replaces the
/// old view-only banner. Below 480 px its text shortens so the bar never
/// wraps.
class ModeChip extends StatelessWidget {
  const ModeChip({
    super.key,
    required this.session,
    required this.controlling,
    required this.compact,
  });

  final SessionState session;
  final bool controlling;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    final (label, background, foreground) = switch ((
      session.control,
      controlling,
      compact,
    )) {
      (false, _, _) => ('View only', const Color(0xFFFFA000), Colors.black),
      (true, false, true) => ('View', const Color(0x24FFFFFF), Colors.white),
      (true, false, false) => (
        'Viewing',
        const Color(0x24FFFFFF),
        Colors.white,
      ),
      (true, true, true) => (
        'Ctrl',
        const Color(0xFF79c4ff),
        const Color(0xFF06121f),
      ),
      (true, true, false) => (
        'Controlling',
        const Color(0xFF79c4ff),
        const Color(0xFF06121f),
      ),
    };
    return Semantics(
      label: 'Mode: $label',
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
        decoration: BoxDecoration(
          color: background,
          borderRadius: BorderRadius.circular(8),
        ),
        child: Text(
          label,
          style: TextStyle(
            fontSize: 11,
            fontWeight: FontWeight.w600,
            color: foreground,
            height: 1.2,
          ),
        ),
      ),
    );
  }
}

/// The way chip (task dp1 step 6): the way the session runs — "Direct (UDP)"
/// or "Direct (TCP)" — beside the mode chip, the same glass as the clipboard
/// note. The compact bar hides it; the bar never wraps.
class WayChip extends StatelessWidget {
  const WayChip({super.key, required this.way});

  final String way;

  @override
  Widget build(BuildContext context) {
    return Semantics(
      label: 'Way: $way',
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
        decoration: BoxDecoration(
          color: const Color(0x24FFFFFF),
          borderRadius: BorderRadius.circular(8),
        ),
        child: Text(
          way,
          style: const TextStyle(
            fontSize: 11,
            fontWeight: FontWeight.w600,
            color: Colors.white,
            height: 1.2,
          ),
        ),
      ),
    );
  }
}

/// The clipboard chip (issue #20, #39): shows whether clipboard text sharing
/// is on for this session. A controller with control can switch it on or off
/// once; a session whose grant has no clipboard (issue #39) shows the chip as
/// the way to turn it on for that computer, so copy and paste starts without
/// re-pairing.
class ClipboardChip extends StatelessWidget {
  const ClipboardChip({
    super.key,
    required this.on,
    required this.controlling,
    required this.granted,
    required this.onTap,
  });

  final bool on;
  final bool controlling;
  final bool granted;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final background = on ? const Color(0xFF79c4ff) : const Color(0x24FFFFFF);
    final foreground = on ? const Color(0xFF06121f) : Colors.white;
    final chip = Container(
      padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 3),
      decoration: BoxDecoration(
        color: background,
        borderRadius: BorderRadius.circular(8),
      ),
      child: Icon(
        on ? Icons.content_paste : Icons.content_paste_go,
        size: 16,
        color: foreground,
      ),
    );
    if (!controlling && !granted) {
      return Semantics(
        label: 'Copy and paste is off for this computer, tap to turn it on',
        button: true,
        child: InkWell(
          onTap: onTap,
          borderRadius: BorderRadius.circular(8),
          child: chip,
        ),
      );
    }
    if (!controlling) {
      return Semantics(label: 'Clipboard: ${on ? 'on' : 'off'}', child: chip);
    }
    return Semantics(
      label: 'Clipboard ${on ? 'on' : 'off'}, tap to switch',
      button: true,
      child: InkWell(
        onTap: onTap,
        borderRadius: BorderRadius.circular(8),
        child: chip,
      ),
    );
  }
}

/// A short note beside the clipboard chip: why the last clipboard move did not
/// happen (the text was too large for the wire, or the phone's clipboard was
/// marked sensitive). It is transient state from the session, not a setting.
class ClipboardNote extends StatelessWidget {
  const ClipboardNote({super.key, required this.note});

  final String note;

  @override
  Widget build(BuildContext context) {
    return Semantics(
      label: 'Clipboard: $note',
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 3),
        decoration: BoxDecoration(
          color: const Color(0x24FFFFFF),
          borderRadius: BorderRadius.circular(8),
        ),
        child: Text(
          note,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: const TextStyle(color: Colors.white, fontSize: 11),
        ),
      ),
    );
  }
}

/// The one line for a replaced binary (task rk9 step 3): the app still runs
/// the code it started with after a .deb upgrade, so the bar asks for a
/// restart. It sits beside the clipboard note, same glass chip, one line.
class UpdateNote extends StatelessWidget {
  const UpdateNote({super.key, required this.note});

  final String note;

  @override
  Widget build(BuildContext context) {
    return Semantics(
      label: note,
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 3),
        decoration: BoxDecoration(
          color: const Color(0xFFFFA000),
          borderRadius: BorderRadius.circular(8),
        ),
        child: Text(
          note,
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: const TextStyle(
            color: Colors.black,
            fontSize: 11,
            fontWeight: FontWeight.w600,
          ),
        ),
      ),
    );
  }
}

/// The stream dot (rd45): the latency/quality indicator beside the mode chip.
/// The wire carries no latency metric yet, so it honestly reports whether the
/// stream is live: electric blue while frames flow, dim while waiting.
class StreamDot extends StatelessWidget {
  const StreamDot({super.key, required this.live});

  final bool live;

  @override
  Widget build(BuildContext context) {
    return Tooltip(
      message: live ? 'Stream live' : 'Waiting for the first frame…',
      child: Container(
        width: 8,
        height: 8,
        decoration: BoxDecoration(
          color: live ? const Color(0xFF79c4ff) : Colors.white38,
          shape: BoxShape.circle,
        ),
      ),
    );
  }
}

/// The one disconnect control (rd45): a red circle with a bold white X at 75%
/// of the bar's width, joined to the bar, the only way out of the session.
/// Hover grows and brightens it, press darkens it.
class DisconnectButton extends StatefulWidget {
  const DisconnectButton({super.key, required this.onPressed});

  final VoidCallback onPressed;

  @override
  State<DisconnectButton> createState() => _DisconnectButtonState();
}

class _DisconnectButtonState extends State<DisconnectButton> {
  bool _hover = false;
  bool _pressed = false;

  @override
  Widget build(BuildContext context) {
    const base = Color(0xFFE53935);
    final color = _pressed
        ? const Color(0xFFC62828)
        : _hover
        ? const Color(0xFFEF5350)
        : base;
    return Semantics(
      button: true,
      label: 'Disconnect',
      child: Tooltip(
        message: 'Disconnect',
        child: MouseRegion(
          cursor: SystemMouseCursors.click,
          onEnter: (_) => setState(() => _hover = true),
          onExit: (_) => setState(() {
            _hover = false;
            _pressed = false;
          }),
          child: GestureDetector(
            onTap: widget.onPressed,
            onTapDown: (_) => setState(() => _pressed = true),
            onTapUp: (_) => setState(() => _pressed = false),
            onTapCancel: () => setState(() => _pressed = false),
            child: AnimatedScale(
              duration: const Duration(milliseconds: 120),
              scale: _hover ? 1.06 : 1.0,
              child: Container(
                width: 44,
                height: 44,
                decoration: BoxDecoration(
                  color: color,
                  shape: BoxShape.circle,
                  border: Border.all(
                    // A 1 px lighter rim so the button reads against the bar.
                    color: Colors.white.withValues(alpha: 0.35),
                    width: 1,
                  ),
                  boxShadow: const [
                    BoxShadow(
                      color: Color(0x66000000),
                      blurRadius: 8,
                      offset: Offset(0, 2),
                    ),
                  ],
                ),
                child: const Icon(Icons.close, size: 20, color: Colors.white),
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// The phone's pull tab (rd45): a small translucent grip at the top centre.
/// Tapping it — or dragging down on it — reveals the session bar; it is never
/// a system-gesture swipe.
class PullTab extends StatelessWidget {
  const PullTab({super.key, required this.onShow});

  final VoidCallback onShow;

  @override
  Widget build(BuildContext context) {
    return Semantics(
      button: true,
      label: 'Show session controls',
      child: Tooltip(
        message: 'Show session controls',
        child: GestureDetector(
          key: const Key('session-pull-tab'),
          onTap: onShow,
          onVerticalDragUpdate: (details) {
            final dy = details.primaryDelta;
            if (dy != null && dy > 8) onShow();
          },
          child: Padding(
            padding: const EdgeInsets.only(top: 4),
            child: Container(
              padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 4),
              decoration: BoxDecoration(
                color: Colors.white.withValues(alpha: 0.16),
                borderRadius: const BorderRadius.vertical(
                  bottom: Radius.circular(10),
                ),
                border: Border.all(color: const Color(0x1FFFFFFF)),
              ),
              child: const Icon(
                Icons.keyboard_arrow_down,
                size: 20,
                color: Colors.white70,
              ),
            ),
          ),
        ),
      ),
    );
  }
}
