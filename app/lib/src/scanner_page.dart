import 'package:camera/camera.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'qr_plane_decoder.dart';

/// The scanner's camera resolution. The host's share QR is a dense
/// version-11 grid shown about 200 px tall: at `medium` (720x480 on most
/// phones) it only decoded when it filled 70 % of the frame, i.e. never from
/// a normal distance (issue #19). `high` (1280x720) reads it from 30 %.
const kScannerResolution = ResolutionPreset.high;

/// The camera scanner (task rd27, issue #3; FOSS rework rd43): point the
/// camera at the computer's QR code. The frames are decoded in pure Dart
/// (zxing2, on the camera's Y plane — see qr_plane_decoder.dart); no Google
/// Play services, nothing proprietary in the chain. The decoded text is
/// handed to [onScan] and never logged or stored here; the bounded,
/// versioned parse and the secret proof happen in the Rust bridge
/// (`resolve_invitation`). A camera error is answered in place by the denial
/// recovery, which offers the way around it.
///
/// The camera permission is requested at scan time (the camera plugin asks
/// when the controller initializes); while the system prompt is up, and
/// whenever the camera is not live, the screen carries the plain explanation
/// of what the camera is for.
class QrScanner extends StatefulWidget {
  const QrScanner({
    super.key,
    required this.onScan,
    required this.onManual,
    required this.onOpenSettings,
    required this.onClose,
  });

  /// The decoded QR text, once per detection.
  final void Function(String rawValue) onScan;

  /// Skip the camera and enter the invitation by hand.
  final VoidCallback onManual;

  /// Open this app's system settings page.
  final VoidCallback onOpenSettings;

  /// Leave the scanner and return to the home screen.
  final VoidCallback onClose;

  @override
  State<QrScanner> createState() => _QrScannerState();
}

enum _ScannerPhase {
  /// The camera is being set up; the system permission prompt may be up.
  starting,

  /// The preview is live and frames are being decoded.
  live,

  /// The permission was refused.
  denied,

  /// No camera could be started for any other reason.
  noCamera,
}

/// The scanner's duplicate filter, extracted from the frame handler so the
/// rule is testable on its own (issue #21, finding 4). The decoded text is
/// only passed through — it is never logged or stored here.
class ScanGate {
  String? _lastScan;
  int _sameInARow = 0;

  /// Feed the decode result of one throttled frame — [null] when nothing
  /// was decodable. Returns the text to emit, or null to stay quiet.
  String? feed(String? text) {
    if (text == null) {
      // Nothing decodable in this frame; the code may have left the view.
      _sameInARow = 0;
      return null;
    }
    if (text == _lastScan) {
      // The same code is still in view: it already fired, stay quiet.
      _sameInARow++;
      if (_sameInARow >= 8) return null;
    } else {
      _sameInARow = 0;
    }
    _lastScan = text;
    return text;
  }
}

class _QrScannerState extends State<QrScanner> {
  static const MethodChannel _settings = MethodChannel('rhydesk/permissions');

  CameraController? _camera;
  _ScannerPhase _phase = _ScannerPhase.starting;

  // Decode throttling and duplicate suppression (the old scanner's
  // DetectionSpeed.noDuplicates, in pure Dart): at most one decode every
  // 200 ms (~5/s), and the same code that stays in view fires once.
  final Stopwatch _throttle = Stopwatch()..start();
  final ScanGate _gate = ScanGate();

  @override
  void initState() {
    super.initState();
    _start();
  }

  @override
  void dispose() {
    _throttle.stop();
    final camera = _camera;
    _camera = null;
    if (camera != null) {
      camera.dispose();
    }
    super.dispose();
  }

  // Try the camera: list the cameras, initialize the back one (the plugin
  // asks for the camera permission here, at scan time) and stream its Y
  // plane through the pure-Dart decoder. Any failure lands on the recovery
  // card, which names the way around it.
  Future<void> _start() async {
    if (mounted) setState(() => _phase = _ScannerPhase.starting);
    try {
      final cameras = await availableCameras();
      if (!mounted) return;
      if (cameras.isEmpty) {
        setState(() => _phase = _ScannerPhase.noCamera);
        return;
      }
      final back = cameras.firstWhere(
        (camera) => camera.lensDirection == CameraLensDirection.back,
        orElse: () => cameras.first,
      );
      final controller = CameraController(
        back,
        kScannerResolution,
        enableAudio: false,
      );
      await controller.initialize();
      if (!mounted) {
        await controller.dispose();
        return;
      }
      await controller.startImageStream(_onCameraImage);
      if (!mounted) {
        await controller.dispose();
        return;
      }
      _camera = controller;
      _throttle
        ..reset()
        ..start();
      setState(() => _phase = _ScannerPhase.live);
    } on CameraException catch (error) {
      if (!mounted) return;
      setState(() => _phase = error.code == 'CameraAccessDenied'
          ? _ScannerPhase.denied
          : _ScannerPhase.noCamera);
    } catch (_) {
      // No platform (a widget test has none), or any other setup failure:
      // the recovery card answers with the way around it.
      if (mounted) setState(() => _phase = _ScannerPhase.denied);
    }
  }

  // One camera frame: throttled, decoded on the Y plane only. Nothing is
  // logged, stored or sent except the decoded text itself, once.
  void _onCameraImage(CameraImage image) {
    if (_phase != _ScannerPhase.live) return;
    if (_throttle.elapsedMilliseconds < 200) return;
    _throttle
      ..reset()
      ..start();
    final plane = image.planes.first;
    final text = decodeQrFromPlane(
      plane.bytes,
      image.width,
      image.height,
      plane.bytesPerRow,
    );
    final emit = _gate.feed(text);
    if (emit != null) widget.onScan(emit);
  }

