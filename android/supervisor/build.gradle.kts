plugins {
    id("com.android.application")
    kotlin("android")
}

android {
    namespace = "info.brage.dadboard.supervisor"
    compileSdk = 36

    defaultConfig {
        applicationId = "info.brage.dadboard.supervisor"
        minSdk = 31
        targetSdk = 36
        versionCode = 1
        versionName = "1.0.0"
    }

    buildTypes {
        getByName("release") {
            isMinifyEnabled = false
            isDebuggable = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
}

// Intentionally zero external dependencies: pure Android framework + Kotlin stdlib
// so the frozen Device Owner supervisor stays minimal and trivially buildable offline.
dependencies {}
