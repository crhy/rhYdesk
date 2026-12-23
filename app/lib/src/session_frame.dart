import 'dart:async';

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'controller.dart';
import 'session_input.dart';

/// The frame area: the controller's uploaded picture, scaled to fit or shown at
/// actual size, with the input forwarding. Touch: drag moves the pointer, tap
/// clicks, long-press right-clicks (task rd28). Mouse: hover and drag move the
/// pointer and the button bitmask names press and release. Everything is
/// dropped when the host granted no control (design 06), so the wire never
/// sees a refusal.
class FrameArea extends StatefulWidget {
  const FrameArea({
    super.key,
    required this.controller,
    required this.frame,
    required this.control,
    required this.actualSize,
    required this.onTopEdge,
    required this.onInput,
  });

  final Controller controller;
  final FrameInfo frame;
  final bool control;
  final bool actualSize;

  /// Whether the pointer rests in the top 2 px of the frame (rd45): the
  /// session screen turns that into the full-screen bar's top-edge dwell.
  final ValueChanged<bool> onTopEdge;

  /// Called once input is forwarded to the host (rd45): the bar's mode chip
  /// turns from "Viewing" into "Controlling".
  final VoidCallback onInput;

  @override
  State<FrameArea> createState() => _FrameAreaState();
}

class _FrameAreaState extends State<FrameArea> {
  // The session screen owns the keyboard, so it holds its own focus node and
  // takes focus when it appears: autofocus alone would not steal it from a
  // field focused behind the overlay, and a keystroke must reach the host.
  final FocusNode _focusNode = FocusNode(debugLabel: 'session-frame');

  /// The button bitmask of the last mouse event, to name what changed.
  int _lastButtons = 0;
  // Keys sent down as keysyms, by the key the user pressed, so the release
  // sends the same keysym even if a modifier changed in between.
  final Map<LogicalKeyboardKey, int> _keysDown = <LogicalKeyboardKey, int>{};

  // Touch gesture state (task rd28): a press that does not travel is a tap
  // (a click); a press that travels is a drag (pointer moves); a press held
  // past the delay is a long-press (a right-click).
  static const Duration _longPressDelay = Duration(milliseconds: 500);
  static const double _touchSlop = 18.0;

  // The strip at the very top of the frame the bar's dwell watches (rd45).
  static const double _topEdgeSlack = 2;

  Offset? _touchOrigin;
  bool _touchDragged = false;
  bool _longPressFired = false;
  Timer? _longPressTimer;

  @override
  void initState() {
    super.initState();
    _focusNode.requestFocus();
  }

  @override
  void dispose() {
    _longPressTimer?.cancel();
    _focusNode.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final frame = widget.frame;
    return LayoutBuilder(
      builder: (context, constraints) {
        return Listener(
          // Opaque so the whole frame surface captures pointer input even
          // before the first image finishes decoding; the letterbox margins
          // belong to the remote screen too.
          behavior: HitTestBehavior.opaque,
          // The key the tests tap and the pointer events land on: the real
          // input surface of the remote screen (issue #21).
          key: const Key('session-input'),
          // A mouse hover moves the pointer, and the top edge of the frame is
          // where the full-screen bar's dwell starts (rd45).
          onPointerHover: (event) {
            widget.onTopEdge(event.position.dy <= _topEdgeSlack);
            if (widget.control) _move(context, constraints, event.position);
          },
          onPointerMove: (event) {
            if (event.kind == PointerDeviceKind.touch) {
              _touchMove(context, constraints, event);
            } else {
              widget.onTopEdge(event.position.dy <= _topEdgeSlack);
              if (widget.control) _move(context, constraints, event.position);
            }
          },
          onPointerDown: (event) {
            if (event.kind == PointerDeviceKind.touch) {
              _touchDown(context, constraints, event);
            } else {
              _pointer(context, constraints, event);
            }
          },
          onPointerUp: (event) {
            if (event.kind == PointerDeviceKind.touch) {
              _touchUp();
            } else {
              _pointer(context, constraints, event);
            }
          },
          onPointerCancel: (event) {
            if (event.kind == PointerDeviceKind.touch) {
              _touchCancel();
            } else {
              _pointer(context, constraints, event);
            }
          },
          onPointerSignal: (event) {
            if (widget.control && event is PointerScrollEvent) {
              // The wheel carries no coordinates either: the host scrolls
              // wherever its pointer already is, so the mapped position goes
              // first and the wheel lands under the cursor (issue #21).
              _move(context, constraints, event.position);
              widget.onInput();
              widget.controller.sendScroll(
                delta: _scrollClicks(event.scrollDelta.dy),
              );
            }
          },
          child: Focus(
            focusNode: _focusNode,
            onKeyEvent: (node, event) =>
                widget.control ? _key(event) : KeyEventResult.ignored,
            child: Center(
              child: ClipRect(
                // The controller uploads each frame as it arrives and swaps
                // the picture only once the next is ready, so the view never
                // blanks between frames (30+ flashes a second otherwise).
                child: RawImage(
                  key: const Key('session-frame'),
                  image: widget.controller.sessionPicture,
                  width: frame.width.toDouble(),
                  height: frame.height.toDouble(),
                  fit: widget.actualSize ? BoxFit.none : BoxFit.contain,
                ),
              ),
            ),
          ),
        );
      },
    );
  }

