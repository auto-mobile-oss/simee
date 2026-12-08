plugins {
  alias(libs.plugins.android.application)
}

android {
  namespace = "dev.simee.ondevice.placeholder"
  compileSdk = libs.versions.android.compileSdk.get().toInt()

  defaultConfig {
    applicationId = "dev.simee.ondevice.placeholder"
    minSdk = libs.versions.android.minSdk.get().toInt()
    targetSdk = libs.versions.android.targetSdk.get().toInt()
    versionCode = 1
    versionName = "0.0.0"
  }

  compileOptions {
    val java = JavaVersion.toVersion(libs.versions.java.target.get())
    sourceCompatibility = java
    targetCompatibility = java
  }
}
