import java.util.Properties

// The Android app: NativeActivity around libribolita_app (the Freya UI and app_core, built by
// build-native.sh with cargo-ndk), with the launcher icon from the repo's `icons`.

plugins {
    id("com.android.application")
    // blew's Bluetooth layer is Kotlin (copied from the crate by build-native.sh); the app is Java.
    id("org.jetbrains.kotlin.android")
}

val example = (findProperty("example") as String?) ?: "counter"
val profile = (findProperty("profile") as String?) ?: "release"
val abis = ((findProperty("abis") as String?) ?: "arm64-v8a").split(",")
val repo = rootDir.parentFile.parentFile

// Every build is signed with the shared release key, which lives outside the repository, so
// installs update each other whichever build type they come from.
val signing = Properties().apply {
    File(System.getProperty("user.home"), "android-release/signing.properties").inputStream().use { load(it) }
}

val buildNative = tasks.register<Exec>("buildNative") {
    workingDir = rootDir
    commandLine(listOf("./build-native.sh", example, profile) + abis)
    inputs.property("example", example)
    inputs.files(
        listOf("app/src", "app_core", "common", "core", "node", "wasm_shared", "examples/$example")
            .map { fileTree(repo.resolve(it)) { exclude("**/target/**", "**/android/**") } },
        repo.resolve("Cargo.toml"), repo.resolve("Cargo.lock"),
    )
    outputs.dirs("src/main/jniLibs", "blew-kt")
}
tasks.matching { it.name == "preBuild" }.configureEach { dependsOn(buildNative) }

kotlin {
    compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) }
}

android {
    namespace = "com.ribolita.app"

    signingConfigs {
        create("shared") {
            storeFile = file(signing.getProperty("storeFile"))
            storePassword = signing.getProperty("storePassword")
            keyAlias = signing.getProperty("keyAlias")
            keyPassword = signing.getProperty("keyPassword")
        }
    }
    compileSdk = 35
    ndkVersion = "27.2.12479018"

    defaultConfig {
        applicationId = "com.ribolita.app"
        // Freya's skia is built against API 26 (see build-native.sh)
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
        ndk { abiFilters += abis }
    }

    buildTypes {
        debug {
            signingConfig = signingConfigs.getByName("shared")
        }
        release {
            signingConfig = signingConfigs.getByName("shared")
            isMinifyEnabled = false
        }
    }

    sourceSets["main"].jniLibs.srcDirs("src/main/jniLibs")
    sourceSets["main"].res.srcDirs(repo.resolve("icons/android/res"))
    sourceSets["main"].java.srcDirs("blew-kt")

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
    // the window insets, and what blew's Kotlin uses
    implementation("androidx.core:core:1.15.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")
    // the camera, whose frames the app scans for QR codes itself
    implementation("androidx.camera:camera-camera2:1.4.2")
    implementation("androidx.camera:camera-lifecycle:1.4.2")
}