  // A touch press: move the pointer to the spot, arm the long-press.
  void _touchDown(
    BuildContext context,
    BoxConstraints constraints,
    PointerEvent event,
  ) {
    _touchOrigin = event.position;
    _touchDragged = false;
    _longPressFired = false;
    _longPressTimer?.cancel();
    if (widget.control) _move(context, constraints, event.position);
    _longPressTimer = Timer(_longPressDelay, () {
      if (_touchOrigin == null || _touchDragged || !widget.control) return;
      _longPressFired = true;
      // The held press is real control input, so the mode chip turns too
      // (issue #21): the right-click goes through the same callback a tap's
      // click does.
      widget.onInput();
      widget.controller.sendButton(button: 'right', down: true);
      widget.controller.sendButton(button: 'right', down: false);
    });
  }

  // A touch drag: past the slop the press becomes a move and the long-press
  // is off; the pointer follows the finger.
  void _touchMove(
    BuildContext context,
    BoxConstraints constraints,
    PointerEvent event,
  ) {
    final origin = _touchOrigin;
    if (origin != null && !_touchDragged) {
      if ((event.position - origin).distance > _touchSlop) {
        _touchDragged = true;
        _longPressTimer?.cancel();
      }
    }
    if (widget.control) _move(context, constraints, event.position);
  }

  // A touch release: a press that never travelled and never long-pressed is
  // a tap — a click at the tapped pixel.
  void _touchUp() {
    _longPressTimer?.cancel();
    _longPressTimer = null;
    final origin = _touchOrigin;
    _touchOrigin = null;
    final tapped = !_touchDragged && !_longPressFired;
    _touchDragged = false;
    if (origin == null || !widget.control || !tapped) return;
    widget.onInput();
    widget.controller.sendButton(button: 'left', down: true);
    widget.controller.sendButton(button: 'left', down: false);
  }

  void _touchCancel() {
    _longPressTimer?.cancel();
    _longPressTimer = null;
    _touchOrigin = null;
    _touchDragged = false;
  }

  // Name the buttons that changed between the last mouse event and this one
  // and forward each press or release; the bitmask is tracked even without
  // control so a later grant starts from the right state.
  void _pointer(
    BuildContext context,
    BoxConstraints constraints,
    PointerEvent event,
  ) {
    final previous = _lastButtons;
    _lastButtons = event.buttons;
    if (!widget.control) return;
    // A button event carries no coordinates, so a freshly pressed button —
    // the first click of a session, or any click after a resize — sends the
    // mapped position under the pointer first: without it the host would
    // click wherever its pointer was last positioned (issue #21). The press
    // is real control input, so the mode chip turns too; hover alone does not
    // count (a cursor resting over the window acts on nothing).
    if ((event.buttons & ~previous) != 0) {
      _move(context, constraints, event.position);
      widget.onInput();
    }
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
    // F11 belongs to the viewer (full screen), never to the host, and neither
    // does Ctrl+Alt+Home (rd45): both bubble up to the session screen.
    if (event.logicalKey == LogicalKeyboardKey.f11) {
      return KeyEventResult.ignored;
    }
    final keyboard = HardwareKeyboard.instance;
    if (event.logicalKey == LogicalKeyboardKey.home &&
        keyboard.isControlPressed &&
        keyboard.isAltPressed) {
      return KeyEventResult.ignored;
    }
    final shortcut =
        keyboard.isControlPressed ||
        keyboard.isAltPressed ||
        keyboard.isMetaPressed;
    final keysym = keysymForKey(
      event.logicalKey,
      shortcut: shortcut,
      shift: keyboard.isShiftPressed,
    );
    if (event is KeyDownEvent || event is KeyRepeatEvent) {
      if (keysym != null) {
        // A named key, a modifier, or a letter under Ctrl/Alt/Super: send the
        // key itself and never its character as well (Backspace's character is
        // 0x08, which the host cannot type).
        _keysDown[event.logicalKey] = keysym;
        widget.onInput();
        widget.controller.sendKey(keysym: keysym, down: true);
        return KeyEventResult.handled;
      }
      final text = printableText(event.character);
      if (text.isNotEmpty) {
        widget.onInput();
        widget.controller.sendText(text: text);
      }
      return KeyEventResult.handled;
    }
    if (event is KeyUpEvent) {
      final pressed = _keysDown.remove(event.logicalKey) ?? keysym;
      if (pressed != null) {
        widget.controller.sendKey(keysym: pressed, down: false);
      }
      return KeyEventResult.handled;
    }
    return KeyEventResult.ignored;
  }

  void _move(
    BuildContext context,
    BoxConstraints constraints,
    Offset position,
  ) {
    final box = context.findRenderObject();
    final frame = widget.frame;
    if (box is! RenderBox || frame.width <= 0 || frame.height <= 0) return;
    final local = box.globalToLocal(position);
    // The same transform the fit and actual-size modes paint with, so the
    // host pixel under the pointer is the one sent (task rd28).
    final host = hostPoint(
      actualSize: widget.actualSize,
      frameWidth: frame.width,
      frameHeight: frame.height,
      boxWidth: constraints.maxWidth,
      boxHeight: constraints.maxHeight,
      local: local,
    );
    widget.controller.sendPointerMove(
      x: host.dx.round().clamp(0, 65535),
      y: host.dy.round().clamp(0, 65535),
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