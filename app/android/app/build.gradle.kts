import java.util.Properties
import java.io.FileInputStream

plugins {
    id("com.android.application")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    id("dev.flutter.flutter-gradle-plugin")
}

// Release signing (task rd27): the keystore and its secrets live in
// key.properties, which is gitignored (app/android/.gitignore). Without the
// file the release build signs with the debug key so `flutter run --release`
// still works; a real release needs the file.
val keystoreProperties = Properties()
val keystorePropertiesFile = rootProject.file("key.properties")
val hasReleaseKeystore = keystorePropertiesFile.exists()
if (hasReleaseKeystore) {
    keystoreProperties.load(FileInputStream(keystorePropertiesFile))
}

android {
    namespace = "dev.rhydesk.rhydesk"
    compileSdk = flutter.compileSdkVersion
    ndkVersion = flutter.ndkVersion

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    defaultConfig {
        // The Android app is "rhYdesk Wallet" (task rd43, rhY 2026-12-17).
        // The id is fixed at first F-Droid listing and can never change.
        applicationId = "dev.rhydesk.wallet"
        // You can update the following values to match your application needs.
        // For more information, see: https://flutter.dev/to/review-gradle-config.
        minSdk = flutter.minSdkVersion
        targetSdk = flutter.targetSdkVersion
        // Uses the version code from pubspec.yaml. When using split APKs, 1000 * ABI_VERSION
        // is added automatically by Flutter. (https://developer.android.com/studio/build/configure-apk-splits#configure-APK-versions)
        // You can force using the value of versionCode by specifying the `-P force-version-code-ignoring-abi=true`
        // flag during build.
        versionCode = flutter.versionCode
        versionName = flutter.versionName
    }

    signingConfigs {
        if (hasReleaseKeystore) {
            create("release") {
                keyAlias = keystoreProperties.getProperty("keyAlias")
                keyPassword = keystoreProperties.getProperty("keyPassword")
                storeFile = file(keystoreProperties.getProperty("storeFile"))
                storePassword = keystoreProperties.getProperty("storePassword")
            }
        }
    }

    buildTypes {
        release {
            // Sign with the real keystore when key.properties is present,
            // otherwise the debug key so the release build still runs. This
            // stays on one line: fdroid's keysigning cleaner removes the
            // signingConfigs block above and keeps this line, and a "?: "
            // continuation line would be left dangling and fail to compile.
            signingConfig = signingConfigs.findByName("release") ?: signingConfigs.getByName("debug")
        }
    }

    // F-Droid bans the dependency-metadata block AGP hides in the APK signing
    // block: it is compressed and encrypted with a Google Play key, so F-Droid
    // has no way to inspect it. Dropping it keeps the scanner clean.
    dependenciesInfo {
        includeInApk = false
        includeInBundle = false
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

flutter {
    source = "../.."
}

dependencies {
    // The wallet's screen-lock gate (issue #39 step 4): BiometricPrompt with
    // the device credential, over the rhydesk/lock channel.
    implementation("androidx.biometric:biometric:1.1.0")
}
