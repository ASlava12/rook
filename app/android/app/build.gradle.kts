plugins {
    id("com.android.application")
    id("kotlin-android")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    id("dev.flutter.flutter-gradle-plugin")
}

android {
    namespace = "dev.rook.rook_app"
    compileSdk = flutter.compileSdkVersion
    ndkVersion = flutter.ndkVersion

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = JavaVersion.VERSION_17.toString()
    }

    defaultConfig {
        // TODO: Specify your own unique Application ID (https://developer.android.com/studio/build/application-id.html).
        applicationId = "dev.rook.rook_app"
        // You can update the following values to match your application needs.
        // For more information, see: https://flutter.dev/to/review-gradle-config.
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        minSdk = 29
        targetSdk = flutter.targetSdkVersion
        versionCode = flutter.versionCode
        versionName = flutter.versionName
    }

    // The isolated AVD fixture has its own output directory and cannot be
    // selected by release builds or a regular flutter run.
    if (providers.gradleProperty("rookEmulatorDirect").orNull == "true") {
        val requested = gradle.startParameter.taskNames
        require(requested.isNotEmpty() && requested.all {
            it.substringAfterLast(':') in setOf("assembleDebug", "assembleDebugAndroidTest")
        }) { "The direct fixture is for emulator debug tests only" }
        val fixture = file("../../bridge/target/emulator-jni")
        check(fixture.resolve("x86_64/librook_bridge.so").isFile) { "Build emulator-direct first" }
        sourceSets.getByName("main").jniLibs.setSrcDirs(listOf(fixture))
        tasks.matching { it.name == "preReleaseBuild" }.configureEach {
            doFirst { error("Emulator fixtures cannot be released") }
        }
    }

    // cargo-ndk can also copy hashed dependency artifacts. The JNI library
    // statically links iroh. Only the application's own bridge is loaded.
    packaging {
        jniLibs.excludes += setOf("**/libiroh-*.so", "**/libiroh_relay-*.so")
    }

    // Build the bridge first with cargo-ndk. Avoid silently shipping a LAN-only APK.
    tasks.matching { it.name == "preReleaseBuild" }.configureEach {
        doFirst {
            for (abi in listOf("arm64-v8a", "armeabi-v7a", "x86_64")) {
                check(file("src/main/jniLibs/$abi/librook_bridge.so").isFile) {
                    "Build the Rook Android bridge first (see app/README.md)"
                }
            }
        }
    }

    buildTypes {
        debug {
            applicationIdSuffix = ".debug"
        }
        release {
            // TODO: Add your own signing config for the release build.
            // Signing with the debug keys for now, so `flutter run --release` works.
            signingConfig = signingConfigs.getByName("debug")
        }
    }
}

flutter {
    source = "../.."
}

dependencies {
    androidTestImplementation("androidx.test:runner:1.6.2")
    androidTestImplementation("junit:junit:4.13.2")
}
