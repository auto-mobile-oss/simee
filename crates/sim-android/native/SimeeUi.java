// simee's UI observation server (#2104): the whole accessibility hierarchy of an Android device,
// read through UiAutomation as the shell user, with no APK installed. `crates/sim-android/src/ui.rs`
// builds it with javac and d8 (cached by source hash), pushes it to /data/local/tmp and runs it
// detached with `CLASSPATH=<dex> setsid app_process /system/bin SimeeUi <version>`.
//
// It connects UiAutomation the way AOSP's UiAutomationShellWrapper does (the constructor and
// `connect(int)` are hidden, so they are reached by reflection) with
// FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES, so TalkBack and other services keep running, and
// serves frames on the abstract socket `simee-ui`.
//
// Frames, both ways: a 4-byte big-endian length, then that many bytes of UTF-8 JSON. Requests are
// {"op":"observe"|"watch"|"unwatch"|"ping"|"release"}. Answers carry "t": "observe" (every window
// with its node tree), "diff" (what changed since the frame whose seq is "base"), "pong",
// "released" or "error". `sim_core::a11y::wire` is the Rust side and documents every field.
//
// Watch timing follows AutoMobile's HierarchyDebouncer: a 5 ms quick debounce after an event, a
// 100 ms animation window after an extraction whose structural hash (everything but bounds) didn't
// change, and at most one unsolicited extraction every 250 ms. A diff is pushed only when
// something changed. Accessibility events coalesce: at most one is waiting on the watch thread.
//
// Every watcher holds the frame the server diffs from (`Watch.base`): a watcher that joins gets
// that frame whole, and the base moves only with a diff every watcher gets. Each client has its
// own writer thread and queue, so a client that stops reading stalls nobody else; one that falls
// MAX_QUEUED diffs behind has them dropped and gets the whole screen once it reads again.
//
// Lines on stdout (the log the host polls): "simee-ui ready pid=<pid> api=<sdk> version=<v>", or
// "simee-ui error <code>: <why>" before exiting.

import android.accessibilityservice.AccessibilityServiceInfo;
import android.app.UiAutomation;
import android.graphics.Point;
import android.graphics.Rect;
import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.os.Build;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.os.SystemClock;
import android.util.DisplayMetrics;
import android.util.SparseArray;
import android.view.Display;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;

import java.io.DataInputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.lang.reflect.Constructor;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;

import org.json.JSONObject;

public final class SimeeUi {
    static final String SOCKET = "simee-ui";
    static final String PID_FILE = "/data/local/tmp/simee-ui.pid";
    static final long QUICK_MS = 5;
    static final long ANIMATION_MS = 100;
    static final long INTERVAL_MS = 250;
    /** The largest request accepted; requests are a few bytes. */
    static final int MAX_REQUEST = 64 * 1024;
    static final int MAX_DEPTH = 256;
    /** How many diffs a watcher may fall behind before they are dropped and it is resynced. */
    static final int MAX_QUEUED = 16;
    /** How many replies a client may leave unread before it is dropped. */
    static final int MAX_REPLIES = 64;
    /** How long a `watch` waits for the watch thread, which never blocks on a client. */
    static final long JOIN_LIMIT_MS = 10_000;
    /** How long `release` waits for its answer to be written before the process exits. */
    static final long DRAIN_MS = 1_000;

    // Node flag bits (`sim_core::a11y::wire::flag`).
    static final int CLICKABLE = 1, LONG_CLICKABLE = 1 << 1, FOCUSABLE = 1 << 2, FOCUSED = 1 << 3,
            A11Y_FOCUSED = 1 << 4, SCROLLABLE = 1 << 5, CHECKABLE = 1 << 6, CHECKED = 1 << 7,
            SELECTED = 1 << 8, ENABLED = 1 << 9, PASSWORD = 1 << 10, EDITABLE = 1 << 11,
            VISIBLE = 1 << 12, HEADING = 1 << 13, IMPORTANT = 1 << 14, MULTI_LINE = 1 << 15,
            CONTENT_INVALID = 1 << 16, DISMISSABLE = 1 << 17, CONTEXT_CLICKABLE = 1 << 18,
            SCREEN_READER_FOCUSABLE = 1 << 19, SHOWING_HINT = 1 << 20, TEXT_ENTRY_KEY = 1 << 21;

    static UiAutomation ua;
    static final Object EXTRACT = new Object();
    static final AtomicLong SEQ = new AtomicLong();
    static final Map<Integer, String> ACTIONS = new HashMap<>();
    static Method sourceNodeId;
    static Handler work;
    static final CopyOnWriteArrayList<Client> watchers = new CopyOnWriteArrayList<>();
    /** An `onEvent` is posted and hasn't run: further events need no other. */
    static final AtomicBoolean EVENT_POSTED = new AtomicBoolean();

