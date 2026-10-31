// The Ribolita app's UI, for desktop and Android. Everything it does happens in Rust (the
// `app_ffi` crate), which it calls through bindings UniFFI generates: `just run-kotlin` and
// `just build-android` build the library and the bindings first.

plugins {
    kotlin("multiplatform") version "2.4.21" apply false
    kotlin("plugin.compose") version "2.4.21" apply false
    id("org.jetbrains.compose") version "1.12.1" apply false
    id("com.android.application") version "9.4.1" apply false
    id("com.android.kotlin.multiplatform.library") version "9.4.1" apply false
}
