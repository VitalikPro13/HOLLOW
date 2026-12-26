import java.util.Base64

plugins {
    id("com.android.application")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    // It applies Kotlin itself while gradle.properties keeps android.builtInKotlin=false.
    id("dev.flutter.flutter-gradle-plugin")
}

// Android's version code is pubspec's build number with one digit more: 0 for the website's APK,
// which holds every ABI, and the ABI's own for F-Droid's, which has one APK per ABI. So a phone
// may go from the website's to F-Droid's at any time, and back with the next release. A code that
// was published never comes down again: phones refuse it, and an uninstall wipes the identity.
val abiDigit = mapOf("armeabi-v7a" to 1, "arm64-v8a" to 2, "x86_64" to 4)
fun versionCodeOf(abi: String? = null) = 10 * flutter.versionCode + if (abi == null) 0 else abiDigit.getValue(abi)

android {
    namespace = "com.anonlisten.hollow"
    compileSdk = flutter.compileSdkVersion
    ndkVersion = flutter.ndkVersion

    compileOptions {
        isCoreLibraryDesugaringEnabled = true
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    defaultConfig {
        // TODO: Specify your own unique Application ID (https://developer.android.com/studio/build/application-id.html).
        applicationId = "com.anonlisten.hollow"
        // You can update the following values to match your application needs.
        // For more information, see: https://flutter.dev/to/review-gradle-config.
        // Android 9: release APKs are signed APK Signature Scheme v3 only (one signer for
        // every channel, the release skill), which Android 7 to 8.1 cannot read.
        minSdk = 28
        targetSdk = flutter.targetSdkVersion
        versionCode = versionCodeOf()
        versionName = flutter.versionName
    }

    buildTypes {
        release {
            // Unsigned on purpose: scripts/android_signing.ps1 signs release APKs (the
            // release key's v3 with the lineage from the old key, which Gradle cannot do)
            // and checks them against android/signing_pins.txt. Debug and profile builds keep
            // the machine's debug key and are debuggable: no stand-in for a release APK.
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
    // The OS call session (#154): Telecom's VoIP calls, CallStyle via androidx.core.
    implementation("androidx.core:core-telecom:1.1.0")
    testImplementation("junit:junit:4.13.2")
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

flutter {
    source = "../.."
}

// Flutter's own version codes for split APKs (ABI * 1000 + code) are switched off, they would win
// over ours.
if (project.hasProperty("hollow.fdroid")) {
    // Halves F-Droid's download; Android unpacks the libraries at install. The website's APK
    // keeps them stored, so that the phone maps them straight from the APK.
    android.packaging.jniLibs.useLegacyPackaging = true
    extra["force-version-code-ignoring-abi"] = "true"
    androidComponents {
        onVariants { variant ->
            for (output in variant.outputs) {
                val abi = output.filters.find {
                    it.filterType == com.android.build.api.variant.FilterConfiguration.FilterType.ABI
                }?.identifier ?: continue // A build without --split-per-abi.
                output.versionCode.set(versionCodeOf(abi))
            }
        }
    }
}

// Google push lives in a file of its own, which the F-Droid build deletes: their scanner
// refuses the lines themselves, whatever condition stands around them.
if (!project.hasProperty("hollow.fdroid")) {
    apply(from = "play-services.gradle")
}

// The F-Droid build leaves the shop, KLIPY, Twitch and the unasked feeds out by a Dart flag
// alone. Forgotten, the APK would build, carry no Google and still ask every one of them.
if (project.hasProperty("hollow.fdroid")) {
    val flag = "HOLLOW_FDROID="
    val defines = (project.findProperty("dart-defines") as String?).orEmpty().split(",")
        .map { String(Base64.getDecoder().decode(it)) }
    if (defines.lastOrNull { it.startsWith(flag) } != "${flag}true") {
        throw GradleException(
            "This tree is prepared for F-Droid (hollow.fdroid): build it with --dart-define=HOLLOW_FDROID=true"
        )
    }
}