    public static void main(String[] args) {
        String version = args.length > 0 ? args[0] : "dev";
        // A crash on any thread (UiAutomation's included) is a line the host reads, not a hang.
        Thread.setDefaultUncaughtExceptionHandler((thread, e) -> fail("crash", "thread " + thread.getName() + ": " + describe(e), 5));
        // AccessibilityInteractionClient makes its handler on the main looper, which app_process
        // doesn't prepare; the main thread loops it once everything is set up.
        Looper.prepareMainLooper();
        LocalServerSocket server;
        try {
            server = new LocalServerSocket(SOCKET);
        } catch (IOException e) {
            fail("socket", "the abstract socket @" + SOCKET + " is taken: another simee-ui server is running (" + e.getMessage() + ")", 4);
            return;
        }
        HandlerThread a11y = new HandlerThread("simee-ui-a11y");
        a11y.start();
        try {
            ua = connect(a11y.getLooper());
        } catch (Throwable t) {
            String why = describe(t);
            boolean busy = why.contains("already registered");
            fail(busy ? "busy" : "connect", busy
                    ? "another UiAutomation client holds the device's accessibility connection (uiautomator, an instrumentation test, or another simee-ui): " + why
                    : "UiAutomation didn't connect: " + why, busy ? 3 : 2);
            return;
        }
        AccessibilityServiceInfo info = ua.getServiceInfo();
        info.flags |= AccessibilityServiceInfo.FLAG_RETRIEVE_INTERACTIVE_WINDOWS
                | AccessibilityServiceInfo.FLAG_REPORT_VIEW_IDS
                | AccessibilityServiceInfo.FLAG_INCLUDE_NOT_IMPORTANT_VIEWS;
        info.eventTypes = AccessibilityEvent.TYPES_ALL_MASK;
        ua.setServiceInfo(info);
        initActions();
        try {
            sourceNodeId = AccessibilityNodeInfo.class.getDeclaredMethod("getSourceNodeId");
            sourceNodeId.setAccessible(true);
        } catch (Throwable t) {
            sourceNodeId = null;
        }
        HandlerThread watch = new HandlerThread("simee-ui-watch");
        watch.start();
        work = new Handler(watch.getLooper());
        ua.setOnAccessibilityEventListener(new UiAutomation.OnAccessibilityEventListener() {
            @Override
            public void onAccessibilityEvent(AccessibilityEvent event) {
                if (!watchers.isEmpty() && EVENT_POSTED.compareAndSet(false, true)) {
                    work.post(Watch::onEvent);
                }
            }
        });
        writePidFile(version);
        System.out.println("simee-ui ready pid=" + android.os.Process.myPid() + " api=" + Build.VERSION.SDK_INT + " version=" + version);
        System.out.flush();
        Thread acceptor = new Thread(() -> serve(server), "simee-ui-accept");
        acceptor.setDaemon(true);
        acceptor.start();
        Looper.loop();
    }

    static void serve(LocalServerSocket server) {
        int failures = 0;
        while (true) {
            try {
                LocalSocket socket = server.accept();
                failures = 0;
                Client c = new Client(socket);
                Thread t = new Thread(c, "simee-ui-client");
                t.setDaemon(true);
                t.start();
            } catch (IOException e) {
                // Backs off (10 ms doubling to 1 s) and logs the 1st, 2nd, 4th... failure in a row,
                // so an accept that keeps failing neither spins nor floods the log.
                failures++;
                if ((failures & (failures - 1)) == 0) {
                    System.out.println("simee-ui accept failed (" + failures + " in a row): " + e.getMessage());
                    System.out.flush();
                }
                SystemClock.sleep(Math.min(1000L, 10L << Math.min(failures - 1, 7)));
            }
        }
    }

    static void fail(String code, String why, int status) {
        System.out.println("simee-ui error " + code + ": " + why.replace('\n', ' '));
        System.out.flush();
        System.exit(status);
    }

    static String describe(Throwable t) {
        Throwable root = t;
        while (root.getCause() != null && root.getCause() != root) {
            root = root.getCause();
        }
        String msg = root.getMessage();
        return root.getClass().getSimpleName() + (msg == null ? "" : ": " + msg);
    }

    /** `new UiAutomation(looper, new UiAutomationConnection())` then `connect(flags)`. */
    static UiAutomation connect(Looper looper) throws Exception {
        Class<?> connectionClass = Class.forName("android.app.UiAutomationConnection");
        Class<?> connectionIface = Class.forName("android.app.IUiAutomationConnection");
        Constructor<?> cc = connectionClass.getDeclaredConstructor();
        cc.setAccessible(true);
        Object connection = cc.newInstance();
        Constructor<UiAutomation> uc = UiAutomation.class.getDeclaredConstructor(Looper.class, connectionIface);
        uc.setAccessible(true);
        UiAutomation automation = uc.newInstance(looper, connection);
        Method connect = UiAutomation.class.getDeclaredMethod("connect", int.class);
        connect.setAccessible(true);
        connect.invoke(automation, UiAutomation.FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES);
        return automation;
    }

    static void release() {
        try {
            Method disconnect = UiAutomation.class.getDeclaredMethod("disconnect");
            disconnect.setAccessible(true);
            disconnect.invoke(ua);
        } catch (Throwable ignored) {
            // The process exits next; the system drops the connection when it does.
        }
        new File(PID_FILE).delete();
        System.out.flush();
        System.exit(0);
    }

    static void writePidFile(String version) {
        try (FileOutputStream out = new FileOutputStream(PID_FILE)) {
            out.write((android.os.Process.myPid() + " " + version + "\n").getBytes(StandardCharsets.UTF_8));
        } catch (IOException e) {
            System.out.println("simee-ui couldn't write " + PID_FILE + ": " + e.getMessage());
        }
    }

