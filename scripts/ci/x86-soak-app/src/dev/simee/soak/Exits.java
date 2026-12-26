package dev.simee.soak;

import android.app.ApplicationExitInfo;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.List;

/**
 * Run by adb's shell, not as an app: `CLASSPATH=<apk> app_process / dev.simee.soak.Exits <directory> <package>...`. It saves the whole
 * tombstone of each native crash that Android remembers of the packages, and the stacks of each ANR. An image without root shows them
 * nowhere else in full: the dropbox cuts them, and what goes is the memory map.
 */
public final class Exits {
    public static void main(String[] args) throws Exception {
        File to = new File(args[0]);
        to.mkdirs();
        Object service = Class.forName("android.app.ActivityManager").getMethod("getService").invoke(null);
        java.lang.reflect.Method exits = service.getClass().getMethod("getHistoricalProcessExitReasons", String.class, int.class, int.class, int.class);
        for (int i = 1; i < args.length; i++) {
            try {
                Object slice = exits.invoke(service, args[i], 0, 0, 0);
                for (Object one : (List<?>) slice.getClass().getMethod("getList").invoke(slice)) save((ApplicationExitInfo) one, to);
            } catch (Throwable e) {
                System.out.println("no exits of " + args[i] + ": " + (e.getCause() == null ? e : e.getCause()));
            }
        }
        System.exit(0);
    }

    private static void save(ApplicationExitInfo exit, File to) {
        boolean crash = exit.getReason() == ApplicationExitInfo.REASON_CRASH_NATIVE;
        if (!crash && exit.getReason() != ApplicationExitInfo.REASON_ANR) return;
        String name = exit.getTimestamp() + "-" + exit.getProcessName().replace(':', '_') + "-" + exit.getPid() + (crash ? ".tombstone.pb" : ".anr.gz");
        File file = new File(to, name);
        if (file.exists()) return;
        try (InputStream in = exit.getTraceInputStream()) {
            if (in == null) {
                System.out.println(name + ": Android has no trace of it");
                return;
            }
            try (OutputStream out = new FileOutputStream(file)) {
                byte[] some = new byte[65536];
                for (int n; (n = in.read(some)) > 0; ) out.write(some, 0, n);
            }
            System.out.println(name + ": " + file.length() + " bytes");
        } catch (Throwable e) {
            System.out.println(name + ": " + e);
        }
    }
}
