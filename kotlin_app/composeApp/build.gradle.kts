// The UI, shared by the desktop app (here) and the Android one (`androidApp`).

plugins {
    kotlin("multiplatform")
    kotlin("plugin.compose")
    id("org.jetbrains.compose")
    id("com.android.kotlin.multiplatform.library")
}

/** Where cargo put libapp_ffi for this machine, and where the bindings to it were generated. */
val rustLib = providers.gradleProperty("rustLib").getOrElse("../../target/release")
val bindings = layout.buildDirectory.dir("generated/uniffi")
val composeVersion = "1.12.1"
val jna = "5.19.1"
/** Compose's desktop artifact for this machine, e.g. `linux-x64`. */
val desktopOs = System.getProperty("os.name").lowercase().let { os ->
    when {
        "mac" in os -> "macos"
        "win" in os -> "windows"
        else -> "linux"
    }
} + if (System.getProperty("os.arch") in listOf("aarch64", "arm64")) "-arm64" else "-x64"

kotlin {
    jvmToolchain(21)
    jvm("desktop")
    android {
        namespace = "ribolita.ui"
        compileSdk = 37
        minSdk = 26
    }

    sourceSets {
        commonMain {
            // the bindings are JVM code (JNA), which Android runs too
            kotlin.srcDir(bindings)
            dependencies {
                implementation("org.jetbrains.compose.runtime:runtime:$composeVersion")
                implementation("org.jetbrains.compose.foundation:foundation:$composeVersion")
                implementation("org.jetbrains.compose.ui:ui:$composeVersion")
                implementation("org.jetbrains.compose.material3:material3:1.9.0")
                implementation("org.jetbrains.kotlinx:kotlinx-coroutines-core:1.11.0")
                compileOnly("net.java.dev.jna:jna:$jna")
            }
        }
        named("desktopMain") {
            dependencies {
                implementation("org.jetbrains.compose.desktop:desktop-jvm-$desktopOs:$composeVersion")
                implementation("net.java.dev.jna:jna:$jna")
            }
        }
        named("desktopTest") {
            dependencies {
                implementation(kotlin("test"))
                implementation("org.jetbrains.compose.ui:ui-test:$composeVersion")
            }
        }
        androidMain {
            dependencies {
                // JNA's native part, built for Android
                implementation("net.java.dev.jna:jna:$jna@aar")
            }
        }
    }
}

compose.desktop {
    application {
        mainClass = "ribolita.MainKt"
        jvmArgs += "-Djna.library.path=${file(rustLib).absolutePath}"
    }
}

tasks.named<Test>("desktopTest") {
    useJUnitPlatform()
    systemProperty("jna.library.path", file(rustLib).absolutePath)
}
