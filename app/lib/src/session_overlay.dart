import 'dart:math' as math;

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'controller.dart';
import 'native/session.dart';

/// The in-app session screen (task rd26): the Tailremote-style single flow —
/// Connecting -> Waiting for host approval -> Viewing, one obvious Disconnect,
/// plain-language errors — replacing the desktop's external `rhydesk connect`
/// X11 window. It covers the window while a session is live; the CLI viewer
/// stays for the two-VM gate only. Input flows only while the host granted
/// control (design 06).
class SessionOverlay extends StatelessWidget {
  const SessionOverlay({super.key, required this.controller});

  final Controller controller;

  @override
  Widget build(BuildContext context) {
    final session = controller.session;
    if (session == null || session.phase == SessionPhase.idle) {
      return const SizedBox.shrink();
    }
    if (session.phase == SessionPhase.failed) {
      return _FailedCard(controller: controller, session: session);
    }
    if (session.phase == SessionPhase.viewing) {
      return _ViewingScreen(controller: controller, session: session);
    }
    return _ProgressCard(controller: controller, session: session);
  }
}

/// Connecting and Waiting for host approval (task rd26): one card, one word,
/// one Disconnect. The target name is kept by the controller until the peer's
/// alias lands, so the card is labelled from the first moment.
class _ProgressCard extends StatelessWidget {
  const _ProgressCard({required this.controller, required this.session});

  final Controller controller;
  final SessionState session;

