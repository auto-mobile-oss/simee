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
// {"op":"observe"|"watch"|"unwatch"|"ping"|"release"}, {"op":"frame","epoch","seq"} (is that frame still
// the screen, #4470), and the actions (#2115)
// {"op":"act","window","key","action","bundle","expect"?} and {"op":"global","action","id"}, answered
// {"t":"acted","accepted","offered"?} or an error ("stale" when the window or key is gone). It answers in the observe/watch wire format
// v1 (docs/observe.md): observe frames and diff frames, told apart by "frame", with every envelope
// field but `device` and `captured_ns`, which only the host knows and the client stamps on receipt.
// Its own replies carry "t": "pong", "frame", "unwatched", "released", "acted" or "error". `sim_core::a11y::wire` is
// the Rust side: the same hash, and the receiver that applies the diffs.
//
// A frame's nodes and windows are built once as values (`obj()`: sorted maps, lists, strings,
// Long, Double, Boolean); both the JSON written and the hash are taken from them, so the hash is
// over exactly what is sent.
//
// Watch timing follows AutoMobile's HierarchyDebouncer: a 5 ms quick debounce after an event, a
// 100 ms animation window after a read whose structural hash (bounds left out) didn't change, and
// at most one unsolicited read every 250 ms. A diff is pushed only when something changed. A screen
// with a Compose view is also read every 500 ms while watched (`Watch.recheck`): Compose raises no
// content events for this reader (#4844).
// Accessibility events coalesce: at most one is waiting on the watch thread.
//
// Every watcher holds the frame the server diffs from (`Watch.base`): a watcher that joins gets
// that frame whole, and the base moves only with a diff every watcher gets. Each client has its
// own writer thread and queue, so a client that stops reading stalls nobody else; one that falls
// MAX_QUEUED diffs behind has them dropped and gets the whole screen once it reads again. The
// watcher list and each client's `watching` change only on the watch thread: `watch`, `unwatch`
// and a disconnect are posted there, in order with the joins and diffs.
//
// Transient UI (#3048): while anyone watches, toasts and notifications
// (TYPE_NOTIFICATION_STATE_CHANGED), announcements (TYPE_ANNOUNCEMENT) and live regions (a snackbar
// is one) that appear or change what they say go to every watcher as they happen, as
// {"t":"event","type":"notification_state_changed"|"announcement"|"live_region", ...} with the
// event's package, class, text and uptime; `sim_core::ui_events` reads them. Live regions are found
// from content changes on their own thread (`Events`), one node read per changed source, so the
// accessibility thread never waits on an app.
//
// A framework restart (`am restart`, `ctl.restart zygote`) leaves this process running with its
// UiAutomation connection to a system_server that is gone: reads then answer nothing or fail. A
// binder death notification on a system_server service ends the process the moment the old one dies
// (no cost on a healthy read), and a read that finds no window checks the same binder once more, in
// case the notification never came: it answers `restarted` and exits. Either way the pid file goes
// and the socket closes first (and a file says why), so the host's next call starts a server on the
// new system_server (`ui::read_restarting`) rather than reaching this one again.
//
// Lines on stdout (the log the host polls): "simee-ui ready pid=<pid> api=<sdk> version=<v>", or
// "simee-ui error <code>: <why>" before exiting; "simee-ui exit framework: <why>" when it exits
// because the framework restarted.

import android.accessibilityservice.AccessibilityServiceInfo;
import android.app.Notification;
import android.app.UiAutomation;
import android.graphics.Point;
import android.graphics.Rect;
import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Looper;
import android.os.SystemClock;
import android.system.Os;
import android.text.Spanned;
import android.text.style.ClickableSpan;
import android.text.style.URLSpan;
import android.util.DisplayMetrics;
import android.util.SparseArray;
import android.view.Display;
import android.view.View;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;

import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.File;
import java.io.FileDescriptor;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.lang.reflect.Constructor;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.TreeSet;
import java.util.concurrent.Callable;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.Future;
import java.util.concurrent.FutureTask;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.SynchronousQueue;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;
import java.util.function.Function;

import org.json.JSONObject;

public final class SimeeUi {
    static final String SOCKET = "simee-ui";
    static final String PID_FILE = "/data/local/tmp/simee-ui.pid";
    /**
     * One line per server that left because the framework restarted (`framework <pid>`), the last
     * `EXIT_KEEP` kept: the host tells a watch whose server went with the framework from one
     * another client stopped, by the pid of the server it watches, so another server's start or
     * exit doesn't change the answer.
     */
    static final String EXIT_FILE = "/data/local/tmp/simee-ui.exit";
    /** How many exits the exit file keeps (`ui.rs`'s `EXIT_KEEP`). */
    static final int EXIT_KEEP = 8;
    /** The peers served: shell (adbd) and, on userdebug images, root. */
    static final int SHELL_UID = 2000;
    static final int ROOT_UID = 0;
    /**
     * A client that connects and sends no request is dropped after this long. It applies to the
     * first request only: a `watch` connection then idles between requests with no limit.
     */
    static final int FIRST_REQUEST_TIMEOUT_MS = 10_000;

    /** The wire format version every frame carries. */
    static final int WIRE = 1;
    static final long QUICK_MS = 5;
    static final long ANIMATION_MS = 100;
    static final long INTERVAL_MS = 250;
    /** How long after a watch's read of a Compose screen it looks again with no event. */
    static final long RECHECK_MS = 500;
    /** The largest request accepted (`sim_core::a11y::act::MAX_REQUEST`): room for a long `set_text`. */
    static final int MAX_REQUEST = 1 << 20;
    /**
     * AutoMobile's read budget (`HierarchySnapshotOptions`, `ViewHierarchyExtractor.MAX_CHILDREN`;
     * `sim_a11y::automobile`'s `MAX_DEPTH`, `MAX_NODES`, `MAX_CHILDREN`): how deep a tree is read
     * (the root is 0), how many nodes one read visits across its windows, and how many children
     * of a node. What a limit leaves out is named in its window's `truncation`. The Rust receiver
     * parses frames this deep (`wire::parse_json`).
     */
    static final int MAX_DEPTH = 100;
    static final int MAX_NODES = 10_000;
    static final int MAX_CHILDREN = 256;
    /**
     * `WindowReadGuard`'s `WINDOW_READ_BUDGET_MS` and `WINDOW_READ_QUARANTINE_MS`: what one call
     * for a window's root or for the window list may take, and how long a window that missed it
     * is left alone. The walk below a root has no time limit, as in AutoMobile.
     */
    static final long WINDOW_READ_MS = 1_500;
    static final long WINDOW_QUARANTINE_MS = 5_000;
    /** The guard key of the window list (AutoMobile's `WINDOW_LIST_KEY`) and of the active window's root. */
    static final int WINDOW_LIST_KEY = -1;
    static final int ACTIVE_ROOT_KEY = -2;
    /**
     * Display insets (#4464): the window manager's dump is read in the process (the `window` binder's
     * `dump`, as `dumpsys window displays` does) on every capture, so a bar an app has just hidden is
     * hidden in the frame it is judged by, and one that takes longer than `INSETS_READ_MS` is skipped
     * like a slow window (`guarded`, key `INSETS_KEY`).
     */
    static final long INSETS_READ_MS = 800;
    static final long INSETS_QUARANTINE_MS = 5_000;
    static final int INSETS_KEY = -3;
    /** The first API whose window manager reports typed insets (`WindowInsets.Type`, AutoMobile's gate). */
    static final int INSETS_API = 30;
    /** How many diffs a watcher may fall behind before they are dropped and it is resynced. */
    static final int MAX_QUEUED = 16;
    /** How many replies a client may leave unread before it is dropped. */
    static final int MAX_REPLIES = 64;
    /** How long a `watch` waits for the watch thread, which never blocks on a client. */
    static final long JOIN_LIMIT_MS = 10_000;
    /** How long `release` waits for its answer to be written before the process exits. */
    static final long DRAIN_MS = 1_000;
    /** The exit status of a server whose system_server restarted under it. */
    static final int FRAMEWORK_EXIT = 6;
    /** A service of system_server whose binder dies with it: `watchFramework` watches this one. */
    static final String FRAMEWORK_SERVICE = "accessibility";
    /** A changed window whose ops number more than this and more than half its nodes is sent whole. */
    static final int WHOLE_OPS = 16;

    // Node flag bits; bit i is FLAG_NAMES[i], the names `native.flags` lists.
    static final int CLICKABLE = 1, LONG_CLICKABLE = 1 << 1, FOCUSABLE = 1 << 2, FOCUSED = 1 << 3,
            A11Y_FOCUSED = 1 << 4, SCROLLABLE = 1 << 5, CHECKABLE = 1 << 6, CHECKED = 1 << 7,
            SELECTED = 1 << 8, ENABLED = 1 << 9, PASSWORD = 1 << 10, EDITABLE = 1 << 11,
            VISIBLE = 1 << 12, HEADING = 1 << 13, IMPORTANT = 1 << 14, MULTI_LINE = 1 << 15,
            CONTENT_INVALID = 1 << 16, DISMISSABLE = 1 << 17, CONTEXT_CLICKABLE = 1 << 18,
            SCREEN_READER_FOCUSABLE = 1 << 19, SHOWING_HINT = 1 << 20, TEXT_ENTRY_KEY = 1 << 21, EXTRAS = 1 << 22;
    static final String[] FLAG_NAMES = {"clickable", "long_clickable", "focusable", "focused", "accessibility_focused",
            "scrollable", "checkable", "checked", "selected", "enabled", "password", "editable", "visible_to_user", "heading",
            "important", "multi_line", "content_invalid", "dismissable", "context_clickable", "screen_reader_focusable",
            "showing_hint", "text_entry_key", "extras"};

    static UiAutomation ua;
    /** A system_server binder (`FRAMEWORK_SERVICE`) the connection depends on, or null when it couldn't be got. */
    static volatile IBinder framework;
    /** This process's pid, as the pid file names it; set once the server serves. */
    static String ownPid = "0";
    static String pidFile = PID_FILE;
    static String exitFile = EXIT_FILE;
    static volatile LocalServerSocket serverSocket;
    /** The server no longer serves new clients or claims the pid file: set by `stopServing`. */
    static final AtomicBoolean LEAVING = new AtomicBoolean();
    static final AtomicBoolean RETIRING = new AtomicBoolean();
    static final Object EXTRACT = new Object();
    /** This reader instance: a `seq` means something only within it. */
    static final String EPOCH = epoch();
    static final AtomicLong SEQ = new AtomicLong();
    /** Content-changing accessibility events seen since this reader started (AutoMobile's `frameContext` counter, #4470). */
    static final AtomicLong CHANGES = new AtomicLong();
    /** The newest `seq` a content change has made stale: a frame above it has seen every change so far. */
    static final AtomicLong STALE_UPTO = new AtomicLong();
    static final Map<Integer, String> ACTIONS = new HashMap<>();
    /**
     * The fields hashed (docs/observe.md "Hashing", `wire::NODE_HASHED` and `WINDOW_HASHED`), less
     * the ones `H` writes itself (`key`, `children`, `root`): a field added later is sent, not hashed.
     */
    static final HashSet<String> NODE_HASHED = new HashSet<>(Arrays.asList("role", "label", "value", "hint",
            "identifier", "bounds", "enabled", "focusable", "focused", "selected", "checked", "heading", "actions", "native"));
    static final HashSet<String> WINDOW_HASHED = new HashSet<>(Arrays.asList("kind", "pid", "app", "bounds",
            "display", "layer", "active", "focused", "title", "pip"));
    static Method sourceNodeId;
    /**
     * The last window-state event (a new activity or dialog in front), `{package, class}`, or null
     * before any: the envelope's `window_state`, which the host reads `foreground_activity` from
     * (docs/observe.md "AutoMobile's view"). Kept whether or not anyone watches.
     */
    static volatile String[] windowState;
    static Handler work;
    static final CopyOnWriteArrayList<Client> watchers = new CopyOnWriteArrayList<>();
    /** An `onEvent` is posted and hasn't run: further events need no other. */
    static final AtomicBoolean EVENT_POSTED = new AtomicBoolean();

    /**
     * AutoMobile's `advancesFrameContext`: the events that change what a frame shows, whether or not
     * anyone watches (a frame read before the last client left must not pass after it comes back).
     */
    static boolean changesFrame(int eventType) {
        switch (eventType) {
            case AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED:
            case AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED:
            case AccessibilityEvent.TYPE_WINDOWS_CHANGED:
            case AccessibilityEvent.TYPE_VIEW_TEXT_CHANGED:
            case AccessibilityEvent.TYPE_VIEW_SCROLLED:
                return true;
            default:
                return false;
        }
    }

    static void raise(AtomicLong mark, long to) {
        for (long now = mark.get(); now < to && !mark.compareAndSet(now, to); now = mark.get()) {
            // Another thread raised it: look again.
        }
    }

    /** When the last of `CHANGES` came, by `Watch.uptime`. */
    static volatile long changedAt;

    /** A content change was seen: every frame read so far is stale. */
    static void noteChange() {
        changedAt = Watch.uptime.getAsLong();
        CHANGES.incrementAndGet();
        raise(STALE_UPTO, SEQ.get());
    }

    /**
     * The `seq` of a read that began when `changesAtStart` events had been seen. When another has been
     * seen since, something changed while it was read and the frame may hold part of it: it is stale
     * from the start.
     */
    static long numbered(long changesAtStart) {
        long seq = SEQ.incrementAndGet();
        if (CHANGES.get() != changesAtStart) {
            raise(STALE_UPTO, seq);
        }
        return seq;
    }

    /** A frame a later, identical read vouched for: it is current while `CHANGES` is still `at`. */
    static final class Revalidated {
        final long seq;
        final long at;

        Revalidated(long seq, long at) {
            this.seq = seq;
            this.at = at;
        }
    }

    static volatile Revalidated revalidated;

    /**
     * A read that began at `read.changesAtStart` found the screen as `held` (the frame the watchers
     * hold) shows it: when nothing has changed since that read began, `held` is the screen again,
     * though an event marked it stale, and its `seq` is current once more. (A new `seq` can't be
     * sent without a diff the watchers would have to apply, so the held one is vouched for.)
     */
    static void unchanged(Obs held, Obs read) {
        if (CHANGES.get() == read.changesAtStart) {
            revalidated = new Revalidated(held.seq, read.changesAtStart);
        }
    }

    /**
     * Whether the frame `epoch`/`seq` is still the screen: it is this reader's, it was sent, and no
     * content change was seen since its read began. A read that ends having seen a change is marked
     * stale itself (`extract`), so a change during a read is never missed, only (rarely) over-counted.
     */
    static boolean current(String epoch, long seq) {
        if (!EPOCH.equals(epoch) || seq > SEQ.get()) {
            return false;
        }
        Revalidated again = revalidated;
        return seq > STALE_UPTO.get() || again != null && again.seq == seq && again.at == CHANGES.get();
    }

    /** An event's type (replaced by a test: an `AccessibilityEvent` can't be built on a JVM). */
    static java.util.function.ToIntFunction<AccessibilityEvent> typeOf = AccessibilityEvent::getEventType;

    /** What UiAutomation tells this server of every accessibility event, on its own thread. */
    static final UiAutomation.OnAccessibilityEventListener LISTENER = new UiAutomation.OnAccessibilityEventListener() {
        @Override
        public void onAccessibilityEvent(AccessibilityEvent event) {
            int type = typeOf.applyAsInt(event);
            if (changesFrame(type)) {
                noteChange();
            }
            if (type == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) {
                windowState = new String[] {nz(event.getPackageName()), nz(event.getClassName())};
            }
            if (watchers.isEmpty()) {
                return;
            }
            Events.offer(event);
            if (EVENT_POSTED.compareAndSet(false, true)) {
                work.post(Watch::onEvent);
            }
        }
    };

