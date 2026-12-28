// What a waiting process gets ready before it knows its app.
package simee.host

object Preload {
  /**
   * Sets up classes each app's start uses, which also checks their code. Only ones that ask no system service: those
   * answer for an app, and there is none yet.
   */
  fun run() {
    for (name in CLASSES) Class.forName(name)
  }

  private val CLASSES =
    listOf(
      "android.app.ActivityThread", "android.app.Activity", "android.app.Instrumentation", "android.content.pm.PackageParser",
      "android.view.View", "android.view.ViewGroup", "android.view.ViewRootImpl", "android.view.WindowManagerGlobal",
      "com.android.internal.policy.PhoneWindow", "com.android.internal.policy.DecorView", "android.widget.TextView",
      "android.graphics.HardwareRenderer", "android.graphics.RenderNode", "android.graphics.Typeface", "android.animation.ValueAnimator",
    )
}
