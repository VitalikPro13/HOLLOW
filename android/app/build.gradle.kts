plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("com.google.gms.google-services")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    id("dev.flutter.flutter-gradle-plugin")
}

android {
    namespace = "com.anonlisten.hollow"
    compileSdk = flutter.compileSdkVersion
    ndkVersion = flutter.ndkVersion

    compileOptions {
        isCoreLibraryDesugaringEnabled = true
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = JavaVersion.VERSION_17.toString()
    }

    defaultConfig {
        // TODO: Specify your own unique Application ID (https://developer.android.com/studio/build/application-id.html).
        applicationId = "com.anonlisten.hollow"
        // You can update the following values to match your application needs.
        // For more information, see: https://flutter.dev/to/review-gradle-config.
        minSdk = flutter.minSdkVersion
        targetSdk = flutter.targetSdkVersion
        versionCode = flutter.versionCode
        versionName = flutter.versionName
    }

    buildTypes {
        release {
            // Unsigned on purpose: scripts/android_signing.ps1 signs release APKs (the
            // old key's v2 plus the release key's v3 rotation, which Gradle cannot do) and
            // checks them against android/signing_pins.txt. Debug and profile builds keep
            // the machine's debug key; a local release-mode run is `flutter run --profile`.
            signingConfig = null
        }
    }
}

// The UnifiedPush connector depends on the JVM `tink` artifact and
// flutter_secure_storage on `tink-android`: same classes, a duplicate-class
// build failure. tink-android is the superset (it adds the Android keystore
// integration secure storage needs), so it alone stays, at the connector's
// version.
configurations.all {
    exclude(group = "com.google.crypto.tink", module = "tink")
    resolutionStrategy.force("com.google.crypto.tink:tink-android:1.23.0")
}

dependencies {
    coreLibraryDesugaring("com.android.tools:desugar_jdk_libs:2.1.4")
    implementation(platform("com.google.firebase:firebase-bom:33.7.0"))
    implementation("com.google.firebase:firebase-messaging")
    // The OS call session (#154): Telecom's VoIP calls, CallStyle via androidx.core.
    implementation("androidx.core:core-telecom:1.1.0")
    testImplementation("junit:junit:4.13.2")
}

flutter {
    source = "../.."
}
