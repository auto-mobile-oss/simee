plugins {
  id("automobile.android-library")
}

android {
  namespace = "dev.jasonpearson.automobile.prototype.map.maplibre"

  defaultConfig { testInstrumentationRunner = null }

  testOptions { unitTests.isIncludeAndroidResources = true }
}

kotlin {
  compilerOptions {
    optIn.add("dev.jasonpearson.automobile.ctrlproxy.prototype.InternalAutoMobilePrototypeApi")
  }
}

// The one place MapLibre Native enters the build (#4098). Only ProtoViewer and the app shell link
// this module; CtrlProxy never does, and PrototypeRuntimeIsolationTest fails if its classpath ever
// holds MapLibre. The renderer in :prototype-compose sees only the PrototypeMapEngine interface.
dependencies {
  api(projects.prototypeCompose)

  implementation(libs.maplibre.android) {
    // Declared by the AAR's POM but referenced by none of its classes; its lint checks would also
    // turn every `Log` call in the app into an error.
    exclude(group = "com.jakewharton.timber", module = "timber")
  }
  implementation(libs.androidx.core)
  implementation(libs.androidx.lifecycle.runtime)
  // The blocked HTTP client MapLibre is handed, so no request leaves the process.
  implementation(libs.okhttp)

  testImplementation(libs.bundles.unit.test)
}