  @override
  Widget build(BuildContext context) {
    final target = controller.sessionTarget ?? 'the computer';
    final waiting = session.phase == SessionPhase.waitingForApproval;
    return ColoredBox(
      color: Colors.black87,
      child: Center(
        child: Card(
          margin: const EdgeInsets.all(24),
          child: Padding(
            padding: const EdgeInsets.all(32),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                if (waiting)
                  const Icon(Icons.hourglass_empty, size: 40)
                else
                  const CircularProgressIndicator(),
                const SizedBox(height: 16),
                Text(
                  waiting
                      ? 'Waiting for host approval on $target'
                      : 'Connecting to $target',
                  style: const TextStyle(
                      fontSize: 18, fontWeight: FontWeight.w600),
                ),
                const SizedBox(height: 8),
                Text(
                  waiting
                      ? 'Accept the request on the host computer.'
                      : 'Dialling the computer over its direct route.',
                  style: Theme.of(context).textTheme.bodySmall,
                ),
                const SizedBox(height: 24),
                OutlinedButton(
                  onPressed: controller.disconnectSession,
                  child: const Text('Disconnect'),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

/// The failed flow (task rd26): the backend's plain-language error and one
/// Close that ends the run, so the screen closes and the list is back.
class _FailedCard extends StatelessWidget {
  const _FailedCard({required this.controller, required this.session});

  final Controller controller;
  final SessionState session;

  @override
  Widget build(BuildContext context) {
    final target = controller.sessionTarget ?? 'the computer';
    return ColoredBox(
      color: Colors.black87,
      child: Center(
        child: Card(
          margin: const EdgeInsets.all(24),
          child: Padding(
            padding: const EdgeInsets.all(32),
            child: Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                Text(
                  'The session with $target failed',
                  style: const TextStyle(
                      fontSize: 18, fontWeight: FontWeight.w600),
                ),
                const SizedBox(height: 8),
                Text(session.error ?? 'The session ended.'),
                const SizedBox(height: 24),
                FilledButton(
                  onPressed: controller.disconnectSession,
                  child: const Text('Close'),
                ),
              ],
            ),
          ),
        ),
      ),
    );
  }
}

/// The Viewing screen (task rd26): the frame fills the window, the top bar
/// names the peer and carries the one Disconnect, and the frame area forwards
/// pointer, wheel and keyboard input while control is granted.
class _ViewingScreen extends StatelessWidget {
  const _ViewingScreen({required this.controller, required this.session});

  final Controller controller;
  final SessionState session;

  @override
  Widget build(BuildContext context) {
    final frame = controller.sessionFrame;
    final name = session.alias ?? controller.sessionTarget ?? 'the computer';
    return ColoredBox(
      color: Colors.black,
      child: Column(
        children: [
          _TopBar(controller: controller, name: name),
          Expanded(
            child: frame == null
                ? const Center(
                    child: Text(
                      'Waiting for the first frame…',
                      style: TextStyle(color: Colors.white70),
                    ),
                  )
                : _FrameArea(
                    controller: controller, frame: frame, control: session.control,
                  ),
          ),
        ],
      ),
    );
  }
}

class _TopBar extends StatelessWidget {
  const _TopBar({required this.controller, required this.name});

  final Controller controller;
  final String name;

  @override
  Widget build(BuildContext context) {
    final session = controller.session!;
    final granted = session.granted.join(', ');
    return Container(
      color: Colors.black87,
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
      child: Row(
        children: [
          const Icon(Icons.visibility, size: 16, color: Colors.white),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              session.control ? 'Viewing $name' : 'Viewing $name (view only)',
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(
                  fontSize: 16,
                  fontWeight: FontWeight.w600,
                  color: Colors.white),
            ),
          ),
          if (granted.isNotEmpty) ...[
            // Flexible so a long scope list ellipsizes instead of pushing the
            // Disconnect off the bar.
            Flexible(
              child: Text(
                granted,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(color: Colors.white70),
              ),
            ),
            const SizedBox(width: 16),
          ],
          FilledButton(
            onPressed: controller.disconnectSession,
            child: const Text('Disconnect'),
          ),
        ],
      ),
    );
  }
}

/// The frame area: the BMP through `Image.memory`, scaled to fit, with the
/// input forwarding. Pointer coordinates map through the same contain fit so
/// a click lands where the pixel is shown; everything is dropped when the
/// host granted no control (design 06), so the wire never sees a refusal.
/// The buttons are named from the bitmask's change between events: a press
/// reports the buttons now down, a release the ones still down, so the
/// difference names what changed.
class _FrameArea extends StatefulWidget {
  const _FrameArea({
    required this.controller,
    required this.frame,
    required this.control,
  });

  final Controller controller;
  final FrameImage frame;
  final bool control;

  @override
  State<_FrameArea> createState() => _FrameAreaState();
}

class _FrameAreaState extends State<_FrameArea> {
  // The session screen owns the keyboard, so it holds its own focus node and
  // takes focus when it appears: autofocus alone would not steal it from a
  // field focused behind the overlay, and a keystroke must reach the host.
  final FocusNode _focusNode = FocusNode(debugLabel: 'session-frame');

  /// The button bitmask of the last pointer event, to name what changed.
  int _lastButtons = 0;

  @override
  void initState() {
    super.initState();
    _focusNode.requestFocus();
  }

  @override
  void dispose() {
    _focusNode.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final controller = widget.controller;
    final frame = widget.frame;
    return LayoutBuilder(
      builder: (context, constraints) {
        return Listener(
          // Opaque so the whole frame surface captures pointer input even
          // before the first image finishes decoding; the letterbox margins
          // belong to the remote screen too.
          behavior: HitTestBehavior.opaque,
          // A mouse hover moves the pointer; a touch drag moves it too.
          onPointerHover: (event) {
            if (widget.control) _move(context, constraints, event.position);
          },
          onPointerMove: (event) {
            if (widget.control) _move(context, constraints, event.position);
          },
          onPointerDown: _pointer,
          onPointerUp: _pointer,
          onPointerCancel: _pointer,
          onPointerSignal: (event) {
            if (widget.control && event is PointerScrollEvent) {
              controller.sendScroll(delta: _scrollClicks(event.scrollDelta.dy));
            }
          },
          child: Focus(
            focusNode: _focusNode,
            onKeyEvent: (node, event) =>
                widget.control ? _key(event) : KeyEventResult.ignored,
            child: Center(
              child: Image.memory(frame.bmp, fit: BoxFit.contain),
            ),
          ),
        );
      },
    );
  }

  // Name the buttons that changed between the last event and this one and
  // forward each press or release; the bitmask is tracked even without
  // control so a later grant starts from the right state.
  void _pointer(PointerEvent event) {
    final previous = _lastButtons;
    _lastButtons = event.buttons;
    if (!widget.control) return;
    void check(int mask, String name) {
      final pressed = event.buttons & mask != 0;
      final wasPressed = previous & mask != 0;
      if (pressed && !wasPressed) {
        widget.controller.sendButton(button: name, down: true);
      } else if (!pressed && wasPressed) {
        widget.controller.sendButton(button: name, down: false);
      }
    }
    check(kPrimaryButton, 'left');
    check(kSecondaryButton, 'right');
    check(kTertiaryButton, 'middle');
  }

  KeyEventResult _key(KeyEvent event) {
    if (event is KeyDownEvent || event is KeyRepeatEvent) {
      final keysym = _keysyms[event.logicalKey];
      if (keysym != null) widget.controller.sendKey(keysym: keysym, down: true);
      final character = event.character;
      if (character != null && character.isNotEmpty) {
        widget.controller.sendText(text: character);
      }
      return KeyEventResult.handled;
    }
    if (event is KeyUpEvent) {
      final keysym = _keysyms[event.logicalKey];
      if (keysym != null) widget.controller.sendKey(keysym: keysym, down: false);
      return KeyEventResult.handled;
    }
    return KeyEventResult.ignored;
  }

  void _move(BuildContext context, BoxConstraints constraints, Offset position) {
    final box = context.findRenderObject();
    final frame = widget.frame;
    if (box is! RenderBox || frame.width == 0 || frame.height == 0) return;
    final local = box.globalToLocal(position);
    // The image is shown with BoxFit.contain: map through the same scale and
    // centring offsets so the host pixel under the pointer is the one sent.
    final scale = math.min(
      constraints.maxWidth / frame.width,
      constraints.maxHeight / frame.height,
    );
    if (scale <= 0) return;
    final offsetX = (constraints.maxWidth - frame.width * scale) / 2;
    final offsetY = (constraints.maxHeight - frame.height * scale) / 2;
    widget.controller.sendPointerMove(
      x: ((local.dx - offsetX) / scale).round().clamp(0, 65535),
      y: ((local.dy - offsetY) / scale).round().clamp(0, 65535),
    );
  }

  // Wheel clicks: the wire carries wheel clicks (one per notch, positive
  // down, as the CLI viewer sends them) while Flutter reports pixel deltas,
  // so scale by a notch and keep every nudge at least one click.
  int _scrollClicks(double dy) {
    var clicks = (dy / 100).round();
    if (clicks == 0 && dy != 0) clicks = dy.isNegative ? -1 : 1;
    return clicks;
  }
}

// X11 keysym codes for the keys the wire carries beyond printable text
// (XK_* values); text itself travels through the Text event instead.
final Map<LogicalKeyboardKey, int> _keysyms = <LogicalKeyboardKey, int>{
  LogicalKeyboardKey.enter: 0xff0d,
  LogicalKeyboardKey.escape: 0xff1b,
  LogicalKeyboardKey.backspace: 0xff08,
  LogicalKeyboardKey.tab: 0xff09,
  LogicalKeyboardKey.arrowLeft: 0xff51,
  LogicalKeyboardKey.arrowUp: 0xff52,
  LogicalKeyboardKey.arrowRight: 0xff53,
  LogicalKeyboardKey.arrowDown: 0xff54,
};