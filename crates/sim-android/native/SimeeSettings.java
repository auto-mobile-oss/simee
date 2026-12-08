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
// Lines on stdout (the log the host polls): "simee-settings ready pid=<pid> api=<sdk> version=<v>",
// or "simee-settings error <code>: <why>" before exiting.

import android.net.LocalServerSocket;
import android.net.LocalSocket;
import android.os.Binder;
import android.os.Build;
import android.os.Bundle;
import android.os.IBinder;
import android.os.SystemClock;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;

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
}
