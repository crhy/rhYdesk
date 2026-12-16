import 'package:material_ui/material_ui.dart';
import 'package:mobile_scanner/mobile_scanner.dart';

/// The camera scanner (task rd27, issue #3): point the camera at the
/// computer's QR code. The decoded text is handed to [onScan] and never logged
/// or stored here; the bounded, versioned parse and the secret proof happen in
/// the Rust bridge (`resolve_invitation`). A camera error is answered in place
/// by the denial recovery, which offers the way around it.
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

class _QrScannerState extends State<QrScanner> {
  late final MobileScannerController _controller;

  @override
  void initState() {
    super.initState();
    // QR only, back camera, one detection at a time. The plugin asks for the
    // camera permission on start; a refusal reaches `errorBuilder`, which
    // answers with the recovery card instead of a preview.
    _controller = MobileScannerController(
      autoStart: true,
      facing: CameraFacing.back,
      formats: const <BarcodeFormat>[BarcodeFormat.qrCode],
      detectionSpeed: DetectionSpeed.noDuplicates,
    );
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  void _detect(BarcodeCapture capture) {
    if (capture.barcodes.isEmpty) return;
    final raw = capture.barcodes.first.rawValue;
    if (raw == null || raw.isEmpty) return;
    widget.onScan(raw);
  }

  // Try the camera again: stop whatever is left, then start. A refusal simply
  // answers with the recovery card again; the system prompt appears whenever
  // the permission can still be asked.
  Future<void> _retry() async {
    try {
      await _controller.stop();
    } on MobileScannerException {
      // Already stopped or never attached: starting again is what matters.
    }
    try {
      await _controller.start();
    } on MobileScannerException {
      // The error reaches `errorBuilder` with its reason.
    }
  }

  @override
  Widget build(BuildContext context) {
    return ColoredBox(
      color: Colors.black,
      child: MobileScanner(
        controller: _controller,
        fit: BoxFit.cover,
        onDetect: _detect,
        errorBuilder: (context, error) => ScannerDeniedCard(
          denied: error.errorCode == MobileScannerErrorCode.permissionDenied,
          onRetry: _retry,
          onManual: widget.onManual,
          onOpenSettings: widget.onOpenSettings,
          onClose: widget.onClose,
        ),
        // The guidance and the one way out, above the live preview only; on an
        // error the recovery card replaces the preview and this is not shown.
        overlayBuilder: (context, constraints) => SafeArea(
          child: Column(
            children: [
              Padding(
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
            ],
          ),
        ),
      ),
    );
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