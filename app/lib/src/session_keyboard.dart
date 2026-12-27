import 'package:material_ui/material_ui.dart';

import 'controller.dart';

/// The on-screen keyboard panel (task rd28): on touch there is no hardware
/// keyboard, so letters, space, backspace and enter travel through the same
/// authenticated input path. Shift is sticky: the next letter is upper case.
class KeyboardPanel extends StatefulWidget {
  const KeyboardPanel({
    super.key,
    required this.controller,
    required this.onInput,
  });

  final Controller controller;

  /// A key pressed on the panel counts as control input (rd45).
  final VoidCallback onInput;

  @override
  State<KeyboardPanel> createState() => _KeyboardPanelState();
}

class _KeyboardPanelState extends State<KeyboardPanel> {
  bool _shift = false;

  void _letter(String character) {
    widget.onInput();
    widget.controller.sendText(
      text: _shift ? character.toUpperCase() : character,
    );
    if (_shift) setState(() => _shift = false);
  }

  void _tap(int keysym) {
    widget.onInput();
    widget.controller.sendKey(keysym: keysym, down: true);
    widget.controller.sendKey(keysym: keysym, down: false);
  }

  @override
  Widget build(BuildContext context) {
    return Container(
      color: Colors.black87,
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Wrap(
            spacing: 4,
            runSpacing: 4,
            children: [
              for (var code = 97; code <= 122; code++)
                PanelKey(
                  label: String.fromCharCode(code),
                  onPressed: () => _letter(String.fromCharCode(code)),
                ),
            ],
          ),
          const SizedBox(height: 4),
          Row(
            children: [
              PanelKey(
                label: 'Shift',
                wide: true,
                selected: _shift,
                onPressed: () => setState(() => _shift = !_shift),
              ),
              PanelKey(
                label: 'Space',
                wide: true,
                onPressed: () {
                  widget.onInput();
                  widget.controller.sendText(text: ' ');
                },
              ),
              PanelKey(label: 'Backspace', onPressed: () => _tap(0xff08)),
              PanelKey(label: 'Enter', onPressed: () => _tap(0xff0d)),
            ],
          ),
        ],
      ),
    );
  }
}

class PanelKey extends StatelessWidget {
  const PanelKey({
    super.key,
    required this.label,
    required this.onPressed,
    this.wide = false,
    this.selected = false,
  });

  final String label;
  final VoidCallback onPressed;
  final bool wide;
  final bool selected;

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      height: 40,
      width: wide ? 72 : 34,
      child: OutlinedButton(
        onPressed: onPressed,
        style: OutlinedButton.styleFrom(
          backgroundColor: selected ? Colors.white24 : null,
          foregroundColor: Colors.white,
          padding: const EdgeInsets.symmetric(horizontal: 6),
          minimumSize: const Size(0, 36),
          tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        ),
        child: Text(label, style: const TextStyle(fontSize: 13)),
      ),
    );
  }
}