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

// One line per module, the directory name is the module name. Planned (#2453; imports in #2454):
// control-proxy, protocol, the prototype renderers, the SDK parts, junit-runner and the fixtures.
include(":placeholder")
