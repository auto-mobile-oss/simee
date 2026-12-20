dependencyResolutionManagement {
  @Suppress("UnstableApiUsage") repositoriesMode.set(RepositoriesMode.PREFER_PROJECT)
  // Use Maven Central as the default repository (where Gradle will download dependencies) in all
  // subprojects.
  @Suppress("UnstableApiUsage")
  repositories {
    google()
    // Google's Maven Central mirror first (Maven Central rate-limits CI); mavenCentral() stays the
    // fallback.
    maven {
      url = uri("https://maven-central.storage-download.googleapis.com/maven2/")
      mavenContent { releasesOnly() }
    }
    mavenCentral()
  }
}

pluginManagement {
  // Convention plugins (e.g. automobile.kotlin-common) live in the build-logic
  // included build.
  includeBuild("build-logic")
  repositories {
    google {
      content {
        includeGroupByRegex("com\\.android.*")
        includeGroupByRegex("com\\.google.*")
        includeGroupByRegex("androidx.*")
      }
    }
    maven {
      url = uri("https://maven-central.storage-download.googleapis.com/maven2/")
      mavenContent { releasesOnly() }
    }
    mavenCentral()
    gradlePluginPortal()
  }
}

enableFeaturePreview("TYPESAFE_PROJECT_ACCESSORS")

// One line per module, the directory name is the module name (imported from AutoMobile, UPSTREAM.md).
include(":control-proxy")
include(":control-proxy-baselineprofile")
include(":auto-mobile-sdk")
include(":protocol")
include(":prototype-compose")
include(":prototype-saved")
include(":prototype-map-maplibre")
include(":prototype-app-shell")
include(":protoviewer")
include(":junit-runner")
include(":test-plan-validation")

// AutoMobile's Android fixture apps (#2487, FIXTURES.md).
include(":automotive-fixture")
include(":glasses-fixture")
include(":killprofile-fixture")
include(":leanback-fixture")
include(":tv-fixture")
include(":wear-fixture")

// The playground app and its feature modules.
for (module in
  listOf(
    "analytics",
    "app",
    "design:assets",
    "design:system",
    "demos",
    "discover",
    "experimentation",
    "home",
    "login",
    "mediaplayer",
    "onboarding",
    "settings",
    "slides",
    "storage",
  )) {
  include(":playground:$module")
}

rootProject.name = "simee-ondevice"
