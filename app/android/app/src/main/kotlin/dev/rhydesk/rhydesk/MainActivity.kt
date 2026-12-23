package dev.rhydesk.rhydesk

import android.Manifest
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.provider.Settings
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel

class MainActivity : FlutterActivity() {
    private val storageChannel = "rhydesk/storage"
    private val permissionsChannel = "rhydesk/permissions"
    private val clipboardChannel = "rhydesk/clipboard"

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
                            val sensitive = clipboardManager?.primaryClip?.let { clip ->
                                (0 until clip.itemCount).any { i ->
                                    clip.getItemAt(i).description.extras
                                        ?.getBoolean(ClipDescription.EXTRA_IS_SENSITIVE) == true
                                }
                            } ?: false
                            result.success(sensitive)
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