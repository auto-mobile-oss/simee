package dev.simee.hostart;

import android.graphics.Rect;
import android.graphics.Region;
import android.view.AccessibilityInteractionController;
import android.view.View;
import android.view.ViewRootImpl;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.IAccessibilityInteractionConnectionCallback;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Proxy;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import org.json.JSONArray;
import org.json.JSONObject;

/**
 * The view tree of the top window as accessibility nodes, read the way an accessibility service
 * reads it: AccessibilityInteractionController, the window's own implementation of
 * IAccessibilityInteractionConnection, answers "the node with this id" with a real
 * AccessibilityNodeInfo (View.createAccessibilityNodeInfo, or the AccessibilityNodeProvider of a
 * view such as Compose's); children are asked for by the ids the parent lists. No knowledge of the
 * app's screens is used.
 */
final class Observe {
  private Observe() {}

  private static final AtomicInteger INTERACTION = new AtomicInteger(1);

  // What simee's UI server asks for: view ids reported, views the framework calls not important
  // included (UiAutomation's FLAG_INCLUDE_NOT_IMPORTANT_VIEWS and FLAG_REPORT_VIEW_IDS).
  private static final int FLAGS = AccessibilityNodeInfo.FLAG_SERVICE_REQUESTS_REPORT_VIEW_IDS
      | AccessibilityNodeInfo.FLAG_SERVICE_REQUESTS_INCLUDE_NOT_IMPORTANT_VIEWS;

  /** The whole tree of the top window as JSON. */
  static JSONObject tree() throws Exception {
    ViewRootImpl root = Input.root();
    AccessibilityInteractionController aic = Main.call(5000, root::getAccessibilityInteractionController);
    View decor = Main.call(5000, root::getView);
    long rootId = AccessibilityNodeInfo.makeNodeId(
        Main.call(5000, decor::getAccessibilityViewId), android.view.accessibility.AccessibilityNodeProvider.HOST_VIEW_ID);
    JSONObject out = new JSONObject();
    int[] count = {0};
    out.put("root", node(aic, rootId, count, 0));
    out.put("nodes", count[0]);
    return out;
  }

  private static JSONObject node(AccessibilityInteractionController aic, long id, int[] count, int depth) throws Exception {
    AccessibilityNodeInfo info = fetch(aic, id);
    if (info == null) return null;
    count[0]++;
    JSONObject o = new JSONObject();
    o.put("class", String.valueOf(info.getClassName()));
    put(o, "text", info.getText());
    put(o, "desc", info.getContentDescription());
    put(o, "hint", info.getHintText());
    put(o, "state", info.getStateDescription());
    put(o, "res", info.getViewIdResourceName());
    put(o, "role", info.getExtras().getCharSequence("AccessibilityNodeInfo.roleDescription"));
    Rect b = new Rect();
    info.getBoundsInScreen(b);
    o.put("bounds", new JSONArray().put(b.left).put(b.top).put(b.right).put(b.bottom));
    o.put("checkable", info.isCheckable());
    o.put("checked", info.isChecked());
    o.put("password", info.isPassword());
    o.put("editable", info.isEditable());
    o.put("clickable", info.isClickable());
    o.put("scrollable", info.isScrollable());
    o.put("enabled", info.isEnabled());
    o.put("focused", info.isFocused());
    o.put("selected", info.isSelected());
    o.put("visible", info.isVisibleToUser());
    int n = info.getChildCount();
    if (n > 0 && depth < 60) {
      JSONArray kids = new JSONArray();
      for (int i = 0; i < n; i++) {
        JSONObject c = node(aic, info.getChildId(i), count, depth + 1);
        if (c != null) kids.put(c);
      }
      o.put("children", kids);
    }
    return o;
  }

  private static void put(JSONObject o, String k, CharSequence v) throws Exception {
    if (v != null && v.length() > 0) o.put(k, v.toString());
  }

  /** One AccessibilityInteractionController round trip, from a thread other than the main one. */
  private static AccessibilityNodeInfo fetch(AccessibilityInteractionController aic, long nodeId) throws Exception {
    int interaction = INTERACTION.getAndIncrement();
    AccessibilityNodeInfo[] result = new AccessibilityNodeInfo[1];
    CountDownLatch done = new CountDownLatch(1);
    InvocationHandler h = (p, m, args) -> {
      switch (m.getName()) {
        case "setFindAccessibilityNodeInfoResult":
          result[0] = (AccessibilityNodeInfo) args[0];
          done.countDown();
          break;
        case "setPrefetchAccessibilityNodeInfoResult":
        case "asBinder":
          break;
        default:
          Log.i("accessibility callback " + m.getName() + " ignored");
      }
      return null;
    };
    IAccessibilityInteractionConnectionCallback cb = (IAccessibilityInteractionConnectionCallback) Proxy.newProxyInstance(
        IAccessibilityInteractionConnectionCallback.class.getClassLoader(),
        new Class<?>[] {IAccessibilityInteractionConnectionCallback.class}, h);
    Main.call(5000, () -> {
      aic.findAccessibilityNodeInfoByAccessibilityIdClientThread(nodeId, new Region(), interaction, cb, FLAGS,
          android.os.Process.myPid(), Thread.currentThread().getId(), null, null, null);
      return null;
    });
    if (!done.await(10, TimeUnit.SECONDS)) throw new IllegalStateException("no accessibility answer for node " + Long.toHexString(nodeId));
    return result[0];
  }

  /** Every node of the tree, flattened, for tests that look nodes up. */
  static List<JSONObject> flatten(JSONObject root) throws Exception {
    List<JSONObject> all = new ArrayList<>();
    ArrayDeque<JSONObject> q = new ArrayDeque<>();
    q.add(root);
    while (!q.isEmpty()) {
      JSONObject n = q.poll();
      all.add(n);
      JSONArray kids = n.optJSONArray("children");
      for (int i = 0; kids != null && i < kids.length(); i++) q.add(kids.getJSONObject(i));
    }
    return all;
  }
}
