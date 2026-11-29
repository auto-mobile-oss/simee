plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}

val composeVersion: String by project
val composeActivityVersion: String by project

android {
    namespace = "dev.simee.composesample"
    compileSdk {
        version = release(37) { minorApiLevel = 1 }
    }

    defaultConfig {
        applicationId = "dev.simee.composesample"
        minSdk = 29
        targetSdk = 36
        versionCode = 1
        versionName = composeVersion
    }

    buildTypes {
        // Debuggable, not minified: what a developer runs from the IDE.
        debug {
            applicationIdSuffix = ".debug"
        }
        // Not debuggable, R8 full mode with obfuscation: what ships. Signed with the debug key so
        // it installs on a test device.
        release {
            applicationIdSuffix = ".release"
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
            signingConfig = signingConfigs.getByName("debug")
        }
        // Minified like release but debuggable: separates what R8 breaks from what
        // debuggability gates.
        create("minified") {
            initWith(getByName("release"))
            applicationIdSuffix = ".minified"
            isDebuggable = true
            matchingFallbacks += "release"
        }
    }

    buildFeatures {
        compose = true
    }
}

dependencies {
    implementation("androidx.activity:activity-compose:$composeActivityVersion")
    implementation("androidx.compose.runtime:runtime:$composeVersion")
    implementation("androidx.compose.ui:ui:$composeVersion")
    implementation("androidx.compose.foundation:foundation:$composeVersion")
    implementation("androidx.compose.animation:animation:$composeVersion")
}
