buildscript {
  dependencies {
    // Kotlin for the modules that use Compose or serialization: the version the catalog names.
    classpath(libs.kgp)
  }
}

plugins {
  alias(libs.plugins.android.application) apply false
  alias(libs.plugins.android.library) apply false
  alias(libs.plugins.compose.compiler) apply false
  alias(libs.plugins.kotlin.serialization) apply false
}

// Defaults every application and library module shares, so a module's own build file names only
// what differs (namespace, applicationId, minSdk, dependencies). The imported AutoMobile fixtures
// (#2487) were written against the same defaults.
subprojects {
  val versions = rootProject.extensions.getByType<VersionCatalogsExtension>().named("libs")
  val compileSdkParts = versions.findVersion("android-compileSdk").get().requiredVersion.split(".")
  val compileSdkMajor = compileSdkParts[0].toInt()
  val compileSdkMinor = compileSdkParts.getOrNull(1)?.toInt() ?: 0
  val minSdkVersion = versions.findVersion("android-minSdk").get().requiredVersion.toInt()
  val targetSdkVersion = versions.findVersion("android-targetSdk").get().requiredVersion.toInt()
  val javaVersion = JavaVersion.toVersion(versions.findVersion("java-target").get().requiredVersion)

  plugins.withId("com.android.application") {
    extensions.configure<com.android.build.api.dsl.ApplicationExtension> {
      compileSdk { version = release(compileSdkMajor) { minorApiLevel = compileSdkMinor } }
      defaultConfig {
        minSdk = minSdkVersion
        targetSdk = targetSdkVersion
        versionName = "0.0.0"
      }
      compileOptions {
        sourceCompatibility = javaVersion
        targetCompatibility = javaVersion
      }
    }
  }
  plugins.withId("com.android.library") {
    extensions.configure<com.android.build.api.dsl.LibraryExtension> {
      compileSdk { version = release(compileSdkMajor) { minorApiLevel = compileSdkMinor } }
      defaultConfig { minSdk = minSdkVersion }
      compileOptions {
        sourceCompatibility = javaVersion
        targetCompatibility = javaVersion
      }
    }
  }
}
