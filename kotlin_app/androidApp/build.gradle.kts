// The Android app: an activity around the shared UI, with libapp_ffi in `src/main/jniLibs`
// (`just build-android` puts it there), and the launcher icon from the repo's `icons`.

plugins {
    id("com.android.application")
    kotlin("plugin.compose")
}

android {
    namespace = "com.ribolita.app"
    compileSdk = 37

    defaultConfig {
        applicationId = "com.ribolita.app"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
        // only the ABIs libapp_ffi was built for: on others the app couldn't start
        ndk { abiFilters += file("src/main/jniLibs").list().orEmpty() }
    }

    sourceSets["main"].res.directories += "../../icons/android/res"

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_21
        targetCompatibility = JavaVersion.VERSION_21
    }
}

kotlin {
    jvmToolchain(21)
}

dependencies {
    implementation(project(":composeApp"))
    implementation("androidx.activity:activity-compose:1.13.0")
}
