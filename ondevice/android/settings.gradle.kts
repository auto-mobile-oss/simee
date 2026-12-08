pluginManagement {
  repositories {
    google {
      content {
        includeGroupByRegex("com\\.android.*")
        includeGroupByRegex("com\\.google.*")
        includeGroupByRegex("androidx.*")
      }
    }
    mavenCentral()
    gradlePluginPortal()
  }
}

dependencyResolutionManagement {
  repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
  repositories {
    google()
    mavenCentral()
  }
}

rootProject.name = "simee-ondevice"

enableFeaturePreview("TYPESAFE_PROJECT_ACCESSORS")

// One line per module, the directory name is the module name. Planned (#2453; imports in #2454):
// control-proxy, protocol, the prototype renderers, the SDK parts and junit-runner.
include(":placeholder")

// AutoMobile's Android fixture apps (#2487). These need no other module and always build.
include(":glasses-fixture")

include(":killprofile-fixture")

include(":wear-fixture")

// These depend on the AutoMobile SDK (`:auto-mobile-sdk`, with `:protocol`), and the playground
// also on `:junit-runner` and `:prototype-compose`, none of which are in this tree yet. Their
// sources are here; they join the build as soon as the SDK's directory does, so adding it is the
// only step left (ondevice/android/FIXTURES.md).
if (file("auto-mobile-sdk").isDirectory) {
  include(":automotive-fixture")
  include(":leanback-fixture")
  include(":tv-fixture")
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
}
