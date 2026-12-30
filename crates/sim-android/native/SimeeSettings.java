// simee's settings agent (#2603): the `settings` method's native path on Android. It calls the
// settings provider directly, as the shell user, the way the stock `settings` command does inside
// SettingsProvider (the provider's `call` with GET_/PUT_/DELETE_/LIST_<namespace> and the user in
// `_user`), with no `adb shell` per call and no APK installed. It never touches UiAutomation, so it
// runs beside `observe`/`watch`'s SimeeUi server, uiautomator and instrumentation tests.
//
// `crates/sim-android/src/settings_agent.rs` builds it with javac and d8 (cached by source hash),
// pushes it to /data/local/tmp and runs it detached with
// `CLASSPATH=<dex> setsid app_process /system/bin SimeeSettings <version>`. One per device, kept
// running and reused; `{"op":"quit"}` stops it.
//
// The provider is reached as `content` (and scrcpy) reach it: ActivityManager's
// getContentProviderExternal("settings") for an IContentProvider, then its hidden `call`, whose
// signature changed across releases (found by reflection: an AttributionSource from API 31, a
// calling package and attribution tag on API 30, a calling package and authority before).
//
// It serves the abstract socket `simee-settings`: one request per connection, one line of JSON
// each way, then the connection closes. Requests:
//   {"v":"<version>","op":"get"|"put"|"delete"|"list","ns":"system"|"secure"|"global",
//    "user":<id, -2 for the current user>,"key"?,"value"?}
//   {"op":"ping"} and {"op":"quit"} (not checked against "v").
// Replies: {"ok":true,"value":<string|null>} (get), {"ok":true} (put),
// {"ok":true,"deleted":<rows|null>} (delete), {"ok":true,"rows":["key=value",...]} (list, as the
// provider builds them), {"ok":true,"version":..,"pid":..,"api":..} (ping, quit), or
// {"ok":false,"code":"version"|"bad"|"failed","error":"<why>"}. A request of another version is
// refused before it acts ("version"), so the host can restart the agent and send it again.
//
// It also carries `intent` and `app_links`' native path (#2617), so one agent per device serves
// every short system-service call simee makes as shell (none of them takes UiAutomation):
//   {"v","op":"intent","kind":"start"|"broadcast"|"service","action"?,"data"?,"type"?,
//    "categories":[..],"component"?,"package"?,"extras":[{"key","type","value"}],"flags":<int>,
//    "user":<id, -2 current, -1 all>,"wait":<bool>}
// builds a typed Intent (no `am` command line is parsed) and calls the binder services `am`
// itself calls, as shell with the calling package com.android.shell: IActivityTaskManager's
// startActivityAsUser (startActivityAndWait for `wait`), IActivityManager's broadcastIntent and
// startService. (Context.startActivity and friends are thin wrappers over these that need an
// attached application, which an app_process has not.) Replies {"ok":true,"intent":"Intent {..}"
// (as `am` echoes it), "sent":"Intent {..}"} plus, per kind: "code" (a start's result), "cmp"
// and "wait":{..} (WaitResult's fields); "result" and "resultFrom" (a broadcast's: the ordered
// result code where it is delivered, before API 34, else broadcastIntent's status); or
// "component":[package, class]|null (a service's).
//   {"v","op":"links","call":"get"|"status","package","user":<id>|null,"domains":[..],"state"?}
// calls DomainVerificationManager's binder (API 31+): getDomainVerificationInfo,
// getDomainVerificationUserState and setDomainVerificationStatus, and reads the package's
// signers from IPackageManager. (setDomainVerificationUserSelection needs
// UPDATE_DOMAIN_VERIFICATION_USER_SELECTION, which shell doesn't hold: a user's selection is
// `pm`'s alone.) Replies
// {"ok":true,"id","info":[[host,state],..]|null,"user":{"user","asked","allowed",
// "hosts":[[host,state],..]} (user 0's when none was asked),"signatures":["AB:CD:..",..],
// "system":<a system app>,"set":<the set call's code>?}.
//
// And `content`'s native path (#2775), a content provider's query, insert, update, delete and call
// through its IContentProvider, as the stock `content` command reaches it:
//   {"v","op":"content","action":"query"|"insert"|"update"|"delete"|"call","uri",
//    "user":<id, -2 current>,"projection":[..]|null,"where"?,"sort"?,
//    "values":[{"key","type":"s"|"i"|"l"|"d"|"b"|"n","value"}],"method"?,"arg"?,"extras":[..]}
// ActivityManager's getContentProviderExternal(authority, user) for the provider, then its hidden
// query/insert/update/delete/call (an AttributionSource from API 31, a calling package and
// attribution tag on API 30), and removeContentProviderExternal after. Replies
// {"ok":true,"columns":[..],"rows":[[<string|null>,..],..]} (a query: each value as `content`
// prints it, NULL as null, a blob as "BLOB"), {"ok":true,"result":<the Bundle's text|null>} (a
// call, unparcelled first as `content` does), {"ok":true,"uri":<inserted|null>} (an insert), or
// {"ok":true,"count":<rows>} (an update or delete).
//
// And `ime`'s native path (#2770), the input methods as `ime` reads and changes them:
//   {"v","op":"ime","action":"list"|"enable"|"disable"|"set"|"current"|"reset","id"?,
//    "user":<id, -2 current>}
// IInputMethodManager's getEnabledInputMethodList and getInputMethodList (the lists `ime list -s`
// and `-a -s` print), the default method read from the secure setting `default_input_method` (as
// the stock path reads it: there is no call that prints it), and, for enable, disable, set and
// reset, the input_method service's own shell command through IBinder.shellCommand (IMMS keeps
// those off IInputMethodManager: `ime` itself is `cmd input_method`), with its output captured.
// Replies {"ok":true,"before":<the default before, id|null>,"output":"<the command's output>",
// "code":<its exit code|null>,"enabled":[id,..],"installed":[id,..] (list only),
// "current":<the default after, id|null>}; the host reads the output for a refusal and the state
// back, as it does after the stock `ime`.
// `keyboard`'s native return key (#4260), the focused editor's action:
//   {"v","op":"ime","action":"editor"}
// Replies {"ok":true,"output":"<dumpsys input_method's mInputShown and EditorInfo lines>","code":null}.
//
// And `app_ops` and `notification_policy`'s native path (#2472): a system service's own shell
// command or dump, as `cmd <service>` and `dumpsys <service>` run them, with no shell:
//   {"v","op":"svc","call":"shell"|"dump","service":"appops"|"notification"|"package"|..,"args":[..]}
// calls the service's IBinder.shellCommand (`cmd appops get|set`, `cmd notification
// allow_listener|disallow_listener|allow_dnd|disallow_dnd`, `cmd package grant|revoke`: `appops` and
// `pm` are `cmd` themselves) or IBinder.dump (`dumpsys notification`, `dumpsys package`) with the
// arguments as given; only those pairs are served. Replies {"ok":true,"output":"<what it printed,
// out and err>","code":<the shell command's result|null for a dump>}; the host reads the output
// as it reads the stock command's. A failure is "<cmd|dumpsys> <service> <verb>: <exception>".
// `system` and `clock`'s native path (#2661) adds `cmd notification set_dnd` and `cmd alarm
// set-time` (AlarmManagerService's setTime, as shell, which holds SET_TIME: the stock way to set
// the guest's wall clock), and reads the clock with
//   {"v","op":"clock"}
// Replies {"ok":true,"epoch_ms":<System.currentTimeMillis>,"time_zone":<persist.sys.timezone|null>,
// "utc_offset_s":<that zone's offset now>}: what `date +%s`, `getprop persist.sys.timezone` and
// `date +%z` print.
//
// And `widgets`' native path (#3050): the appwidget service's dump through `svc` (as above,
// `dumpsys appwidget`), and binding and deleting widget ids as the shell user's own host:
//   {"v","op":"widgets","action":"bind","package":"com.android.shell","host":<host id>,
//    "provider":"<package/class>"}
//   {"v","op":"widgets","action":"delete","package":"com.android.shell","id":<widget id>}
// A bind grants the package the bind permission (IAppWidgetService.setBindAppWidgetPermission, what
// the stock `appwidget grantbind` would, which `cmd appwidget` lacks as a shell command on API 35), allocates an id under the host (allocateAppWidgetId) and binds it to
// the provider for the current user (bindAppWidgetId); an id the service refused to bind is deleted
// again. Replies {"ok":true,"id":<id>,"bound":<bool>}. A delete is deleteAppWidgetId as that host
// (the service ignores an id the caller doesn't host); replies {"ok":true}.
//
// And what no emulated input device sends (#4785): `pointer`'s mouse hover and `stylus`' tilt, as
// {"v","op":"motion",..} (the `Motion` class says the fields).
//   {"v","op":"capture","display":<logical id>,"layer_stack":<n>,"width","height"}
//     -> {"ok":true,"width","height","png":<base64>}: a display's picture (the `Capture` class).
//
// And `tasks`' native path (#2483): the activity service's own dump through `svc` (as above,
// `dumpsys activity activities`, and only that section), which ActivityTaskManagerService prints;
// the host parses it as it parses the stock command's.
//
// And `users`' native path (#2474), the users as `pm list users` and `am get-current-user` read them:
//   {"v","op":"users"}
// IUserManager's getUsers (pre-created users left out, as `pm list users` does), each user's
// UserInfo id, name and flags, IActivityManager's isUserRunning for each, and
// ActivityManager.getCurrentUser. Replies {"ok":true,"users":[{"id","name","flags","running"},..],
// "current":<id>}.
//
// And `profile`'s wait (#4440), the package manager's per-user state (which packages are off) written to
// `package-restrictions.xml` now instead of about ten seconds after a change:
//   {"v","op":"flush_packages","user":<id>}
// IPackageManager's flushPackageRestrictionsAsUser. Replies {"ok":true}; the file is written on a thread of the
// package manager's from Android 13 or so, so the host still looks at the file's time.
//
// And `apps`' native path (#4770), every app installed for the current user, with the name its launcher shows:
//   {"v","op":"apps"}
// IPackageManager's getInstalledPackages, and queryIntentActivities for MAIN with LAUNCHER and with
// LEANBACK_LAUNCHER. The name is the launcher activity's own when the app has one such activity, else
// the app's, read from the APKs' resources in the device's language. Replies {"ok":true,"apps":[{"id",
// "label":<string|null>,"system","launchable","version":<string|null>,"code"},..]}.
//
// And `logs`' native path (#2477): the device's log read from logd's own sockets, as logcat reads
// and clears it, with no `logcat` process:
//   {"v","op":"logs","lids":[<logd log id>,..],"start_ms":<Unix ms>|null,"last_ms":<ms>|null,
//    "package"?,"clear":<bool>}
// A read is `dumpAndClose lids=.. start=..` on the seqpacket socket `logdr` (shell is in the log
// group, so logd sends every uid's entries); each entry comes back as
// [sec, nsec, utc_offset_s, pid, tid, uid|null, "P", tag, message] (an events entry's tag name from
// EventLog and its values printed as logcat prints them), and the host prints them as logcat's
// threadtime lines (`sim_core::log_query`). `package` adds "uid" (IPackageManager's, user 0), the
// uid whose entries the host keeps. A clear is `clear <id>` per buffer on the stream socket `logd`.
// Replies {"ok":true,"entries":[..],"uid"?} or {"ok":true,"cleared":[ids]}.
//
// And `audio_event`'s focus kinds (#2953): audio focus taken from apps and given back, as another
// app taking it would, through IAudioService (no `cmd` takes focus):
//   {"v","op":"audio_focus","action":"request","gain":<AUDIOFOCUS_GAIN*>,"usage":<USAGE_*>}
//   {"v","op":"audio_focus","action":"abandon"}
// A request is requestAudioFocus with one client id ("simee-audio-event"), the calling package
// com.android.shell, a binder this agent keeps and no focus dispatcher (simee listens for
// nothing); it holds the focus as long as this process lives (AudioService abandons a dead
// client's), and a second request replaces the first. An abandon is abandonAudioFocus for that
// client. Replies {"ok":true,"result":<AUDIOFOCUS_REQUEST_*>,"held":<simee holds focus after>,
// "was_held":<it did before>}. A failure is "requestAudioFocus|abandonAudioFocus: <exception>".
//
// And `locale`'s right-to-left switch (#164): Android works the layout direction out only when its
// configuration gets locales, so `debug.force_rtl` alone moves nothing. As Developer options'
// "Force RTL layout direction" does, this hands the configuration its own locales again:
//   {"v","op":"direction"}
// Replies {"ok":true,"rtl":<the direction in force after>}. A failure is "direction: <exception>".
// With "locales" (BCP 47 tags, commas between) the configuration takes those instead, as Settings'
// language list does: open apps stay and lay themselves out again. "store" says the user chose
// them, which has the framework keep them (`system_locales`, `persist.sys.locale`).
//   {"v","op":"direction","locales":"fr-FR,en-US","store":true}
//
// And `notification_post`'s channel and action buttons (#2471), which `cmd notification post` has
// no option for:
//   {"v","op":"notify","tag","title":<string|null>,"text","picture":<device path|null>,"channel",
//    "importance":<1..4|null>,"actions":[{"label","intent":<`intent`'s fields, without "op">}]}
// The channel is made when it isn't there (default importance unless given), and lowered when
// `importance` is below what it has. The post goes through INotificationManager as the shell package
// with the shell command's own id, so a post of either kind with the same tag replaces the last.
// Replies {"ok":true,"output":"","code":0}, or {"ok":true,"posted":false,"importance":<the
// channel's>} with nothing posted when the channel can't have the importance asked (Android lets an
// app lower one, never raise it). A failure is "notify: <exception>".
//
// Lines on stdout (the log the host polls): "simee-settings ready pid=<pid> api=<sdk> version=<v>",
// or "simee-settings error <code>: <why>" before exiting.

