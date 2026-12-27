package dev.rhydesk.rhydesk

import android.Manifest
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import io.flutter.embedding.android.FlutterFragmentActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel

class MainActivity : FlutterFragmentActivity() {
    private val storageChannel = "rhydesk/storage"
    private val permissionsChannel = "rhydesk/permissions"
    private val clipboardChannel = "rhydesk/clipboard"
    private val lockChannel = "rhydesk/lock"

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        // Load the Rust library before Dart runs so JNI_OnLoad captures the
        // JavaVM for the key store bridge (crates/rhydesk-ffi/src/keystore.rs).
        System.loadLibrary("rhydesk_ffi")

        flutterEngine
            .dartExecutor
            .binaryMessenger
            .let { messenger ->
                MethodChannel(messenger, storageChannel).setMethodCallHandler { call, result ->
                    when (call.method) {
                        "dataDirectory" -> result.success(applicationContext.filesDir.absolutePath)
                        "deviceName" -> {
                            // The name the owner gave the phone (Settings >
                            // About > Device name), otherwise its model. The
                            // hostname is "localhost" on every Android, so it
                            // is never used (task rz2b step 8).
                            val owner = Settings.Global.getString(contentResolver, "device_name")
                            result.success(owner?.takeIf { it.isNotBlank() } ?: Build.MODEL)
                        }
                        else -> result.notImplemented()
                    }
                }
                MethodChannel(messenger, permissionsChannel).setMethodCallHandler { call, result ->
                    when (call.method) {
                        "requestCamera" -> {
                            val granted = checkSelfPermission(Manifest.permission.CAMERA) ==
                                PackageManager.PERMISSION_GRANTED
                            if (granted) {
                                result.success(true)
                            } else {
                                requestPermissions(
                                    arrayOf(Manifest.permission.CAMERA),
                                    CAMERA_REQUEST_CODE,
                                )
                                result.success(false)
                            }
                        }
                        "openSettings" -> {
                            // The user denied the camera permanently; the only
                            // way back is the app's own settings screen.
                            val intent = Intent(
                                Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                                Uri.fromParts("package", packageName, null),
                            )
                            startActivity(intent)
                            result.success(true)
                        }
                        else -> result.notImplemented()
                    }
                }
                val clipboardManager = getSystemService(ClipboardManager::class.java)
                MethodChannel(messenger, clipboardChannel).setMethodCallHandler { call, result ->
                    when (call.method) {
                        "isSensitive" -> {
                            // The phone's clipboard can be marked sensitive by the
                            // app that put it there (a password manager, say). The
                            // controller asks before sending clipboard text to the
                            // host; sensitive text stays on the phone.
                            val sensitive = clipboardManager?.primaryClipDescription?.extras
                                ?.getBoolean(ClipDescription.EXTRA_IS_SENSITIVE) ?: false
                            result.success(sensitive)
                        }
                        else -> result.notImplemented()
                    }
                }
                // The wallet's screen-lock gate (issue #39 step 4): the wallet
                // opens only after the phone's lock - biometrics or the device
                // credential - accepts; a phone without one is told so.
                MethodChannel(messenger, lockChannel).setMethodCallHandler { call, result ->
                    val auths = BiometricManager.Authenticators.BIOMETRIC_STRONG or
                        BiometricManager.Authenticators.DEVICE_CREDENTIAL
                    when (call.method) {
                        "hasLock" -> result.success(
                            BiometricManager.from(this).canAuthenticate(auths) ==
                                BiometricManager.BIOMETRIC_SUCCESS
                        )
                        "authenticate" -> {
                            val prompt = BiometricPrompt(
                                this,
                                ContextCompat.getMainExecutor(this),
                                object : BiometricPrompt.AuthenticationCallback() {
                                    override fun onAuthenticationSucceeded(
                                        authResult: BiometricPrompt.AuthenticationResult,
                                    ) {
                                        result.success(true)
                                    }
                                    override fun onAuthenticationError(
                                        errorCode: Int,
                                        errString: CharSequence,
                                    ) {
                                        // Cancelled or no credential: the wallet stays closed.
                                        result.success(false)
                                    }
                                    override fun onAuthenticationFailed() {
                                        // One attempt failed; the prompt stays up.
                                    }
                                },
                            )
                            prompt.authenticate(
                                BiometricPrompt.PromptInfo.Builder()
                                    .setTitle("Open rhYdesk wallet")
                                    .setSubtitle("Confirm with the phone's screen lock.")
                                    .setAllowedAuthenticators(auths)
                                    .setConfirmationRequired(false)
                                    .build(),
                            )
                        }
                        else -> result.notImplemented()
                    }
                }
            }
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == CAMERA_REQUEST_CODE) {
            val granted = grantResults.isNotEmpty()
                && grantResults[0] == PackageManager.PERMISSION_GRANTED
            flutterEngine?.dartExecutor?.binaryMessenger?.let { messenger ->
                MethodChannel(messenger, permissionsChannel)
                    .invokeMethod("onCameraPermission", granted)
            }
        }
    }

    companion object {
        private const val CAMERA_REQUEST_CODE = 4711
    }
}