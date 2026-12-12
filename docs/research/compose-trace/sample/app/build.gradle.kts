plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}
android {
    namespace = "dev.simee.composesample"
    compileSdk { version = release(37) { minorApiLevel = 1 } }
    defaultConfig {
        applicationId = "dev.simee.composesample"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = "1"
    }
    flavorDimensions += "tracing"
    productFlavors {
        // Compose 1.13 (BOM 2026.11.01), nothing added.
        create("plain") { dimension = "tracing"; applicationIdSuffix = ".plain" }
        // The same, with <profileable android:shell="true"/> (src/profileable/AndroidManifest.xml).
        create("profileable") { dimension = "tracing"; applicationIdSuffix = ".profileable" }
        // Compose 1.13 with runtime-tracing 1.13 (androidx.tracing 2.x, in-process sink).
        create("traced") { dimension = "tracing"; applicationIdSuffix = ".traced" }
        // Compose 1.12.1 (BOM 2026.09.00) with runtime-tracing 1.12.1 (tracing-perfetto SDK) and its .so bundled.
        create("legacy") { dimension = "tracing"; applicationIdSuffix = ".legacy" }
        // The same without the bundled .so (pushed from the host).
        create("legacynobin") { dimension = "tracing"; applicationIdSuffix = ".legacynobin" }
    }
    buildTypes {
        debug { applicationIdSuffix = ".debug" }
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
            signingConfig = signingConfigs.getByName("debug")
        }
    }
    buildFeatures { compose = true }
    compileOptions { sourceCompatibility = JavaVersion.VERSION_17; targetCompatibility = JavaVersion.VERSION_17 }
}
dependencies {
    for (f in listOf("plain", "profileable", "traced")) "${f}Implementation"(platform("androidx.compose:compose-bom:2026.11.01"))
    for (f in listOf("legacy", "legacynobin")) "${f}Implementation"(platform("androidx.compose:compose-bom:2026.09.00"))
    implementation("androidx.activity:activity-compose:1.12.4")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.material3:material3")
    "tracedImplementation"("androidx.compose.runtime:runtime-tracing")
    "legacyImplementation"("androidx.compose.runtime:runtime-tracing")
    "legacyImplementation"("androidx.tracing:tracing-perfetto-binary:1.0.1")
    "legacynobinImplementation"("androidx.compose.runtime:runtime-tracing")
}