  // Try the camera again: tear down whatever is left, then start. A refusal
  // simply answers with the recovery card again; the system prompt appears
  // whenever the permission can still be asked.
  Future<void> _retry() async {
    final camera = _camera;
    _camera = null;
    if (camera != null) {
      await camera.dispose();
    }
    await _start();
  }

  void _openSettings() =>
      _settings.invokeMethod<void>('openSettings').catchError((Object error) {});

  @override
  Widget build(BuildContext context) {
    switch (_phase) {
      case _ScannerPhase.live:
        return ColoredBox(
          color: Colors.black,
          child: Stack(
            children: [
              // The preview keeps its own aspect (the plugin's CameraPreview
              // does that); the black around it is the scanner's backdrop.
              Center(child: CameraPreview(_camera!)),
              // The guidance and the one way out, above the live preview.
              SafeArea(
                child: Padding(
                  padding: const EdgeInsets.all(16),
                  child: Row(
                    children: [
                      const Expanded(
                        child: Text(
                          'Point the camera at the computer’s QR code',
                          style: TextStyle(
                            color: Colors.white,
                            fontSize: 16,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                      ),
                      IconButton(
                        onPressed: widget.onClose,
                        icon: const Icon(Icons.close, color: Colors.white),
                        tooltip: 'Close',
                      ),
                    ],
                  ),
                ),
              ),
            ],
          ),
        );
      case _ScannerPhase.denied:
      case _ScannerPhase.noCamera:
        return ScannerDeniedCard(
          denied: _phase == _ScannerPhase.denied,
          onRetry: _retry,
          onManual: widget.onManual,
          onOpenSettings: _openSettings,
          onClose: widget.onClose,
        );
      case _ScannerPhase.starting:
        // While the camera comes up — and behind the system permission
        // prompt — the plain explanation is what the user reads.
        return const ColoredBox(
          color: Colors.black,
          child: SafeArea(
            child: Center(
              child: Padding(
                padding: EdgeInsets.all(32),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Text(
                      'Point the camera at the computer’s QR code',
                      style: TextStyle(
                        color: Colors.white,
                        fontSize: 16,
                        fontWeight: FontWeight.w600,
                      ),
                      textAlign: TextAlign.center,
                    ),
                    SizedBox(height: 8),
                    Text(
                      'rhYdesk uses the camera only to scan the computer’s '
                      'QR code. Nothing is recorded, stored or sent.',
                      style: TextStyle(color: Colors.white70, fontSize: 14),
                      textAlign: TextAlign.center,
                    ),
                  ],
                ),
              ),
            ),
          ),
        );
    }
  }
}

/// The camera denial recovery (task rd27): what the camera is for, how to
/// enable it, and the way around it. Returned in place of the preview when the
/// permission is refused or no camera is usable; every button names the next
/// action. Extracted so the recovery is testable without a camera.
class ScannerDeniedCard extends StatelessWidget {
  const ScannerDeniedCard({
    super.key,
    required this.onRetry,
    required this.onManual,
    required this.onOpenSettings,
    required this.onClose,
    this.denied = true,
  });

  /// Try the camera again (the system prompt appears when it can).
  final VoidCallback onRetry;

  /// Skip the camera and enter the invitation by hand.
  final VoidCallback onManual;

  /// Open this app's system settings page.
  final VoidCallback onOpenSettings;

  /// Return to the home screen.
  final VoidCallback onClose;

  /// True when the permission was refused, false when no camera exists.
  final bool denied;

  @override
  Widget build(BuildContext context) {
    return ColoredBox(
      color: Theme.of(context).scaffoldBackgroundColor,
      child: SafeArea(
        child: Center(
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 480),
            child: Padding(
              padding: const EdgeInsets.all(24),
              child: Card(
                child: Padding(
                  padding: const EdgeInsets.all(24),
                  child: Column(
                    mainAxisSize: MainAxisSize.min,
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        denied
                            ? 'The camera is turned off'
                            : 'No camera is available',
                        style: const TextStyle(
                            fontSize: 20, fontWeight: FontWeight.w600),
                      ),
                      const SizedBox(height: 8),
                      Text(
                        'rhYdesk uses the camera only to scan the computer’s '
                        'QR code. Nothing is recorded, stored or sent.',
                        style: Theme.of(context).textTheme.bodyMedium,
                      ),
                      if (denied) ...[
                        const SizedBox(height: 8),
                        Text(
                          'Turn the camera on for rhYdesk in Settings, then '
                          'try again. Or skip the camera and enter the '
                          'invitation by hand.',
                          style: Theme.of(context).textTheme.bodySmall,
                        ),
                      ],
                      const SizedBox(height: 20),
                      Wrap(
                        spacing: 8,
                        runSpacing: 8,
                        children: [
                          FilledButton(
                            onPressed: onRetry,
                            child: const Text('Try again'),
                          ),
                          OutlinedButton(
                            onPressed: onManual,
                            child: const Text('Enter 12 words'),
                          ),
                          if (denied)
                            OutlinedButton(
                              onPressed: onOpenSettings,
                              child: const Text('Open settings'),
                            ),
                          TextButton(
                            onPressed: onClose,
                            child: const Text('Back'),
                          ),
                        ],
                      ),
                    ],
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}