import android.content.ComponentName;
import android.content.Intent;
import android.content.res.Configuration;
import android.net.LocalServerSocket;
import android.net.Uri;
import android.net.LocalSocket;
import android.net.LocalSocketAddress;
import android.os.Binder;
import android.os.Build;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.ParcelFileDescriptor;
import android.os.SystemClock;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileDescriptor;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.LinkedHashSet;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.TimeZone;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

public final class SimeeSettings {
    static final String SOCKET = "simee-settings";
    static final String PID_FILE = "/data/local/tmp/simee-settings.pid";
    static final String AUTHORITY = "settings";
    static final String SHELL_PACKAGE = "com.android.shell";
    static final int SHELL_UID = 2000;
    /** The longest request line read: a key and a value, with room. */
    static final int MAX_REQUEST = 1 << 20;
    /** Root, the other peer served besides shell: adbd runs as root on userdebug images. */
    static final int ROOT_UID = 0;
    /** A client that connects and sends nothing is dropped after this long. */
    static final int READ_TIMEOUT_MS = 10_000;

    static String version = "dev";
    /** The provider, got once and kept (the settings provider lives as long as system_server). */
    static Object provider;
    static Method call;
    /** Which `call` signature `call` is: 0 AttributionSource, 1 package+tag, 2 package+authority, 3 package. */
    static int callKind;
    static Object attribution;
    static final Object LOCK = new Object();

    public static void main(String[] args) {
        if (args.length == 2 && args[0].equals("pin")) {
            Pin.run(args[1]);
            return;
        }
        version = args.length > 0 ? args[0] : "dev";
        Thread.setDefaultUncaughtExceptionHandler((thread, e) -> fail("crash", "thread " + thread.getName() + ": " + describe(e), 5));
        LocalServerSocket server;
        try {
            server = new LocalServerSocket(SOCKET);
        } catch (IOException e) {
            fail("socket", "the abstract socket @" + SOCKET + " is taken: another simee-settings agent is running (" + e.getMessage() + ")", 4);
            return;
        }
        try {
            synchronized (LOCK) {
                connect();
            }
        } catch (Throwable t) {
            fail("provider", "couldn't reach the settings provider: " + describe(t), 2);
            return;
        }
        writePidFile();
        System.out.println("simee-settings ready pid=" + android.os.Process.myPid() + " api=" + Build.VERSION.SDK_INT + " version=" + version);
        System.out.flush();
        int failures = 0;
        while (true) {
            try {
                LocalSocket socket = server.accept();
                failures = 0;
                Thread t = new Thread(() -> serve(socket), "simee-settings-client");
                t.setDaemon(true);
                t.start();
            } catch (IOException e) {
                failures++;
                if ((failures & (failures - 1)) == 0) {
                    System.out.println("simee-settings accept failed (" + failures + " in a row): " + e.getMessage());
                    System.out.flush();
                }
                SystemClock.sleep(Math.min(1000L, 10L << Math.min(failures - 1, 7)));
            }
        }
    }