    static String epoch() {
        String hex = Long.toHexString(new SecureRandom().nextLong());
        return "0000000000000000".substring(hex.length()) + hex;
    }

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
        serverSocket = server;
        ownPid = String.valueOf(android.os.Process.myPid());
        // A line left by an earlier process that had this pid would name this server as gone.
        recordExit(null);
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
        watchFramework();
        try {
            sourceNodeId = AccessibilityNodeInfo.class.getDeclaredMethod("getSourceNodeId");
            sourceNodeId.setAccessible(true);
        } catch (Throwable t) {
            sourceNodeId = null;
        }
        HandlerThread watch = new HandlerThread("simee-ui-watch");
        watch.start();
        work = new Handler(watch.getLooper());
        Events.start();
        ua.setOnAccessibilityEventListener(LISTENER);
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
                // Only adbd (shell, or root on userdebug images) reaches the server: any app can
                // connect to an abstract socket, and this one reads every window and injects input.
                // Checked before anything is read; a peer that can't be identified is refused too.
                try {
                    int uid = socket.getPeerCredentials().getUid();
                    if (uid != SHELL_UID && uid != ROOT_UID) {
                        socket.close();
                        continue;
                    }
                } catch (IOException e) {
                    try {
                        socket.close();
                    } catch (IOException ignored) {
                        // Already gone.
                    }
                    continue;
                }
                Client c = new Client(socket);
                Thread t = new Thread(c, "simee-ui-client");
                t.setDaemon(true);
                t.start();
            } catch (IOException e) {
                if (LEAVING.get()) {
                    return;
                }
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
        new File(pidFile).delete();
        System.out.flush();
        System.exit(0);
    }

    /**
     * Links to the death of a system_server binder: when the framework restarts, this process's
     * UiAutomation connection is to a system_server that no longer exists and every read is empty
     * or fails, so the server ends and the host starts a fresh one. A binder that can't be got or
     * linked leaves only `frameworkGone`'s check on an empty read.
     */
    static void watchFramework() {
        try {
            Method get = Class.forName("android.os.ServiceManager").getMethod("getService", String.class);
            IBinder binder = (IBinder) get.invoke(null, FRAMEWORK_SERVICE);
            if (binder == null) {
                System.out.println("simee-ui doesn't watch the framework: no `" + FRAMEWORK_SERVICE + "` service");
                return;
            }
            binder.linkToDeath(() -> retire("system_server died: the framework restarted"), 0);
            framework = binder;
        } catch (Throwable t) {
            System.out.println("simee-ui doesn't watch the framework: " + describe(t));
        }
        System.out.flush();
    }

    /** Whether the system_server binder `watchFramework` holds is dead. */
    static boolean frameworkGone() {
        IBinder binder = framework;
        return binder != null && !binder.pingBinder();
    }

    /**
     * Stops serving because the framework restarted, before anything is answered or the process
     * ends: the pid file goes (if it still names this process) and the abstract socket is closed, so
     * a host that probes or connects next starts a server on the new system_server instead of
     * reusing this one, which would answer `restarted` again. The exit file says why.
     */
    static void stopServing() {
        if (!LEAVING.compareAndSet(false, true)) {
            return;
        }
        File pid = new File(pidFile);
        try {
            String text = new String(java.nio.file.Files.readAllBytes(pid.toPath()), StandardCharsets.UTF_8);
            if (text.startsWith(ownPid + " ")) {
                pid.delete();
            }
        } catch (IOException ignored) {
            // No pid file, or none that is readable: there is nothing of this server's to remove.
        }
        recordExit(ownPid);
        LocalServerSocket socket = serverSocket;
        if (socket != null) {
            try {
                socket.close();
            } catch (IOException ignored) {
                // Closed with the process.
            }
        }
    }

    /**
     * Rewrites the exit file with the lines that don't name this process, then `leaving` (when
     * given) as a line `framework <pid>`, the last `EXIT_KEEP` lines in all. Failing to write it
     * only costs the host the way to tell this exit from a stop: a `restarted` answer still says it.
     */
    static void recordExit(String leaving) {
        File file = new File(exitFile);
        java.util.ArrayList<String> lines = new java.util.ArrayList<>();
        try {
            for (String line : new String(java.nio.file.Files.readAllBytes(file.toPath()), StandardCharsets.UTF_8).split("\n")) {
                if (!line.isEmpty() && !line.trim().equals("framework " + ownPid)) {
                    lines.add(line);
                }
            }
        } catch (IOException ignored) {
            // No exit file yet.
        }
        if (leaving != null) {
            lines.add("framework " + leaving);
        }
        while (lines.size() > EXIT_KEEP) {
            lines.remove(0);
        }
        if (lines.isEmpty()) {
            file.delete();
            return;
        }
        // Its own temp file (the host's script names its own), so two writers don't write one.
        File temp = new File(exitFile + "." + ownPid + ".new");
        try (FileOutputStream out = new FileOutputStream(temp)) {
            out.write((String.join("\n", lines) + "\n").getBytes(StandardCharsets.UTF_8));
        } catch (IOException ignored) {
            return;
        }
        try {
            // Replacing, as `rename` does on Android; `File.renameTo` refuses an existing target on Windows.
            java.nio.file.Files.move(temp.toPath(), file.toPath(), java.nio.file.StandardCopyOption.REPLACE_EXISTING);
        } catch (IOException e) {
            temp.delete();
        }
    }

    /** Ends the process because the framework restarted, with the log line the host reads. */
    static void retire(String why) {
        stopServing();
        if (!RETIRING.compareAndSet(false, true)) {
            return;
        }
        System.out.println("simee-ui exit framework: " + why);
        System.out.flush();
        System.exit(FRAMEWORK_EXIT);
    }

    /** A read that found the framework gone: answered `restarted`, and the server exits once the answer is written. */
    static final class FrameworkRestarted extends RuntimeException {
        FrameworkRestarted(String why) {
            super(why);
        }
    }

    /**
     * The error frame for a failed read. One that found the framework gone stops serving first (so
     * the host's next ask reaches a new server) and ends the process once the frame is out.
     */
    static String readError(RuntimeException e) {
        if (!(e instanceof FrameworkRestarted)) {
            return error("extract", describe(e));
        }
        stopServing();
        Thread t = new Thread(() -> {
            SystemClock.sleep(DRAIN_MS);
            retire(e.getMessage());
        }, "simee-ui-retire");
        t.setDaemon(true);
        t.start();
        return error("restarted", e.getMessage());
    }

    static void writePidFile(String version) {
        try (FileOutputStream out = new FileOutputStream(pidFile)) {
            out.write((ownPid + " " + version + "\n").getBytes(StandardCharsets.UTF_8));
        } catch (IOException e) {
            System.out.println("simee-ui couldn't write " + pidFile + ": " + e.getMessage());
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

    // ---- Values ------------------------------------------------------------------------------

    /** UTF-8 byte order of member names, which is code point order (docs/observe.md "Hashing"). */
    static final Comparator<String> NAME_ORDER = (a, b) -> {
        int i = 0;
        int j = 0;
        while (i < a.length() && j < b.length()) {
            int ca = a.codePointAt(i);
            int cb = b.codePointAt(j);
            if (ca != cb) {
                return Integer.compare(ca, cb);
            }
            i += Character.charCount(ca);
            j += Character.charCount(cb);
        }
        return Integer.compare(a.length() - i, b.length() - j);
    };

    /** A JSON object as a value: members sorted as the hash writes them. Null members are left out. */
    static TreeMap<String, Object> obj() {
        return new TreeMap<>(NAME_ORDER);
    }

    static TreeMap<String, Object> box(Rect b) {
        TreeMap<String, Object> m = obj();
        m.put("x", (long) b.left);
        m.put("y", (long) b.top);
        m.put("width", (long) Math.max(0, b.right - b.left));
        m.put("height", (long) Math.max(0, b.bottom - b.top));
        return m;
    }

    /** Text as sent: null when empty, an unpaired surrogate as U+FFFD (so its UTF-8 is what JSON carries). */
    static String nz(CharSequence s) {
        if (s == null || s.length() == 0) {
            return null;
        }
        String t = s.toString();
        for (int i = 0; i < t.length(); i++) {
            if (Character.isSurrogate(t.charAt(i))) {
                return clean(t);
            }
        }
        return t;
    }

    static String clean(String s) {
        StringBuilder sb = new StringBuilder(s.length());
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            if (Character.isHighSurrogate(c) && i + 1 < s.length() && Character.isLowSurrogate(s.charAt(i + 1))) {
                sb.append(c).append(s.charAt(++i));
            } else if (Character.isSurrogate(c)) {
                sb.append('�');
            } else {
                sb.append(c);
            }
        }
        return sb.toString();
    }

    /** A float as the double its shortest text means, so the number sent and the number hashed agree; NaN and infinities are 0. */
    static double dbl(float f) {
        if (Float.isNaN(f) || Float.isInfinite(f)) {
            return 0;
        }
        return Double.parseDouble(Float.toString(f));
    }

    static void json(StringBuilder sb, Object v) {
        if (v == null) {
            sb.append("null");
        } else if (v instanceof String) {
            J.quote(sb, (String) v);
        } else if (v instanceof Double) {
            sb.append(Double.toString((Double) v));
        } else if (v instanceof Map) {
            sb.append('{');
            members(sb, cast(v));
            sb.append('}');
        } else if (v instanceof List) {
            sb.append('[');
            boolean first = true;
            for (Object e : (List<?>) v) {
                if (!first) {
                    sb.append(',');
                }
                first = false;
                json(sb, e);
            }
            sb.append(']');
        } else {
            sb.append(v);
        }
    }

    /** An object's members, no braces. */
    static String members(Map<String, Object> m) {
        StringBuilder sb = new StringBuilder();
        members(sb, m);
        return sb.toString();
    }

    static void members(StringBuilder sb, Map<String, Object> m) {
        boolean first = true;
        for (Map.Entry<String, Object> e : m.entrySet()) {
            if (e.getValue() == null) {
                continue;
            }
            if (!first) {
                sb.append(',');
            }
            first = false;
            J.quote(sb, e.getKey());
            sb.append(':');
            json(sb, e.getValue());
        }
    }

    @SuppressWarnings("unchecked")
    static Map<String, Object> cast(Object v) {
        return (Map<String, Object>) v;
    }

    // ---- Hashing -----------------------------------------------------------------------------

    /**
     * FNV-1a 64 from the standard offset basis over docs/observe.md's byte stream: a tag byte and a
     * payload per part. `skipBounds` leaves every `bounds` member out: the structural hash the
     * debounce uses, never sent.
     */
    static final class H {
        long h = 0xcbf29ce484222325L;
        final boolean skipBounds;

        H(boolean skipBounds) {
            this.skipBounds = skipBounds;
        }

        void b(int x) {
            h = (h ^ (x & 0xff)) * 0x100000001b3L;
        }

        void u32(int n) {
            b(n >>> 24);
            b(n >>> 16);
            b(n >>> 8);
            b(n);
        }

        void str(String s) {
            byte[] u = s.getBytes(StandardCharsets.UTF_8);
            b('s');
            u32(u.length);
            for (byte x : u) {
                b(x);
            }
        }

        void num(double d) {
            long bits = Double.doubleToLongBits(d == 0 ? 0.0 : d);
            b('d');
            for (int shift = 56; shift >= 0; shift -= 8) {
                b((int) (bits >>> shift));
            }
        }

        boolean kept(String name, Object v) {
            return v != null && !(skipBounds && name.equals("bounds"));
        }

        int count(Map<String, Object> m) {
            return count(m, null);
        }

        /** The members of `m` written: kept, and (with `hashed`) one of those names. */
        int count(Map<String, Object> m, HashSet<String> hashed) {
            int n = 0;
            for (Map.Entry<String, Object> e : m.entrySet()) {
                if (kept(e.getKey(), e.getValue()) && (hashed == null || hashed.contains(e.getKey()))) {
                    n++;
                }
            }
            return n;
        }

        void value(Object v) {
            if (v == null) {
                b('n');
            } else if (v instanceof Boolean) {
                b((Boolean) v ? 't' : 'f');
            } else if (v instanceof Double) {
                num((Double) v);
            } else if (v instanceof Number) {
                num((double) ((Number) v).longValue());
            } else if (v instanceof String) {
                str((String) v);
            } else if (v instanceof List) {
                List<?> l = (List<?>) v;
                b('a');
                u32(l.size());
                for (Object e : l) {
                    value(e);
                }
            } else {
                Map<String, Object> m = cast(v);
                b('o');
                u32(count(m));
                for (Map.Entry<String, Object> e : m.entrySet()) {
                    if (kept(e.getKey(), e.getValue())) {
                        str(e.getKey());
                        value(e.getValue());
                    }
                }
            }
        }

        /** A node: its fields with `key` and `children` merged in at their sorted places. */
        void node(Win w, String key) {
            Node n = w.nodes.get(key);
            b('o');
            u32(count(n.fields, NODE_HASHED) + 2);
            boolean children = false;
            boolean keyDone = false;
            for (Map.Entry<String, Object> e : n.fields.entrySet()) {
                String name = e.getKey();
                if (!kept(name, e.getValue()) || !NODE_HASHED.contains(name)) {
                    continue;
                }
                if (!children && NAME_ORDER.compare("children", name) < 0) {
                    children(w, n);
                    children = true;
                }
                if (!keyDone && NAME_ORDER.compare("key", name) < 0) {
                    str("key");
                    str(key);
                    keyDone = true;
                }
                str(name);
                value(e.getValue());
            }
            if (!children) {
                children(w, n);
            }
            if (!keyDone) {
                str("key");
                str(key);
            }
        }

        void children(Win w, Node n) {
            str("children");
            b('a');
            u32(n.kids.size());
            for (String k : n.kids) {
                node(w, k);
            }
        }

        /** A window: its fields with `root` merged in (not `id`, not `hash`). */
        void window(Win w) {
            b('o');
            u32(count(w.fields, WINDOW_HASHED) + (w.root == null ? 0 : 1));
            boolean rootDone = w.root == null;
            for (Map.Entry<String, Object> e : w.fields.entrySet()) {
                String name = e.getKey();
                if (!kept(name, e.getValue()) || !WINDOW_HASHED.contains(name)) {
                    continue;
                }
                if (!rootDone && NAME_ORDER.compare("root", name) < 0) {
                    str("root");
                    node(w, w.root);
                    rootDone = true;
                }
                str(name);
                value(e.getValue());
            }
            if (!rootDone) {
                str("root");
                node(w, w.root);
            }
        }

        String hex() {
            String s = Long.toHexString(h);
            return "0000000000000000".substring(s.length()) + s;
        }
    }

    // ---- Reading -----------------------------------------------------------------------------

    static final class Node {
        final String key;
        /** The node's own fields: everything but `key`, `id`, `order` and `children`. */
        TreeMap<String, Object> fields;
        /** `fields` as JSON members, no braces: what a diff compares and sends. */
        String json;
        final List<String> kids = new ArrayList<>();

        Node(String key) {
            this.key = key;
        }
    }

    static final class Win {
        int id;
        /** The window's own fields: everything but `id`, `hash` and `root`. */
        TreeMap<String, Object> fields;
        String json;
        String root;
        String hash;
        long structural;
        /** Pre-order. */
        final LinkedHashMap<String, Node> nodes = new LinkedHashMap<>();
        final HashSet<String> keys = new HashSet<>();
        /** Why part of this window's tree was left out, sorted: `max_depth`, `max_nodes`, `max_children`, `root_timeout`, `read_busy`. */
        final TreeSet<String> truncation = new TreeSet<>();
    }

    /**
     * `HierarchySnapshotBudget` (`sim_a11y::automobile::Budget`, the same arithmetic): one read's
     * node and depth limits, shared by its windows in turn (`openScope` per window). Each window
     * not yet read keeps a reservation of `maxNodes / (2 x slots)` nodes, so a large window early
     * in the list can't starve the later ones.
     */
    static final class Budget {
        final int maxDepth;
        final int maxNodes;
        final int reservation;
        int remainingSlots;
        int nodes;
        /** The node count the open scope may reach. */
        int limit;

        Budget(int maxDepth, int maxNodes, int slots) {
            this.maxDepth = maxDepth;
            this.maxNodes = Math.max(maxNodes, 1);
            slots = Math.max(slots, 1);
            this.reservation = Math.max(this.maxNodes / (2 * slots), 1);
            this.remainingSlots = slots;
            this.limit = this.maxNodes;
        }

        /** `openScope`: the next window's share; `reserved`: it takes one of the slots. */
        void openScope(boolean reserved) {
            if (reserved) {
                remainingSlots = Math.max(remainingSlots - 1, 0);
            }
            long held = Math.min((long) maxNodes, (long) remainingSlots * reservation);
            limit = (int) (maxNodes - held);
        }

        /** `enter`: whether a node at `depth` may be read, counting it if so; else the reason goes to `reasons`. */
        boolean enter(int depth, Set<String> reasons) {
            if (depth > maxDepth) {
                reasons.add("max_depth");
                return false;
            }
            if (nodes >= limit) {
                reasons.add("max_nodes");
                return false;
            }
            nodes++;
            return true;
        }
    }

    /** One `\u2022` per UTF-16 unit of a password field's text, as CtrlProxy masks it: the length shows, the text never does. */
    static String mask(String text) {
        StringBuilder b = new StringBuilder(text.length());
        for (int i = 0; i < text.length(); i++) {
            b.append('\u2022');
        }
        return b.toString();
    }

    static final String[] TEST_TAG_KEYS = {"androidx.compose.ui.semantics.testTag", "androidx.compose.ui.semantics.TestTag",
            "androidx.compose.ui.testTag", "testTag", "test-tag"};

    /**
     * A Compose test tag from a node's extras (`ViewHierarchyExtractor.testTagFromExtras`): the
     * first of the keys Compose and its wrappers use that has a non-blank value, else the first
     * extra, in the Bundle's order, whose key contains "testtag" in any case. Null when none.
     */
    static String testTag(Map<String, ?> extras) {
        if (extras == null || extras.isEmpty()) {
            return null;
        }
        for (String key : TEST_TAG_KEYS) {
            Object v = extras.get(key);
            if (v != null && !v.toString().trim().isEmpty()) {
                return v.toString();
            }
        }
        for (Map.Entry<String, ?> e : extras.entrySet()) {
            if (e.getKey() != null && e.getKey().toLowerCase(Locale.ROOT).contains("testtag")) {
                return e.getValue() == null ? null : nz(e.getValue().toString());
            }
        }
        return null;
    }

    /** The key Compose offers a node's `Modifier.testTag` under (`ExtraDataTestTagKey`). */
    static final String COMPOSE_TEST_TAG = TEST_TAG_KEYS[0];

    /**
     * A node's test tag. Compose doesn't send it with the node: it names the key among the extras
     * the node offers (`getAvailableExtraData`) and fills it in for a reader that asks (`ask`, a
     * call into the app; its answer is the extras then). One call for each node with a tag, and
     * none when the app set `testTagsAsResourceId`: the resource id `rid` of a Compose node is
     * then its tag, and Compose gives its nodes no other.
     */
    static String testTag(Map<String, ?> sent, List<String> offered, String rid, Function<String, Map<String, String>> ask) {
        String tag = testTag(sent);
        String key = tag == null ? testTagKey(offered) : null;
        if (key == null) {
            return tag;
        }
        return key.equals(COMPOSE_TEST_TAG) && rid != null ? rid : testTag(ask.apply(key));
    }

    /** The key a test tag is offered under, in `testTag`'s order; null when none is. */
    static String testTagKey(List<String> offered) {
        if (offered == null) {
            return null;
        }
        for (String key : TEST_TAG_KEYS) {
            if (offered.contains(key)) {
                return key;
            }
        }
        for (String key : offered) {
            if (key != null && key.toLowerCase(Locale.ROOT).contains("testtag")) {
                return key;
            }
        }
        return null;
    }

    /** What a guarded read gave: its value, or `skipped` when it ran out of time or its key is quarantined. */
    static final class Read<T> {
        final T value;
        final boolean skipped;
        /** The read never started: every pool worker was stuck (`skipped` too). It didn't time out. */
        final boolean rejected;

        Read(T value, boolean skipped) {
            this(value, skipped, false);
        }

        Read(T value, boolean skipped, boolean rejected) {
            this.value = value;
            this.skipped = skipped;
            this.rejected = rejected;
        }
    }

    /**
     * Reads run on a small cached pool of daemon threads, not one thread each: Android keeps an
     * `AccessibilityInteractionClient` per calling thread for good, so a thread per call would
     * grow memory for as long as a watch runs. An idle worker is reused (and ends after 30 s); a
     * worker stuck in a binder call is never waited for, the next read gets another.
     */
    static final ThreadPoolExecutor POOL = new ThreadPoolExecutor(0, 8, 30, TimeUnit.SECONDS, new SynchronousQueue<Runnable>(), r -> {
        Thread t = new Thread(r, "simee-ui-read");
        t.setDaemon(true);
        return t;
    });
    /** The reads that missed their time, by key: one is neither retried nor queued behind while it is stuck. */
    static final Map<Integer, Future<?>> STUCK = new HashMap<>();
    static final Map<Integer, Long> RETRY_AT = new HashMap<>();

    /** A read's outcome handed from its worker to the caller; whichever comes second disposes of a node the other gave up on. */
    static final class Slot<T> {
        T value;
        boolean done;
        boolean abandoned;
    }

    /** How `discard` lets go of a window or a node (replaced by a test: `recycle` is the framework's own call). */
    static java.util.function.Consumer<AccessibilityWindowInfo> windowRecycler = w -> recycle(w);
    static java.util.function.Consumer<AccessibilityNodeInfo> nodeRecycler = n -> recycle(n);

    /**
     * Lets go of what a read gave back after its caller stopped waiting: a node, a window, a list of
     * them, or the per-display window lists `getWindowsOnAllDisplays` answers (API 30-32 recycle them).
     */
    static void discard(Object late) {
        if (late instanceof AccessibilityNodeInfo) {
            nodeRecycler.accept((AccessibilityNodeInfo) late);
        } else if (late instanceof AccessibilityWindowInfo) {
            windowRecycler.accept((AccessibilityWindowInfo) late);
        } else if (late instanceof List) {
            for (Object item : (List<?>) late) {
                discard(item);
            }
        } else if (late instanceof SparseArray) {
            SparseArray<?> all = (SparseArray<?>) late;
            for (int i = 0; i < all.size(); i++) {
                discard(all.valueAt(i));
            }
        }
    }

    /** Runs when a read has just missed its time, before it is given up on (a test finishes the worker here). */
    static Runnable afterTimeout = () -> {};

    /**
     * `QuarantiningWindowReadGuard.read`: `body` on a worker, given `WINDOW_READ_MS` (`timeoutMs`).
     * A read that misses it is `skipped`, its worker left to finish alone (a node it returns late
     * is recycled), and its key (a window id) isn't read again until that worker is done and
     * `quarantineMs` have passed since the miss.
     */
    static <T> Read<T> guarded(int key, long timeoutMs, long quarantineMs, Callable<T> body) {
        synchronized (STUCK) {
            Future<?> stuck = STUCK.get(key);
            Long retry = RETRY_AT.get(key);
            if (stuck != null && !stuck.isDone() || retry != null && System.nanoTime() / 1_000_000 < retry) {
                return new Read<>(null, true);
            }
            STUCK.remove(key);
            RETRY_AT.remove(key);
        }
        Slot<T> slot = new Slot<>();
        FutureTask<T> task = new FutureTask<>(() -> {
            T v = body.call();
            synchronized (slot) {
                slot.value = v;
                slot.done = true;
                if (slot.abandoned) {
                    discard(v);
                }
            }
            return v;
        });
        try {
            POOL.execute(task);
        } catch (RejectedExecutionException e) {
            // Every worker is stuck: this read can't be started either, which isn't a timeout.
            return new Read<>(null, true, true);
        }
        try {
            return new Read<>(task.get(timeoutMs, TimeUnit.MILLISECONDS), false);
        } catch (TimeoutException e) {
            afterTimeout.run();
            synchronized (slot) {
                slot.abandoned = true;
                if (slot.done) {
                    discard(slot.value);
                }
            }
            synchronized (STUCK) {
                STUCK.put(key, task);
                RETRY_AT.put(key, System.nanoTime() / 1_000_000 + quarantineMs);
            }
            return new Read<>(null, true);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            return new Read<>(null, true);
        } catch (ExecutionException e) {
            Throwable cause = e.getCause();
            throw cause instanceof RuntimeException ? (RuntimeException) cause : new IllegalStateException(cause);
        }
    }

    /**
     * Why a window has no tree: `read_failed` (reading it threw), the reason its read was skipped
     * (`root_timeout`, `read_busy`: also in its `truncation`), else `null_root` (the framework gave
     * no root: the app blocks accessibility, or the window is closing).
     */
    static String incompleteReason(boolean readFailed, String skipReason) {
        return readFailed ? "read_failed" : skipReason != null ? skipReason : "null_root";
    }

    static final class Obs {
        long seq;
        /** `CHANGES` when the read began. */
        long changesAtStart;
        long up;
        long ms;
        String displays;
        /** `{"window":..,"node":..}` or `null`. */
        String focus = "null";
        /** `{"package":..,"class":..}` as the last window-state event said, or null before one. */
        String windowState;
        long structural;
        /** A Compose view is on screen, whose changes may raise no event (`Watch.recheck`). */
        boolean compose;
        final List<Win> windows = new ArrayList<>();
    }

    /** A read since `extract` began saw a Compose view. */
    static volatile boolean composeSeen;

    /** Whether a node of this class hosts Compose content (`ComposeView`, `AndroidComposeView`). */
    static boolean hostsCompose(String cls) {
        return cls != null && cls.startsWith("androidx.compose.ui.platform.");
    }

    /** Run as each read begins (replaced by a test: the framework's cache isn't on a JVM). */
    static Runnable forgetNodes = SimeeUi::forgetNodes;

    /**
     * Drops the framework's node cache, so a read is of the app's tree as it is now. The cache is
     * dropped by events alone, and an app can send its last event before its tree has caught up (a
     * Compose screen on a busy device): a read in between caches the old screen, and nothing drops
     * it again. `observe` then answered the screen before the last navigation until the reader was
     * restarted (#2468).
     */
    static void forgetNodes() {
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                UiAutomation.class.getMethod("clearCache").invoke(ua);
                return;
            }
            Class<?> clients = Class.forName("android.view.accessibility.AccessibilityInteractionClient");
            Object client = clients.getMethod("getInstance").invoke(null);
            if (Build.VERSION.SDK_INT == 33) {
                // One cache a connection since API 33; one for the process before.
                int id = (Integer) UiAutomation.class.getMethod("getConnectionId").invoke(ua);
                clients.getMethod("clearCache", int.class).invoke(client, id);
                return;
            }
            clients.getMethod("clearCache").invoke(client);
        } catch (ReflectiveOperationException | RuntimeException e) {
            if (!forgetFailed) {
                forgetFailed = true;
                System.err.println("simee-ui: the node cache can't be cleared: " + describe(e));
            }
        }
    }

    static boolean forgetFailed;

    static Obs extract() {
        synchronized (EXTRACT) {
            forgetNodes.run();
            composeSeen = false;
            long start = SystemClock.uptimeMillis();
            long changesAtStart = CHANGES.get();
            // The read's rotation is vouched for only if no display changed from here to its end (#4473).
            WATCH.start();
            Map<Integer, Long> displayChanges = generations();
            Obs obs = new Obs();
            List<AccessibilityWindowInfo> windows = new ArrayList<>();
            List<Integer> displayOf = new ArrayList<>();
            // The window list is a system_server call that can stall: past its budget, the read
            // falls back to the active window (`selectDisplayWindows`).
            boolean listTimedOut = false;
            if (Build.VERSION.SDK_INT >= 30) {
                Read<SparseArray<List<AccessibilityWindowInfo>>> got =
                        guarded(WINDOW_LIST_KEY, WINDOW_READ_MS, WINDOW_QUARANTINE_MS, () -> ua.getWindowsOnAllDisplays());
                listTimedOut = got.skipped;
                SparseArray<List<AccessibilityWindowInfo>> all = got.value;
                for (int i = 0; all != null && i < all.size(); i++) {
                    for (AccessibilityWindowInfo w : all.valueAt(i)) {
                        windows.add(w);
                        displayOf.add(all.keyAt(i));
                    }
                }
            } else {
                Read<List<AccessibilityWindowInfo>> got =
                        guarded(WINDOW_LIST_KEY, WINDOW_READ_MS, WINDOW_QUARANTINE_MS, () -> ua.getWindows());
                listTimedOut = got.skipped;
                for (AccessibilityWindowInfo w : got.skipped ? new ArrayList<AccessibilityWindowInfo>() : got.value) {
                    windows.add(w);
                    displayOf.add(Display.DEFAULT_DISPLAY);
                }
            }
            // A window on a display that can't be described is left out: every window must be on
            // one of `displays` (docs/observe.md "Applying a diff" step 8), and a display that
            // can't be read has just gone or soon will.
            boolean fellBack = false;
            if (windows.isEmpty() && !listTimedOut && frameworkGone()) {
                throw new FrameworkRestarted("system_server restarted: this server's UiAutomation connection is to the old one");
            }
            if (windows.isEmpty() && listTimedOut) {
                Read<AccessibilityWindowInfo> active = guarded(ACTIVE_ROOT_KEY, WINDOW_READ_MS, WINDOW_QUARANTINE_MS, () -> {
                    AccessibilityNodeInfo r = ua.getRootInActiveWindow();
                    if (r == null) {
                        return null;
                    }
                    try {
                        return r.getWindow();
                    } finally {
                        recycle(r);
                    }
                });
                if (active.value == null) {
                    throw new IllegalStateException("the window list timed out and the active window couldn't be read");
                }
                windows.add(active.value);
                displayOf.add(Display.DEFAULT_DISPLAY);
                fellBack = true;
            }
            TreeMap<Integer, Object> described = displays(new TreeSet<>(displayOf));
            if (described.isEmpty() && !windows.isEmpty()) {
                if (frameworkGone()) {
                    throw new FrameworkRestarted("system_server restarted: this server's UiAutomation connection is to the old one");
                }
                throw new IllegalStateException("no display the windows are on could be read: " + displayOf);
            }
            H structural = new H(true);
            // A slot a window, and one more for the active window's fallback read when there are
            // several windows (`reserveFallback`), which holds nodes back from the windows before it.
            // Each display has its own budget, as `a11y_tree`'s host budget has (one read per display).
            Map<Integer, int[]> counts = new HashMap<>();
            for (int i = 0; i < windows.size(); i++) {
                if (described.containsKey(displayOf.get(i))) {
                    int[] c = counts.computeIfAbsent(displayOf.get(i), d -> new int[2]);
                    c[0]++;
                    c[1] |= windows.get(i).isActive() ? 1 : 0;
                }
            }
            Map<Integer, Budget> budgets = new HashMap<>();
            for (Map.Entry<Integer, int[]> e : counts.entrySet()) {
                int[] c = e.getValue();
                budgets.put(e.getKey(), new Budget(MAX_DEPTH, MAX_NODES, c[0] + (c[1] != 0 && c[0] > 1 ? 1 : 0)));
            }
            for (int i = 0; i < windows.size(); i++) {
                if (!described.containsKey(displayOf.get(i))) {
                    continue;
                }
                AccessibilityWindowInfo w = windows.get(i);
                Win win = new Win();
                win.id = w.getId();
                Budget budget = budgets.get(displayOf.get(i));
                budget.openScope(true);
                if (fellBack) {
                    win.truncation.add("window_list_timeout");
                }
                // The one call that can hang is the window's root: `getRoot()` gets its 1 500 ms, a
                // window whose root misses it is left out of this read (quarantined for 5 s).
                AccessibilityNodeInfo root;
                boolean readFailed = false;
                String skipReason = null;
                try {
                    Read<AccessibilityNodeInfo> got = guarded(win.id, WINDOW_READ_MS, WINDOW_QUARANTINE_MS, () -> w.getRoot());
                    root = got.value;
                    if (got.skipped) {
                        skipReason = got.rejected ? "read_busy" : "root_timeout";
                        win.truncation.add(skipReason);
                    }
                } catch (RuntimeException e) {
                    root = null;
                    readFailed = true;
                }
                String pkg = root == null ? null : nz(root.getPackageName());
                Rect b = new Rect();
                w.getBoundsInScreen(b);
                TreeMap<String, Object> f = obj();
                f.put("kind", kind(w.getType()));
                f.put("app", pkg);
                f.put("bounds", box(b));
                f.put("display", (long) displayOf.get(i));
                f.put("layer", (long) w.getLayer());
                f.put("active", w.isActive());
                f.put("focused", w.isFocused());
                f.put("title", nz(w.getTitle()));
                f.put("pip", w.isInPictureInPictureMode());
                if (root != null) {
                    if (budget.enter(0, win.truncation)) {
                        win.root = visit(root, win, obs, "0", 0, pkg, budget);
                    }
                    markDialog(f, win.nodes.values());
                } else {
                    // Why there is no tree (docs/observe.md "Windows"): the framework gave no root
                    // (the app blocks accessibility, or the window is closing), or reading it threw.
                    // A read that timed out or never started says so, not `null_root`.
                    f.put("incomplete", incompleteReason(readFailed, skipReason));
                }
                if (!win.truncation.isEmpty()) {
                    f.put("truncation", new ArrayList<Object>(win.truncation));
                }
                win.fields = f;
                win.json = members(f);
                H full = new H(false);
                full.window(win);
                win.hash = full.hex();
                H shape = new H(true);
                shape.window(win);
                win.structural = shape.h;
                structural.num(win.id);
                structural.num(win.structural);
                obs.windows.add(win);
            }
            settleRotation(described, displayChanges);
            StringBuilder ds = new StringBuilder();
            json(ds, new ArrayList<>(described.values()));
            obs.displays = ds.toString();
            String[] state = windowState;
            if (state != null) {
                StringBuilder ws = new StringBuilder("{\"package\":");
                if (state[0] == null) {
                    ws.append("null");
                } else {
                    J.quote(ws, state[0]);
                }
                ws.append(",\"class\":");
                if (state[1] == null) {
                    ws.append("null");
                } else {
                    J.quote(ws, state[1]);
                }
                obs.windowState = ws.append('}').toString();
            }
            obs.structural = structural.h;
            obs.compose = composeSeen;
            obs.up = SystemClock.uptimeMillis();
            obs.ms = obs.up - start;
            obs.changesAtStart = changesAtStart;
            obs.seq = numbered(changesAtStart);
            return obs;
        }
    }

    /** docs/observe.md "Windows": the shared kind of an AccessibilityWindowInfo type. */
    static String kind(int type) {
        switch (type) {
            case AccessibilityWindowInfo.TYPE_APPLICATION: return "app";
            case AccessibilityWindowInfo.TYPE_INPUT_METHOD: return "keyboard";
            case AccessibilityWindowInfo.TYPE_ACCESSIBILITY_OVERLAY:
            case 6: // TYPE_MAGNIFICATION_OVERLAY
                return "overlay";
            // TYPE_SYSTEM, TYPE_SPLIT_SCREEN_DIVIDER, and a type a later release adds.
            default: return "system";
        }
    }

    /**
     * docs/observe.md "Android native fields" (#2431): the links in a node's text, one
     * `{start, end, text, url?}` per ClickableSpan (a URLSpan gives its URL), offsets in UTF-16
     * units of `native.text`; null when there are none.
     */
    static List<Object> links(CharSequence text) {
        if (!(text instanceof Spanned)) {
            return null;
        }
        Spanned sp = (Spanned) text;
        ClickableSpan[] spans;
        try {
            spans = sp.getSpans(0, sp.length(), ClickableSpan.class);
        } catch (RuntimeException e) {
            return null;
        }
        if (spans == null || spans.length == 0) {
            return null;
        }
        List<Object> out = new ArrayList<>();
        for (ClickableSpan span : spans) {
            int start = sp.getSpanStart(span);
            int end = sp.getSpanEnd(span);
            if (start < 0 || end < start) {
                continue;
            }
            TreeMap<String, Object> l = obj();
            l.put("start", (long) start);
            l.put("end", (long) end);
            l.put("text", sp.subSequence(start, end).toString());
            String url = span instanceof URLSpan ? ((URLSpan) span).getURL() : null;
            l.put("url", url == null || url.isEmpty() ? null : url);
            out.add(l);
        }
        return out.isEmpty() ? null : out;
    }

    /**
     * docs/observe.md "Windows" (#2431): an app or system window showing a dialog is `alert`. Android
     * has no window type for one, so its tree says: AlertDialog's title or buttons (`*:id/alertTitle`,
     * `android:id/button1` to `button3`, which AppCompat's and Material's dialogs keep), or the
     * permission controller's grant dialog (`*:id/grant_dialog`, `*:id/permission_*_button`).
     */
    static String alertKind(String kind, Iterable<Node> nodes) {
        if (!kind.equals("app") && !kind.equals("system")) {
            return kind;
        }
        for (Node n : nodes) {
            Object id = n.fields == null ? null : n.fields.get("identifier");
            if (id instanceof String && dialogId((String) id)) {
                return "alert";
            }
        }
        return kind;
    }

    /**
     * Sets a window's `kind` to `alert` when its tree shows a dialog (`alertKind`) and then its
     * `origin` to the kind it had, `app` or `system` (`TYPE_SYSTEM`): AutoMobile's tap rule under
     * the bars skips a system window, and an `alert` no longer says which it was.
     */
    static void markDialog(Map<String, Object> fields, Iterable<Node> nodes) {
        String base = (String) fields.get("kind");
        String kind = alertKind(base, nodes);
        fields.put("kind", kind);
        if (kind.equals("alert")) {
            fields.put("origin", base);
        }
    }

    static boolean dialogId(String id) {
        int at = id.indexOf(":id/");
        if (at < 0) {
            return false;
        }
        String pkg = id.substring(0, at);
        String name = id.substring(at + 4);
        if (name.equals("alertTitle")) {
            return true;
        }
        if (pkg.equals("android") && (name.equals("button1") || name.equals("button2") || name.equals("button3"))) {
            return true;
        }
        boolean permissions = pkg.endsWith(".permissioncontroller") || pkg.endsWith(".packageinstaller");
        return permissions && (name.equals("grant_dialog") || (name.startsWith("permission_") && name.endsWith("_button")));
    }

    /** The node's key: its source node id (the view's accessibility id and virtual id), stable for as long as the view lives; its path when that can't be read. */
    static String keyOf(AccessibilityNodeInfo n, String path, Win win) {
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
        for (int i = 1; !win.keys.add(unique); i++) {
            unique = key + "#" + i;
        }
        return unique;
    }

    /** Reads `n` (already entered into `budget`) and its subtree, to the limits `truncation` names. */
    static String visit(AccessibilityNodeInfo n, Win win, Obs obs, String path, int depth, String windowPkg, Budget budget) {
        String key = keyOf(n, path, win);
        Node node = new Node(key);
        win.nodes.put(key, node);
        if (n.isFocused() && obs.focus.equals("null")) {
            StringBuilder f = new StringBuilder("{\"window\":").append(win.id).append(",\"node\":");
            J.quote(f, key);
            obs.focus = f.append('}').toString();
        }
        readChildren(n, depth, budget, win.truncation, FRAMEWORK, (child, i) ->
                node.kids.add(visit(child, win, obs, path + "." + i, depth + 1, windowPkg, budget)));
        node.fields = fields(n, !node.kids.isEmpty(), windowPkg);
        node.json = members(node.fields);
        return key;
    }

    /** How a tree is walked: a node's child count, its child `i` (null when it is gone) and the release of a child once read. */
    interface Kids<N> {
        int count(N n);

        N child(N n, int i);

        void release(N child);
    }

    interface ChildVisitor<N> {
        void visit(N child, int index);
    }

    static final Kids<AccessibilityNodeInfo> FRAMEWORK = new Kids<AccessibilityNodeInfo>() {
        public int count(AccessibilityNodeInfo n) {
            return n.getChildCount();
        }

        public AccessibilityNodeInfo child(AccessibilityNodeInfo n, int i) {
            try {
                return n.getChild(i);
            } catch (RuntimeException e) {
                return null;
            }
        }

        public void release(AccessibilityNodeInfo child) {
            recycle(child);
        }
    };

    /**
     * The walk below `n` (at `depth`) to AutoMobile's limits: at most `MAX_CHILDREN` children, each
     * entered into `budget` (depth, then the node count) before it is read; the first one refused
     * ends its siblings, which would be refused the same way. The reasons go to `reasons`. No time limit.
     */
    static <N> void readChildren(N n, int depth, Budget budget, Set<String> reasons, Kids<N> kids, ChildVisitor<N> visitor) {
        int count = kids.count(n);
        if (count > MAX_CHILDREN) {
            reasons.add("max_children");
        }
        for (int i = 0; i < Math.min(count, MAX_CHILDREN); i++) {
            N child = kids.child(n, i);
            if (child == null) {
                continue;
            }
            boolean read = budget.enter(depth + 1, reasons);
            if (read) {
                visitor.visit(child, i);
            }
            kids.release(child);
            if (!read) {
                break;
            }
        }
    }

    /** A node's text as a frame carries it: null when empty, and for a password field one `•` per UTF-16 unit, whatever the framework gave. */
    static String textOf(CharSequence text, boolean password) {
        String t = nz(text);
        return password && t != null ? mask(t) : t;
    }

    /** docs/observe.md "Nodes": `A11yNode`'s fields, with Android's own under `native`. */
    static TreeMap<String, Object> fields(AccessibilityNodeInfo n, boolean hasChildren, String windowPkg) {
        String cls = nz(n.getClassName());
        if (hostsCompose(cls)) {
            composeSeen = true;
        }
        int f = flags(n);
        boolean password = (f & PASSWORD) != 0;
        // Masked at the source (CtrlProxy does): no frame holds a password field's text.
        String text = textOf(n.getText(), password);
        String desc = nz(n.getContentDescription());
        String rid = nz(n.getViewIdResourceName());
        String sd = Build.VERSION.SDK_INT >= 30 ? nz(n.getStateDescription()) : null;
        String pkg = nz(n.getPackageName());
        if (pkg == null) {
            pkg = windowPkg;
        }
        String webRole = extra(n, CHROME_ROLE);
        String role = (f & EDITABLE) != 0 ? "text_field" : role(cls, (f & CLICKABLE) != 0, hasChildren, webRole);
        TreeMap<String, Object> m = obj();
        m.put("role", role);
        // a11y_tree's rules: a field's text is its value; elsewhere the description, else the text, labels it.
        if (role.equals("text_field")) {
            m.put("label", desc);
            m.put("value", text);
        } else {
            m.put("label", desc != null ? desc : text);
            m.put("value", sd);
        }
        if (Build.VERSION.SDK_INT >= 26) {
            m.put("hint", nz(n.getHintText()));
        }
        m.put("identifier", rid);
        Rect b = new Rect();
        n.getBoundsInScreen(b);
        m.put("bounds", box(b));
        m.put("enabled", (f & ENABLED) != 0);
        m.put("focusable", (f & FOCUSABLE) != 0);
        m.put("focused", (f & FOCUSED) != 0);
        m.put("selected", (f & SELECTED) != 0);
        if ((f & CHECKABLE) != 0) {
            m.put("checked", (f & CHECKED) != 0);
        }
        m.put("heading", (f & HEADING) != 0);
        List<Object> actions = new ArrayList<>();
        List<AccessibilityNodeInfo.AccessibilityAction> list = n.getActionList();
        if (list != null) {
            for (AccessibilityNodeInfo.AccessibilityAction action : list) {
                String name = ACTIONS.get(action.getId());
                if (name == null) {
                    String label = nz(action.getLabel());
                    name = "custom:" + (label == null ? Integer.toString(action.getId()) : label);
                }
                actions.add(name);
            }
        }
        m.put("actions", actions);
        TreeMap<String, Object> nat = obj();
        List<Object> names = new ArrayList<>();
        for (int i = 0; i < FLAG_NAMES.length; i++) {
            if ((f & (1 << i)) != 0) {
                names.add(FLAG_NAMES[i]);
            }
        }
        nat.put("flags", names);
        nat.put("text", text);
        nat.put("links", password ? null : links(n.getText()));
        nat.put("web_role", webRole);
        nat.put("url", extra(n, TARGET_URL));
        nat.put("desc", desc);
        nat.put("class", cls);
        nat.put("resource-id", rid);
        nat.put("package", pkg);
        nat.put("state_description", sd);
        nat.put("error", nz(n.getError()));
        if (Build.VERSION.SDK_INT >= 28) {
            nat.put("pane_title", nz(n.getPaneTitle()));
            nat.put("tooltip", nz(n.getTooltipText()));
        }
        if (Build.VERSION.SDK_INT >= 33) {
            nat.put("unique_id", nz(n.getUniqueId()));
        }
        if (Build.VERSION.SDK_INT >= 34) {
            nat.put("container-title", nz(n.getContainerTitle()));
        }
        AccessibilityNodeInfo.RangeInfo range = n.getRangeInfo();
        if (range != null) {
            TreeMap<String, Object> r = obj();
            r.put("type", (long) range.getType());
            r.put("min", dbl(range.getMin()));
            r.put("max", dbl(range.getMax()));
            r.put("current", dbl(range.getCurrent()));
            nat.put("range", r);
        }
        AccessibilityNodeInfo.CollectionInfo coll = n.getCollectionInfo();
        if (coll != null) {
            TreeMap<String, Object> c = obj();
            c.put("rows", (long) coll.getRowCount());
            c.put("columns", (long) coll.getColumnCount());
            c.put("hierarchical", coll.isHierarchical());
            c.put("selection_mode", (long) coll.getSelectionMode());
            nat.put("collection", c);
        }
        AccessibilityNodeInfo.CollectionItemInfo item = n.getCollectionItemInfo();
        if (item != null) {
            TreeMap<String, Object> c = obj();
            c.put("row", (long) item.getRowIndex());
            c.put("row_span", (long) item.getRowSpan());
            c.put("column", (long) item.getColumnIndex());
            c.put("column_span", (long) item.getColumnSpan());
            c.put("heading", item.isHeading());
            c.put("selected", item.isSelected());
            nat.put("collection_item", c);
        }
        if (n.getInputType() != 0) {
            nat.put("input_type", (long) n.getInputType());
        }
        if (n.getLiveRegion() != 0) {
            nat.put("live_region", (long) n.getLiveRegion());
        }
        if (n.getMaxTextLength() > 0) {
            nat.put("max_text_length", (long) n.getMaxTextLength());
        }
        if (n.getDrawingOrder() != 0) {
            nat.put("drawing-order", (long) n.getDrawingOrder());
        }
        // Last: asking for the tag reads the node again, and a frame's fields are of one read.
        nat.put("test-tag", testTag(extras(n), offeredExtras(n), rid, key -> askExtra(n, key)));
        m.put("native", nat);
        return m;
    }

    /**
     * Web content's role and a link's URL, as Chromium (Chrome and the WebView) puts them in a
     * node's extras: docs/observe.md "Android native fields" (#2431).
     */
    static final String CHROME_ROLE = "AccessibilityNodeInfo.chromeRole";
    static final String TARGET_URL = "AccessibilityNodeInfo.targetUrl";

    /** The extra `name` of `n` as text, or null (none, empty, or extras that can't be read). */
    static String extra(AccessibilityNodeInfo n, String name) {
        try {
            Bundle b = n.getExtras();
            return b == null ? null : nz(b.getCharSequence(name));
        } catch (RuntimeException e) {
            return null;
        }
    }

    /** The extras `n` has for a reader that asks (API 26); null when there are none or they can't be read. */
    static List<String> offeredExtras(AccessibilityNodeInfo n) {
        try {
            return Build.VERSION.SDK_INT >= 26 ? n.getAvailableExtraData() : null;
        } catch (RuntimeException e) {
            return null;
        }
    }

    /** `n`'s extras once its app has been asked for `key`; null when the node is gone. */
    static Map<String, String> askExtra(AccessibilityNodeInfo n, String key) {
        try {
            return n.refreshWithExtraData(key, new Bundle()) ? extras(n) : null;
        } catch (RuntimeException e) {
            return null;
        }
    }

    /** The node's extras as text by key, in the Bundle's order; null when there are none or they can't be read. */
    @SuppressWarnings("deprecation")
    static Map<String, String> extras(AccessibilityNodeInfo n) {
        try {
            Bundle b = n.getExtras();
            if (b == null || b.isEmpty()) {
                return null;
            }
            Map<String, String> out = new LinkedHashMap<>();
            for (String key : b.keySet()) {
                Object v = key == null ? null : b.get(key);
                if (v != null) {
                    out.put(key, v.toString());
                }
            }
            return out;
        } catch (RuntimeException e) {
            return null;
        }
    }

    /**
     * The role a node stands for: a web link is `link` (#2431: `webRole` is Chromium's role for a
     * web content node, null elsewhere); otherwise its widget class's role,
     * `sim_core::a11y::uiautomator::role_for_class`, the rule `a11y_tree` uses for a dump. A bare
     * `View` that can be clicked and holds nothing is how Compose draws a button.
     */
    static String role(String cls, boolean clickable, boolean hasChildren, String webRole) {
        if ("link".equals(webRole)) return "link";
        String c = cls == null ? "" : cls;
        String name = c.substring(Math.max(c.lastIndexOf('.'), c.lastIndexOf('$')) + 1);
        if (name.contains("RadioButton")) return "radio";
        if (name.contains("CheckBox") || name.contains("Checkbox")) return "checkbox";
        if (name.contains("Switch") || name.contains("ToggleButton")) return "switch";
        if (name.contains("EditText") || name.contains("AutoCompleteTextView") || name.equals("TextInputEditText")) return "text_field";
        if (name.contains("Button") || name.contains("FloatingActionButton") || name.contains("Chip")) return "button";
        if (name.contains("SeekBar") || name.endsWith("Slider")) return "slider";
        if (name.contains("ImageView")) return "image";
        if (name.contains("TextView") || name.equals("Text")) return "text";
        if (name.contains("WebView")) return "web";
        if (name.contains("RecyclerView") || name.contains("ListView") || name.contains("GridView")) return "list";
        if (name.contains("ScrollView") || name.contains("ViewPager")) return "scroll_view";
        if (name.contains("Tab") && !name.contains("Table")) return "tab";
        if (clickable && !hasChildren) return "button";
        if (name.endsWith("Layout") || name.endsWith("ViewGroup") || name.equals("View") || hasChildren) return "group";
        return "other";
    }

    @SuppressWarnings("deprecation")
    static void recycle(AccessibilityWindowInfo w) {
        if (Build.VERSION.SDK_INT < 33) {
            w.recycle();
        }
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
        if (countedExtras(n)) f |= EXTRAS;
        return f;
    }

    static final String SPANS_PREFIX = "androidx.view.accessibility.AccessibilityNodeInfoCompat.SPANS_";
    static final String COMPAT_BOOLEANS = "androidx.view.accessibility.AccessibilityNodeInfoCompat.BOOLEAN_PROPERTY_KEY";

    /**
     * Whether `n` has an extra AutoMobile's wrapper pruning counts (docs/observe.md "The tree read
     * through the reader"; `VolatileExtras.isPruningNoise`): a key that isn't androidx's SPANS_
     * bookkeeping with a value, other than androidx's compat boolean bitmask at "0".
     */
    @SuppressWarnings("deprecation")
    static boolean countedExtras(AccessibilityNodeInfo n) {
        try {
            Bundle b = n.getExtras();
            if (b == null || b.isEmpty()) {
                return false;
            }
            for (String key : b.keySet()) {
                if (key == null || key.startsWith(SPANS_PREFIX)) {
                    continue;
                }
                Object value = b.get(key);
                if (value != null && !(key.equals(COMPAT_BOOLEANS) && "0".equals(value.toString()))) {
                    return true;
                }
            }
            return false;
        } catch (RuntimeException e) {
            return false;
        }
    }

    /** `DisplayManagerGlobal` and its `getRealDisplay`, or null when this release has neither. */
    static Object displayManager;
    static Method realDisplayMethod;
    static boolean displayManagerTried;

    static synchronized Display realDisplay(int id) {
        if (!displayManagerTried) {
            displayManagerTried = true;
            try {
                Class<?> global = Class.forName("android.hardware.display.DisplayManagerGlobal");
                displayManager = global.getMethod("getInstance").invoke(null);
                realDisplayMethod = global.getMethod("getRealDisplay", int.class);
            } catch (Throwable t) {
                displayManager = null;
                realDisplayMethod = null;
            }
        }
        if (realDisplayMethod == null) {
            return null;
        }
        try {
            return (Display) realDisplayMethod.invoke(displayManager, id);
        } catch (Throwable t) {
            return null;
        }
    }

    static final java.util.regex.Pattern APP_DISPLAY = java.util.regex.Pattern.compile("virtual:([^,:]+),\\d+,(.+),\\d+");

    /**
     * The name `tap`, `swipe` and `screenshot` take for an overlay display or one an app created
     * (#4101), which outlives its id: `overlay:<n>`, `virtual:<package>:<name>`. Null for a built-in
     * display, and one a recording made as shell. `sim_guest::display_inventory` reads the same.
     */
    static String displayKey(int id) {
        try {
            Object info = displayManager.getClass().getMethod("getDisplayInfo", int.class).invoke(displayManager, id);
            String unique = (String) info.getClass().getField("uniqueId").get(info);
            if (unique.startsWith("overlay:")) {
                return unique;
            }
            java.util.regex.Matcher made = APP_DISPLAY.matcher(unique);
            String key = made.matches() ? "virtual:" + made.group(1) + ":" + made.group(2) : unique;
            return key.matches("virtual:[^,:]+:.+") && !key.startsWith("virtual:com.android.shell:") ? key : null;
        } catch (Throwable t) {
            return null;
        }
    }

    /**
     * Each display a window is on that can be read, by id: id, real size (`getRealSize`, which is
     * the logical size: `wm size` applied and turned with the rotation, the pixels a tap is in),
     * density over 160, rotation and its insets (#4464). Each is read on its own, so one that is
     * gone (null) or throws leaves the others.
     */
    static TreeMap<Integer, Object> displays(TreeSet<Integer> ids) {
        TreeMap<Integer, Object> out = new TreeMap<>();
        Map<Integer, Display> shown = new HashMap<>();
        for (int id : ids) {
            try {
                Display d = realDisplay(id);
                if (d == null) {
                    continue;
                }
                Point size = new Point();
                d.getRealSize(size);
                DisplayMetrics m = new DisplayMetrics();
                d.getRealMetrics(m);
                TreeMap<String, Object> j = obj();
                j.put("id", (long) id);
                j.put("width", (long) size.x);
                j.put("height", (long) size.y);
                j.put("scale", m.densityDpi / 160.0);
                j.put("rotation", (long) d.getRotation());
                String key = displayKey(id);
                if (key != null) {
                    j.put("key", key);
                }
                out.put(id, j);
                shown.put(id, d);
            } catch (Throwable t) {
                // This display is left out, and so are its windows.
            }
        }
        addInsets(out, shown);
        return out;
    }

    // ---- Display insets (#4464) --------------------------------------------------------------

    /** One `InsetsSource` of the window manager's dump: a bar, a gesture area or a cutout side. */
    static final class Source {
        /** `WindowInsets.Type`'s name: `statusBars`, `navigationBars`, `captionBar`, `displayCutout`, `systemGestures`, `mandatorySystemGestures` or `tappableElement`. */
        String type;
        /** Left, top, right, bottom in the display's pixels as it shows. */
        int[] frame;
        boolean visible;
        /** `TOP`, `BOTTOM`, `LEFT` or `RIGHT`, or null when the dump names none. */
        String side;
    }

    static final java.util.regex.Pattern SOURCE_FRAME =
            java.util.regex.Pattern.compile("[fF]rame=\\D*?(-?\\d+)\\D+?(-?\\d+)\\D+?(-?\\d+)\\D+?(-?\\d+)");
    static final java.util.regex.Pattern SOURCE_VISIBLE = java.util.regex.Pattern.compile("[vV]isible=(true|false)");
    static final java.util.regex.Pattern SOURCE_SIDE = java.util.regex.Pattern.compile("sideHint=(\\w+)");
    static final java.util.regex.Pattern SOURCE_ID = java.util.regex.Pattern.compile("\\bid=(\\S+)");
    static final java.util.regex.Pattern SOURCE_TYPE = java.util.regex.Pattern.compile("[tT]ype=(\\S+)");
    static final java.util.regex.Pattern DISPLAY_ID = java.util.regex.Pattern.compile("mDisplayId=(\\d+)");

    /** The `WindowInsets.Type` an `InsetsSource`'s type names (`statusBars`, or older releases' `ITYPE_STATUS_BAR`), or null for one that isn't a bar, gesture area or cutout (the keyboard). */
    static String insetType(String raw) {
        String t = raw.toUpperCase(Locale.ROOT).replace("_", "");
        if (t.contains("EXTRA") || t.contains("CLIMATE")) {
            return null;
        }
        if (t.contains("MANDATORY") && t.contains("GESTURE")) {
            return "mandatorySystemGestures";
        }
        if (t.contains("GESTURE")) {
            return "systemGestures";
        }
        if (t.contains("TAPPABLE")) {
            return "tappableElement";
        }
        if (t.contains("STATUSBAR")) {
            return "statusBars";
        }
        if (t.contains("NAVIGATIONBAR")) {
            return "navigationBars";
        }
        if (t.contains("CAPTION")) {
            return "captionBar";
        }
        if (t.contains("CUTOUT")) {
            return "displayCutout";
        }
        return null;
    }

    /**
     * The sources of each display in `dumpsys window displays`, by display id: the `InsetsSource`
     * lines of its section, each source once (the dump lists a source again under its provider).
     * `crates/sim-core/src/safe_area.rs` reads the same lines on the host.
     */
    static Map<Integer, List<Source>> parseInsetSources(String dump) {
        Map<Integer, List<Source>> out = new HashMap<>();
        List<Source> current = null;
        Set<String> seen = new HashSet<>();
        for (String raw : dump.split("\n")) {
            String line = raw.trim();
            if (line.startsWith("Display: ")) {
                java.util.regex.Matcher id = DISPLAY_ID.matcher(line);
                current = id.find() ? out.computeIfAbsent(Integer.parseInt(id.group(1)), k -> new ArrayList<>()) : null;
                seen = new HashSet<>();
            } else if (current != null && line.startsWith("InsetsSource")) {
                java.util.regex.Matcher type = SOURCE_TYPE.matcher(line);
                java.util.regex.Matcher frame = SOURCE_FRAME.matcher(line);
                if (!type.find() || !frame.find()) {
                    continue;
                }
                String name = insetType(type.group(1));
                java.util.regex.Matcher id = SOURCE_ID.matcher(line);
                if (name == null || !seen.add(id.find() ? id.group(1) : line)) {
                    continue;
                }
                Source src = new Source();
                src.type = name;
                src.frame = new int[] {Integer.parseInt(frame.group(1)), Integer.parseInt(frame.group(2)),
                        Integer.parseInt(frame.group(3)), Integer.parseInt(frame.group(4))};
                java.util.regex.Matcher visible = SOURCE_VISIBLE.matcher(line);
                src.visible = visible.find() && visible.group(1).equals("true");
                java.util.regex.Matcher side = SOURCE_SIDE.matcher(line);
                src.side = side.find() ? side.group(1) : null;
                current.add(src);
            }
        }
        return out;
    }

    /**
     * The side of the display a source's frame lies along when the dump names none, as
     * `InsetsSource.calculateInsets` decides: 0 top, 1 bottom, 2 left, 3 right, or -1.
     */
    static int sideOf(Source s, int w, int h) {
        if (s.side != null) {
            switch (s.side) {
                case "TOP": return 0;
                case "BOTTOM": return 1;
                case "LEFT": return 2;
                case "RIGHT": return 3;
                default: break;
            }
        }
        int l = s.frame[0], t = s.frame[1], r = s.frame[2], b = s.frame[3];
        if (l <= 0 && r >= w) {
            if (t <= 0) {
                return 0;
            }
            if (b >= h) {
                return 1;
            }
        }
        if (t <= 0 && b >= h) {
            if (l <= 0) {
                return 2;
            }
            if (r >= w) {
                return 3;
            }
        }
        return -1;
    }

    /**
     * The edges the sources of `types` take from a display `w` by `h`, `{top, bottom, left, right}`:
     * on each side the largest of them, as `WindowInsets.getInsets` takes it. Only the visible ones
     * count unless `ignoreVisibility` (`getInsetsIgnoringVisibility`).
     */
    static int[] edges(List<Source> sources, boolean ignoreVisibility, int w, int h, String... types) {
        int[] e = new int[4];
        List<String> want = Arrays.asList(types);
        for (Source s : sources) {
            if (!want.contains(s.type) || !(ignoreVisibility || s.visible) || s.frame[2] <= s.frame[0] || s.frame[3] <= s.frame[1]) {
                continue;
            }
            int side = sideOf(s, w, h);
            if (side < 0) {
                continue;
            }
            int inset = side == 0 ? s.frame[3] : side == 1 ? h - s.frame[1] : side == 2 ? s.frame[2] : w - s.frame[0];
            e[side] = Math.max(e[side], Math.max(0, Math.min(inset, Math.max(w, h))));
        }
        return e;
    }

    static boolean shows(List<Source> sources, String type) {
        for (Source s : sources) {
            if (s.type.equals(type) && s.visible) {
                return true;
            }
        }
        return false;
    }

    static TreeMap<String, Object> edgesJson(int[] e) {
        TreeMap<String, Object> m = obj();
        m.put("top", (long) e[0]);
        m.put("bottom", (long) e[1]);
        m.put("left", (long) e[2]);
        m.put("right", (long) e[3]);
        return m;
    }

    /** AutoMobile's `DisplayCutoutInfo.unknown()`: a cutout whose shape can't be vouched for. */
    static TreeMap<String, Object> cutoutUnknown() {
        TreeMap<String, Object> m = obj();
        m.put("classification", "unknown");
        return m;
    }

    /**
     * AutoMobile's `DisplayCutoutInfo.fromBoundingRects` (`none` for no cutout, `notch` for one broad
     * shallow obstruction along an edge, `hole_punch` for one small obstruction clear of every edge,
     * else `unknown`, with the bounds kept for several). `rects` is each non-empty `{left, top, right,
     * bottom}`, or null when the display has no cutout.
     */
    static TreeMap<String, Object> cutoutInfo(List<int[]> rects, int w, int h) {
        if (rects == null) {
            TreeMap<String, Object> none = obj();
            none.put("classification", "none");
            return none;
        }
        if (w <= 0 || h <= 0 || rects.isEmpty()) {
            return cutoutUnknown();
        }
        List<Object> bounds = new ArrayList<>();
        for (int[] r : rects) {
            if (r[2] - r[0] <= 0 || r[3] - r[1] <= 0 || r[0] < 0 || r[1] < 0 || r[2] > w || r[3] > h) {
                return cutoutUnknown();
            }
            TreeMap<String, Object> b = obj();
            b.put("x", (long) r[0]);
            b.put("y", (long) r[1]);
            b.put("width", (long) (r[2] - r[0]));
            b.put("height", (long) (r[3] - r[1]));
            bounds.add(b);
        }
        String kind = "unknown";
        if (rects.size() == 1) {
            int[] r = rects.get(0);
            int bw = r[2] - r[0], bh = r[3] - r[1];
            boolean notch = ((r[1] == 0 || r[3] == h) && bw * 5 >= w && bh * 4 <= h)
                    || ((r[0] == 0 || r[2] == w) && bh * 5 >= h && bw * 4 <= w);
            boolean touches = r[0] == 0 || r[1] == 0 || r[2] == w || r[3] == h;
            boolean hole = !touches && bw * 6 <= w && bh * 6 <= h && (long) bw * bh * 100 <= (long) w * h;
            kind = notch ? "notch" : hole ? "hole_punch" : "unknown";
        }
        TreeMap<String, Object> m = obj();
        m.put("classification", kind);
        m.put("bounds", bounds);
        return m;
    }

    /**
     * A display's `insets` (docs/observe.md "Display insets"), AutoMobile's `ObservationInsetsInfo`
     * from the dump's sources: the system bars visible and stable, the cutout's edges and shape, the
     * gesture areas, `tappable_element` (the part of the bars that takes touches: the bar's height
     * on three-button navigation, 0 on gesture navigation) and which bars are showing. Null when the
     * dump has no source for the display.
     */
    static TreeMap<String, Object> insetsJson(List<Source> sources, int w, int h, List<int[]> cutout) {
        if (sources == null || sources.isEmpty()) {
            return null;
        }
        String[] bars = {"statusBars", "navigationBars", "captionBar"};
        TreeMap<String, Object> systemBars = obj();
        systemBars.put("visible", edgesJson(edges(sources, false, w, h, bars)));
        systemBars.put("stable", edgesJson(edges(sources, true, w, h, bars)));
        boolean status = shows(sources, "statusBars");
        boolean nav = shows(sources, "navigationBars");
        TreeMap<String, Object> chrome = obj();
        chrome.put("visibility", status && nav ? "visible" : !status && !nav ? "hidden" : "partial");
        chrome.put("status_bar", status ? "visible" : "hidden");
        chrome.put("navigation_bar", nav ? "visible" : "hidden");
        TreeMap<String, Object> m = obj();
        m.put("source", "window-manager-dump");
        m.put("units", "physical-pixels");
        m.put("system_bars", systemBars);
        m.put("display_cutout", edgesJson(edges(sources, true, w, h, "displayCutout")));
        m.put("display_cutout_info", cutoutInfo(cutout, w, h));
        m.put("system_gestures", edgesJson(edges(sources, false, w, h, "systemGestures")));
        m.put("mandatory_system_gestures", edgesJson(edges(sources, false, w, h, "mandatorySystemGestures")));
        m.put("tappable_element", edgesJson(edges(sources, false, w, h, "tappableElement")));
        m.put("system_chrome", chrome);
        return m;
    }

    /** `AccessibilityServiceInfo.FEEDBACK_ALL_MASK`: a service of any feedback. */
    static final int ANY_FEEDBACK = -1;
    /** `UserHandle.USER_CURRENT`. */
    static final int USER_CURRENT = -2;

    /** The accessibility manager's proxy, once asked for. */
    static volatile Object accessibility;

    /**
     * Whether a service that explores by touch (TalkBack) takes the touches now, for an `observe`'s answer alone (a
     * watch's frames don't say it): `"touch_exploration":true`, nothing when none does, and `null` when it can't be
     * read. The host takes it out of the frame. One call to system_server, no further round trip to the host (#6066).
     */
    static String touchExploration() {
        try {
            Object manager = accessibility;
            if (manager == null) {
                Method get = Class.forName("android.os.ServiceManager").getMethod("getService", String.class);
                IBinder binder = (IBinder) get.invoke(null, "accessibility");
                manager = Class.forName("android.view.accessibility.IAccessibilityManager$Stub")
                        .getMethod("asInterface", IBinder.class).invoke(null, binder);
                accessibility = manager;
            }
            Object enabled = Class.forName("android.view.accessibility.IAccessibilityManager")
                    .getMethod("getEnabledAccessibilityServiceList", int.class, int.class).invoke(manager, ANY_FEEDBACK, USER_CURRENT);
            if (!(enabled instanceof List)) {
                // A `ParceledListSlice`, where the platform answers one.
                enabled = enabled.getClass().getMethod("getList").invoke(enabled);
            }
            for (Object service : (List<?>) enabled) {
                if ((((AccessibilityServiceInfo) service).flags & AccessibilityServiceInfo.FLAG_REQUEST_TOUCH_EXPLORATION_MODE) != 0) {
                    return ",\"touch_exploration\":true";
                }
            }
            return "";
        } catch (Throwable t) {
            return ",\"touch_exploration\":null";
        }
    }

    /** `dumpsys window displays` as this process reads it: the `window` service's `dump` into a pipe. */
    static String windowDump() throws Exception {
        Method get = Class.forName("android.os.ServiceManager").getMethod("getService", String.class);
        IBinder binder = (IBinder) get.invoke(null, "window");
        if (binder == null) {
            throw new IllegalStateException("no `window` service");
        }
        FileDescriptor[] pipe = Os.pipe();
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        Thread reader = new Thread(() -> {
            try (FileInputStream in = new FileInputStream(pipe[0])) {
                byte[] buf = new byte[8192];
                int n;
                while ((n = in.read(buf)) > 0) {
                    out.write(buf, 0, n);
                }
            } catch (IOException ignored) {
                // What was read is what there is.
            }
        }, "simee-ui-dump");
        reader.setDaemon(true);
        reader.start();
        try {
            binder.dump(pipe[1], new String[] {"displays"});
        } finally {
            Os.close(pipe[1]);
        }
        reader.join(INSETS_READ_MS);
        return out.toString("UTF-8");
    }

    /** Where the dump comes from and the API level it is read on: the window service and `Build`, replaced by a test. */
    static Callable<String> dumpSource = SimeeUi::windowDump;
    static java.util.function.IntSupplier apiLevel = () -> Build.VERSION.SDK_INT;
    /** Said once: a dump that can't be read fails on every capture, and the log is not for that. */
    static boolean insetsFailureLogged;

    /**
     * Adds `insets` to each display the window manager has sources for (API 30+; none below, and
     * none when the dump can't be read). The dump is read on every capture: the bars an app hides
     * and shows are what a tap is judged by. A dump that can't be read or parsed (no `window`
     * service, a refused dump, a line of a shape this release doesn't have) leaves `insets` out
     * and the frame whole; so does a display whose own insets can't be built.
     */
    static void addInsets(TreeMap<Integer, Object> described, Map<Integer, Display> shown) {
        if (apiLevel.getAsInt() < INSETS_API || described.isEmpty()) {
            return;
        }
        Map<Integer, List<Source>> sources;
        try {
            sources = guarded(INSETS_KEY, INSETS_READ_MS, INSETS_QUARANTINE_MS, () -> parseInsetSources(dumpSource.call())).value;
        } catch (Throwable t) {
            if (!insetsFailureLogged) {
                insetsFailureLogged = true;
                System.out.println("simee-ui leaves insets out: " + describe(t));
                System.out.flush();
            }
            return;
        }
        if (sources == null) {
            return;
        }
        for (Map.Entry<Integer, Object> e : described.entrySet()) {
            try {
                Map<String, Object> j = cast(e.getValue());
                int w = ((Long) j.get("width")).intValue();
                int h = ((Long) j.get("height")).intValue();
                TreeMap<String, Object> insets = insetsJson(sources.get(e.getKey()), w, h, cutoutOf(shown.get(e.getKey())));
                if (insets != null) {
                    j.put("insets", insets);
                }
            } catch (Throwable t) {
                // This display has no insets; the others and the frame stay.
            }
        }
    }

    /** The boxes of a display's cutout (`Display.getCutout`), empty for one that can't be read, null for none. */
    static List<int[]> cutoutOf(Display display) {
        try {
            android.view.DisplayCutout c = display.getCutout();
            if (c == null) {
                return null;
            }
            List<int[]> out = new ArrayList<>();
            for (Rect r : c.getBoundingRects()) {
                if (!r.isEmpty()) {
                    out.add(new int[] {r.left, r.top, r.right, r.bottom});
                }
            }
            return out;
        } catch (RuntimeException ex) {
            return new ArrayList<>();
        }
    }

    // ---- Rotation provenance (#4473) ---------------------------------------------------------

    /**
     * Counts, per display, the changes that can invalidate the rotation a read took (AutoMobile's
     * `RotationProvenanceTracker`): a display is added, removed or changed in its size or rotation.
     * A read that ends with the same count and the same rotation it began with read one orientation;
     * an A -> B -> A turn leaves the rotation as it was and the count not.
     */
    static final class DisplayWatch {
        final Map<Integer, AtomicLong> generations = new java.util.concurrent.ConcurrentHashMap<>();
        /** Each display's size and rotation as the last event or the baseline saw them. */
        final Map<Integer, String> last = new java.util.concurrent.ConcurrentHashMap<>();
        volatile Handler handler;
        /** A display's size and rotation as a change is judged by, null when it can't be read (replaced by a test). */
        java.util.function.Function<Integer, String> stateOf = id -> {
            Display d = realDisplay(id);
            if (d == null) {
                return null;
            }
            Point size = new Point();
            d.getRealSize(size);
            return size.x + "x" + size.y + "/" + d.getRotation();
        };
        boolean tried;

        AtomicLong counter(int id) {
            return generations.computeIfAbsent(id, k -> new AtomicLong());
        }

        long generation(int id) {
            return counter(id).get();
        }

        /** Whether display changes are counted: they are once a listener is registered. */
        boolean tracked() {
            return handler != null;
        }

        /** Registers the listener once; a release without the hidden API leaves `tracked` false. */
        synchronized void start() {
            if (tried) {
                return;
            }
            tried = true;
            try {
                Class<?> global = Class.forName("android.hardware.display.DisplayManagerGlobal");
                Object manager = global.getMethod("getInstance").invoke(null);
                HandlerThread thread = new HandlerThread("simee-ui-display");
                thread.start();
                if (!attach(global, manager, new Handler(thread.getLooper()))) {
                    thread.quit();
                }
            } catch (Throwable t) {
                System.out.println("simee-ui doesn't count display changes: " + describe(t));
                System.out.flush();
            }
        }

        /**
         * Takes each display's state, then registers the listener on `manager` (a `DisplayManagerGlobal`)
         * with `h`; false when this release has no overload to register through.
         */
        boolean attach(Class<?> global, Object manager, Handler h) throws Exception {
            android.hardware.display.DisplayManager.DisplayListener listener = new android.hardware.display.DisplayManager.DisplayListener() {
                @Override
                public void onDisplayAdded(int id) {
                    changed(id, true);
                }

                @Override
                public void onDisplayRemoved(int id) {
                    last.remove(id);
                    changed(id, true);
                }

                @Override
                public void onDisplayChanged(int id) {
                    changed(id, false);
                }
            };
            Method register = registerOverload(global.getMethods());
            if (register == null) {
                return false;
            }
            // What each display is now, so the first event on one that never turned changes nothing.
            baseline(displayIds(global, manager));
            register.invoke(manager, registerArgs(register, listener, h));
            handler = h;
            return true;
        }

        /**
         * The `DisplayManagerGlobal.registerDisplayListener` that takes a `Handler`: `(listener,
         * handler)` before API 33, then `(.., events)`, `(.., events, package)` and `(.., events,
         * privateEvents)` by release, the fewest arguments first. The `Executor` overloads of the
         * same name and arity are not it, so the second parameter is checked, not the count alone
         * (`getMethods` has no order). Null when this release has none.
         */
        static Method registerOverload(Method[] methods) {
            Method best = null;
            for (Method m : methods) {
                Class<?>[] types = m.getParameterTypes();
                if (!m.getName().equals("registerDisplayListener") || types.length < 2
                        || types[0] != android.hardware.display.DisplayManager.DisplayListener.class || types[1] != Handler.class) {
                    continue;
                }
                if (best == null || types.length < best.getParameterTypes().length) {
                    best = m;
                }
            }
            return best;
        }

        /**
         * The arguments of `register`: the listener and handler, then added, removed and changed
         * (`DisplayManager.EVENT_FLAG_DISPLAY_*`: 7) for the first `long`, no private events, and the
         * shell's package for a `String`.
         */
        static Object[] registerArgs(Method register, Object listener, Handler handler) {
            Class<?>[] types = register.getParameterTypes();
            Object[] args = new Object[types.length];
            args[0] = listener;
            args[1] = handler;
            boolean events = true;
            for (int i = 2; i < types.length; i++) {
                if (types[i] == String.class) {
                    args[i] = "com.android.shell";
                } else if (types[i] == long.class) {
                    args[i] = events ? 7L : 0L;
                    events = false;
                } else {
                    args[i] = 0;
                }
            }
            return args;
        }

        /** The ids of the displays there are now (`DisplayManagerGlobal.getDisplayIds`), none when this release won't say. */
        static int[] displayIds(Class<?> global, Object manager) {
            try {
                return (int[]) global.getMethod("getDisplayIds").invoke(manager);
            } catch (Throwable t) {
                try {
                    return (int[]) global.getMethod("getDisplayIds", boolean.class).invoke(manager, false);
                } catch (Throwable u) {
                    return new int[0];
                }
            }
        }

        /** Records each display's state, unless an event already has: the first change event on a display that never turned counts nothing. */
        void baseline(int[] ids) {
            for (int id : ids) {
                try {
                    String now = stateOf.apply(id);
                    if (now != null) {
                        last.putIfAbsent(id, now);
                    }
                } catch (RuntimeException e) {
                    // This display has no baseline: its first change counts, as it did.
                }
            }
        }

        /** A display event: counted unless a change left the display's size and rotation as they were. */
        void changed(int id, boolean always) {
            String now = stateOf.apply(id);
            if (!always) {
                if (now == null || now.equals(last.put(id, now))) {
                    return;
                }
            } else if (now != null) {
                last.put(id, now);
            }
            counter(id).incrementAndGet();
        }

        /** Waits for the events delivered before this call, as AutoMobile's `synchronize`; false when that can't be proven. */
        boolean drained() {
            Handler h = handler;
            if (h == null) {
                return false;
            }
            CountDownLatch barrier = new CountDownLatch(1);
            if (!h.post(barrier::countDown)) {
                return false;
            }
            try {
                return barrier.await(1_000, TimeUnit.MILLISECONDS);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return false;
            }
        }
    }

    static final DisplayWatch WATCH = new DisplayWatch();

    /** A display's rotation now (`Display.getRotation`), or null when it can't be read. */
    static java.util.function.Function<Integer, Long> rotationNow = id -> {
        try {
            Display d = realDisplay(id);
            return d == null ? null : (Long) (long) d.getRotation();
        } catch (RuntimeException e) {
            return null;
        }
    };

    /** Each display's change count now (a display never counted is at 0). */
    static Map<Integer, Long> generations() {
        Map<Integer, Long> out = new HashMap<>();
        for (Map.Entry<Integer, AtomicLong> e : WATCH.generations.entrySet()) {
            out.put(e.getKey(), e.getValue().get());
        }
        return out;
    }

    /**
     * Whether a read's rotation is proven: it ended on the rotation it began with and, when display
     * changes are counted, no change was counted meanwhile (`rotationIfUnchanged`).
     */
    static boolean rotationHolds(boolean counted, long countAtStart, long countAtEnd, long rotationAtStart, Long rotationAtEnd) {
        return rotationAtEnd != null && rotationAtEnd == rotationAtStart && (!counted || countAtStart == countAtEnd);
    }

    /**
     * Nulls the `rotation` of a display whose rotation the read can't vouch for, and marks its
     * cutout `unknown` (the bounds are only meaningful in the orientation of the size), as
     * AutoMobile does when a display change landed during its capture.
     */
    static void settleRotation(TreeMap<Integer, Object> described, Map<Integer, Long> before) {
        boolean counted = WATCH.tracked();
        // Every event delivered up to now has been counted before the counts are read again.
        boolean drained = !counted || WATCH.drained();
        for (Map.Entry<Integer, Object> e : described.entrySet()) {
            Map<String, Object> j = cast(e.getValue());
            Object start = j.get("rotation");
            Long end = rotationNow.apply(e.getKey());
            boolean holds = start != null && drained
                    && rotationHolds(counted, before.getOrDefault(e.getKey(), 0L), WATCH.generation(e.getKey()), (Long) start, end);
            if (!holds) {
                j.remove("rotation");
                if (j.get("insets") != null) {
                    cast(j.get("insets")).put("display_cutout_info", cutoutUnknown());
                }
            }
        }
    }

    // ---- Frames ------------------------------------------------------------------------------

    static String head(String frame, Obs s) {
        StringBuilder sb = new StringBuilder("\"wire\":").append(WIRE).append(",\"frame\":\"").append(frame).append('"');
        if (frame.equals("observe")) {
            sb.append(",\"platform\":\"android\",\"source\":\"uiautomation\"");
        }
        return sb.append(",\"epoch\":\"").append(EPOCH).append("\",\"seq\":").append(s.seq).append(",\"device_uptime_ms\":").append(s.up)
                .append(",\"read_ms\":").append(s.ms).toString();
    }

    /** An observe frame. */
    static String full(Obs s) {
        return full(s, "");
    }

    /** An observe frame with the envelope members `more` (each led by a comma). */
    static String full(Obs s, String more) {
        StringBuilder out = new StringBuilder("{").append(head("observe", s)).append(more).append(",\"displays\":").append(s.displays)
                .append(",\"focus\":").append(s.focus);
        if (s.windowState != null) {
            out.append(",\"window_state\":").append(s.windowState);
        }
        out.append(",\"windows\":[");
        for (int i = 0; i < s.windows.size(); i++) {
            if (i > 0) {
                out.append(',');
            }
            window(out, s.windows.get(i));
        }
        return out.append("]}").toString();
    }

    /** A whole window: `id`, its fields, `hash`, and its tree with each node's `id` and `order`. */
    static void window(StringBuilder out, Win w) {
        out.append("{\"id\":").append(w.id).append(',').append(w.json).append(",\"hash\":\"").append(w.hash).append("\",\"root\":");
        if (w.root == null) {
            out.append("null");
        } else {
            tree(out, w, w.root, "0", new int[1]);
        }
        out.append('}');
    }

    static void tree(StringBuilder out, Win w, String key, String path, int[] order) {
        Node n = w.nodes.get(key);
        out.append("{\"key\":");
        J.quote(out, key);
        out.append(",\"id\":\"").append(path).append("\",\"order\":").append(order[0]++).append(',').append(n.json).append(",\"children\":[");
        for (int i = 0; i < n.kids.size(); i++) {
            if (i > 0) {
                out.append(',');
            }
            tree(out, w, n.kids.get(i), path + "." + i, order);
        }
        out.append("]}");
    }

    /**
     * The diff frame from `a` to `b`, or null when nothing differs (bounds included). A window that
     * stays is sent as ops (adds and updates pre-order, then one remove per removed subtree), or
     * whole when its ops would outnumber half its nodes.
     */
    static String diff(Obs a, Obs b) {
        Map<Integer, Win> before = new HashMap<>();
        for (Win w : a.windows) {
            before.put(w.id, w);
        }
        StringBuilder added = new StringBuilder();
        StringBuilder changed = new StringBuilder();
        StringBuilder order = new StringBuilder();
        HashSet<Integer> present = new HashSet<>();
        for (Win w : b.windows) {
            present.add(w.id);
            comma(order).append(w.id);
            Win old = before.get(w.id);
            if (old == null) {
                window(comma(added), w);
                continue;
            }
            StringBuilder ops = new StringBuilder();
            int count = 0;
            for (Node n : w.nodes.values()) {
                Node was = old.nodes.get(n.key);
                if (was != null && was.json.equals(n.json) && was.kids.equals(n.kids)) {
                    continue;
                }
                comma(ops).append("{\"op\":\"").append(was == null ? "add" : "update").append("\",\"key\":");
                J.quote(ops, n.key);
                ops.append(",\"node\":{").append(n.json).append(",\"child_keys\":[");
                for (int i = 0; i < n.kids.size(); i++) {
                    if (i > 0) {
                        ops.append(',');
                    }
                    J.quote(ops, n.kids.get(i));
                }
                ops.append("]}}");
                count++;
            }
            Map<String, String> parent = new HashMap<>();
            for (Node o : old.nodes.values()) {
                for (String k : o.kids) {
                    parent.put(k, o.key);
                }
            }
            for (Node o : old.nodes.values()) {
                String p = parent.get(o.key);
                if (!w.nodes.containsKey(o.key) && (p == null || w.nodes.containsKey(p))) {
                    comma(ops).append("{\"op\":\"remove\",\"key\":");
                    J.quote(ops, o.key);
                    ops.append('}');
                    count++;
                }
            }
            boolean own = !old.json.equals(w.json) || !eq(old.root, w.root);
            if (!own && count == 0) {
                continue;
            }
            if (count > WHOLE_OPS && count > w.nodes.size() / 2) {
                window(comma(added), w);
                continue;
            }
            comma(changed).append("{\"id\":").append(w.id).append(",\"hash\":\"").append(w.hash).append('"');
            if (own) {
                changed.append(",\"window\":{").append(w.json).append(",\"root\":");
                if (w.root == null) {
                    changed.append("null");
                } else {
                    J.quote(changed, w.root);
                }
                changed.append('}');
            }
            changed.append(",\"ops\":[").append(ops).append("]}");
        }
        StringBuilder removed = new StringBuilder();
        for (Win w : a.windows) {
            if (!present.contains(w.id)) {
                comma(removed).append(w.id);
            }
        }
        boolean orderChanged = a.windows.size() != b.windows.size();
        for (int i = 0; !orderChanged && i < b.windows.size(); i++) {
            orderChanged = a.windows.get(i).id != b.windows.get(i).id;
        }
        boolean displaysChanged = !a.displays.equals(b.displays);
        boolean focusChanged = !a.focus.equals(b.focus);
        boolean stateChanged = !eq(a.windowState, b.windowState);
        if (added.length() == 0 && changed.length() == 0 && removed.length() == 0 && !orderChanged && !displaysChanged && !focusChanged
                && !stateChanged) {
            return null;
        }
        StringBuilder out = new StringBuilder("{").append(head("diff", b)).append(",\"base_seq\":").append(a.seq)
                .append(",\"windows\":{\"added\":[").append(added).append("],\"removed\":[").append(removed)
                .append("],\"changed\":[").append(changed).append("]}");
        // The order goes whenever it changed, and whenever a window is added (or sent whole) or removed.
        if (orderChanged || added.length() > 0 || removed.length() > 0) {
            out.append(",\"order\":[").append(order).append(']');
        }
        if (displaysChanged) {
            out.append(",\"displays\":").append(b.displays);
        }
        if (focusChanged) {
            out.append(",\"focus\":").append(b.focus);
        }
        if (stateChanged) {
            out.append(",\"window_state\":").append(b.windowState == null ? "null" : b.windowState);
        }
        return out.append('}').toString();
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

    /** The watch stream's state, and the watcher list's changes, only on the `work` thread. */
    static final class Watch {
        static Obs base;
        static long lastStructural;
        static boolean pending;
        static boolean scheduled;
        static boolean animating;
        static long animationEnd;
        static long lastStart = -1;
        /** A `recheck` is posted and hasn't run. */
        static boolean rechecking;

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
            long now = uptime.getAsLong();
            long elapsed = lastStart < 0 ? INTERVAL_MS : now - lastStart;
            long wait = Math.max(QUICK_MS, INTERVAL_MS - elapsed);
            if (animating) {
                wait = Math.max(wait, animationEnd - now);
            }
            scheduled = true;
            poster.accept(Watch::fire, wait);
        }

        /** The read and the clock the watch uses (replaced by a test: neither runs on a JVM). */
        static java.util.function.Supplier<Obs> reader = SimeeUi::extract;
        static java.util.function.LongSupplier uptime = SystemClock::uptimeMillis;
        /** Runs `fire` on the watch thread after a delay (replaced by a test: there is no handler on a JVM). */
        static java.util.function.BiConsumer<Runnable, Long> poster = (r, delay) -> work.postDelayed(r, delay);

        /**
         * Compose raises accessibility events only while an accessibility service is enabled, and a
         * UiAutomation connection isn't one (#4844): text typed in a Compose field, or a counter that
         * moves, tells this reader nothing. So while someone watches and the last read had a Compose
         * view, the screen is read again RECHECK_MS after it, event or not.
         */
        static void recheckLater(Obs s) {
            if (s.compose && !rechecking && !watchers.isEmpty()) {
                rechecking = true;
                poster.accept(Watch::recheck, RECHECK_MS);
            }
        }

        static void recheck() {
            rechecking = false;
            if (watchers.isEmpty()) {
                return;
            }
            if (scheduled) {
                // An event's read is due, and posts the next of these.
                return;
            }
            read(false);
        }

        static void fire() {
            scheduled = false;
            pending = false;
            read(true);
        }

        /** Reads the screen for the watchers: `asked` by an event, or a `recheck` with none. */
        static void read(boolean asked) {
            if (watchers.isEmpty()) {
                return;
            }
            // A recheck leaves an event's timing alone: neither its interval nor its animation window starts here.
            if (asked) {
                lastStart = uptime.getAsLong();
            }
            Obs s;
            try {
                s = reader.get();
            } catch (RuntimeException e) {
                broadcast(readError(e));
                if (base != null) {
                    recheckLater(base);
                }
                schedule();
                return;
            }
            recheckLater(s);
            if (!asked && s.structural == lastStructural) {
                // The same shape with no event says nothing of an animation.
            } else if (s.structural == lastStructural) {
                animating = true;
                animationEnd = uptime.getAsLong() + ANIMATION_MS;
            } else {
                animating = false;
                lastStructural = s.structural;
            }
            String d = base == null ? null : diff(base, s);
            if (d != null) {
                // Stale even when no event said so (a recheck's find).
                raise(STALE_UPTO, base.seq);
                revalidated = null;
                base = s;
                broadcast(d);
            } else if (base != null) {
                // Nothing differs, but an event may have marked the frame the watchers hold stale.
                unchanged(base, s);
            }
            schedule();
        }

        /**
         * A watcher joins, or rejoins to resync: it gets the whole screen as of the frame the other
         * watchers hold, so the diffs they get keep following. When the screen changed, they get the
         * diff to it first and everyone moves on; when it didn't, the base stays where it is (a read
         * counts a new seq, and moving the base to it would leave them a frame behind).
         */
        static void join(Client c) {
            if (c.closed || !c.watching) {
                return;
            }
            // Checked before the remove: a sole watcher that sends watch again is not the first.
            boolean first = watchers.isEmpty();
            watchers.remove(c);
            if (first) {
                // The first watcher after none: what live regions said before is forgotten, so a
                // region that says "Saved" again now is sent again (#3048).
                Events.forget();
            }
            Obs s;
            try {
                s = reader.get();
            } catch (RuntimeException e) {
                c.send(readError(e));
                return;
            }
            Obs whole = s;
            if (base == null || watchers.isEmpty()) {
                base = s;
            } else {
                String d = diff(base, s);
                if (d != null) {
                    base = s;
                    broadcast(d);
                } else {
                    // The joiner gets the base's seq, so the base must be current if the screen is.
                    unchanged(base, s);
                    whole = asOf(base, s);
                }
            }
            lastStructural = s.structural;
            if (c.send(full(whole))) {
                watchers.addIfAbsent(c);
                recheckLater(s);
                // An event that came while this read ran, with no one watching to schedule a read for it
                // (the listener skips them then), would leave the frame just sent stale for good.
                if (CHANGES.get() != s.changesAtStart) {
                    pending = true;
                    schedule();
                }
            }
        }

        /**
         * The base read, `read` having found the screen unchanged: the base's seq and tree (the frame
         * the other watchers hold), with `read`'s time and duration, when the screen was last seen so.
         */
        static Obs asOf(Obs base, Obs read) {
            Obs o = new Obs();
            o.seq = base.seq;
            o.up = read.up;
            o.ms = read.ms;
            o.displays = base.displays;
            o.focus = base.focus;
            o.windowState = base.windowState;
            o.structural = base.structural;
            o.windows.addAll(base.windows);
            return o;
        }

        /** A watcher leaves: `unwatch` (answered), or its connection ended. */
        static void leave(Client c, boolean answer) {
            c.watching = false;
            watchers.remove(c);
            if (answer) {
                c.send("{\"t\":\"unwatched\"}");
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

    // ---- Transient UI events (#3048) ----------------------------------------------------------

    /**
     * Toasts, notifications, announcements and live regions, to every watcher as they happen. A
     * notification-state or announcement event carries its text and goes out from the accessibility
     * thread at once. A content change may be a live region's: its source is read on this class's
     * own thread (the newest change of each source waits there, at most MAX_PENDING sources), and a
     * live region at or above it, or added under it, goes out when it is new or says something else
     * than it last did.
     */
    static final class Events {
        static final int MAX_PENDING = 64;
        /** How far up from a change's source a live region is looked for. */
        static final int MAX_UP = 4;
        /** How many nodes under a subtree change are looked through for a live region added there. */
        static final int MAX_SCAN = 64;
        /** How many nodes of a live region its text is taken from. */
        static final int MAX_REGION_NODES = 32;
        /** How many live regions' last text is remembered (the oldest go first). */
        static final int MAX_REGIONS = 256;

        static Handler handler;
        static Method recordSourceId;
        // Guarded by itself.
        static final LinkedHashMap<String, AccessibilityEvent> pending = new LinkedHashMap<>();
        /** Each live region's text as last sent, by window and node; only the events thread uses it. */
        static final LinkedHashMap<String, String> regions = new LinkedHashMap<String, String>(16, 0.75f, true) {
            @Override
            protected boolean removeEldestEntry(Map.Entry<String, String> eldest) {
                return size() > MAX_REGIONS;
            }
        };

        static void start() {
            HandlerThread t = new HandlerThread("simee-ui-events");
            t.start();
            handler = new Handler(t.getLooper());
            try {
                recordSourceId = android.view.accessibility.AccessibilityRecord.class.getDeclaredMethod("getSourceNodeId");
                recordSourceId.setAccessible(true);
            } catch (Throwable e) {
                recordSourceId = null;
            }
        }

        /**
         * Forgets each live region's last text, on the events thread (the only one that uses it), in
         * order with the content changes posted before it. Nobody watched meanwhile, so what a region
         * said then was never sent and isn't remembered as sent.
         */
        static void forget() {
            Handler h = handler;
            if (h != null) {
                h.post(regions::clear);
            }
        }

        /** On UiAutomation's thread: never reads a node and never blocks. */
        static void offer(AccessibilityEvent e) {
            switch (e.getEventType()) {
                case AccessibilityEvent.TYPE_NOTIFICATION_STATE_CHANGED:
                    send("notification_state_changed", e, e.getClassName(), texts(e.getText()), e.getContentDescription(),
                            e.getParcelableData() instanceof Notification, null);
                    break;
                case AccessibilityEvent.TYPE_ANNOUNCEMENT:
                    send("announcement", e, e.getClassName(), texts(e.getText()), e.getContentDescription(), false, null);
                    break;
                case AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED: {
                    String key = e.getWindowId() + ":" + recordId(e);
                    boolean post;
                    synchronized (pending) {
                        if (pending.size() >= MAX_PENDING && !pending.containsKey(key)) {
                            return;
                        }
                        post = pending.put(key, AccessibilityEvent.obtain(e)) == null;
                    }
                    if (post) {
                        handler.post(() -> take(key));
                    }
                    break;
                }
                default:
                    break;
            }
        }

        static String recordId(AccessibilityEvent e) {
            if (recordSourceId != null) {
                try {
                    return String.valueOf(recordSourceId.invoke(e));
                } catch (Throwable ignored) {
                    // Keyed by window alone below.
                }
            }
            return "?";
        }

        static void take(String key) {
            AccessibilityEvent e;
            synchronized (pending) {
                e = pending.remove(key);
            }
            if (e == null || watchers.isEmpty()) {
                return;
            }
            try {
                liveRegions(e);
            } catch (RuntimeException ignored) {
                // The node went away meanwhile: nothing to say.
            }
        }

        static void liveRegions(AccessibilityEvent e) {
            AccessibilityNodeInfo source = e.getSource();
            if (source == null) {
                return;
            }
            AccessibilityNodeInfo n = source;
            for (int up = 0; n != null && up <= MAX_UP; up++) {
                if (n.getLiveRegion() != View.ACCESSIBILITY_LIVE_REGION_NONE) {
                    region(e, n);
                    return;
                }
                n = n.getParent();
            }
            if ((e.getContentChangeTypes() & AccessibilityEvent.CONTENT_CHANGE_TYPE_SUBTREE) == 0) {
                return;
            }
            ArrayDeque<AccessibilityNodeInfo> queue = new ArrayDeque<>();
            queue.add(source);
            int seen = 0;
            while (!queue.isEmpty() && seen < MAX_SCAN) {
                AccessibilityNodeInfo node = queue.poll();
                seen++;
                if (node != source && node.getLiveRegion() != View.ACCESSIBILITY_LIVE_REGION_NONE) {
                    region(e, node);
                    continue;
                }
                for (int i = 0; i < node.getChildCount(); i++) {
                    AccessibilityNodeInfo child = node.getChild(i);
                    if (child != null) {
                        queue.add(child);
                    }
                }
            }
        }

        /** A live region: sent when it is new or its text changed; one that says nothing isn't. */
        static void region(AccessibilityEvent e, AccessibilityNodeInfo region) {
            List<String> text = new ArrayList<>();
            List<String> ids = new ArrayList<>();
            ArrayDeque<AccessibilityNodeInfo> queue = new ArrayDeque<>();
            queue.add(region);
            int seen = 0;
            while (!queue.isEmpty() && seen < MAX_REGION_NODES) {
                AccessibilityNodeInfo node = queue.poll();
                seen++;
                String t = textOf(node.getText(), node.isPassword());
                if (t == null) {
                    t = nz(node.getContentDescription());
                }
                if (t != null) {
                    text.add(t);
                }
                String id = node.getViewIdResourceName();
                if (id != null) {
                    ids.add(id);
                }
                for (int i = 0; i < node.getChildCount(); i++) {
                    AccessibilityNodeInfo child = node.getChild(i);
                    if (child != null) {
                        queue.add(child);
                    }
                }
            }
            String said = String.join("\n", text);
            String before = regions.put(region.getWindowId() + ":" + nodeKey(region), said);
            if (said.isEmpty() || said.equals(before)) {
                return;
            }
            send("live_region", e, region.getClassName(), text, null, false, ids);
        }

        static String nodeKey(AccessibilityNodeInfo node) {
            if (sourceNodeId != null) {
                try {
                    return String.valueOf(sourceNodeId.invoke(node));
                } catch (Throwable ignored) {
                    // The node's own hash, which is its id and window.
                }
            }
            return String.valueOf(node.hashCode());
        }

        static List<String> texts(List<CharSequence> pieces) {
            List<String> out = new ArrayList<>();
            for (CharSequence piece : pieces) {
                String t = nz(piece);
                if (t != null) {
                    out.add(t);
                }
            }
            return out;
        }

        static void send(String type, AccessibilityEvent e, CharSequence cls, List<String> text, CharSequence description,
                boolean notification, List<String> ids) {
            TreeMap<String, Object> m = obj();
            m.put("t", "event");
            m.put("type", type);
            m.put("package", nz(e.getPackageName()));
            m.put("class", nz(cls));
            m.put("text", text);
            m.put("description", nz(description));
            m.put("uptime_ms", e.getEventTime());
            m.put("notification", notification);
            if (ids != null) {
                m.put("ids", ids);
            }
            m.values().removeIf(v -> v == null);
            StringBuilder sb = new StringBuilder();
            json(sb, m);
            String frame = sb.toString();
            for (Client c : watchers) {
                c.event(frame);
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

    // ---- Actions (#2115) ----------------------------------------------------------------------

    /**
     * Node and global actions. `sim_core::a11y::act` checks a request's action and arguments and
     * sends the arguments as the typed Bundle entries the framework reads; this resolves the node
     * and performs. A node is found by its key the way `extract` gives keys (a pre-order walk of
     * its window to the same depth, `#n` for a key already used), so a key the window no longer
     * holds is `stale` and nothing is performed. A key names a View, and a recycled list row keeps
     * its View (and key) when it is rebound to other data: `expect` (the node's label, value or
     * identifier as observe gave them) is compared with the node found, and a difference is
     * `stale` too.
     */
    static final class Act {
        static final Map<String, Integer> BY_NAME = new HashMap<>();

        static synchronized int idOf(String name) {
            if (BY_NAME.isEmpty()) {
                for (Map.Entry<Integer, String> e : ACTIONS.entrySet()) {
                    BY_NAME.put(e.getValue(), e.getKey());
                }
            }
            Integer id = BY_NAME.get(name);
            return id == null ? -1 : id;
        }

        /** Sleeps between looks at the event count (replaced by a test, with `Watch.uptime`). */
        static java.util.function.LongConsumer sleeper = SystemClock::sleep;

        /**
         * Holds an accepted action's answer until the screen has gone quiet, as AutoMobile's CtrlProxy
         * does (`HierarchyDebouncer.extractAfterQuiescence`): up to `first_ms` for the first event that
         * changes the screen, then until none has come for `quiet_ms`, `cap_ms` in all. `before` is
         * the event count before the action, so an event that came while it ran counts. Answers the `held` member.
         */
        static String hold(JSONObject quiet, long before) {
            return hold(quiet.optLong("first_ms", 200), quiet.optLong("quiet_ms", 50), quiet.optLong("cap_ms", 500), before);
        }

        static String hold(long firstMs, long quietMs, long capMs, long before) {
            long start = Watch.uptime.getAsLong();
            long elapsed = 0;
            boolean quiet = false;
            while (true) {
                boolean changed = CHANGES.get() != before;
                if (changed ? Watch.uptime.getAsLong() - changedAt >= quietMs : elapsed >= firstMs) {
                    quiet = true;
                }
                if (quiet || elapsed >= capMs) {
                    return ",\"held\":{\"ms\":" + elapsed + ",\"changed\":" + changed + ",\"quiet\":" + quiet + "}";
                }
                sleeper.accept(HOLD_POLL_MS);
                elapsed = Watch.uptime.getAsLong() - start;
            }
        }

        /** How often `hold` looks at the event count (AutoMobile's 10 ms). */
        static final long HOLD_POLL_MS = 10;

        static String acted(boolean accepted, Boolean offered) {
            return acted(accepted, offered, "");
        }

        static String acted(boolean accepted, Boolean offered, String held) {
            return "{\"t\":\"acted\",\"accepted\":" + accepted + (offered == null ? "" : ",\"offered\":" + offered) + held + "}";
        }

        static String global(JSONObject request) {
            int id = request.optInt("id", -1);
            if (id <= 0) {
                return error("bad_request", "`global` needs the action's `id`");
            }
            try {
                return acted(ua.performGlobalAction(id), null);
            } catch (RuntimeException e) {
                return error("extract", "performGlobalAction(" + id + ") threw " + describe(e));
            }
        }

        static String node(JSONObject request) {
            if (!request.has("window") || !request.has("key")) {
                return error("bad_request", "`act` needs `window` and `key`");
            }
            long windowId = request.optLong("window");
            String key = request.optString("key", "");
            String action = request.optString("action", "");
            Bundle bundle;
            try {
                bundle = bundle(request.optJSONArray("bundle"));
            } catch (Exception e) {
                return error("bad_request", "`act`'s bundle: " + describe(e));
            }
            AccessibilityNodeInfo target;
            try {
                AccessibilityWindowInfo w = windowById(windowId);
                if (w == null) {
                    return error("stale", "window " + windowId + " is gone: observe again for its current windows");
                }
                AccessibilityNodeInfo root = w.getRoot();
                target = root == null ? null : find(root, key);
                if (target == null) {
                    return error("stale", "window " + windowId + " has no node `" + key + "` now: observe again for its current keys");
                }
                JSONObject expect = request.optJSONObject("expect");
                if (expect != null) {
                    String differs = differs(target, expect);
                    if (differs != null) {
                        return error("stale", "node `" + key + "` of window " + windowId + " no longer shows the `expect`ed "
                                + differs + " (a recycled view rebound to other data?): observe again");
                    }
                }
            } catch (RuntimeException e) {
                return error("extract", "finding the node threw " + describe(e));
            }
            int id = -1;
            boolean offered = false;
            List<AccessibilityNodeInfo.AccessibilityAction> list = target.getActionList();
            if (action.startsWith("custom:")) {
                String want = action.substring("custom:".length());
                // By label first, as observe names it; then by numeric id.
                if (list != null) {
                    for (AccessibilityNodeInfo.AccessibilityAction a : list) {
                        if (!ACTIONS.containsKey(a.getId()) && want.equals(nz(a.getLabel()))) {
                            id = a.getId();
                            break;
                        }
                    }
                    if (id == -1) {
                        // Only a custom action's id: `custom:16` must not perform the standard `click`.
                        for (AccessibilityNodeInfo.AccessibilityAction a : list) {
                            if (!ACTIONS.containsKey(a.getId()) && Integer.toString(a.getId()).equals(want)) {
                                id = a.getId();
                                break;
                            }
                        }
                    }
                }
                if (id == -1) {
                    return acted(false, false);
                }
                offered = true;
            } else {
                id = idOf(action);
                if (id == -1) {
                    return error("bad_request", "unknown action `" + action + "` on API " + Build.VERSION.SDK_INT);
                }
                if (list != null) {
                    for (AccessibilityNodeInfo.AccessibilityAction a : list) {
                        if (a.getId() == id) {
                            offered = true;
                            break;
                        }
                    }
                }
            }
            try {
                JSONObject quiet = request.optJSONObject("quiet");
                long before = CHANGES.get();
                boolean accepted = target.performAction(id, bundle);
                return acted(accepted, offered, accepted && quiet != null ? hold(quiet, before) : "");
            } catch (RuntimeException e) {
                return error("extract", "performAction(" + action + ") threw " + describe(e));
            }
        }

        /** The first `expect` field (label, value, identifier) the node shows otherwise, or null when all match. */
        static String differs(AccessibilityNodeInfo node, JSONObject expect) {
            TreeMap<String, Object> now = fields(node, node.getChildCount() > 0, null);
            for (String name : new String[] {"label", "value", "identifier"}) {
                if (!expect.has(name)) {
                    continue;
                }
                Object want = expect.isNull(name) ? null : expect.optString(name, null);
                Object have = now.get(name);
                if (want == null ? have != null : !want.equals(have)) {
                    return name;
                }
            }
            return null;
        }

        static Bundle bundle(org.json.JSONArray entries) throws Exception {
            if (entries == null || entries.length() == 0) {
                return null;
            }
            Bundle b = new Bundle();
            for (int i = 0; i < entries.length(); i++) {
                JSONObject e = entries.getJSONObject(i);
                String k = e.getString("key");
                String type = e.getString("type");
                switch (type) {
                    case "chars": b.putCharSequence(k, e.getString("value")); break;
                    case "string": b.putString(k, e.getString("value")); break;
                    case "int": b.putInt(k, e.getInt("value")); break;
                    case "float": b.putFloat(k, (float) e.getDouble("value")); break;
                    case "bool": b.putBoolean(k, e.getBoolean("value")); break;
                    default: throw new IllegalArgumentException("an entry of type `" + type + "`");
                }
            }
            return b;
        }

        static AccessibilityWindowInfo windowById(long id) {
            if (Build.VERSION.SDK_INT >= 30) {
                SparseArray<List<AccessibilityWindowInfo>> all = ua.getWindowsOnAllDisplays();
                for (int i = 0; i < all.size(); i++) {
                    for (AccessibilityWindowInfo w : all.valueAt(i)) {
                        if (w.getId() == id) {
                            return w;
                        }
                    }
                }
                return null;
            }
            for (AccessibilityWindowInfo w : ua.getWindows()) {
                if (w.getId() == id) {
                    return w;
                }
            }
            return null;
        }

        /** The node `key` names: `extract`'s keys, given in the same pre-order to the same depth. */
        static AccessibilityNodeInfo find(AccessibilityNodeInfo root, String key) {
            Win keys = new Win();
            return find(root, key, keys, "0", 0);
        }

        static AccessibilityNodeInfo find(AccessibilityNodeInfo n, String key, Win keys, String path, int depth) {
            if (keyOf(n, path, keys).equals(key)) {
                return n;
            }
            if (depth >= MAX_DEPTH) {
                return null;
            }
            int count = Math.min(n.getChildCount(), MAX_CHILDREN);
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
                AccessibilityNodeInfo hit = find(child, key, keys, path + "." + i, depth + 1);
                if (hit != null) {
                    return hit;
                }
            }
            return null;
        }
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
        /** Whether a resync rejoins: set by `watch`, cleared by `unwatch` and on disconnect, on the watch thread. */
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

        /**
         * A transient UI event, queued in order with the replies; never blocks. One that finds the
         * client MAX_REPLIES frames behind is dropped (an event is worth less than the connection).
         */
        synchronized void event(String json) {
            if (!closed && queue.size() < MAX_REPLIES) {
                queue.add(new Frame(json, false));
                notifyAll();
            }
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

        /**
         * Ends the connection: both ways shut first, which wakes this client's reader and writer
         * threads where a bare close may not (Linux).
         */
        synchronized void close() {
            closed = true;
            queue.clear();
            notifyAll();
            try {
                socket.shutdownInput();
            } catch (IOException ignored) {
                // Already shut.
            }
            try {
                socket.shutdownOutput();
            } catch (IOException ignored) {
                // Already shut.
            }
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
                socket.setSoTimeout(FIRST_REQUEST_TIMEOUT_MS);
                boolean first = true;
                while (!closed) {
                    int len = in.readInt();
                    if (len < 0 || len > MAX_REQUEST) {
                        send(error("bad_request", "a request frame of " + len + " bytes; the largest is " + MAX_REQUEST));
                        break;
                    }
                    byte[] body = new byte[len];
                    in.readFully(body);
                    if (first) {
                        first = false;
                        socket.setSoTimeout(0);
                    }
                    JSONObject request;
                    try {
                        request = new JSONObject(new String(body, StandardCharsets.UTF_8));
                    } catch (Exception e) {
                        send(error("bad_request", "a request isn't a JSON object: " + e.getMessage()));
                        continue;
                    }
                    handle(request.optString("op", ""), request);
                }
            } catch (IOException e) {
                // The peer went away.
            } finally {
                work.post(() -> Watch.leave(this, false));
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

        void handle(String op, JSONObject request) {
            switch (op) {
                case "act":
                    send(Act.node(request));
                    break;
                case "global":
                    send(Act.global(request));
                    break;
                case "observe":
                    try {
                        send(full(extract(), touchExploration()));
                    } catch (RuntimeException e) {
                        send(readError(e));
                    }
                    break;
                case "watch": {
                    // On the watch thread, which never blocks on a client and is the only thread that
                    // changes `watching` and the watcher list; waited for so that the whole frame
                    // goes out before the answer to any later request. A timeout and the join race
                    // for `taken`: whichever takes it decides, so a timed-out watch never joins later.
                    final AtomicBoolean taken = new AtomicBoolean();
                    final CountDownLatch joined = new CountDownLatch(1);
                    work.post(() -> {
                        try {
                            if (taken.compareAndSet(false, true)) {
                                watching = true;
                                Watch.join(this);
                            }
                        } finally {
                            joined.countDown();
                        }
                    });
                    try {
                        if (!joined.await(JOIN_LIMIT_MS, TimeUnit.MILLISECONDS)) {
                            if (taken.compareAndSet(false, true)) {
                                send(error("timeout", "the watch thread didn't take the watch within " + JOIN_LIMIT_MS + " ms"));
                            } else {
                                joined.await();
                            }
                        }
                    } catch (InterruptedException e) {
                        Thread.currentThread().interrupt();
                    }
                    break;
                }
                case "unwatch":
                    // On the watch thread, after any join or diff already posted: nothing follows `unwatched`.
                    work.post(() -> Watch.leave(this, true));
                    break;
                case "ping":
                    send("{\"t\":\"pong\",\"up\":" + SystemClock.uptimeMillis() + "}");
                    break;
                case "frame": {
                    String epoch = request.optString("epoch", "");
                    long seq = request.optLong("seq", -1);
                    if (epoch.isEmpty() || seq < 0) {
                        send(error("bad_request", "`frame` needs the `epoch` and `seq` of an observe frame"));
                        break;
                    }
                    StringBuilder sb = new StringBuilder("{\"t\":\"frame\",\"current\":").append(current(epoch, seq)).append(",\"epoch\":");
                    J.quote(sb, EPOCH);
                    send(sb.append(",\"seq\":").append(SEQ.get()).append('}').toString());
                    break;
                }
                case "release":
                    send("{\"t\":\"released\"}");
                    drain(DRAIN_MS);
                    release();
                    break;
                default:
                    send(error("bad_request", "unknown op `" + op + "`: observe, watch, unwatch, ping, frame, release, act, global"));
            }
        }
    }

    // ---- JSON --------------------------------------------------------------------------------

    static final class J {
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
