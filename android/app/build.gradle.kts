plugins {
    id("com.android.application")
    kotlin("android")
}

android {
    namespace = "info.brage.dadboard"
    compileSdk = 36

    defaultConfig {
        applicationId = "info.brage.dadboard"
        minSdk = 31
        targetSdk = 36
        versionCode = 3
        versionName = "1.1.0"

        // Secrets (tablet_token, bundle_pubkey_spki_b64, tier2_pin) live in assets/config.json,
        // injected after Gradle builds the unsigned APK and before apksigner signs it.
        buildConfigField("int", "SHELL_VERSION", "2")
    }

    buildTypes {
        getByName("release") {
            isMinifyEnabled = false
            isDebuggable = false
        }
    }

    buildFeatures {
        buildConfig = true
    }

    val factoryAssetsDir = layout.buildDirectory.dir("generated/factory-assets")
    val syncFactoryAssets = tasks.register<Sync>("syncFactoryAssets") {
        into(factoryAssetsDir)
        into("factory") {
            from("../../web/factory")
        }
    }

    tasks.named("preBuild").configure {
        dependsOn(syncFactoryAssets)
    }

    sourceSets {
        getByName("main") {
            // Embed ONLY immutable web/factory/ into APK assets/factory/
            assets.srcDirs("src/main/assets", factoryAssetsDir)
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

dependencies {
    implementation(project(":core"))
    implementation("androidx.webkit:webkit:1.12.1")
    implementation("com.squareup.okhttp3:okhttp:4.12.0")
}