    static void fail(String code, String why, int status) {
        System.out.println("simee-settings error " + code + ": " + why.replace('\n', ' '));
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

    static void writePidFile() {
        try (FileOutputStream out = new FileOutputStream(PID_FILE)) {
            out.write((android.os.Process.myPid() + " " + version + "\n").getBytes(StandardCharsets.UTF_8));
        } catch (IOException e) {
            System.out.println("simee-settings couldn't write " + PID_FILE + ": " + e.getMessage());
        }
    }

    // ---- The provider ---------------------------------------------------------------------------

    /** `ActivityManager.getService().getContentProviderExternal("settings", 0, token, tag).provider`. */
    static void connect() throws Exception {
        Object am = Class.forName("android.app.ActivityManager").getMethod("getService").invoke(null);
        IBinder token = new Binder();
        Object holder = null;
        for (Method m : am.getClass().getMethods()) {
            if (!m.getName().equals("getContentProviderExternal")) {
                continue;
            }
            Class<?>[] p = m.getParameterTypes();
            if (p.length == 4 && p[0] == String.class && p[1] == int.class && p[2] == IBinder.class && p[3] == String.class) {
                holder = m.invoke(am, AUTHORITY, 0, token, "simee-settings");
            } else if (p.length == 3 && p[0] == String.class && p[1] == int.class && p[2] == IBinder.class) {
                holder = m.invoke(am, AUTHORITY, 0, token);
            } else {
                continue;
            }
            break;
        }
        if (holder == null) {
            throw new IllegalStateException("ActivityManager gave no holder for the provider `" + AUTHORITY + "`");
        }
        Field f = holder.getClass().getDeclaredField("provider");
        f.setAccessible(true);
        provider = f.get(holder);
        if (provider == null) {
            throw new IllegalStateException("the provider `" + AUTHORITY + "` has no binder");
        }
        Class<?> source = null;
        try {
            source = Class.forName("android.content.AttributionSource");
        } catch (ClassNotFoundException ignored) {
            // Before API 31.
        }
        for (Method m : provider.getClass().getMethods()) {
            if (!m.getName().equals("call")) {
                continue;
            }
            Class<?>[] p = m.getParameterTypes();
            int kind = -1;
            if (source != null && p.length == 5 && p[0] == source && p[4] == Bundle.class) {
                kind = 0;
            } else if (p.length == 6 && p[0] == String.class && p[5] == Bundle.class) {
                kind = 1;
            } else if (p.length == 5 && p[0] == String.class && p[4] == Bundle.class) {
                kind = 2;
            } else if (p.length == 4 && p[0] == String.class && p[3] == Bundle.class) {
                kind = 3;
            }
            if (kind >= 0 && (call == null || kind < callKind)) {
                call = m;
                callKind = kind;
            }
        }
        if (call == null) {
            throw new IllegalStateException("IContentProvider has no `call` this agent knows");
        }
        if (callKind == 0) {
            // new AttributionSource.Builder(SHELL_UID).setPackageName("com.android.shell").build()
            Class<?> builder = Class.forName("android.content.AttributionSource$Builder");
            Object b = builder.getConstructor(int.class).newInstance(SHELL_UID);
            builder.getMethod("setPackageName", String.class).invoke(b, SHELL_PACKAGE);
            attribution = builder.getMethod("build").invoke(b);
        }
    }

    static Object userManager;
    static Method userExistsMethod;

    /**
     * Whether user `id` exists: `IUserManager.getUserInfo(id) != null`, the `settings` command's own
     * check. True when it can't be asked (the provider then decides), which the log says once.
     */
    static boolean userExists(int id) {
        synchronized (LOCK) {
            try {
                if (userExistsMethod == null) {
                    Object binder = Class.forName("android.os.ServiceManager").getMethod("getService", String.class).invoke(null, "user");
                    userManager = Class.forName("android.os.IUserManager$Stub").getMethod("asInterface", IBinder.class).invoke(null, binder);
                    userExistsMethod = userManager.getClass().getMethod("getUserInfo", int.class);
                }
                return userExistsMethod.invoke(userManager, id) != null;
            } catch (Throwable t) {
                if (!userCheckFailed) {
                    userCheckFailed = true;
                    System.out.println("simee-settings can't check users, the provider decides: " + describe(t));
                    System.out.flush();
                }
                return true;
            }
        }
    }

    static boolean userCheckFailed;

    /**
     * `ActivityManager.getCurrentUser()`. A dead system server surfaces through the reflective call
     * as an InvocationTargetException with no text: unwrap it so the cause (a DeadObjectException, or
     * the DeadSystemException `rethrowFromSystemServer` makes of it) reaches the error and the
     * client can tell a stale agent from a refusal (#4183).
     */
    static int currentUser() throws Exception {
        try {
            return (Integer) Class.forName("android.app.ActivityManager").getMethod("getCurrentUser").invoke(null);
        } catch (InvocationTargetException e) {
            Throwable cause = e.getCause();
            throw cause instanceof Exception ? (Exception) cause : e;
        }
    }

    /** `user` as an id: -2 is the user in the foreground (as `--user current`); -1 for a user that doesn't exist. */
    static int resolveUser(int user) throws Exception {
        if (user == -2) {
            return currentUser();
        }
        return user >= 0 && userExists(user) ? user : -1;
    }

    static Bundle providerCall(String method, String arg, Bundle extras) throws Exception {
        Object[] a;
        switch (callKind) {
            case 0:
                a = new Object[] {attribution, AUTHORITY, method, arg, extras};
                break;
            case 1:
                a = new Object[] {SHELL_PACKAGE, null, AUTHORITY, method, arg, extras};
                break;
            case 2:
                a = new Object[] {SHELL_PACKAGE, AUTHORITY, method, arg, extras};
                break;
            default:
                a = new Object[] {SHELL_PACKAGE, method, arg, extras};
                break;
        }
        try {
            return (Bundle) call.invoke(provider, a);
        } catch (InvocationTargetException e) {
            Throwable cause = e.getCause();
            throw cause instanceof Exception ? (Exception) cause : e;
        }
    }

    // ---- Requests -------------------------------------------------------------------------------

    static void serve(LocalSocket socket) {
        try (LocalSocket s = socket) {
            // Only adbd (shell, or root on userdebug images) reaches the agent: any app can connect
            // to an abstract socket, and this one writes settings with shell's rights.
            int uid = s.getPeerCredentials().getUid();
            if (uid != SHELL_UID && uid != ROOT_UID) {
                return;
            }
            s.setSoTimeout(READ_TIMEOUT_MS);
            String line = readLine(s.getInputStream());
            JSONObject reply;
            boolean quit = false;
            try {
                JSONObject req = new JSONObject(line == null ? "" : line);
                String op = req.optString("op");
                quit = op.equals("quit");
                reply = answer(req, op);
            } catch (Throwable t) {
                reply = error("bad", "couldn't read the request: " + describe(t));
            }
            OutputStream out = s.getOutputStream();
            out.write((reply.toString() + "\n").getBytes(StandardCharsets.UTF_8));
            out.flush();
            if (quit) {
                new File(PID_FILE).delete();
                System.out.println("simee-settings quit");
                System.out.flush();
                System.exit(0);
            }
        } catch (IOException ignored) {
            // The host went away; nothing to answer.
        }
    }

    /** One line, without its newline: `null` when the stream ends before one. */
    static String readLine(InputStream in) throws IOException {
        ByteArrayOutputStream buf = new ByteArrayOutputStream();
        int b;
        while ((b = in.read()) != -1) {
            if (b == '\n') {
                return new String(buf.toByteArray(), StandardCharsets.UTF_8);
            }
            if (buf.size() >= MAX_REQUEST) {
                throw new IOException("request longer than " + MAX_REQUEST + " bytes");
            }
            buf.write(b);
        }
        return buf.size() == 0 ? null : new String(buf.toByteArray(), StandardCharsets.UTF_8);
    }

    static JSONObject error(String code, String why) {
        JSONObject o = new JSONObject();
        try {
            o.put("ok", false);
            o.put("code", code);
            o.put("error", why);
        } catch (Exception ignored) {
            // put of a String never throws.
        }
        return o;
    }

    static JSONObject answer(JSONObject req, String op) throws Exception {
        JSONObject out = new JSONObject();
        if (op.equals("ping") || op.equals("quit")) {
            out.put("ok", true);
            out.put("version", version);
            out.put("pid", android.os.Process.myPid());
            out.put("api", Build.VERSION.SDK_INT);
            return out;
        }
        String v = req.optString("v");
        if (!v.equals(version)) {
            return error("version", "this agent is version " + version + ", the request " + (v.isEmpty() ? "named none" : v));
        }
        if (op.equals("intent")) {
            return Intents.send(req);
        }
        if (op.equals("links")) {
            return Links.call(req);
        }
        if (op.equals("content")) {
            return Content.run(req);
        }
        if (op.equals("ime")) {
            return Ime.run(req);
        }
        if (op.equals("svc")) {
            return Svc.run(req);
        }
        if (op.equals("notify")) {
            return Notify.run(req);
        }
        if (op.equals("users")) {
            return Users.list();
        }
        if (op.equals("flush_packages")) {
            return flushPackages(req.getInt("user"));
        }
        if (op.equals("apps")) {
            return Apps.list();
        }
        if (op.equals("widgets")) {
            return Widgets.run(req);
        }
        if (op.equals("clock")) {
            return Clock.read();
        }
        if (op.equals("logs")) {
            return Logs.run(req);
        }
        if (op.equals("audio_focus")) {
            return AudioFocus.run(req);
        }
        if (op.equals("direction")) {
            return Direction.apply(req);
        }
        if (op.equals("capture")) {
            return Capture.run(req);
        }
        if (op.equals("motion")) {
            return Motion.run(req);
        }
        String ns = req.optString("ns");
        if (!ns.equals("system") && !ns.equals("secure") && !ns.equals("global")) {
            return error("bad", "namespace must be system, secure or global, not `" + ns + "`");
        }
        if (!req.has("user")) {
            return error("bad", "the request names no user");
        }
        int user = req.getInt("user");
        // As the `settings` command refuses a user that doesn't exist (the provider itself would
        // answer the global table for any id).
        if (user >= 0 && !userExists(user)) {
            return error("bad", "Invalid user: " + user);
        }
        Bundle extras = new Bundle();
        extras.putInt("_user", user);
        String key = req.isNull("key") ? null : req.optString("key", null);
        if (!op.equals("list") && (key == null || key.isEmpty())) {
            return error("bad", op + " needs a key");
        }
        Bundle r;
        try {
            switch (op) {
                case "get": {
                    synchronized (LOCK) {
                        r = providerCall("GET_" + ns, key, extras);
                    }
                    String value = r == null ? null : r.getString("value");
                    out.put("value", value == null ? JSONObject.NULL : value);
                    break;
                }
                case "put": {
                    if (req.isNull("value")) {
                        return error("bad", "put needs a value");
                    }
                    extras.putString("value", req.getString("value"));
                    synchronized (LOCK) {
                        providerCall("PUT_" + ns, key, extras);
                    }
                    break;
                }
                case "delete": {
                    synchronized (LOCK) {
                        r = providerCall("DELETE_" + ns, key, extras);
                    }
                    // The rows removed, the one int in the result ("result_rows_deleted").
                    Object rows = null;
                    if (r != null) {
                        for (String k : r.keySet()) {
                            Object o = r.get(k);
                            if (o instanceof Integer) {
                                rows = o;
                                break;
                            }
                        }
                    }
                    out.put("deleted", rows == null ? JSONObject.NULL : rows);
                    break;
                }
                case "list": {
                    synchronized (LOCK) {
                        r = providerCall("LIST_" + ns, null, extras);
                    }
                    // "key=value" strings, as `settings list` prints them ("result_settings_list").
                    ArrayList<String> list = null;
                    if (r != null) {
                        for (String k : r.keySet()) {
                            ArrayList<String> l = r.getStringArrayList(k);
                            if (l != null) {
                                list = l;
                                break;
                            }
                        }
                    }
                    if (list == null) {
                        return error("failed", "the provider's LIST_" + ns + " returned no list");
                    }
                    JSONArray rows = new JSONArray();
                    for (String row : list) {
                        rows.put(row);
                    }
                    out.put("rows", rows);
                    break;
                }
                default:
                    return error("bad", "op must be get, put, delete, list, ping or quit, not `" + op + "`");
            }
        } catch (Exception e) {
            return error("failed", describe(e));
        }
        out.put("ok", true);
        return out;
    }

    // ---- intent and app_links (#2617) ------------------------------------------------------------

    /** A system service's binder interface: `<Stub>.asInterface(ServiceManager.getService(name))`. */
    static Object systemService(String name, String stub) throws Exception {
        Object binder = Class.forName("android.os.ServiceManager").getMethod("getService", String.class).invoke(null, name);
        if (binder == null) {
            throw new IllegalStateException("no system service `" + name + "`");
        }
        return Class.forName(stub).getMethod("asInterface", IBinder.class).invoke(null, binder);
    }

    /** `o`'s public method `name` with `n` parameters, or null. */
    static Method method(Object o, String name, int n) {
        for (Method m : o.getClass().getMethods()) {
            if (m.getName().equals(name) && m.getParameterTypes().length == n) {
                return m;
            }
        }
        return null;
    }

    /** Calls `m`, unwrapping what the call itself threw. */
    static Object invoke(Method m, Object target, Object... args) throws Exception {
        try {
            return m.invoke(target, args);
        } catch (InvocationTargetException e) {
            Throwable cause = e.getCause();
            throw cause instanceof Exception ? (Exception) cause : e;
        }
    }

    /** Has the package manager write `user`'s package state now, not at the end of its ten second wait. */
    static JSONObject flushPackages(int user) throws Exception {
        Object pm = systemService("package", "android.content.pm.IPackageManager$Stub");
        Method m = method(pm, "flushPackageRestrictionsAsUser", 1);
        if (m == null) {
            return error("failed", "flush_packages: this Android has no flushPackageRestrictionsAsUser");
        }
        try {
            invoke(m, pm, user);
        } catch (Exception e) {
            return thrown("flush_packages", e);
        }
        return new JSONObject().put("ok", true);
    }

    /** What a refused call threw, as `am` and `pm` print it: `java.lang.SecurityException: why`. */
    static JSONObject thrown(String call, Exception e) {
        String msg = e.getMessage();
        return error("failed", call + ": " + e.getClass().getName() + (msg == null ? "" : ": " + msg));
    }

    static final class Direction {
        static JSONObject apply(JSONObject req) throws Exception {
            try {
                Object am = Class.forName("android.app.ActivityManager").getMethod("getService").invoke(null);
                Method read = method(am, "getConfiguration", 0);
                Configuration now = (Configuration) invoke(read, am);
                // Nothing but the locales, whose setter takes the direction from them and the property.
                Configuration change = new Configuration();
                Configuration.class.getMethod("unset").invoke(change);
                String locales = req.optString("locales", "");
                change.setLocales(locales.isEmpty() ? now.getLocales() : android.os.LocaleList.forLanguageTags(locales));
                if (req.optBoolean("store", false)) {
                    Configuration.class.getField("userSetLocale").setBoolean(change, true);
                }
                // API 31 names the caller too.
                Method update = method(am, "updatePersistentConfigurationWithAttribution", 3);
                if (update != null) {
                    invoke(update, am, change, Intents.SHELL_PACKAGE, null);
                } else {
                    update = method(am, "updatePersistentConfiguration", 1);
                    if (update == null) {
                        return error("failed", "direction: IActivityManager on API " + Build.VERSION.SDK_INT + " has no updatePersistentConfiguration");
                    }
                    invoke(update, am, change);
                }
                Configuration after = (Configuration) invoke(read, am);
                JSONObject out = new JSONObject();
                out.put("ok", true);
                out.put("rtl", after.getLayoutDirection() == android.view.View.LAYOUT_DIRECTION_RTL);
                return out;
            } catch (Exception e) {
                return thrown("direction", e);
            }
        }
    }

    static final class Intents {
        static final String SHELL_PACKAGE = "com.android.shell";
        /** `Intent.FLAG_RECEIVER_FROM_SHELL`, which `am broadcast` adds. */
        static final int FLAG_RECEIVER_FROM_SHELL = 0x00400000;
        /** The first release whose broadcast queue drops a result for a caller with no app record. */
        static final int RESULT_DROPPED_FROM = 34;

        static JSONObject send(JSONObject req) throws Exception {
            Intent intent;
            try {
                intent = build(req);
            } catch (Exception e) {
                return error("bad", "the intent doesn't build: " + describe(e));
            }
            String kind = req.optString("kind");
            int user = req.optInt("user", -2);
            JSONObject out = new JSONObject();
            out.put("intent", intent.toString());
            try {
                switch (kind) {
                    case "start":
                        start(intent, user, req.optBoolean("wait"), out);
                        break;
                    case "broadcast":
                        broadcast(intent, user, out);
                        break;
                    case "service":
                        service(intent, user, out);
                        break;
                    default:
                        return error("bad", "kind must be start, broadcast or service, not `" + kind + "`");
                }
            } catch (Exception e) {
                return thrown(kind, e);
            }
            out.put("sent", intent.toString());
            out.put("ok", true);
            return out;
        }

        static String str(JSONObject o, String key) {
            return o.isNull(key) ? null : o.optString(key, null);
        }

        /** The Intent `am`'s makeIntent would build from the same fields, built from typed values. */
        static Intent build(JSONObject req) throws Exception {
            Intent intent = new Intent();
            String action = str(req, "action");
            if (action != null) {
                intent.setAction(action);
            }
            String data = str(req, "data");
            String type = str(req, "type");
            if (data != null || type != null) {
                intent.setDataAndType(data == null ? null : Uri.parse(data), type);
            }
            JSONArray categories = req.optJSONArray("categories");
            for (int i = 0; categories != null && i < categories.length(); i++) {
                intent.addCategory(categories.getString(i));
            }
            String component = str(req, "component");
            if (component != null) {
                ComponentName cn = ComponentName.unflattenFromString(component);
                if (cn == null) {
                    throw new IllegalArgumentException("bad component name: " + component);
                }
                intent.setComponent(cn);
            }
            String pkg = str(req, "package");
            if (pkg != null) {
                intent.setPackage(pkg);
            }
            JSONArray extras = req.optJSONArray("extras");
            for (int i = 0; extras != null && i < extras.length(); i++) {
                extra(intent, extras.getJSONObject(i));
            }
            intent.setFlags(req.optInt("flags", 0));
            return intent;
        }

        static void extra(Intent intent, JSONObject e) throws Exception {
            String key = e.getString("key");
            String type = e.getString("type");
            switch (type) {
                case "string": intent.putExtra(key, e.getString("value")); break;
                case "null": intent.putExtra(key, (String) null); break;
                case "bool": intent.putExtra(key, e.getBoolean("value")); break;
                case "int": intent.putExtra(key, e.getInt("value")); break;
                case "long": intent.putExtra(key, e.getLong("value")); break;
                case "float": intent.putExtra(key, (float) e.getDouble("value")); break;
                case "uri": intent.putExtra(key, Uri.parse(e.getString("value"))); break;
                case "component": {
                    ComponentName cn = ComponentName.unflattenFromString(e.getString("value"));
                    if (cn == null) {
                        throw new IllegalArgumentException("bad component name: " + e.getString("value"));
                    }
                    intent.putExtra(key, cn);
                    break;
                }
                case "int_array": {
                    JSONArray a = e.getJSONArray("value");
                    int[] v = new int[a.length()];
                    for (int i = 0; i < v.length; i++) v[i] = a.getInt(i);
                    intent.putExtra(key, v);
                    break;
                }
                case "long_array": {
                    JSONArray a = e.getJSONArray("value");
                    long[] v = new long[a.length()];
                    for (int i = 0; i < v.length; i++) v[i] = a.getLong(i);
                    intent.putExtra(key, v);
                    break;
                }
                case "float_array": {
                    JSONArray a = e.getJSONArray("value");
                    float[] v = new float[a.length()];
                    for (int i = 0; i < v.length; i++) v[i] = (float) a.getDouble(i);
                    intent.putExtra(key, v);
                    break;
                }
                case "string_array": {
                    JSONArray a = e.getJSONArray("value");
                    String[] v = new String[a.length()];
                    for (int i = 0; i < v.length; i++) v[i] = a.getString(i);
                    intent.putExtra(key, v);
                    break;
                }
                case "int_list": {
                    JSONArray a = e.getJSONArray("value");
                    ArrayList<Integer> v = new ArrayList<>();
                    for (int i = 0; i < a.length(); i++) v.add(a.getInt(i));
                    intent.putIntegerArrayListExtra(key, v);
                    break;
                }
                case "long_list": {
                    JSONArray a = e.getJSONArray("value");
                    ArrayList<Long> v = new ArrayList<>();
                    for (int i = 0; i < a.length(); i++) v.add(a.getLong(i));
                    intent.putExtra(key, v);
                    break;
                }
                case "float_list": {
                    JSONArray a = e.getJSONArray("value");
                    ArrayList<Float> v = new ArrayList<>();
                    for (int i = 0; i < a.length(); i++) v.add((float) a.getDouble(i));
                    intent.putExtra(key, v);
                    break;
                }
                case "string_list": {
                    JSONArray a = e.getJSONArray("value");
                    ArrayList<String> v = new ArrayList<>();
                    for (int i = 0; i < a.length(); i++) v.add(a.getString(i));
                    intent.putStringArrayListExtra(key, v);
                    break;
                }
                default:
                    throw new IllegalArgumentException("unknown extra type `" + type + "`");
            }
        }

        /**
         * `am start`: IActivityTaskManager.startActivityAsUser (or startActivityAndWait), with
         * FLAG_ACTIVITY_NEW_TASK added after the intent is echoed, as `am` adds it. The signature
         * gained a calling feature id in API 30.
         */
        static void start(Intent intent, int user, boolean wait, JSONObject out) throws Exception {
            out.put("intent", intent.toString());
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            ComponentName cn = intent.getComponent();
            out.put("cmp", cn == null ? JSONObject.NULL : cn.toShortString());
            Object atm = systemService("activity_task", "android.app.IActivityTaskManager$Stub");
            String name = wait ? "startActivityAndWait" : "startActivityAsUser";
            Method m = method(atm, name, 12);
            Object r;
            if (m != null) {
                r = invoke(m, atm, null, SHELL_PACKAGE, null, intent, intent.getType(), null, null, 0, 0, null, null, user);
            } else if ((m = method(atm, name, 11)) != null) {
                r = invoke(m, atm, null, SHELL_PACKAGE, intent, intent.getType(), null, null, 0, 0, null, null, user);
            } else {
                throw new IllegalStateException("IActivityTaskManager has no " + name + " this agent knows");
            }
            if (!wait) {
                out.put("code", ((Integer) r).intValue());
                return;
            }
            // WaitResult's public fields: result, timeout, who, totalTime, launchState (API 29+).
            Class<?> c = r.getClass();
            out.put("code", c.getField("result").getInt(r));
            JSONObject w = new JSONObject();
            w.put("timeout", c.getField("timeout").getBoolean(r));
            Object who = c.getField("who").get(r);
            w.put("activity", who == null ? JSONObject.NULL : ((ComponentName) who).flattenToShortString());
            w.put("total_time", c.getField("totalTime").getLong(r));
            int launch = 0;
            try {
                launch = c.getField("launchState").getInt(r);
            } catch (NoSuchFieldException ignored) {
                // Before API 29.
            }
            w.put("launch_state", launch);
            out.put("wait", w);
        }

        /**
         * The broadcast's result, as `am broadcast` hears it: an IIntentReceiver binder written by
         * hand (its Stub is hidden), whose performReceive is the first transaction: the interface
         * token, the intent (a typed object), then the result code.
         */
        static final class Receiver extends Binder {
            static final String DESCRIPTOR = "android.content.IIntentReceiver";
            final CountDownLatch done = new CountDownLatch(1);
            volatile int code;

            @Override
            protected boolean onTransact(int what, Parcel in, Parcel reply, int flags) {
                if (what != IBinder.FIRST_CALL_TRANSACTION) {
                    try {
                        return super.onTransact(what, in, reply, flags);
                    } catch (Exception e) {
                        return false;
                    }
                }
                try {
                    in.enforceInterface(DESCRIPTOR);
                    if (in.readInt() != 0) {
                        Intent.CREATOR.createFromParcel(in);
                    }
                    code = in.readInt();
                } catch (RuntimeException e) {
                    System.out.println("simee-settings couldn't read a broadcast result: " + describe(e));
                    System.out.flush();
                } finally {
                    done.countDown();
                }
                return true;
            }
        }

        /**
         * `am broadcast`: an ordered broadcast with FLAG_RECEIVER_FROM_SHELL. Before API 34 the
         * result comes back to a receiver, as `am` waits for it; from API 34 the queue drops a
         * result whose caller has no app record (an app_process has none), so the broadcast is
         * sent without one and its result is broadcastIntent's own status (0 once enqueued).
         */
        static void broadcast(Intent intent, int user, JSONObject out) throws Exception {
            intent.addFlags(FLAG_RECEIVER_FROM_SHELL);
            out.put("intent", intent.toString());
            Object am = systemService("activity", "android.app.IActivityManager$Stub");
            Method m = method(am, "broadcastIntent", 13);
            if (m == null) {
                throw new IllegalStateException("IActivityManager has no broadcastIntent this agent knows");
            }
            boolean receive = Build.VERSION.SDK_INT < RESULT_DROPPED_FROM;
            Receiver rx = receive ? new Receiver() : null;
            Object to = rx == null ? null
                    : Class.forName("android.content.IIntentReceiver$Stub").getMethod("asInterface", IBinder.class).invoke(null, rx);
            // (caller, intent, resolvedType, resultTo, resultCode, resultData, map,
            //  requiredPermissions, appOp (OP_NONE), options, serialized, sticky, userId)
            int status = (Integer) invoke(m, am, null, intent, intent.getType(), to, 0, null, null, null, -1, null, true, false, user);
            if (rx != null && rx.done.await(READ_TIMEOUT_MS - 1_000, TimeUnit.MILLISECONDS)) {
                out.put("result", rx.code);
                out.put("resultFrom", "receiver");
            } else {
                out.put("result", status);
                out.put("resultFrom", "enqueue");
            }
        }

        /** `am startservice`: IActivityManager.startService; a calling feature id from API 30. */
        static void service(Intent intent, int user, JSONObject out) throws Exception {
            out.put("intent", intent.toString());
            Object am = systemService("activity", "android.app.IActivityManager$Stub");
            Method m = method(am, "startService", 7);
            Object cn;
            if (m != null) {
                cn = invoke(m, am, null, intent, intent.getType(), false, SHELL_PACKAGE, null, user);
            } else if ((m = method(am, "startService", 6)) != null) {
                cn = invoke(m, am, null, intent, intent.getType(), false, SHELL_PACKAGE, user);
            } else {
                throw new IllegalStateException("IActivityManager has no startService this agent knows");
            }
            if (cn == null) {
                out.put("component", JSONObject.NULL);
            } else {
                JSONArray a = new JSONArray();
                a.put(((ComponentName) cn).getPackageName());
                a.put(((ComponentName) cn).getClassName());
                out.put("component", a);
            }
        }
    }

    static final class Links {
        /** `PackageManager.GET_SIGNING_CERTIFICATES`. */
        static final int GET_SIGNING_CERTIFICATES = 0x08000000;

        static JSONObject call(JSONObject req) throws Exception {
            if (Build.VERSION.SDK_INT < 31) {
                return error("bad", "app links need API 31 or later (this device is API " + Build.VERSION.SDK_INT + ")");
            }
            String what = req.optString("call");
            String pkg = req.optString("package");
            if (pkg.isEmpty()) {
                return error("bad", "the request names no package");
            }
            Integer user = req.isNull("user") || !req.has("user") ? null : req.getInt("user");
            Object dv = systemService("domain_verification", "android.content.pm.verify.domain.IDomainVerificationManager$Stub");
            JSONObject out = new JSONObject();
            try {
                switch (what) {
                    case "get":
                        break;
                    case "status": {
                        // The set's id and domains: "all" is every web domain the package declares.
                        Object state = getUser(dv, pkg, user == null ? 0 : user);
                        String id = state.getClass().getMethod("getIdentifier").invoke(state).toString();
                        Set<String> domains = new LinkedHashSet<>();
                        JSONArray asked = req.getJSONArray("domains");
                        for (int i = 0; i < asked.length(); i++) {
                            domains.add(asked.getString(i));
                        }
                        if (domains.contains("all")) {
                            domains.clear();
                            domains.addAll(hosts(state).keySet());
                        }
                        Object set = Class.forName("android.content.pm.verify.domain.DomainSet").getConstructor(Set.class).newInstance(domains);
                        out.put("set", (Integer) invoke(method(dv, "setDomainVerificationStatus", 3), dv, id, set, req.getInt("state")));
                        break;
                    }
                    default:
                        return error("bad", "call must be get or status, not `" + what + "`");
                }
                Object info = invoke(dv.getClass().getMethod("getDomainVerificationInfo", String.class), dv, pkg);
                Object id = null;
                if (info != null) {
                    id = info.getClass().getMethod("getIdentifier").invoke(info);
                    out.put("info", json(hosts(info)));
                } else {
                    out.put("info", JSONObject.NULL);
                }
                {
                    // User 0's when no user was asked: its verified hosts tell an approved domain
                    // from a denied one (both read "unmodifiable" in the info).
                    Object state = getUser(dv, pkg, user == null ? 0 : user);
                    id = state.getClass().getMethod("getIdentifier").invoke(state);
                    JSONObject u = new JSONObject();
                    u.put("user", user == null ? 0 : user.intValue());
                    u.put("asked", user != null);
                    u.put("allowed", (Boolean) state.getClass().getMethod("isLinkHandlingAllowed").invoke(state));
                    u.put("hosts", json(hosts(state)));
                    out.put("user", u);
                }
                out.put("id", id == null ? JSONObject.NULL : id.toString());
                signing(pkg, user == null ? 0 : user, out);
            } catch (Exception e) {
                if (e.getClass().getName().equals("android.os.ServiceSpecificException")) {
                    // DomainVerificationManager.ERROR_NAME_NOT_FOUND (1): no such package.
                    int code = e.getClass().getField("errorCode").getInt(e);
                    return error("failed", code == 1 ? "unknown package " + pkg : "DomainVerificationManager refused (" + code + "): " + e.getMessage());
                }
                return thrown(what, e);
            }
            out.put("ok", true);
            return out;
        }

        static Object getUser(Object dv, String pkg, int user) throws Exception {
            Object state = invoke(dv.getClass().getMethod("getDomainVerificationUserState", String.class, int.class), dv, pkg, user);
            if (state == null) {
                throw new IllegalStateException("no domain verification state for " + pkg + " and user " + user);
            }
            return state;
        }

        @SuppressWarnings("unchecked")
        static Map<String, Integer> hosts(Object o) throws Exception {
            return (Map<String, Integer>) o.getClass().getMethod("getHostToStateMap").invoke(o);
        }

        /** `[[host, state], ..]` in the map's own order, which is the order pm prints. */
        static JSONArray json(Map<String, Integer> map) throws Exception {
            JSONArray a = new JSONArray();
            for (Map.Entry<String, Integer> e : map.entrySet()) {
                JSONArray pair = new JSONArray();
                pair.put(e.getKey());
                pair.put(e.getValue().intValue());
                a.put(pair);
            }
            return a;
        }

        /**
         * The package's current signers' SHA-256 digests (`AB:CD:..` as pm prints them) in
         * "signatures", and whether it is a system app in "system".
         */
        static void signing(String pkg, int user, JSONObject reply) throws Exception {
            Object pm = systemService("package", "android.content.pm.IPackageManager$Stub");
            Object info = null;
            for (Method m : pm.getClass().getMethods()) {
                if (!m.getName().equals("getPackageInfo") || m.getParameterTypes().length != 3) {
                    continue;
                }
                Class<?> flags = m.getParameterTypes()[1];
                info = invoke(m, pm, pkg, flags == long.class ? (Object) (long) GET_SIGNING_CERTIFICATES : (Object) GET_SIGNING_CERTIFICATES, user);
                break;
            }
            JSONArray out = new JSONArray();
            reply.put("signatures", out);
            reply.put("system", false);
            if (info == null) {
                return;
            }
            Object app = info.getClass().getField("applicationInfo").get(info);
            if (app != null) {
                // ApplicationInfo.FLAG_SYSTEM.
                reply.put("system", (app.getClass().getField("flags").getInt(app) & 1) != 0);
            }
            Object signing = info.getClass().getField("signingInfo").get(info);
            if (signing == null) {
                return;
            }
            Object[] signers = (Object[]) signing.getClass().getMethod("getApkContentsSigners").invoke(signing);
            MessageDigest sha = MessageDigest.getInstance("SHA-256");
            for (Object s : signers) {
                byte[] d = sha.digest((byte[]) s.getClass().getMethod("toByteArray").invoke(s));
                StringBuilder hex = new StringBuilder();
                for (int i = 0; i < d.length; i++) {
                    if (i > 0) hex.append(':');
                    hex.append(String.format("%02X", d[i] & 0xff));
                }
                out.put(hex.toString());
            }
        }
    }

    // ---- content (#2775) ---------------------------------------------------------------------------

    static final class Content {
        /** `Cursor.FIELD_TYPE_*`. */
        static final int NULL = 0, INTEGER = 1, FLOAT = 2, STRING = 3, BLOB = 4;

        static JSONObject run(JSONObject req) throws Exception {
            String action = req.optString("action");
            String text = Intents.str(req, "uri");
            Uri uri = text == null ? null : Uri.parse(text);
            String authority = uri == null ? null : uri.getAuthority();
            if (authority == null || authority.isEmpty()) {
                return error("bad", "the request names no content://authority uri");
            }
            int user = req.optInt("user", 0);
            try {
                if (user == -2) {
                    // As `content --user current` would mean it: the user in the foreground.
                    user = currentUser();
                } else if (user >= 0 && !userExists(user)) {
                    return error("bad", "Invalid user: " + user);
                }
            } catch (Exception e) {
                return thrown(action, e);
            }
            Object am = Class.forName("android.app.ActivityManager").getMethod("getService").invoke(null);
            IBinder token = new Binder();
            Object provider;
            try {
                provider = acquire(am, authority, user, token);
            } catch (Exception e) {
                return thrown(action, e);
            }
            if (provider == null) {
                return error("failed", action + ": Could not find provider: " + authority);
            }
            JSONObject out = new JSONObject();
            try {
                Object[] lead = lead();
                switch (action) {
                    case "query": {
                        String[] projection = null;
                        JSONArray p = req.optJSONArray("projection");
                        if (p != null) {
                            projection = new String[p.length()];
                            for (int i = 0; i < projection.length; i++) projection[i] = p.getString(i);
                        }
                        Bundle args = sqlArgs(Intents.str(req, "where"), Intents.str(req, "sort"));
                        Object c = providerCall(provider, "query", lead, uri, projection, args, null);
                        rows((android.database.Cursor) c, out);
                        break;
                    }
                    case "insert": {
                        Object r = providerCall(provider, "insert", lead, uri, values(req), null);
                        out.put("uri", r == null ? JSONObject.NULL : r.toString());
                        break;
                    }
                    case "update": {
                        Bundle args = sqlArgs(Intents.str(req, "where"), null);
                        out.put("count", providerCall(provider, "update", lead, uri, values(req), args));
                        break;
                    }
                    case "delete": {
                        Bundle args = sqlArgs(Intents.str(req, "where"), null);
                        out.put("count", providerCall(provider, "delete", lead, uri, args));
                        break;
                    }
                    case "call": {
                        String method = Intents.str(req, "method");
                        if (method == null || method.isEmpty()) {
                            return error("bad", "call needs a method");
                        }
                        Bundle r = (Bundle) providerCall(provider, "call", lead, authority, method, Intents.str(req, "arg"), extras(req));
                        if (r != null) {
                            // Unparcels it, so its text is its entries (as `content` prints it).
                            r.size();
                        }
                        out.put("result", r == null ? JSONObject.NULL : r.toString());
                        break;
                    }
                    default:
                        return error("bad", "action must be query, insert, update, delete or call, not `" + action + "`");
                }
            } catch (Exception e) {
                return thrown(action, e);
            } finally {
                release(am, authority, user, token);
            }
            out.put("ok", true);
            return out;
        }

        /** ContentResolver's hidden `createSqlQueryBundle(where, null, sort)`: null when both are. */
        static Bundle sqlArgs(String where, String sort) {
            if (where == null && sort == null) {
                return null;
            }
            Bundle b = new Bundle();
            if (where != null) {
                b.putString(android.content.ContentResolver.QUERY_ARG_SQL_SELECTION, where);
            }
            if (sort != null) {
                b.putString(android.content.ContentResolver.QUERY_ARG_SQL_SORT_ORDER, sort);
            }
            return b;
        }

        /** `getContentProviderExternal(authority, user, token, tag).provider`, or null for none. */
        static Object acquire(Object am, String authority, int user, IBinder token) throws Exception {
            for (Method m : am.getClass().getMethods()) {
                if (!m.getName().equals("getContentProviderExternal")) {
                    continue;
                }
                Class<?>[] p = m.getParameterTypes();
                Object holder;
                if (p.length == 4 && p[0] == String.class && p[1] == int.class && p[2] == IBinder.class && p[3] == String.class) {
                    holder = invoke(m, am, authority, user, token, "*cmd*");
                } else if (p.length == 3 && p[0] == String.class && p[1] == int.class && p[2] == IBinder.class) {
                    holder = invoke(m, am, authority, user, token);
                } else {
                    continue;
                }
                if (holder == null) {
                    return null;
                }
                Field f = holder.getClass().getDeclaredField("provider");
                f.setAccessible(true);
                return f.get(holder);
            }
            throw new IllegalStateException("ActivityManager has no getContentProviderExternal this agent knows");
        }

        /** Gives the provider back, as `content` does when it's done; a failure only logs. */
        static void release(Object am, String authority, int user, IBinder token) {
            try {
                Method asUser = null;
                Method plain = null;
                for (Method m : am.getClass().getMethods()) {
                    Class<?>[] p = m.getParameterTypes();
                    if (m.getName().equals("removeContentProviderExternalAsUser") && p.length == 3) {
                        asUser = m;
                    } else if (m.getName().equals("removeContentProviderExternal") && p.length == 2) {
                        plain = m;
                    }
                }
                if (asUser != null) {
                    invoke(asUser, am, authority, token, user);
                } else if (plain != null) {
                    invoke(plain, am, authority, token);
                }
            } catch (Exception e) {
                System.out.println("simee-settings couldn't release the provider " + authority + ": " + describe(e));
                System.out.flush();
            }
        }

        /**
         * The caller's leading arguments: an AttributionSource (API 31+), or shell's package and no
         * tag. This always names shell (uid 2000, com.android.shell), as the agent's settings calls
         * do. Stock `content` names its real caller instead, which is root (uid 0, package `root`)
         * when adbd runs as root: a provider that checks or notes an app op against the package can
         * then refuse the agent where it lets `content` through. The agent doesn't claim root's
         * identity; a SecurityException is reported as `<action>: java.lang.SecurityException`, and
         * `backend: auto` runs stock for that call (sim-api's android_content).
         */
        static Object[] lead() throws Exception {
            try {
                Class<?> builder = Class.forName("android.content.AttributionSource$Builder");
                Object b = builder.getConstructor(int.class).newInstance(SHELL_UID);
                builder.getMethod("setPackageName", String.class).invoke(b, SHELL_PACKAGE);
                return new Object[] {builder.getMethod("build").invoke(b)};
            } catch (ClassNotFoundException e) {
                return new Object[] {SHELL_PACKAGE, null};
            }
        }

        /**
         * `provider.<name>(lead.., rest..)`: the overload every non-null argument fits. Since R the
         * interface keeps `@Deprecated` default overloads of the same arity (`delete(String, Uri,
         * String, String[])` beside `delete(String, String, Uri, Bundle)`), and `getMethods()`'s
         * order is unspecified, so the first-argument type alone can pick the wrong one. When
         * several fit (nulls fit any reference type), the one that isn't deprecated wins, then the
         * one that isn't a default method, then the lowest signature text, so the pick is the same
         * every run.
         */
        static Object providerCall(Object provider, String name, Object[] lead, Object... rest) throws Exception {
            int n = lead.length + rest.length;
            Object[] a = new Object[n];
            System.arraycopy(lead, 0, a, 0, lead.length);
            System.arraycopy(rest, 0, a, lead.length, rest.length);
            Method best = null;
            for (Method m : provider.getClass().getMethods()) {
                if (m.getName().equals(name) && fits(m.getParameterTypes(), a) && (best == null || prefer(m, best))) {
                    best = m;
                }
            }
            if (best == null) {
                throw new IllegalStateException("content " + name + " on API " + Build.VERSION.SDK_INT
                        + ": IContentProvider has no `" + name + "` overload taking these " + n + " arguments");
            }
            return invoke(best, provider, a);
        }

        /** Whether each argument fits its parameter: a null any reference type, a value its class. */
        static boolean fits(Class<?>[] p, Object[] a) {
            if (p.length != a.length) {
                return false;
            }
            for (int i = 0; i < p.length; i++) {
                if (a[i] == null ? p[i].isPrimitive() : !box(p[i]).isInstance(a[i])) {
                    return false;
                }
            }
            return true;
        }

        static Class<?> box(Class<?> c) {
            if (!c.isPrimitive()) return c;
            if (c == int.class) return Integer.class;
            if (c == long.class) return Long.class;
            if (c == boolean.class) return Boolean.class;
            if (c == double.class) return Double.class;
            if (c == float.class) return Float.class;
            if (c == short.class) return Short.class;
            if (c == byte.class) return Byte.class;
            return Character.class;
        }

        /** Whether `m` is the better of two overloads that both fit: see [providerCall]. */
        static boolean prefer(Method m, Method than) {
            boolean dm = m.isAnnotationPresent(Deprecated.class), dt = than.isAnnotationPresent(Deprecated.class);
            if (dm != dt) return !dm;
            if (m.isDefault() != than.isDefault()) return !m.isDefault();
            return m.toGenericString().compareTo(than.toGenericString()) < 0;
        }

        /** The rows, each value as `content query` prints it. */
        static void rows(android.database.Cursor c, JSONObject out) throws Exception {
            JSONArray columns = new JSONArray();
            JSONArray rows = new JSONArray();
            out.put("columns", columns);
            out.put("rows", rows);
            if (c == null) {
                return;
            }
            try {
                int n = c.getColumnCount();
                for (int i = 0; i < n; i++) {
                    columns.put(c.getColumnName(i));
                }
                while (c.moveToNext()) {
                    JSONArray row = new JSONArray();
                    for (int i = 0; i < n; i++) {
                        switch (c.getType(i)) {
                            case FLOAT: row.put(String.valueOf(c.getDouble(i))); break;
                            case INTEGER: row.put(String.valueOf(c.getLong(i))); break;
                            case STRING: row.put(c.getString(i)); break;
                            case BLOB: row.put("BLOB"); break;
                            default: row.put(JSONObject.NULL); break;
                        }
                    }
                    rows.put(row);
                }
            } finally {
                c.close();
            }
        }

        static android.content.ContentValues values(JSONObject req) throws Exception {
            android.content.ContentValues v = new android.content.ContentValues();
            JSONArray a = req.optJSONArray("values");
            for (int i = 0; a != null && i < a.length(); i++) {
                JSONObject e = a.getJSONObject(i);
                String key = e.getString("key");
                switch (e.getString("type")) {
                    case "s": v.put(key, e.getString("value")); break;
                    case "i": v.put(key, e.getInt("value")); break;
                    case "l": v.put(key, e.getLong("value")); break;
                    case "d": v.put(key, e.getDouble("value")); break;
                    case "b": v.put(key, e.getBoolean("value")); break;
                    case "n": v.putNull(key); break;
                    default: throw new IllegalArgumentException("value " + key + " has no type this agent knows: " + e.getString("type"));
                }
            }
            return v;
        }

        static Bundle extras(JSONObject req) throws Exception {
            JSONArray a = req.optJSONArray("extras");
            if (a == null || a.length() == 0) {
                return null;
            }
            Bundle b = new Bundle();
            for (int i = 0; i < a.length(); i++) {
                JSONObject e = a.getJSONObject(i);
                String key = e.getString("key");
                switch (e.getString("type")) {
                    case "s": b.putString(key, e.getString("value")); break;
                    case "i": b.putInt(key, e.getInt("value")); break;
                    case "l": b.putLong(key, e.getLong("value")); break;
                    case "d": b.putDouble(key, e.getDouble("value")); break;
                    case "b": b.putBoolean(key, e.getBoolean("value")); break;
                    default: throw new IllegalArgumentException("extra " + key + " has no type this agent knows: " + e.getString("type"));
                }
            }
            return b;
        }
    }

    // ---- ime (#2770) -------------------------------------------------------------------------------

    static final class Ime {
        static final String KEY = "default_input_method";

        static JSONObject run(JSONObject req) throws Exception {
            String action = req.optString("action");
            if (action.equals("editor")) {
                return editor();
            }
            boolean change = action.equals("enable") || action.equals("disable") || action.equals("set") || action.equals("reset");
            if (!change && !action.equals("list") && !action.equals("current")) {
                return error("bad", "action must be list, enable, disable, set, current or reset, not `" + action + "`");
            }
            String id = Intents.str(req, "id");
            boolean needsId = action.equals("enable") || action.equals("disable") || action.equals("set");
            if (needsId && (id == null || id.isEmpty())) {
                return error("bad", action + " needs an id");
            }
            int user;
            try {
                user = resolveUser(req.optInt("user", -2));
            } catch (Exception e) {
                return thrown(action, e);
            }
            if (user < 0) {
                return error("bad", "Invalid user: " + req.optInt("user", -2));
            }
            JSONObject out = new JSONObject();
            Object imm;
            // Until the command has run, any failure (a SecurityException included) changed nothing.
            try {
                imm = systemService("input_method", "com.android.internal.view.IInputMethodManager$Stub");
                Object before = currentId(user);
                out.put("before", before == null ? JSONObject.NULL : before);
                out.put("output", "");
                out.put("code", JSONObject.NULL);
                if (change) {
                    // `ime <args>` is `cmd input_method ime <args>`.
                    String[] args = needsId
                            ? new String[] {"ime", action, "--user", String.valueOf(user), id}
                            : new String[] {"ime", action, "--user", String.valueOf(user)};
                    Svc.shell("input_method", args, out);
                }
            } catch (Exception e) {
                return thrown(action, e);
            }
            // The command may have run: a failure now is reported as one that did not refuse, so the
            // host never re-runs the change.
            try {
                out.put("enabled", ids(imm, "getEnabledInputMethodList", user, false));
                if (action.equals("list")) {
                    out.put("installed", ids(imm, "getInputMethodList", user, true));
                }
                Object now = currentId(user);
                out.put("current", now == null ? JSONObject.NULL : now);
            } catch (Exception e) {
                return thrown(change ? action + " (after the command ran)" : action, e);
            }
            out.put("ok", true);
            return out;
        }

        /**
         * The focused editor as the service holds it (#4260): of `dumpsys input_method`, only the
         * lines that say whether the keyboard is shown and the served field's EditorInfo, each with
         * the line after it (the stock path's `grep -A1`), so the host reads both paths alike and
         * nothing else of the dump leaves the device.
         */
        static JSONObject editor() throws Exception {
            JSONObject out = new JSONObject();
            try {
                Svc.dump("input_method", new String[0], out);
            } catch (Exception e) {
                return thrown("editor", e);
            }
            StringBuilder kept = new StringBuilder();
            boolean after = false;
            for (String line : out.getString("output").split("\n")) {
                boolean match = line.contains("mInputShown=") || line.contains("curEditorInfo:")
                        || line.contains("mCurrentTextBoxAttribute:");
                if (match || after) {
                    kept.append(line).append('\n');
                }
                after = match;
            }
            out.put("output", kept.toString());
            out.put("ok", true);
            return out;
        }

        /** The default method's id, or null when none is set. */
        static String currentId(int user) throws Exception {
            Bundle extras = new Bundle();
            extras.putInt("_user", user);
            Bundle r;
            synchronized (LOCK) {
                r = providerCall("GET_secure", KEY, extras);
            }
            String v = r == null ? null : r.getString("value");
            return v == null || v.isEmpty() || v.equals("null") ? null : v;
        }

        /**
         * The ids IInputMethodManager lists for `user`. Releases differ in the arguments (API 34
         * added a direct-boot awareness, 0 for auto, which the shell's `ime list` passes) and, from
         * API 36, in the result (a safe list that unpacks to a List), so the overload every
         * argument fits is called, as [Content.providerCall] does.
         */
        static JSONArray ids(Object imm, String name, int user, boolean awareness) throws Exception {
            Object r = null;
            boolean called = false;
            Object[][] tries = awareness ? new Object[][] {{user, 0}, {user}} : new Object[][] {{user}};
            for (Object[] a : tries) {
                Method best = null;
                for (Method m : imm.getClass().getMethods()) {
                    if (m.getName().equals(name) && Content.fits(m.getParameterTypes(), a) && (best == null || Content.prefer(m, best))) {
                        best = m;
                    }
                }
                if (best != null) {
                    r = invoke(best, imm, a);
                    called = true;
                    break;
                }
            }
            if (!called) {
                throw new IllegalStateException("ime on API " + Build.VERSION.SDK_INT + ": IInputMethodManager has no `" + name + "` this agent knows");
            }
            if (r != null && !(r instanceof java.util.List)) {
                Method unpack = r.getClass().getMethod("extractFrom", r.getClass());
                r = unpack.invoke(null, r);
            }
            JSONArray ids = new JSONArray();
            if (r != null) {
                for (Object info : (java.util.List<?>) r) {
                    ids.put(((android.view.inputmethod.InputMethodInfo) info).getId());
                }
            }
            return ids;
        }
    }

    // ---- clock (#2661) ------------------------------------------------------------------------------

    static final class Clock {
        /**
         * The wall clock and the zone, as `date +%s`, `getprop persist.sys.timezone` and `date +%z`
         * read them. The zone is the property's now (TimeZone.getDefault() is this process's, fixed
         * when it started), with no zone read as UTC, as bionic reads it.
         */
        static JSONObject read() throws Exception {
            long now = System.currentTimeMillis();
            String zone = (String) Class.forName("android.os.SystemProperties").getMethod("get", String.class)
                    .invoke(null, "persist.sys.timezone");
            boolean none = zone == null || zone.isEmpty();
            JSONObject out = new JSONObject();
            out.put("ok", true);
            out.put("epoch_ms", now);
            out.put("time_zone", none ? JSONObject.NULL : zone);
            out.put("utc_offset_s", TimeZone.getTimeZone(none ? "UTC" : zone).getOffset(now) / 1000);
            return out;
        }
    }

    // ---- app_ops and notification_policy (#2472) ----------------------------------------------------

    static final class Svc {
        static JSONObject run(JSONObject req) throws Exception {
            String call = req.optString("call");
            String service = req.optString("service");
            JSONArray a = req.optJSONArray("args");
            String[] args = new String[a == null ? 0 : a.length()];
            for (int i = 0; i < args.length; i++) {
                args[i] = a.getString(i);
            }
            String label = (call.equals("dump") ? "dumpsys " : "cmd ") + service + (args.length > 0 ? " " + args[0] : "");
            if (!served(call, service, args)) {
                return error("bad", "this agent doesn't serve `" + label + "`");
            }
            JSONObject out = new JSONObject();
            try {
                if (call.equals("dump")) {
                    dump(service, args, out);
                } else {
                    shell(service, args, out);
                }
            } catch (Exception e) {
                return thrown(label, e);
            }
            out.put("ok", true);
            return out;
        }

        /**
         * The service commands and dumps `app_ops`, `notification_policy`, `notification_post`, `system`,
         * `clock`, `widgets`, `tasks`, `device_resources`, `wait_idle`, `push_readiness` and `intent`'s dry run make, and no others.
         */
        static boolean served(String call, String service, String[] args) {
            if (call.equals("dump")) {
                return service.equals("notification") || service.equals("package") || service.equals("appwidget")
                        || (service.equals("activity") && args.length == 1 && args[0].equals("activities"))
                        // Play services' push connection (`push_readiness`, #5631), and no other app's service.
                        || (service.equals("activity") && args.length == 2 && args[0].equals("service")
                                && args[1].equals("com.google.android.gms/.gcm.GcmService"))
                        // An app's frame report, and zeroing it (`wait_idle`'s jank criterion, #4556).
                        || (service.equals("gfxinfo") && (args.length == 1 || (args.length == 2 && args[1].equals("reset"))));
            }
            if (!call.equals("shell") || args.length == 0) {
                return false;
            }
            switch (service) {
                case "appops": return args[0].equals("get") || args[0].equals("set");
                case "notification":
                    return args[0].equals("allow_listener") || args[0].equals("disallow_listener")
                            || args[0].equals("allow_dnd") || args[0].equals("disallow_dnd")
                            || args[0].equals("set_dnd") || args[0].equals("post");
                case "package":
                    return args[0].equals("grant") || args[0].equals("revoke") || args[0].equals("dump")
                            || (args[0].equals("list") && args.length > 1 && args[1].equals("packages"))
                            || args[0].equals("enable") || args[0].equals("disable") || args[0].equals("disable-user")
                            || args[0].equals("disable-until-used") || args[0].equals("default-state")
                            || args[0].equals("query-activities") || args[0].equals("resolve-activity")
                            || args[0].equals("query-services") || args[0].equals("query-receivers");
                case "activity": return args[0].equals("get-current-user");
                case "role": return args[0].equals("get-role-holders");
                case "alarm": return args[0].equals("set-time");
                default: return false;
            }
        }

        /** How long a service the framework always has may take to come (back) up. */
        static final long SERVICE_WAIT_MS = 5_000;

        /**
         * `service`'s binder. Right after a framework restart the new system server hasn't published
         * every service yet (#4276), and nothing has run, so one that is missing is waited for;
         * appwidget isn't, since some form factors have none.
         */
        static IBinder binder(String service) throws Exception {
            Method get = Class.forName("android.os.ServiceManager").getMethod("getService", String.class);
            IBinder b = (IBinder) get.invoke(null, service);
            long deadline = SystemClock.uptimeMillis() + SERVICE_WAIT_MS;
            while (b == null && !service.equals("appwidget") && SystemClock.uptimeMillis() < deadline) {
                Thread.sleep(50);
                b = (IBinder) get.invoke(null, service);
            }
            if (b == null) {
                throw new IllegalStateException("no system service `" + service + "`");
            }
            return b;
        }

        /**
         * Runs `args` as `service`'s shell command (what `cmd <service>` does), with its output (out
         * and err) and result code in `out`. The call is one synchronous transaction: the service
         * has run the command, and sent its result, when it returns; the host's per-request limit
         * bounds it. The output is drained while it runs, so a long one never fills the pipe.
         */
        static void shell(String service, String[] args, JSONObject out) throws Exception {
            IBinder binder = binder(service);
            int[] code = {0};
            CountDownLatch got = new CountDownLatch(1);
            android.os.ResultReceiver receiver = new android.os.ResultReceiver(null) {
                @Override
                protected void onReceiveResult(int resultCode, Bundle resultData) {
                    code[0] = resultCode;
                    got.countDown();
                }
            };
            Method m = IBinder.class.getMethod("shellCommand", FileDescriptor.class, FileDescriptor.class, FileDescriptor.class,
                    String[].class, Class.forName("android.os.ShellCallback"), android.os.ResultReceiver.class);
            ParcelFileDescriptor none = ParcelFileDescriptor.open(new File("/dev/null"), ParcelFileDescriptor.MODE_READ_ONLY);
            try {
                String text = capture(fd -> invoke(m, binder, none.getFileDescriptor(), fd, fd, args, null, receiver));
                out.put("output", text);
            } finally {
                none.close();
            }
            // The result is a oneway call of its own, which may land just after the transaction's reply.
            out.put("code", got.await(RESULT_WAIT_MS, TimeUnit.MILLISECONDS) ? (Object) code[0] : JSONObject.NULL);
        }

        /** How long a shell command's result code may trail its reply. */
        static final long RESULT_WAIT_MS = 2_000;

        /** `service`'s dump with `args` (what `dumpsys <service> <args>` prints), in `out`. */
        static void dump(String service, String[] args, JSONObject out) throws Exception {
            IBinder binder = binder(service);
            out.put("output", capture(fd -> binder.dump(fd, args)));
            out.put("code", JSONObject.NULL);
        }

        interface Writer {
            void write(FileDescriptor fd) throws Exception;
        }

        /** What `writer` writes to a pipe, read on another thread while it writes. */
        static String capture(Writer writer) throws Exception {
            ParcelFileDescriptor[] pipe = ParcelFileDescriptor.createPipe();
            ByteArrayOutputStream text = new ByteArrayOutputStream();
            Throwable[] failed = {null};
            Thread reader = new Thread(() -> {
                try (InputStream in = new ParcelFileDescriptor.AutoCloseInputStream(pipe[0])) {
                    byte[] buf = new byte[8192];
                    int n;
                    while ((n = in.read(buf)) > 0) {
                        text.write(buf, 0, n);
                    }
                } catch (Throwable e) {
                    failed[0] = e;
                }
            }, "simee-settings-capture");
            reader.setDaemon(true);
            reader.start();
            try {
                writer.write(pipe[1].getFileDescriptor());
            } finally {
                // The reader sees the end once this copy and the service's are closed.
                pipe[1].close();
                // Bounded: a service that handed the fd to another thread may keep its copy open.
                reader.join(RESULT_WAIT_MS * 5);
            }
            if (reader.isAlive()) {
                throw new IOException("the service kept its output open for more than " + RESULT_WAIT_MS * 5 + " ms");
            }
            if (failed[0] != null) {
                throw failed[0] instanceof Exception ? (Exception) failed[0] : new IOException(failed[0]);
            }
            return new String(text.toByteArray(), StandardCharsets.UTF_8);
        }
    }

    // ---- notification_post's channel and buttons (#2471) -------------------------------------------

    static final class Notify {
        /** `cmd notification post`'s id (NotificationShellCmd.NOTIFICATION_ID). */
        static final int ID = 2020;
        /** The longest side a picture is decoded at: a notification shows it far smaller. */
        static final int MAX_SIDE = 2048;
        static android.content.Context context;

        static JSONObject run(JSONObject req) throws Exception {
            JSONObject out = new JSONObject();
            try {
                Object service = systemService("notification", "android.app.INotificationManager$Stub");
                String id = req.getString("channel");
                int asked = req.isNull("importance") ? -1 : req.getInt("importance");
                android.app.NotificationChannel channel = channel(service, id);
                if (channel == null || (asked >= 0 && channel.getImportance() != asked)) {
                    int importance = asked >= 0 ? asked : android.app.NotificationManager.IMPORTANCE_DEFAULT;
                    CharSequence name = channel == null ? id : channel.getName();
                    create(service, new android.app.NotificationChannel(id, name, importance));
                    channel = channel(service, id);
                }
                if (channel == null) {
                    return error("failed", "notify: the notification service made no channel `" + id + "`");
                }
                if (asked >= 0 && channel.getImportance() != asked) {
                    out.put("ok", true);
                    out.put("posted", false);
                    out.put("importance", channel.getImportance());
                    return out;
                }
                android.app.Notification n = build(req, id);
                invoke(known(service, "enqueueNotificationWithTag", 6), service, SHELL_PACKAGE, SHELL_PACKAGE, req.getString("tag"), ID, n, 0);
            } catch (Exception e) {
                return thrown("notify", e);
            }
            out.put("ok", true);
            out.put("output", "");
            out.put("code", 0);
            return out;
        }

        static Method known(Object service, String name, int params) {
            Method m = method(service, name, params);
            if (m == null) {
                throw new IllegalStateException("INotificationManager on API " + Build.VERSION.SDK_INT + " has no " + name + " this agent knows");
            }
            return m;
        }

        /** (callingPackage, user, package, channel id) */
        static android.app.NotificationChannel channel(Object service, String id) throws Exception {
            return (android.app.NotificationChannel) invoke(known(service, "getNotificationChannel", 4), service, SHELL_PACKAGE, 0, SHELL_PACKAGE, id);
        }

        static void create(Object service, android.app.NotificationChannel channel) throws Exception {
            Method m = known(service, "createNotificationChannels", 2);
            Object list = m.getParameterTypes()[1].getConstructor(java.util.List.class).newInstance(java.util.Collections.singletonList(channel));
            invoke(m, service, SHELL_PACKAGE, list);
        }

        static android.app.Notification build(JSONObject req, String channel) throws Exception {
            android.content.Context c = context();
            android.app.Notification.Builder b = new android.app.Notification.Builder(c, channel)
                    .setSmallIcon(icon())
                    .setContentText(req.getString("text"));
            if (!req.isNull("title")) {
                b.setContentTitle(req.getString("title"));
            }
            if (!req.isNull("picture")) {
                b.setStyle(new android.app.Notification.BigPictureStyle().bigPicture(picture(req.getString("picture"))));
            }
            JSONArray actions = req.getJSONArray("actions");
            for (int i = 0; i < actions.length(); i++) {
                JSONObject a = actions.getJSONObject(i);
                // One per tag and place, so a post that replaces another updates its own buttons only.
                int code = (req.getString("tag") + "/" + i).hashCode();
                android.app.PendingIntent sent = pending(c, code, a.getJSONObject("intent"));
                b.addAction(new android.app.Notification.Action.Builder(icon(), a.getString("label"), sent).build());
            }
            return b.build();
        }

        static android.graphics.drawable.Icon icon() {
            return android.graphics.drawable.Icon.createWithResource("android", android.R.drawable.stat_notify_chat);
        }

        static android.app.PendingIntent pending(android.content.Context c, int code, JSONObject req) throws Exception {
            Intent intent = Intents.build(req);
            int flags = android.app.PendingIntent.FLAG_UPDATE_CURRENT | android.app.PendingIntent.FLAG_IMMUTABLE;
            switch (req.getString("kind")) {
                case "broadcast": return android.app.PendingIntent.getBroadcast(c, code, intent, flags);
                case "service": return android.app.PendingIntent.getService(c, code, intent, flags);
                default: return android.app.PendingIntent.getActivity(c, code, intent, flags);
            }
        }

        static android.graphics.Bitmap picture(String path) throws IOException {
            android.graphics.BitmapFactory.Options o = new android.graphics.BitmapFactory.Options();
            o.inJustDecodeBounds = true;
            android.graphics.BitmapFactory.decodeFile(path, o);
            o.inJustDecodeBounds = false;
            o.inSampleSize = 1;
            while (Math.max(o.outWidth, o.outHeight) / o.inSampleSize > MAX_SIDE) {
                o.inSampleSize *= 2;
            }
            android.graphics.Bitmap b = android.graphics.BitmapFactory.decodeFile(path, o);
            if (b == null) {
                throw new IOException("the picture doesn't decode");
            }
            return b;
        }

        /**
         * The system context, as the shell package: `ActivityThread.systemMain().getSystemContext()`,
         * what the shell's own app_process commands use, made on a looper thread of its own (its
         * handlers need one) and kept.
         */
        static synchronized android.content.Context context() throws Exception {
            if (context != null) {
                return context;
            }
            Object[] made = {null};
            CountDownLatch ready = new CountDownLatch(1);
            Thread t = new Thread(() -> {
                try {
                    if (android.os.Looper.getMainLooper() == null) {
                        android.os.Looper.prepareMainLooper();
                    } else {
                        android.os.Looper.prepare();
                    }
                    Object thread = Class.forName("android.app.ActivityThread").getMethod("systemMain").invoke(null);
                    made[0] = thread.getClass().getMethod("getSystemContext").invoke(thread);
                } catch (Throwable e) {
                    made[0] = e;
                }
                ready.countDown();
                if (made[0] instanceof android.content.Context) {
                    android.os.Looper.loop();
                }
            }, "simee-settings-context");
            t.setDaemon(true);
            t.start();
            if (!ready.await(CONTEXT_WAIT_MS, TimeUnit.MILLISECONDS)) {
                throw new IllegalStateException("the system context wasn't made within " + CONTEXT_WAIT_MS + " ms");
            }
            if (!(made[0] instanceof android.content.Context)) {
                throw new IllegalStateException("no system context: " + describe((Throwable) made[0]));
            }
            context = new android.content.ContextWrapper((android.content.Context) made[0]) {
                @Override
                public String getPackageName() {
                    return SHELL_PACKAGE;
                }

                @Override
                public String getOpPackageName() {
                    return SHELL_PACKAGE;
                }
            };
            return context;
        }

        static final long CONTEXT_WAIT_MS = 10_000;
    }

    static final class Users {
        /**
         * Every user, as `pm list users` lists them: IUserManager's getUsers with pre-created users
         * left out (and, from API 31, where the list moved to the user service's own shell command,
         * partially created ones too), and `running` from IActivityManager's isUserRunning(id, 0).
         */
        static JSONObject list() throws Exception {
            JSONObject out = new JSONObject();
            try {
                Object um = systemService("user", "android.os.IUserManager$Stub");
                Object am = Class.forName("android.app.ActivityManager").getMethod("getService").invoke(null);
                Method getUsers = method(um, "getUsers", 3);
                if (getUsers == null) {
                    throw new IllegalStateException("users on API " + Build.VERSION.SDK_INT + ": IUserManager has no getUsers this agent knows");
                }
                boolean excludePartial = Build.VERSION.SDK_INT > 30;
                java.util.List<?> users = (java.util.List<?>) invoke(getUsers, um, excludePartial, false, true);
                Method running = method(am, "isUserRunning", 2);
                JSONArray list = new JSONArray();
                for (Object info : users == null ? java.util.Collections.emptyList() : users) {
                    Class<?> c = info.getClass();
                    int id = c.getField("id").getInt(info);
                    JSONObject u = new JSONObject();
                    u.put("id", id);
                    Object name = c.getField("name").get(info);
                    u.put("name", name == null ? "null" : name.toString());
                    u.put("flags", c.getField("flags").getInt(info));
                    u.put("running", running != null && Boolean.TRUE.equals(invoke(running, am, id, 0)));
                    list.put(u);
                }
                out.put("users", list);
                out.put("current", currentUser());
            } catch (Exception e) {
                return thrown("users", e);
            }
            out.put("ok", true);
            return out;
        }
    }

    // ---- apps (#4770) ----------------------------------------------------------------------------

    static final class Apps {
        static JSONObject list() throws Exception {
            JSONObject out = new JSONObject();
            try {
                Object pm = systemService("package", "android.content.pm.IPackageManager$Stub");
                int user = currentUser();
                Map<String, java.util.List<android.content.pm.ActivityInfo>> starts = new java.util.HashMap<>();
                for (String category : new String[] {Intent.CATEGORY_LAUNCHER, Intent.CATEGORY_LEANBACK_LAUNCHER}) {
                    Intent main = new Intent(Intent.ACTION_MAIN).addCategory(category);
                    for (Object o : slice(call(pm, "queryIntentActivities", main, null, 0L, user))) {
                        android.content.pm.ActivityInfo a = ((android.content.pm.ResolveInfo) o).activityInfo;
                        java.util.List<android.content.pm.ActivityInfo> own = starts.get(a.packageName);
                        if (own == null) {
                            starts.put(a.packageName, own = new ArrayList<>());
                        }
                        own.add(a);
                    }
                }
                Object am = Class.forName("android.app.ActivityManager").getMethod("getService").invoke(null);
                android.content.res.Configuration config = (android.content.res.Configuration) invoke(method(am, "getConfiguration", 0), am);
                JSONArray apps = new JSONArray();
                for (Object o : slice(call(pm, "getInstalledPackages", 0L, user))) {
                    android.content.pm.PackageInfo info = (android.content.pm.PackageInfo) o;
                    if (info.applicationInfo == null) {
                        continue;
                    }
                    java.util.List<android.content.pm.ActivityInfo> own = starts.get(info.packageName);
                    String label = null;
                    try {
                        label = label(info.applicationInfo, own != null && own.size() == 1 ? own.get(0) : null, config);
                    } catch (Throwable ignored) {
                        // An APK whose resources can't be read has no name to give; the rest of the list stands.
                    }
                    JSONObject app = new JSONObject();
                    app.put("id", info.packageName);
                    app.put("label", label == null ? JSONObject.NULL : label);
                    app.put("system", (info.applicationInfo.flags & android.content.pm.ApplicationInfo.FLAG_SYSTEM) != 0);
                    app.put("launchable", own != null);
                    app.put("version", info.versionName == null ? JSONObject.NULL : info.versionName);
                    app.put("code", info.getLongVersionCode());
                    apps.put(app);
                }
                out.put("apps", apps);
            } catch (Exception e) {
                return thrown("apps", e);
            }
            out.put("ok", true);
            return out;
        }

        /** Calls `name` with these arguments; the flags are a long from API 33 and an int before. */
        static Object call(Object pm, String name, Object... args) throws Exception {
            Method m = method(pm, name, args.length);
            if (m == null) {
                throw new IllegalStateException("IPackageManager has no " + name + " this agent knows");
            }
            Class<?>[] types = m.getParameterTypes();
            for (int i = 0; i < args.length; i++) {
                if (args[i] instanceof Long && types[i] == int.class) {
                    args[i] = ((Long) args[i]).intValue();
                }
            }
            return invoke(m, pm, args);
        }

        /** A ParceledListSlice's list. */
        static java.util.List<?> slice(Object o) throws Exception {
            return o == null ? java.util.Collections.emptyList() : (java.util.List<?>) o.getClass().getMethod("getList").invoke(o);
        }

        /** The activity's label, else the app's; null when neither names one. */
        static String label(android.content.pm.ApplicationInfo app, android.content.pm.ActivityInfo activity,
                android.content.res.Configuration config) throws Exception {
            boolean own = activity != null && (activity.nonLocalizedLabel != null || activity.labelRes != 0);
            CharSequence text = own ? activity.nonLocalizedLabel : app.nonLocalizedLabel;
            int res = own ? activity.labelRes : app.labelRes;
            if (text == null && res != 0) {
                android.content.res.AssetManager assets = android.content.res.AssetManager.class.getDeclaredConstructor().newInstance();
                try {
                    Method add = android.content.res.AssetManager.class.getMethod("addAssetPath", String.class);
                    add.invoke(assets, app.sourceDir);
                    // A language's strings can be in a split of their own.
                    for (String split : app.splitSourceDirs == null ? new String[0] : app.splitSourceDirs) {
                        add.invoke(assets, split);
                    }
                    text = new android.content.res.Resources(assets, new android.util.DisplayMetrics(), config).getText(res);
                } finally {
                    assets.close();
                }
            }
            String name = text == null ? "" : text.toString().trim();
            return name.isEmpty() ? null : name;
        }
    }

    // ---- widgets (#3050) -------------------------------------------------------------------------

    static final class Widgets {
        static JSONObject run(JSONObject req) throws Exception {
            String action = req.optString("action");
            String pkg = req.optString("package");
            if (!pkg.equals("com.android.shell")) {
                return error("bad", "widgets binds and deletes as com.android.shell only, not `" + pkg + "`");
            }
            Object svc = systemService("appwidget", "com.android.internal.appwidget.IAppWidgetService$Stub");
            JSONObject out = new JSONObject();
            if (action.equals("bind")) {
                ComponentName provider = ComponentName.unflattenFromString(req.optString("provider"));
                if (provider == null) {
                    return error("bad", "`" + req.optString("provider") + "` isn't a component (package/class)");
                }
                // The agent's own user: the service checks the grant and the provider's profile
                // against the calling user, not the foreground one.
                int user = (Integer) Class.forName("android.os.UserHandle").getMethod("myUserId").invoke(null);
                int id;
                try {
                    invoke(need(svc, "setBindAppWidgetPermission", 3), svc, pkg, user, true);
                    id = (Integer) invoke(need(svc, "allocateAppWidgetId", 2), svc, pkg, req.getInt("host"));
                } catch (Exception e) {
                    return thrown("appwidget allocate", e);
                }
                boolean bound;
                try {
                    bound = Boolean.TRUE.equals(invoke(need(svc, "bindAppWidgetId", 5), svc, pkg, id, user, provider, null));
                } catch (Exception e) {
                    invoke(need(svc, "deleteAppWidgetId", 2), svc, pkg, id);
                    return thrown("appwidget bind " + provider.flattenToShortString(), e);
                }
                if (!bound) {
                    invoke(need(svc, "deleteAppWidgetId", 2), svc, pkg, id);
                }
                out.put("id", id);
                out.put("bound", bound);
            } else if (action.equals("delete")) {
                try {
                    invoke(need(svc, "deleteAppWidgetId", 2), svc, pkg, req.getInt("id"));
                } catch (Exception e) {
                    return thrown("appwidget delete", e);
                }
            } else {
                return error("bad", "widgets action must be bind or delete, not `" + action + "`");
            }
            out.put("ok", true);
            return out;
        }

        /** `svc`'s method `name` with `n` parameters, or a failure that names it. */
        static Method need(Object svc, String name, int n) {
            Method m = method(svc, name, n);
            if (m == null) {
                throw new IllegalStateException("IAppWidgetService on API " + Build.VERSION.SDK_INT + " has no " + name + " this agent knows");
            }
            return m;
        }
    }

    /**
     * A process of its own, run as an app's uid (#3050): asks the launcher to pin one of that app's
     * widgets, which the appwidget service takes only from the app itself, in front.
     */
    static final class Pin {
        static void run(String flat) {
            String said;
            try {
                ComponentName provider = ComponentName.unflattenFromString(flat);
                Object svc = systemService("appwidget", "com.android.internal.appwidget.IAppWidgetService$Stub");
                if (!Boolean.TRUE.equals(invoke(Widgets.need(svc, "isRequestPinAppWidgetSupported", 0), svc))) {
                    said = "unsupported";
                } else {
                    Object asked = invoke(Widgets.need(svc, "requestPinAppWidget", 4), svc, provider.getPackageName(), provider, null, null);
                    said = Boolean.TRUE.equals(asked) ? "asked" : "error the appwidget service refused the request";
                }
            } catch (Throwable t) {
                said = "error " + describe(t).replace('\n', ' ');
            }
            System.out.println("simee-pin " + said);
            System.out.flush();
            System.exit(0);
        }
    }

    // ---- logs (#2477) ---------------------------------------------------------------------------

    static final class Logs {
        /** logd's events buffer: binary entries, a tag number and typed values. */
        static final int EVENTS = 2;
        /** The highest log id `logs` reads (crash). */
        static final int MAX_LID = 4;
        /** A seqpacket read's room: LOGGER_ENTRY_MAX_LEN (5 KiB) and the largest header. */
        static final int ENTRY_ROOM = 5 * 1024 + 256;
        /** How long logd may take to dump. */
        static final int READ_TIMEOUT_MS = 20_000;
        /** The most bytes of entries one read ships: the host's one-shot limit, as stock's `logcat -d`. */
        static final int MAX_BYTES = 16 << 20;

        static JSONObject run(JSONObject req) throws Exception {
            JSONArray lids = req.getJSONArray("lids");
            if (lids.length() == 0) {
                return error("bad", "logs needs at least one buffer");
            }
            StringBuilder ids = new StringBuilder();
            for (int i = 0; i < lids.length(); i++) {
                int lid = lids.getInt(i);
                if (lid < 0 || lid > MAX_LID) {
                    return error("bad", "log id " + lid + " isn't one logs reads (0 to " + MAX_LID + ")");
                }
                ids.append(i == 0 ? "" : ",").append(lid);
            }
            JSONObject out = new JSONObject();
            if (req.optBoolean("clear")) {
                for (int i = 0; i < lids.length(); i++) {
                    String said = logd("clear " + lids.getInt(i));
                    if (!said.startsWith("success")) {
                        return error("failed", "logd didn't clear log id " + lids.getInt(i) + ": " + said);
                    }
                }
                out.put("ok", true);
                out.put("cleared", lids);
                return out;
            }
            long startMs = req.isNull("start_ms") ? System.currentTimeMillis() - req.getLong("last_ms") : req.getLong("start_ms");
            if (!req.isNull("package")) {
                String pkg = req.getString("package");
                int uid = packageUid(pkg);
                if (uid < 0) {
                    return error("failed", pkg + " isn't installed on the device");
                }
                out.put("uid", uid);
            }
            String command = "dumpAndClose lids=" + ids + " start=" + Math.max(0L, startMs / 1000) + "."
                    + String.format(Locale.ROOT, "%09d", Math.max(0L, startMs % 1000) * 1_000_000L);
            JSONArray entries = new JSONArray();
            TimeZone zone = TimeZone.getDefault();
            try (LocalSocket s = new LocalSocket(LocalSocket.SOCKET_SEQPACKET)) {
                s.connect(new LocalSocketAddress("logdr", LocalSocketAddress.Namespace.RESERVED));
                s.setSoTimeout(READ_TIMEOUT_MS);
                OutputStream o = s.getOutputStream();
                o.write(command.getBytes(StandardCharsets.US_ASCII));
                o.flush();
                InputStream in = s.getInputStream();
                byte[] buf = new byte[ENTRY_ROOM];
                int n;
                long total = 0;
                while ((n = in.read(buf)) > 0) {
                    total += n;
                    if (total > MAX_BYTES) {
                        return error("failed", "logcat printed more than " + (MAX_BYTES >> 20)
                                + " MiB for this window, so its newest lines were cut: ask a shorter `last`, a later `since` or a narrower filter");
                    }
                    JSONArray e = entry(ByteBuffer.wrap(buf, 0, n).order(ByteOrder.LITTLE_ENDIAN), n, zone);
                    if (e != null) {
                        entries.put(e);
                    }
                }
            }
            out.put("ok", true);
            out.put("entries", entries);
            return out;
        }

        /** One logger_entry (v3 or v4: len, hdr_size, pid, tid, sec, nsec, lid, uid) as the host's row. */
        static JSONArray entry(ByteBuffer b, int n, TimeZone zone) throws Exception {
            if (n < 20) {
                return null;
            }
            int len = b.getShort(0) & 0xffff;
            int hdr = b.getShort(2) & 0xffff;
            if (hdr < 20 || hdr + len > n) {
                return null;
            }
            int pid = b.getInt(4);
            int tid = b.getInt(8);
            long sec = b.getInt(12) & 0xffffffffL;
            long nsec = b.getInt(16) & 0xffffffffL;
            int lid = hdr >= 24 ? b.getInt(20) : 0;
            Object uid = hdr >= 28 ? (Object) (b.getInt(24) & 0xffffffffL) : JSONObject.NULL;
            ByteBuffer payload = ByteBuffer.wrap(b.array(), hdr, len).slice().order(ByteOrder.LITTLE_ENDIAN);
            String priority;
            String tag;
            String message;
            if (lid == EVENTS) {
                if (len < 4) {
                    return null;
                }
                int tagNumber = payload.getInt(0);
                String name = android.util.EventLog.getTagName(tagNumber);
                tag = name != null ? name : "[" + (tagNumber & 0xffffffffL) + "]";
                priority = "I";
                StringBuilder text = new StringBuilder();
                payload.position(4);
                if (payload.hasRemaining()) {
                    value(payload, text);
                }
                message = text.toString();
            } else {
                if (len < 1) {
                    return null;
                }
                priority = String.valueOf(priorityChar(payload.get(0)));
                int tagEnd = nul(payload, 1);
                tag = utf8(payload, 1, tagEnd);
                int msgStart = Math.min(tagEnd + 1, len);
                message = utf8(payload, msgStart, nul(payload, msgStart));
            }
            JSONArray row = new JSONArray();
            row.put(sec);
            row.put(nsec);
            row.put(zone.getOffset(sec * 1000L) / 1000);
            row.put(pid);
            row.put(tid);
            row.put(uid);
            row.put(priority);
            row.put(tag);
            row.put(message);
            return row;
        }

        /** The first NUL at or after `from` in `p`, or its end. */
        static int nul(ByteBuffer p, int from) {
            for (int i = from; i < p.limit(); i++) {
                if (p.get(i) == 0) {
                    return i;
                }
            }
            return p.limit();
        }

        static String utf8(ByteBuffer p, int from, int to) {
            byte[] bytes = new byte[Math.max(0, to - from)];
            for (int i = 0; i < bytes.length; i++) {
                bytes[i] = p.get(from + i);
            }
            return new String(bytes, StandardCharsets.UTF_8);
        }

        /** logcat's letter for a priority: V D I W E F, S for silent, ? otherwise. */
        static char priorityChar(int p) {
            switch (p) {
                case 2: return 'V';
                case 3: return 'D';
                case 4: return 'I';
                case 5: return 'W';
                case 6: return 'E';
                case 7: return 'F';
                case 8: return 'S';
                default: return '?';
            }
        }

        /** One event value as logcat prints it: int and long as decimals, float as %f, a string as
         * is, a list as [a,b,..]. A value cut short ends the text. */
        static void value(ByteBuffer p, StringBuilder out) {
            if (p.remaining() < 1) {
                return;
            }
            int type = p.get();
            switch (type) {
                case 0:
                    if (p.remaining() >= 4) out.append(p.getInt());
                    break;
                case 1:
                    if (p.remaining() >= 8) out.append(p.getLong());
                    break;
                case 2: {
                    if (p.remaining() < 4) break;
                    int n = Math.min(Math.max(p.getInt(), 0), p.remaining());
                    byte[] bytes = new byte[n];
                    p.get(bytes);
                    out.append(new String(bytes, StandardCharsets.UTF_8));
                    break;
                }
                case 3: {
                    if (p.remaining() < 1) break;
                    int count = p.get() & 0xff;
                    out.append('[');
                    for (int i = 0; i < count && p.hasRemaining(); i++) {
                        if (i > 0) out.append(',');
                        value(p, out);
                    }
                    out.append(']');
                    break;
                }
                case 4:
                    if (p.remaining() >= 4) out.append(String.format(Locale.ROOT, "%f", p.getFloat()));
                    break;
                default:
                    break;
            }
        }

        /** One command on logd's control socket (`logd`): its answer, up to its NUL. */
        static String logd(String command) throws IOException {
            try (LocalSocket s = new LocalSocket(LocalSocket.SOCKET_STREAM)) {
                s.connect(new LocalSocketAddress("logd", LocalSocketAddress.Namespace.RESERVED));
                s.setSoTimeout(READ_TIMEOUT_MS);
                OutputStream o = s.getOutputStream();
                o.write((command + "\0").getBytes(StandardCharsets.US_ASCII));
                o.flush();
                InputStream in = s.getInputStream();
                ByteArrayOutputStream said = new ByteArrayOutputStream();
                int c;
                while ((c = in.read()) > 0 && said.size() < 4096) {
                    said.write(c);
                }
                return new String(said.toByteArray(), StandardCharsets.UTF_8);
            }
        }

        /** The package's uid as user 0's IPackageManager.getPackageUid gives it (-1 when none). */
        static int packageUid(String pkg) throws Exception {
            Object pm = systemService("package", "android.content.pm.IPackageManager$Stub");
            Method m = method(pm, "getPackageUid", 3);
            if (m == null) {
                throw new IllegalStateException("IPackageManager has no getPackageUid(package, flags, user)");
            }
            Object flags = m.getParameterTypes()[1] == long.class ? (Object) 0L : (Object) 0;
            return (Integer) invoke(m, pm, pkg, flags, 0);
        }
    }

    // ---- audio_event's focus kinds (#2953) --------------------------------------------------------

    static final class AudioFocus {
        static final String CLIENT = "simee-audio-event";
        /** The binder of the request simee holds, null when it holds none. */
        static IBinder token;
        static android.media.AudioAttributes attributes;

        static JSONObject run(JSONObject req) throws Exception {
            Object audio = systemService("audio", "android.media.IAudioService$Stub");
            String action = req.optString("action");
            JSONObject out = new JSONObject();
            synchronized (AudioFocus.class) {
                out.put("was_held", token != null);
                if (action.equals("request")) {
                    android.media.AudioAttributes aa = new android.media.AudioAttributes.Builder()
                            .setUsage(req.getInt("usage")).build();
                    IBinder cb = new Binder();
                    Method m = null;
                    for (Method c : audio.getClass().getMethods()) {
                        int n = c.getParameterTypes().length;
                        if (c.getName().equals("requestAudioFocus") && (n == 9 || n == 10)) {
                            m = c;
                        }
                    }
                    if (m == null) {
                        return error("failed", "requestAudioFocus: no signature this agent knows on API " + Build.VERSION.SDK_INT);
                    }
                    int gain = req.getInt("gain");
                    Object result;
                    try {
                        // (aa, durationHint, cb, fd, clientId, callingPackage, [attributionTag,] flags, policy, sdk)
                        result = m.getParameterTypes().length == 10
                                ? invoke(m, audio, aa, gain, cb, null, CLIENT, SHELL_PACKAGE, null, 0, null, Build.VERSION.SDK_INT)
                                : invoke(m, audio, aa, gain, cb, null, CLIENT, SHELL_PACKAGE, 0, null, Build.VERSION.SDK_INT);
                    } catch (Exception e) {
                        return thrown("requestAudioFocus", e);
                    }
                    int code = (Integer) result;
                    if (code == 1) {
                        token = cb;
                        attributes = aa;
                    }
                    out.put("result", code);
                } else if (action.equals("abandon")) {
                    int code = 1;
                    if (token != null) {
                        Method m = method(audio, "abandonAudioFocus", 4);
                        if (m == null) {
                            return error("failed", "abandonAudioFocus: no signature this agent knows on API " + Build.VERSION.SDK_INT);
                        }
                        try {
                            code = (Integer) invoke(m, audio, null, CLIENT, attributes, SHELL_PACKAGE);
                        } catch (Exception e) {
                            return thrown("abandonAudioFocus", e);
                        }
                        token = null;
                        attributes = null;
                    }
                    out.put("result", code);
                } else {
                    return error("bad", "audio_focus: unknown action `" + action + "` (request or abandon)");
                }
                out.put("held", token != null);
            }
            out.put("ok", true);
            return out;
        }
    }

    /**
     * `motion` (#4785): a mouse hover or a tilted pen touch, injected as shell through the input
     * manager, as scrcpy does: {"op":"motion","tool","source","buttons","tilt","events":[{"action",
     * "x","y","pressure","at_ms"}]}, the display's own pixels. Replies {"ok":true,"sent":<events>}.
     */
    static final class Motion {
        /** InputManager's INJECT_INPUT_EVENT_MODE_WAIT_FOR_FINISH, what `input` uses. */
        static final int WAIT_FOR_FINISH = 2;

        static JSONObject run(JSONObject req) throws Exception {
            Object manager;
            try {
                manager = Class.forName("android.hardware.input.InputManagerGlobal").getMethod("getInstance").invoke(null);
            } catch (ClassNotFoundException before34) {
                manager = Class.forName("android.hardware.input.InputManager").getMethod("getInstance").invoke(null);
            }
            Method inject = manager.getClass().getMethod("injectInputEvent", android.view.InputEvent.class, int.class);
            JSONArray events = req.getJSONArray("events");
            long down = SystemClock.uptimeMillis();
            for (int i = 0; i < events.length(); i++) {
                JSONObject e = events.getJSONObject(i);
                long wait = down + e.getLong("at_ms") - SystemClock.uptimeMillis();
                if (wait > 0) {
                    Thread.sleep(wait);
                }
                if (!(Boolean) inject.invoke(manager, event(req, e, down, e.getInt("action")), WAIT_FOR_FINISH)) {
                    if (i > 0) {
                        // Nothing stays pressed: the window that had the touch loses it.
                        inject.invoke(manager, event(req, e, down, android.view.MotionEvent.ACTION_CANCEL), WAIT_FOR_FINISH);
                    }
                    return error("failed", "the guest refused motion event " + (i + 1) + " of " + events.length());
                }
            }
            JSONObject out = new JSONObject();
            out.put("ok", true);
            out.put("sent", events.length());
            return out;
        }

        static android.view.MotionEvent event(JSONObject req, JSONObject e, long down, int action) throws Exception {
            android.view.MotionEvent.PointerProperties pointer = new android.view.MotionEvent.PointerProperties();
            pointer.id = 0;
            pointer.toolType = req.getInt("tool");
            android.view.MotionEvent.PointerCoords at = new android.view.MotionEvent.PointerCoords();
            at.x = (float) e.getDouble("x");
            at.y = (float) e.getDouble("y");
            at.pressure = (float) e.getDouble("pressure");
            at.size = 1f;
            at.setAxisValue(android.view.MotionEvent.AXIS_TILT, (float) req.getDouble("tilt"));
            android.view.MotionEvent event = android.view.MotionEvent.obtain(down, SystemClock.uptimeMillis(), action, 1,
                    new android.view.MotionEvent.PointerProperties[] {pointer}, new android.view.MotionEvent.PointerCoords[] {at},
                    0, req.getInt("buttons"), 1f, 1f, 0, 0, req.getInt("source"), 0);
            int display = req.optInt("display", 0);
            if (display != 0) {
                android.view.InputEvent.class.getMethod("setDisplayId", int.class).invoke(event, display);
            }
            return event;
        }
    }

    // ---- capture (#4101) -------------------------------------------------------------------------

    /**
     * One display's picture, an app's private one included, which no display API shows shell:
     * Android 14's window manager captures any display by id, and before it SurfaceFlinger mirrors a
     * layer stack into a display of the caller's.
     */
    static final class Capture {
        /** How long the mirror gets to show its first frame. */
        static final long FRAME_WAIT_MS = 2_000;

        static JSONObject run(JSONObject req) throws Exception {
            android.graphics.Bitmap shot;
            try {
                shot = Build.VERSION.SDK_INT >= 34 ? byWindowManager(req.getInt("display"))
                        : byMirror(req.getInt("layer_stack"), req.getInt("width"), req.getInt("height"));
            } catch (Exception e) {
                return thrown("capture", e);
            }
            if (shot == null) {
                return error("failed", "the guest gave no picture of display " + req.getInt("display"));
            }
            // Where a display draws nothing its pixels are clear black; `screencap`'s are black.
            shot.setHasAlpha(false);
            ByteArrayOutputStream png = new ByteArrayOutputStream();
            shot.compress(android.graphics.Bitmap.CompressFormat.PNG, 100, png);
            JSONObject out = new JSONObject();
            out.put("ok", true);
            out.put("width", shot.getWidth());
            out.put("height", shot.getHeight());
            out.put("png", android.util.Base64.encodeToString(png.toByteArray(), android.util.Base64.NO_WRAP));
            return out;
        }

        static android.graphics.Bitmap byWindowManager(int display) throws Exception {
            Object wm = systemService("window", "android.view.IWindowManager$Stub");
            Method capture = method(wm, "captureDisplay", 3);
            if (capture == null) {
                throw new IllegalStateException("API " + Build.VERSION.SDK_INT + "'s window manager has no captureDisplay this agent knows");
            }
            Object listener = capture.getParameterTypes()[2].getDeclaringClass().getMethod("createSyncCaptureListener").invoke(null);
            invoke(capture, wm, display, null, listener);
            Object buffer = invoke(listener.getClass().getMethod("getBuffer"), listener);
            if (buffer == null) {
                return null;
            }
            android.graphics.Bitmap shown = (android.graphics.Bitmap) buffer.getClass().getMethod("asBitmap").invoke(buffer);
            return shown == null ? null : shown.copy(android.graphics.Bitmap.Config.ARGB_8888, false);
        }

        static android.graphics.Bitmap byMirror(int stack, int width, int height) throws Exception {
            Class<?> control = Class.forName("android.view.SurfaceControl");
            android.graphics.Rect all = new android.graphics.Rect(0, 0, width, height);
            try (android.media.ImageReader reader =
                    android.media.ImageReader.newInstance(width, height, android.graphics.PixelFormat.RGBA_8888, 2)) {
                IBinder mirror = (IBinder) control.getMethod("createDisplay", String.class, boolean.class).invoke(null, "simee", false);
                try {
                    control.getMethod("openTransaction").invoke(null);
                    try {
                        control.getMethod("setDisplaySurface", IBinder.class, android.view.Surface.class).invoke(null, mirror, reader.getSurface());
                        control.getMethod("setDisplayProjection", IBinder.class, int.class, android.graphics.Rect.class, android.graphics.Rect.class)
                                .invoke(null, mirror, 0, all, all);
                        control.getMethod("setDisplayLayerStack", IBinder.class, int.class).invoke(null, mirror, stack);
                    } finally {
                        control.getMethod("closeTransaction").invoke(null);
                    }
                    long until = SystemClock.uptimeMillis() + FRAME_WAIT_MS;
                    while (SystemClock.uptimeMillis() < until) {
                        try (android.media.Image image = reader.acquireLatestImage()) {
                            if (image != null) {
                                return copy(image, width, height);
                            }
                        }
                        Thread.sleep(5);
                    }
                    return null;
                } finally {
                    control.getMethod("destroyDisplay", IBinder.class).invoke(null, mirror);
                }
            }
        }

        static android.graphics.Bitmap copy(android.media.Image image, int width, int height) {
            android.media.Image.Plane plane = image.getPlanes()[0];
            android.graphics.Bitmap rows = android.graphics.Bitmap.createBitmap(
                    plane.getRowStride() / plane.getPixelStride(), height, android.graphics.Bitmap.Config.ARGB_8888);
            rows.copyPixelsFromBuffer(plane.getBuffer());
            return android.graphics.Bitmap.createBitmap(rows, 0, 0, width, height);
        }
    }
}