    static void initActions() {
        put(AccessibilityNodeInfo.ACTION_FOCUS, "focus");
        put(AccessibilityNodeInfo.ACTION_CLEAR_FOCUS, "clear_focus");
        put(AccessibilityNodeInfo.ACTION_SELECT, "select");
        put(AccessibilityNodeInfo.ACTION_CLEAR_SELECTION, "clear_selection");
        put(AccessibilityNodeInfo.ACTION_CLICK, "click");
        put(AccessibilityNodeInfo.ACTION_LONG_CLICK, "long_click");
        put(AccessibilityNodeInfo.ACTION_ACCESSIBILITY_FOCUS, "accessibility_focus");
        put(AccessibilityNodeInfo.ACTION_CLEAR_ACCESSIBILITY_FOCUS, "clear_accessibility_focus");
        put(AccessibilityNodeInfo.ACTION_NEXT_AT_MOVEMENT_GRANULARITY, "next_at_movement_granularity");
        put(AccessibilityNodeInfo.ACTION_PREVIOUS_AT_MOVEMENT_GRANULARITY, "previous_at_movement_granularity");
        put(AccessibilityNodeInfo.ACTION_NEXT_HTML_ELEMENT, "next_html_element");
        put(AccessibilityNodeInfo.ACTION_PREVIOUS_HTML_ELEMENT, "previous_html_element");
        put(AccessibilityNodeInfo.ACTION_SCROLL_FORWARD, "scroll_forward");
        put(AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD, "scroll_backward");
        put(AccessibilityNodeInfo.ACTION_COPY, "copy");
        put(AccessibilityNodeInfo.ACTION_PASTE, "paste");
        put(AccessibilityNodeInfo.ACTION_CUT, "cut");
        put(AccessibilityNodeInfo.ACTION_SET_SELECTION, "set_selection");
        put(AccessibilityNodeInfo.ACTION_EXPAND, "expand");
        put(AccessibilityNodeInfo.ACTION_COLLAPSE, "collapse");
        put(AccessibilityNodeInfo.ACTION_DISMISS, "dismiss");
        put(AccessibilityNodeInfo.ACTION_SET_TEXT, "set_text");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_SHOW_ON_SCREEN, "show_on_screen");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_TO_POSITION, "scroll_to_position");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_UP, "scroll_up");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_LEFT, "scroll_left");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_DOWN, "scroll_down");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_RIGHT, "scroll_right");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_CONTEXT_CLICK, "context_click");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_SET_PROGRESS, "set_progress");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_MOVE_WINDOW, "move_window");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_SHOW_TOOLTIP, "show_tooltip");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_HIDE_TOOLTIP, "hide_tooltip");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_PAGE_UP, "page_up");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_PAGE_DOWN, "page_down");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_PAGE_LEFT, "page_left");
        put(AccessibilityNodeInfo.AccessibilityAction.ACTION_PAGE_RIGHT, "page_right");
        if (Build.VERSION.SDK_INT >= 30) {
            put(AccessibilityNodeInfo.AccessibilityAction.ACTION_PRESS_AND_HOLD, "press_and_hold");
            put(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER, "ime_enter");
        }
        if (Build.VERSION.SDK_INT >= 32) {
            put(AccessibilityNodeInfo.AccessibilityAction.ACTION_DRAG_START, "drag_start");
            put(AccessibilityNodeInfo.AccessibilityAction.ACTION_DRAG_DROP, "drag_drop");
            put(AccessibilityNodeInfo.AccessibilityAction.ACTION_DRAG_CANCEL, "drag_cancel");
        }
        if (Build.VERSION.SDK_INT >= 33) {
            put(AccessibilityNodeInfo.AccessibilityAction.ACTION_SHOW_TEXT_SUGGESTIONS, "show_text_suggestions");
        }
        if (Build.VERSION.SDK_INT >= 34) {
            put(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_IN_DIRECTION, "scroll_in_direction");
        }
    }

    static void put(int id, String name) {
        ACTIONS.put(id, name);
    }

    static void put(AccessibilityNodeInfo.AccessibilityAction action, String name) {
        ACTIONS.put(action.getId(), name);
    }

    // ---- Extraction --------------------------------------------------------------------------

    static final class Node {
        final String key;
        /** The node's own fields as JSON members, no braces and no children. */
        String fields;
        final List<String> kids = new ArrayList<>();

        Node(String key) {
            this.key = key;
        }
    }

    static final class Win {
        int id;
        /** The window's own fields as JSON members, no braces and no root. */
        String meta;
        String root;
        final LinkedHashMap<String, Node> nodes = new LinkedHashMap<>();
    }

    static final class Obs {
        long seq;
        long up;
        long ms;
        String displays;
        String focus;
        String ime;
        long hash;
        final List<Win> windows = new ArrayList<>();
    }

    /** The extraction in progress: focus found so far and the structural hash. */
    static final class Walk {
        String inputFocus;
        String a11yFocus;
        long hash = 0xcbf29ce484222325L;
        final HashSet<String> keys = new HashSet<>();

        void mix(String s) {
            for (int i = 0; i < s.length(); i++) {
                hash = (hash ^ s.charAt(i)) * 0x100000001b3L;
            }
            hash = (hash ^ 0xff) * 0x100000001b3L;
        }
    }

    static Obs extract() {
        synchronized (EXTRACT) {
            long start = SystemClock.uptimeMillis();
            Obs obs = new Obs();
            Walk walk = new Walk();
            List<AccessibilityWindowInfo> windows = new ArrayList<>();
            List<Integer> displayOf = new ArrayList<>();
            if (Build.VERSION.SDK_INT >= 30) {
                SparseArray<List<AccessibilityWindowInfo>> all = ua.getWindowsOnAllDisplays();
                for (int i = 0; i < all.size(); i++) {
                    for (AccessibilityWindowInfo w : all.valueAt(i)) {
                        windows.add(w);
                        displayOf.add(all.keyAt(i));
                    }
                }
            } else {
                for (AccessibilityWindowInfo w : ua.getWindows()) {
                    windows.add(w);
                    displayOf.add(Display.DEFAULT_DISPLAY);
                }
            }
            String ime = null;
            for (int i = 0; i < windows.size(); i++) {
                AccessibilityWindowInfo w = windows.get(i);
                Win win = new Win();
                win.id = w.getId();
                if (w.getType() == AccessibilityWindowInfo.TYPE_INPUT_METHOD) {
                    ime = Integer.toString(win.id);
                }
                AccessibilityNodeInfo root = null;
                try {
                    root = w.getRoot();
                } catch (RuntimeException e) {
                    root = null;
                }
                String pkg = root != null && root.getPackageName() != null ? root.getPackageName().toString() : null;
                Rect b = new Rect();
                w.getBoundsInScreen(b);
                J j = new J();
                j.num("id", win.id).str("type", windowType(w.getType())).num("layer", w.getLayer());
                j.bounds("b", b).bool("active", w.isActive()).bool("focused", w.isFocused());
                j.num("display", displayOf.get(i)).str("pkg", pkg);
                CharSequence title = w.getTitle();
                j.str("title", title == null ? null : title.toString());
                if (w.isAccessibilityFocused()) {
                    j.bool("a11y_focused", true);
                }
                if (w.isInPictureInPictureMode()) {
                    j.bool("pip", true);
                }
                win.meta = j.body();
                walk.mix(win.meta.replace(boundsOf(b), ""));
                walk.keys.clear();
                if (root != null) {
                    win.root = visit(root, win, walk, "0", 0);
                }
                obs.windows.add(win);
            }
            obs.ime = ime;
            J focus = new J();
            focus.raw("input", walk.inputFocus).raw("a11y", walk.a11yFocus);
            obs.focus = "{" + focus.body() + "}";
            obs.displays = displays(obs);
            obs.hash = walk.hash;
            obs.up = SystemClock.uptimeMillis();
            obs.ms = obs.up - start;
            obs.seq = SEQ.incrementAndGet();
            return obs;
        }
    }

    static String windowType(int type) {
        switch (type) {
            case AccessibilityWindowInfo.TYPE_APPLICATION: return "application";
            case AccessibilityWindowInfo.TYPE_INPUT_METHOD: return "input_method";
            case AccessibilityWindowInfo.TYPE_SYSTEM: return "system";
            case AccessibilityWindowInfo.TYPE_ACCESSIBILITY_OVERLAY: return "accessibility_overlay";
            case AccessibilityWindowInfo.TYPE_SPLIT_SCREEN_DIVIDER: return "split_screen_divider";
            case 6: return "magnification_overlay";
            default: return "unknown_" + type;
        }
    }

    /** The node's key: its source node id (the view's accessibility id and virtual id), stable for as long as the view lives; its path when that can't be read. */
    static String keyOf(AccessibilityNodeInfo n, String path, Walk walk) {
        String key = null;
        if (sourceNodeId != null) {
            try {
                key = Long.toHexString((Long) sourceNodeId.invoke(n));
            } catch (Throwable t) {
                key = null;
            }
        }
        if (key == null) {
            key = "p" + path;
        }
        String unique = key;
        for (int i = 1; !walk.keys.add(unique); i++) {
            unique = key + "#" + i;
        }
        return unique;
    }

    static String visit(AccessibilityNodeInfo n, Win win, Walk walk, String path, int depth) {
        String key = keyOf(n, path, walk);
        Node node = new Node(key);
        win.nodes.put(key, node);
        String ref = "{\"w\":" + win.id + ",\"k\":\"" + key + "\"}";
        if (n.isFocused() && walk.inputFocus == null) {
            walk.inputFocus = ref;
        }
        if (n.isAccessibilityFocused() && walk.a11yFocus == null) {
            walk.a11yFocus = ref;
        }
        Rect b = new Rect();
        n.getBoundsInScreen(b);
        J j = new J();
        j.str("k", key);
        j.str("cls", cs(n.getClassName()));
        j.str("text", cs(n.getText()));
        j.str("desc", cs(n.getContentDescription()));
        if (Build.VERSION.SDK_INT >= 26) {
            j.str("hint", cs(n.getHintText()));
        }
        j.str("id", n.getViewIdResourceName());
        j.str("err", cs(n.getError()));
        if (Build.VERSION.SDK_INT >= 30) {
            j.str("sd", cs(n.getStateDescription()));
        }
        if (Build.VERSION.SDK_INT >= 28) {
            j.str("pane", cs(n.getPaneTitle()));
            j.str("tip", cs(n.getTooltipText()));
        }
        if (Build.VERSION.SDK_INT >= 33) {
            j.str("uid", n.getUniqueId());
        }
        CharSequence pkg = n.getPackageName();
        if (pkg != null && !pkg.toString().equals(nodePkgOfWindow(win))) {
            j.str("pkg", pkg.toString());
        }
        j.num("f", flags(n));
        List<AccessibilityNodeInfo.AccessibilityAction> actions = n.getActionList();
        if (actions != null && !actions.isEmpty()) {
            StringBuilder a = new StringBuilder("[");
            for (AccessibilityNodeInfo.AccessibilityAction action : actions) {
                String name = ACTIONS.get(action.getId());
                if (name == null) {
                    CharSequence label = action.getLabel();
                    name = "custom:" + (label == null ? Integer.toString(action.getId()) : label.toString());
                }
                if (a.length() > 1) {
                    a.append(',');
                }
                J.quote(a, name);
            }
            j.raw("a", a.append(']').toString());
        }
        AccessibilityNodeInfo.RangeInfo range = n.getRangeInfo();
        if (range != null) {
            j.raw("range", "[" + range.getType() + "," + num(range.getMin()) + "," + num(range.getMax()) + "," + num(range.getCurrent()) + "]");
        }
        AccessibilityNodeInfo.CollectionInfo coll = n.getCollectionInfo();
        if (coll != null) {
            j.raw("coll", "[" + coll.getRowCount() + "," + coll.getColumnCount() + "," + (coll.isHierarchical() ? 1 : 0) + "," + coll.getSelectionMode() + "]");
        }
        AccessibilityNodeInfo.CollectionItemInfo item = n.getCollectionItemInfo();
        if (item != null) {
            j.raw("item", "[" + item.getRowIndex() + "," + item.getRowSpan() + "," + item.getColumnIndex() + "," + item.getColumnSpan() + ","
                    + (item.isHeading() ? 1 : 0) + "," + (item.isSelected() ? 1 : 0) + "]");
        }
        if (n.getInputType() != 0) {
            j.num("it", n.getInputType());
        }
        if (n.getLiveRegion() != 0) {
            j.num("lr", n.getLiveRegion());
        }
        if (n.getMaxTextLength() > 0) {
            j.num("max", n.getMaxTextLength());
        }
        if (n.getDrawingOrder() != 0) {
            j.num("z", n.getDrawingOrder());
        }
        String structural = j.body();
        walk.mix(structural);
        j.bounds("b", b);
        node.fields = j.body();
        if (depth < MAX_DEPTH) {
            int count = n.getChildCount();
            for (int i = 0; i < count; i++) {
                AccessibilityNodeInfo child;
                try {
                    child = n.getChild(i);
                } catch (RuntimeException e) {
                    child = null;
                }
                if (child == null) {
                    continue;
                }
                node.kids.add(visit(child, win, walk, path + "." + i, depth + 1));
                recycle(child);
            }
        }
        walk.mix("/" + node.kids.size());
        return key;
    }

    /** The package the window's root has: a node only says its own when it differs. */
    static String nodePkgOfWindow(Win win) {
        int at = win.meta.indexOf("\"pkg\":\"");
        if (at < 0) {
            return null;
        }
        int start = at + 7;
        int end = win.meta.indexOf('"', start);
        return end < 0 ? null : win.meta.substring(start, end);
    }

    @SuppressWarnings("deprecation")
    static void recycle(AccessibilityNodeInfo n) {
        if (Build.VERSION.SDK_INT < 33) {
            n.recycle();
        }
    }

    @SuppressWarnings("deprecation")
    static int flags(AccessibilityNodeInfo n) {
        int f = 0;
        if (n.isClickable()) f |= CLICKABLE;
        if (n.isLongClickable()) f |= LONG_CLICKABLE;
        if (n.isFocusable()) f |= FOCUSABLE;
        if (n.isFocused()) f |= FOCUSED;
        if (n.isAccessibilityFocused()) f |= A11Y_FOCUSED;
        if (n.isScrollable()) f |= SCROLLABLE;
        if (n.isCheckable()) f |= CHECKABLE;
        if (n.isChecked()) f |= CHECKED;
        if (n.isSelected()) f |= SELECTED;
        if (n.isEnabled()) f |= ENABLED;
        if (n.isPassword()) f |= PASSWORD;
        if (n.isEditable()) f |= EDITABLE;
        if (n.isVisibleToUser()) f |= VISIBLE;
        if (Build.VERSION.SDK_INT >= 28 && n.isHeading()) f |= HEADING;
        if (n.isImportantForAccessibility()) f |= IMPORTANT;
        if (n.isMultiLine()) f |= MULTI_LINE;
        if (n.isContentInvalid()) f |= CONTENT_INVALID;
        if (n.isDismissable()) f |= DISMISSABLE;
        if (n.isContextClickable()) f |= CONTEXT_CLICKABLE;
        if (Build.VERSION.SDK_INT >= 28 && n.isScreenReaderFocusable()) f |= SCREEN_READER_FOCUSABLE;
        if (Build.VERSION.SDK_INT >= 26 && n.isShowingHintText()) f |= SHOWING_HINT;
        if (Build.VERSION.SDK_INT >= 29 && n.isTextEntryKey()) f |= TEXT_ENTRY_KEY;
        return f;
    }

    static String cs(CharSequence s) {
        return s == null ? null : s.toString();
    }

    static String num(float f) {
        if (Float.isNaN(f) || Float.isInfinite(f)) {
            return "0";
        }
        if (f == Math.rint(f) && Math.abs(f) < 1e9) {
            return Long.toString((long) f);
        }
        return Float.toString(f);
    }

    static String boundsOf(Rect b) {
        return "\"b\":[" + b.left + "," + b.top + "," + b.right + "," + b.bottom + "]";
    }

    /** Every display a window is on, and the default one: id, real size, rotation, density. */
    static String displays(Obs obs) {
        HashSet<Integer> ids = new HashSet<>();
        ids.add(Display.DEFAULT_DISPLAY);
        try {
            Class<?> global = Class.forName("android.hardware.display.DisplayManagerGlobal");
            Object dm = global.getMethod("getInstance").invoke(null);
            for (int id : (int[]) global.getMethod("getDisplayIds").invoke(dm)) {
                ids.add(id);
            }
            StringBuilder out = new StringBuilder("[");
            Method real = global.getMethod("getRealDisplay", int.class);
            for (int id : ids) {
                Display d = (Display) real.invoke(dm, id);
                if (d == null) {
                    continue;
                }
                Point size = new Point();
                d.getRealSize(size);
                DisplayMetrics m = new DisplayMetrics();
                d.getRealMetrics(m);
                J j = new J();
                j.num("id", id).num("w", size.x).num("h", size.y).num("rot", d.getRotation()).num("dpi", m.densityDpi).str("name", d.getName());
                if (out.length() > 1) {
                    out.append(',');
                }
                out.append('{').append(j.body()).append('}');
            }
            return out.append(']').toString();
        } catch (Throwable t) {
            return "[]";
        }
    }

    // ---- Frames ------------------------------------------------------------------------------

    static String head(String type, Obs s) {
        return "\"t\":\"" + type + "\",\"seq\":" + s.seq + ",\"up\":" + s.up + ",\"ms\":" + s.ms + ",\"api\":" + Build.VERSION.SDK_INT
                + ",\"displays\":" + s.displays + ",\"focus\":" + s.focus + ",\"ime\":" + (s.ime == null ? "null" : s.ime);
    }

    static String full(Obs s) {
        StringBuilder out = new StringBuilder("{").append(head("observe", s)).append(",\"windows\":[");
        for (int i = 0; i < s.windows.size(); i++) {
            Win w = s.windows.get(i);
            if (i > 0) {
                out.append(',');
            }
            out.append('{').append(w.meta).append(",\"root\":");
            if (w.root == null) {
                out.append("null");
            } else {
                tree(out, w, w.root);
            }
            out.append('}');
        }
        return out.append("]}").toString();
    }

    static void tree(StringBuilder out, Win w, String key) {
        Node n = w.nodes.get(key);
        out.append('{').append(n.fields);
        if (!n.kids.isEmpty()) {
            out.append(",\"c\":[");
            for (int i = 0; i < n.kids.size(); i++) {
                if (i > 0) {
                    out.append(',');
                }
                tree(out, w, n.kids.get(i));
            }
            out.append(']');
        }
        out.append('}');
    }

    /** What changed from `a` to `b`, or null when nothing did. */
    static String diff(Obs a, Obs b) {
        Map<Integer, Win> before = new HashMap<>();
        for (Win w : a.windows) {
            before.put(w.id, w);
        }
        StringBuilder windows = new StringBuilder();
        StringBuilder nodes = new StringBuilder();
        StringBuilder drop = new StringBuilder();
        StringBuilder order = new StringBuilder();
        HashSet<Integer> present = new HashSet<>();
        for (Win w : b.windows) {
            present.add(w.id);
            if (order.length() > 0) {
                order.append(',');
            }
            order.append(w.id);
            Win old = before.get(w.id);
            boolean metaChanged = old == null || !old.meta.equals(w.meta) || !eq(old.root, w.root);
            if (metaChanged) {
                comma(windows).append('{').append(w.meta).append(",\"r\":");
                if (w.root == null) {
                    windows.append("null");
                } else {
                    J.quote(windows, w.root);
                }
                windows.append('}');
            }
            for (Node n : w.nodes.values()) {
                Node was = old == null ? null : old.nodes.get(n.key);
                if (was != null && was.fields.equals(n.fields) && was.kids.equals(n.kids)) {
                    continue;
                }
                comma(nodes).append("{\"w\":").append(w.id).append(',').append(n.fields).append(",\"ck\":[");
                for (int i = 0; i < n.kids.size(); i++) {
                    if (i > 0) {
                        nodes.append(',');
                    }
                    J.quote(nodes, n.kids.get(i));
                }
                nodes.append("]}");
            }
            if (old != null) {
                for (String key : old.nodes.keySet()) {
                    if (!w.nodes.containsKey(key)) {
                        comma(drop).append("{\"w\":").append(w.id).append(",\"k\":");
                        J.quote(drop, key);
                        drop.append('}');
                    }
                }
            }
        }
        StringBuilder gone = new StringBuilder();
        for (Win w : a.windows) {
            if (!present.contains(w.id)) {
                comma(gone).append(w.id);
            }
        }
        boolean orderChanged = a.windows.size() != b.windows.size();
        for (int i = 0; !orderChanged && i < b.windows.size(); i++) {
            orderChanged = a.windows.get(i).id != b.windows.get(i).id;
        }
        boolean headChanged = !a.focus.equals(b.focus) || !eq(a.ime, b.ime) || !a.displays.equals(b.displays);
        if (windows.length() == 0 && nodes.length() == 0 && drop.length() == 0 && gone.length() == 0 && !orderChanged && !headChanged) {
            return null;
        }
        return "{" + head("diff", b) + ",\"base\":" + a.seq + ",\"order\":[" + order + "],\"windows\":[" + windows + "],\"gone\":[" + gone
                + "],\"nodes\":[" + nodes + "],\"drop\":[" + drop + "]}";
    }

    static StringBuilder comma(StringBuilder sb) {
        if (sb.length() > 0) {
            sb.append(',');
        }
        return sb;
    }

    static boolean eq(String a, String b) {
        return a == null ? b == null : a.equals(b);
    }

    // ---- Watching ----------------------------------------------------------------------------

    /** The watch stream's state, touched only on the `work` thread. */
    static final class Watch {
        static Obs base;
        static long lastHash;
        static boolean pending;
        static boolean scheduled;
        static boolean animating;
        static long animationEnd;
        static long lastStart = -1;

        static void onEvent() {
            EVENT_POSTED.set(false);
            if (watchers.isEmpty()) {
                return;
            }
            long now = SystemClock.uptimeMillis();
            if (animating && now >= animationEnd) {
                animating = false;
            }
            pending = true;
            schedule();
        }

        static void schedule() {
            if (scheduled || !pending || watchers.isEmpty()) {
                return;
            }
            long now = SystemClock.uptimeMillis();
            long elapsed = lastStart < 0 ? INTERVAL_MS : now - lastStart;
            long wait = Math.max(QUICK_MS, INTERVAL_MS - elapsed);
            if (animating) {
                wait = Math.max(wait, animationEnd - now);
            }
            scheduled = true;
            work.postDelayed(Watch::fire, wait);
        }

        static void fire() {
            scheduled = false;
            pending = false;
            if (watchers.isEmpty()) {
                return;
            }
            lastStart = SystemClock.uptimeMillis();
            Obs s;
            try {
                s = extract();
            } catch (RuntimeException e) {
                broadcast(error("extract", describe(e)));
                schedule();
                return;
            }
            if (s.hash == lastHash) {
                animating = true;
                animationEnd = SystemClock.uptimeMillis() + ANIMATION_MS;
            } else {
                animating = false;
                lastHash = s.hash;
            }
            String d = base == null ? null : diff(base, s);
            if (d != null) {
                base = s;
                broadcast(d);
            }
            schedule();
        }

        /**
         * A watcher joins, or rejoins to resync: it gets the whole screen as of the frame the other
         * watchers hold, so the diffs they get keep following. When the screen changed, they get the
         * diff to it first and everyone moves on; when it didn't, the base stays where it is (an
         * extraction counts a new seq, and moving the base to it would leave them a frame behind).
         */
        static void join(Client c) {
            if (c.closed || !c.watching) {
                return;
            }
            watchers.remove(c);
            Obs s;
            try {
                s = extract();
            } catch (RuntimeException e) {
                c.send(error("extract", describe(e)));
                return;
            }
            if (base == null || watchers.isEmpty()) {
                base = s;
            } else {
                String d = diff(base, s);
                if (d != null) {
                    base = s;
                    broadcast(d);
                }
            }
            lastHash = s.hash;
            if (c.send(full(base))) {
                watchers.addIfAbsent(c);
            }
        }

        /** To every watcher, never blocking: one that is gone or too far behind leaves the list. */
        static void broadcast(String frame) {
            for (Client c : watchers) {
                if (!c.push(frame)) {
                    watchers.remove(c);
                }
            }
        }
    }

    static String error(String code, String msg) {
        StringBuilder sb = new StringBuilder("{\"t\":\"error\",\"code\":");
        J.quote(sb, code);
        sb.append(",\"msg\":");
        J.quote(sb, msg);
        return sb.append('}').toString();
    }

    // ---- Clients -----------------------------------------------------------------------------

    static final class Client implements Runnable {
        /** A frame waiting for the writer; `watch` frames may be dropped, replies never. */
        static final class Frame {
            final String json;
            final boolean watch;

            Frame(String json, boolean watch) {
                this.json = json;
                this.watch = watch;
            }
        }

        final LocalSocket socket;
        OutputStream out;
        volatile boolean closed;
        /** Set by `watch`, cleared by `unwatch` and on disconnect: whether a resync rejoins. */
        volatile boolean watching;
        // Guarded by `this`.
        private final ArrayDeque<Frame> queue = new ArrayDeque<>();
        private int queuedWatch;
        /** Its queued diffs were dropped: it rejoins once the queue drains. */
        private boolean resync;
        /** The writer is writing a frame it took off the queue. */
        private boolean writing;
        /** The reader stopped: the writer writes what is queued, then closes. */
        private boolean ended;

        Client(LocalSocket socket) {
            this.socket = socket;
        }

        /** A reply, queued in order. False when the client is gone, or left too many unread. */
        synchronized boolean send(String json) {
            if (closed) {
                return false;
            }
            if (queue.size() >= MAX_REPLIES + MAX_QUEUED) {
                close();
                return false;
            }
            queue.add(new Frame(json, false));
            notifyAll();
            return true;
        }

        /**
         * A watch frame, queued without blocking. False when the client is gone, or MAX_QUEUED
         * diffs behind: those are dropped, and it rejoins (the whole screen) once it reads again.
         */
        synchronized boolean push(String json) {
            if (closed) {
                return false;
            }
            if (queuedWatch >= MAX_QUEUED) {
                queue.removeIf(f -> f.watch);
                queuedWatch = 0;
                resync = true;
                notifyAll();
                return false;
            }
            queue.add(new Frame(json, true));
            queuedWatch++;
            notifyAll();
            return true;
        }

        /** Waits up to `ms` for everything queued to be written. */
        synchronized void drain(long ms) {
            long end = SystemClock.uptimeMillis() + ms;
            try {
                while (!closed && (writing || !queue.isEmpty())) {
                    long left = end - SystemClock.uptimeMillis();
                    if (left <= 0) {
                        return;
                    }
                    wait(left);
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }

        synchronized void close() {
            closed = true;
            queue.clear();
            notifyAll();
            try {
                socket.close();
            } catch (IOException ignored) {
                // Already closed.
            }
        }

        /** The writer thread: the queue to the socket, in order; the only thread that writes. */
        void write() {
            try {
                while (true) {
                    Frame f = null;
                    synchronized (this) {
                        while (!closed && queue.isEmpty() && !resync && !ended) {
                            wait();
                        }
                        if (closed) {
                            return;
                        }
                        if (!queue.isEmpty()) {
                            f = queue.poll();
                            if (f.watch) {
                                queuedWatch--;
                            }
                            writing = true;
                        } else if (resync) {
                            resync = false;
                        } else {
                            return;
                        }
                    }
                    if (f == null) {
                        if (watching) {
                            work.post(() -> Watch.join(this));
                        }
                        continue;
                    }
                    byte[] body = J.utf8(f.json);
                    byte[] len = {(byte) (body.length >>> 24), (byte) (body.length >>> 16), (byte) (body.length >>> 8), (byte) body.length};
                    out.write(len);
                    out.write(body);
                    out.flush();
                    synchronized (this) {
                        writing = false;
                        notifyAll();
                    }
                }
            } catch (IOException | InterruptedException e) {
                // The peer went away.
            } finally {
                close();
            }
        }

        @Override
        public void run() {
            Thread writer = null;
            try {
                out = socket.getOutputStream();
                writer = new Thread(this::write, "simee-ui-writer");
                writer.setDaemon(true);
                writer.start();
                DataInputStream in = new DataInputStream(socket.getInputStream());
                while (!closed) {
                    int len = in.readInt();
                    if (len < 0 || len > MAX_REQUEST) {
                        send(error("bad_request", "a request frame of " + len + " bytes; the largest is " + MAX_REQUEST));
                        break;
                    }
                    byte[] body = new byte[len];
                    in.readFully(body);
                    String op;
                    try {
                        op = new JSONObject(new String(body, StandardCharsets.UTF_8)).optString("op", "");
                    } catch (Exception e) {
                        send(error("bad_request", "a request isn't a JSON object: " + e.getMessage()));
                        continue;
                    }
                    handle(op);
                }
            } catch (IOException e) {
                // The peer went away.
            } finally {
                watching = false;
                watchers.remove(this);
                if (writer == null) {
                    close();
                } else {
                    synchronized (this) {
                        ended = true;
                        notifyAll();
                    }
                }
            }
        }

        void handle(String op) {
            switch (op) {
                case "observe":
                    try {
                        send(full(extract()));
                    } catch (RuntimeException e) {
                        send(error("extract", describe(e)));
                    }
                    break;
                case "watch": {
                    // On the watch thread, which never blocks on a client; waited for so that the
                    // whole frame goes out before the answer to any later request.
                    watching = true;
                    final CountDownLatch joined = new CountDownLatch(1);
                    work.post(() -> {
                        try {
                            Watch.join(this);
                        } finally {
                            joined.countDown();
                        }
                    });
                    try {
                        if (!joined.await(JOIN_LIMIT_MS, TimeUnit.MILLISECONDS)) {
                            watching = false;
                            send(error("timeout", "the watch thread didn't take the watch within " + JOIN_LIMIT_MS + " ms"));
                        }
                    } catch (InterruptedException e) {
                        Thread.currentThread().interrupt();
                    }
                    break;
                }
                case "unwatch":
                    watching = false;
                    watchers.remove(this);
                    send("{\"t\":\"unwatched\"}");
                    break;
                case "ping":
                    send("{\"t\":\"pong\",\"up\":" + SystemClock.uptimeMillis() + "}");
                    break;
                case "release":
                    send("{\"t\":\"released\"}");
                    drain(DRAIN_MS);
                    release();
                    break;
                default:
                    send(error("bad_request", "unknown op `" + op + "`: observe, watch, unwatch, ping, release"));
            }
        }
    }

    // ---- JSON --------------------------------------------------------------------------------

    /** Writes JSON object members; null strings are left out. */
    static final class J {
        final StringBuilder sb = new StringBuilder();

        J key(String k) {
            if (sb.length() > 0) {
                sb.append(',');
            }
            sb.append('"').append(k).append("\":");
            return this;
        }

        J str(String k, String v) {
            if (v != null) {
                key(k);
                quote(sb, v);
            }
            return this;
        }

        J num(String k, long v) {
            key(k).sb.append(v);
            return this;
        }

        J bool(String k, boolean v) {
            key(k).sb.append(v);
            return this;
        }

        J raw(String k, String json) {
            key(k).sb.append(json == null ? "null" : json);
            return this;
        }

        J bounds(String k, Rect b) {
            key(k).sb.append('[').append(b.left).append(',').append(b.top).append(',').append(b.right).append(',').append(b.bottom).append(']');
            return this;
        }

        String body() {
            return sb.toString();
        }

        /** A JSON string; an unpaired surrogate becomes U+FFFD, which JSON parsers accept. */
        static void quote(StringBuilder sb, String s) {
            sb.append('"');
            for (int i = 0; i < s.length(); i++) {
                char c = s.charAt(i);
                switch (c) {
                    case '"': sb.append("\\\""); break;
                    case '\\': sb.append("\\\\"); break;
                    case '\n': sb.append("\\n"); break;
                    case '\r': sb.append("\\r"); break;
                    case '\t': sb.append("\\t"); break;
                    default:
                        if (c < 0x20) {
                            sb.append(String.format("\\u%04x", (int) c));
                        } else if (Character.isHighSurrogate(c)) {
                            if (i + 1 < s.length() && Character.isLowSurrogate(s.charAt(i + 1))) {
                                sb.append(c).append(s.charAt(++i));
                            } else {
                                sb.append('�');
                            }
                        } else if (Character.isLowSurrogate(c)) {
                            sb.append('�');
                        } else {
                            sb.append(c);
                        }
                }
            }
            sb.append('"');
        }

        static byte[] utf8(String s) {
            return s.getBytes(StandardCharsets.UTF_8);
        }
    }
}
