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
//
// And `app_ops` and `notification_policy`'s native path (#2472): a system service's own shell
// command or dump, as `cmd <service>` and `dumpsys <service>` run them, with no shell:
//   {"v","op":"svc","call":"shell"|"dump","service":"appops"|"notification"|"package","args":[..]}
// calls the service's IBinder.shellCommand (`cmd appops get|set`, `cmd notification
// allow_listener|disallow_listener|allow_dnd|disallow_dnd`, `cmd package grant|revoke`: `appops` and
// `pm` are `cmd` themselves) or IBinder.dump (`dumpsys notification`, `dumpsys package`) with the
// arguments as given; only those pairs are served. Replies {"ok":true,"output":"<what it printed,
// out and err>","code":<the shell command's result|null for a dump>}; the host reads the output
// as it reads the stock command's. A failure is "<cmd|dumpsys> <service> <verb>: <exception>".
//
// Lines on stdout (the log the host polls): "simee-settings ready pid=<pid> api=<sdk> version=<v>",
// or "simee-settings error <code>: <why>" before exiting.

import android.content.ComponentName;
import android.content.Intent;
import android.net.LocalServerSocket;
import android.net.Uri;
import android.net.LocalSocket;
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
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.LinkedHashSet;
import java.util.Map;
import java.util.Set;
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

    /** `user` as an id: -2 is the user in the foreground (as `--user current`); -1 for a user that doesn't exist. */
    static int resolveUser(int user) throws Exception {
        if (user == -2) {
            return (Integer) Class.forName("android.app.ActivityManager").getMethod("getCurrentUser").invoke(null);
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

    /** What a refused call threw, as `am` and `pm` print it: `java.lang.SecurityException: why`. */
    static JSONObject thrown(String call, Exception e) {
        String msg = e.getMessage();
        return error("failed", call + ": " + e.getClass().getName() + (msg == null ? "" : ": " + msg));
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
                    user = (Integer) Class.forName("android.app.ActivityManager").getMethod("getCurrentUser").invoke(null);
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

        /** The service commands and dumps `app_ops` and `notification_policy` make, and no others. */
        static boolean served(String call, String service, String[] args) {
            if (call.equals("dump")) {
                return service.equals("notification") || service.equals("package");
            }
            if (!call.equals("shell") || args.length == 0) {
                return false;
            }
            switch (service) {
                case "appops": return args[0].equals("get") || args[0].equals("set");
                case "notification":
                    return args[0].equals("allow_listener") || args[0].equals("disallow_listener")
                            || args[0].equals("allow_dnd") || args[0].equals("disallow_dnd");
                case "package": return args[0].equals("grant") || args[0].equals("revoke");
                default: return false;
            }
        }

        static IBinder binder(String service) throws Exception {
            IBinder b = (IBinder) Class.forName("android.os.ServiceManager").getMethod("getService", String.class).invoke(null, service);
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
}
