plugins {
  id("com.android.application")
  id("org.jetbrains.kotlin.plugin.compose")
}

android {
  namespace = "dev.simee.hostart.fixture"
  compileSdk { version = release(37) { minorApiLevel = 1 } }

  defaultConfig {
    applicationId = "dev.simee.hostart.fixture"
    minSdk = 26
    targetSdk = 36
    versionCode = 1
    versionName = "1"
  }

  buildFeatures { compose = true }

  buildTypes {
    release {
      isMinifyEnabled = false
      signingConfig = signingConfigs.getByName("debug")
    }
  }
}

dependencies {
  implementation(platform("androidx.compose:compose-bom:2026.11.01"))
  implementation("androidx.activity:activity-compose:1.13.0")
  implementation("androidx.compose.foundation:foundation")
  implementation("androidx.compose.material3:material3")
}
