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
        versionCode = 1
        versionName = "1.0.0"

        // Overridden at release build time via -PDADBOARD_* Gradle properties
        buildConfigField("String", "SERVER_BASE_URL", "\"${project.findProperty("DADBOARD_SERVER_URL") ?: "https://dad.brage.info"}\"")
        buildConfigField("String", "TABLET_TOKEN", "\"${project.findProperty("DADBOARD_TABLET_TOKEN") ?: ""}\"")
        buildConfigField("String", "BUNDLE_PUBKEY_SPKI_B64", "\"${project.findProperty("DADBOARD_PUBKEY_SPKI_B64") ?: ""}\"")
        buildConfigField("String", "TIER2_PIN", "\"${project.findProperty("DADBOARD_TIER2_PIN") ?: "2468"}\"")
        buildConfigField("int", "SHELL_VERSION", "1")
    }

    val keystorePath = (project.findProperty("DADBOARD_KEYSTORE_PATH") as String?)
        ?: System.getenv("DADBOARD_KEYSTORE_PATH")
    val keystorePass = (project.findProperty("DADBOARD_KEYSTORE_PASS") as String?)
        ?: System.getenv("DADBOARD_KEYSTORE_PASS")
    val keyAliasName = (project.findProperty("DADBOARD_KEY_ALIAS") as String?)
        ?: System.getenv("DADBOARD_KEY_ALIAS") ?: "dadboard"
    val keyPass = (project.findProperty("DADBOARD_KEY_PASS") as String?)
        ?: System.getenv("DADBOARD_KEY_PASS") ?: keystorePass

    if (!keystorePath.isNullOrBlank() && !keystorePass.isNullOrBlank()) {
        signingConfigs {
            create("release") {
                storeFile = file(keystorePath)
                storePassword = keystorePass
                keyAlias = keyAliasName
                keyPassword = keyPass
            }
        }
    }

    buildTypes {
        getByName("release") {
            isMinifyEnabled = false
            isDebuggable = false
            signingConfigs.findByName("release")?.let { signingConfig = it }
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
