// What `observe` reads.
package simee.host

import android.graphics.Rect
import android.view.View
import android.view.ViewGroup
import android.view.accessibility.AccessibilityManager
import android.view.accessibility.AccessibilityNodeInfo

/** The window's nodes as uiautomator dumps them, from the same AccessibilityNodeInfo a device gives. */
class Dump(root: View) {
  private val views = HashMap<Int, View>()
  private val out = StringBuilder("<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation=\"0\">")
  val nodes = ArrayList<Pair<String, Rect>>()

  init {
    index(root)
    // An accessibility tool, which simee is, sees what an app marks as sensitive.
    val manager = root.context.getSystemService(AccessibilityManager::class.java)
    fun tool(on: Boolean) = method(AccessibilityManager::class.java, "setRequestFromAccessibilityTool", 1).on(manager, on)
    tool(true)
    try { write(root.createAccessibilityNodeInfo(), 0) } finally { tool(false) }
    out.append("</hierarchy>")
  }

  private fun index(v: View) {
    views[method(View::class.java, "getAccessibilityViewId", 0).on(v) as Int] = v
    if (v is ViewGroup) for (i in 0 until v.childCount) index(v.getChildAt(i))
  }

  private fun node(id: Long): AccessibilityNodeInfo? {
    val view = views[AccessibilityNodeInfo.getAccessibilityViewId(id)] ?: return null
    val virtual = AccessibilityNodeInfo.getVirtualDescendantId(id)
    val provider = view.accessibilityNodeProvider
    return if (provider != null) provider.createAccessibilityNodeInfo(virtual) else view.createAccessibilityNodeInfo()
  }

  private fun write(n: AccessibilityNodeInfo, index: Int) {
    val b = Rect().also { n.getBoundsInScreen(it) }
    val text = n.text?.toString().orEmpty()
    val description = n.contentDescription?.toString().orEmpty()
    nodes += text.ifEmpty { description } to b
    out.append("<node index=\"$index\"")
    fun attr(k: String, v: Any?) = out.append(" $k=\"${escape(v?.toString().orEmpty())}\"")
    attr("text", text)
    attr("resource-id", n.viewIdResourceName)
    attr("class", n.className)
    attr("package", n.packageName)
    attr("content-desc", description)
    attr("checkable", n.isCheckable)
    @Suppress("DEPRECATION") attr("checked", n.isChecked)
    attr("clickable", n.isClickable)
    attr("enabled", n.isEnabled)
    attr("focusable", n.isFocusable)
    attr("focused", n.isFocused)
    attr("scrollable", n.isScrollable)
    attr("long-clickable", n.isLongClickable)
    attr("password", n.isPassword)
    attr("selected", n.isSelected)
    attr("bounds", "[${b.left},${b.top}][${b.right},${b.bottom}]")
    out.append(">")
    for (i in 0 until n.childCount) node(n.getChildId(i))?.let { write(it, i) }
    out.append("</node>")
  }

  private fun escape(s: String) = s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;").replace("\"", "&quot;").replace("\n", "&#10;")

  override fun toString() = out.toString()
}
