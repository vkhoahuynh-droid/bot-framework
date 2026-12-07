plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.botframework.manager"
    compileSdk = 35

    defaultConfig {
        // Installed as "Orbit Browser"; `namespace` (Kotlin packages, R, BuildConfig) stays.
        applicationId = "com.orbit.browser"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        // Compared with bot.json `minManagerVersion` (see core/Manager.kt MANAGER_VERSION).
        versionName = "0.1.0"
        ndk {
            // Bundled bot binaries are aarch64 (`android-local` builds).
            abiFilters += listOf("arm64-v8a")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
        }
    }

    buildFeatures {
        aidl = true
        buildConfig = true
    }

    packaging {
        // Bundled `libbot_<name>.so` executables must be extracted to nativeLibraryDir so they
        // can be exec'd (Android 10+ W^X forbids exec from app data directories).
        jniLibs {
            useLegacyPackaging = true
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    testOptions {
        unitTests.isReturnDefaultValues = false
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("dev.rikka.shizuku:api:13.1.5")
    implementation("dev.rikka.shizuku:provider:13.1.5")

    testImplementation("junit:junit:4.13.2")
}
