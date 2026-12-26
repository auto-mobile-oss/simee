package dev.simee.soak;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.ApplicationExitInfo;
import android.content.ComponentName;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.Bundle;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.Message;
import android.os.Messenger;
import android.os.Process;
import android.os.RemoteException;
import android.os.SystemClock;
import android.util.Log;
import android.view.WindowManager;
import android.widget.TextView;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.PrintStream;
import java.nio.file.Files;
import java.util.Arrays;
import java.util.List;
import org.json.JSONObject;

/**
 * Starts processes that start the graphics (Start), `wide` at a time, `count` in all, numbered from `first`. The file files/starts-<first>
 * gets a line of JSON for each, which scripts/ci/x86-starts-check.py reads: n, how (ok, odd, silent, died, or unbound if Android gave no process), kind, gap in microseconds,
 * threads (start.c's fields for each), took in milliseconds, note. At the end comes {"over": <number of the next one>}. One that is
 * silent or dies ends them, once the others have ended: Android remembers only its last 16 dead processes, and with them their tombstones.
 * With `on` it goes on. With `plant`, six go wrong on purpose.
 */
public class Starts extends Activity {
    /** Two for each of at most two at a time, in turn: Android may bind the next one to a process that is just ending. */
    private static final Class<?>[] PROCESSES = {Start.A.class, Start.B.class, Start.C.class, Start.D.class};
    /** Every fourth has one thread, to compare with. The others have two, in each order. */
    private static final String[] KINDS = {"vv", "ev", "ew", "v", "vv", "ev", "ew", "e", "ee", "ev", "ew", "w"};

    private final Handler handler = new Handler(Looper.getMainLooper());
    private PrintStream out;
    private int first, next, end, spread, limit, busy;
    private boolean plant, on, over;
    /** What the first good one was told, or an earlier one of the same boot. */
    private long egl, vulkan;
    /** Microseconds that eglInitialize takes in a process with one thread. */
    private int typical = 20_000;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        TextView text = new TextView(this);
        text.setText("simee starts");
        setContentView(text);
        Intent with = getIntent();
        first = next = with.getIntExtra("first", 1);
        plant = with.getBooleanExtra("plant", false);
        on = plant || with.getBooleanExtra("on", false);
        end = next + (plant ? 6 : with.getIntExtra("count", 1));
        spread = with.getIntExtra("spread", 2000);
        limit = with.getIntExtra("limit", 30) * 1000;
        egl = with.getLongExtra("egl", 0);
        vulkan = with.getLongExtra("vulkan", 0);
        try {
            out = new PrintStream(new FileOutputStream(new File(getFilesDir(), "starts-" + first)), true);
        } catch (IOException e) {
            throw new IllegalStateException(e);
        }
        for (int i = 0; i < Math.min(with.getIntExtra("wide", 1), 2); i++) new Slot(i).next();
    }

    private void write(String line) {
        out.println(line);
        Log.i("simee-start", line);
    }

    private class Slot implements ServiceConnection {
        private final int slot;
        private Class<?> process;
        private int number, gap, pid, plants;
        /** Whether it has its line, whether its process is known to be gone, whether that would be told, and whether the next one may come. */
        private boolean said, dead, linked, ended;
        private String kind;
        private boolean bound;
        private long began;

        Slot(int slot) {
            this.slot = slot;
            process = PROCESSES[slot];
        }

        void next() {
            if (over || next == end) {
                if (busy == 0 && out != null) {
                    write("{\"over\": " + next + ", \"vulkan\": " + vulkan + ", \"egl\": " + egl + "}");
                    out.close();
                    out = null;
                }
                return;
            }
            busy++;
            number = next++;
            // Planted, on the first of two threads: half a list, no swapchain, a surface that EGL refuses, a wrong string, a crash, no answer.
            plants = plant ? number - first + 1 : 0;
            kind = plant ? "vv" : KINDS[number % KINDS.length];
            int turn = number / KINDS.length;
            if (plant || kind.length() == 1) {
                gap = 0;
            } else if (kind.equals("ev") || kind.equals("ew")) {
                // eglInitialize comes to Vulkan somewhere within its time: the other thread begins at each point of it, in turn.
                gap = -(int) (turn % 21 * (long) typical / 20);
            } else {
                // Half of them at the same moment, the rest up to `spread` apart.
                gap = turn % 2 == 0 ? 0 : (turn / 2 % 21 - 10) * spread / 10;
            }
            process = process == PROCESSES[slot] ? PROCESSES[slot + 2] : PROCESSES[slot];
            said = dead = linked = ended = false;
            pid = 0;
            began = SystemClock.elapsedRealtime();
            int mine = number;
            handler.postDelayed(() -> silent(mine), limit);
            bound = bindService(new Intent(Starts.this, process), this, BIND_AUTO_CREATE | BIND_IMPORTANT);
            if (!bound) {
                say("unbound", "", "bindService refused");
                end();
            }
        }

        private void end() {
            if (ended) return;
            ended = true;
            busy--;
            next();
        }

        @Override
        public void onServiceConnected(ComponentName name, IBinder binder) {
            if (said || linked) return;
            Bundle with = new Bundle();
            with.putString("kind", kind);
            with.putLong("egl", egl);
            with.putLong("vulkan", vulkan);
            Message go = Message.obtain(null, number, plants, gap);
            go.replyTo = new Messenger(new Handler(Looper.getMainLooper(), this::came));
            go.setData(with);
            int mine = number;
            try {
                binder.linkToDeath(() -> handler.post(() -> died(mine)), 0);
                linked = true;
                new Messenger(binder).send(go);
            } catch (RemoteException e) {
                died(mine);
            }
        }

        @Override
        public void onServiceDisconnected(ComponentName name) {}

        private boolean came(Message m) {
            if (m.what != number || said) return true;
            Bundle data = m.getData();
            if (!data.containsKey("threads")) {
                // It begins.
                pid = m.arg1;
                return true;
            }
            boolean good = data.getString("note").isEmpty();
            StringBuilder threads = new StringBuilder();
            for (int who = 0; who < data.getInt("threads"); who++) {
                long[] fields = data.getLongArray("thread" + who);
                // The first good one is what the others are compared with. Which of them were right is for the checker: this may be the wrong one.
                if (vulkan == 0 && fields[Start.VULKAN_SUM] != 0) vulkan = fields[Start.VULKAN_SUM];
                if (egl == 0 && fields[Start.EGL_SUM] != 0) egl = fields[Start.EGL_SUM];
                good &= Start.good(fields, vulkan, egl);
                threads.append(who == 0 ? "" : ", ").append(Arrays.toString(fields));
            }
            long took = data.getInt("threads") == 1 && good ? data.getLong("egl") / 1000 : 0;
            if (took > 0) typical = (int) (typical * 7L / 8 + took / 8);
            say(good ? "ok" : "odd", threads.toString(), data.getString("note"));
            return true;
        }

        private void died(int which) {
            if (which != number || dead) return;
            dead = true;
            if (said) {
                // As it should.
                end();
                return;
            }
            // Android would start the service again.
            unbindService(this);
            bound = false;
            // Why it died is written down some seconds later.
            long until = SystemClock.elapsedRealtime() + limit;
            handler.postDelayed(new Runnable() {
                @Override
                public void run() {
                    List<ApplicationExitInfo> exits = getSystemService(ActivityManager.class).getHistoricalProcessExitReasons(null, pid, 1);
                    boolean known = pid != 0 && !exits.isEmpty();
                    if (!known && SystemClock.elapsedRealtime() < until) {
                        handler.postDelayed(this, 1000);
                        return;
                    }
                    ApplicationExitInfo exit = known ? exits.get(0) : null;
                    say("died", "", "pid=" + pid + (known ? " reason=" + exit.getReason() + " status=" + exit.getStatus() + " " + exit.getDescription() : ": Android doesn't say why"));
                    end();
                }
            }, 1000);
        }

        private void silent(int which) {
            if (which != number || said || dead) return;
            for (ActivityManager.RunningAppProcessInfo p : getSystemService(ActivityManager.class).getRunningAppProcesses()) {
                if (p.processName.endsWith(":" + process.getSimpleName().toLowerCase())) pid = p.pid;
            }
            StringBuilder threads = new StringBuilder();
            File[] tasks = new File("/proc/" + pid + "/task").listFiles();
            for (File task : tasks == null ? new File[0] : tasks) {
                try {
                    String stat = new String(Files.readAllBytes(new File(task, "stat").toPath()));
                    threads.append(stat, stat.indexOf('('), stat.lastIndexOf(')') + 3).append("; ");
                } catch (IOException e) {
                    // It ended.
                }
            }
            say(linked ? "silent" : "unbound", "", "pid=" + pid + " " + threads);
            // Nobody would tell of the end of one that never was bound.
            if (!linked) handler.postDelayed(this::end, 1000);
        }

        private void say(String how, String threads, String note) {
            said = true;
            if (("silent".equals(how) || "died".equals(how)) && !on) over = true;
            write("{\"n\": " + number + ", \"how\": \"" + how + "\", \"kind\": \"" + kind + "\", \"gap\": " + gap + ", \"pid\": " + pid + ", \"threads\": [" + threads
                    + "], \"took\": " + (SystemClock.elapsedRealtime() - began) + ", \"note\": " + JSONObject.quote(note) + "}");
            if (bound) unbindService(this);
            bound = false;
            if (pid > 0 && !dead) Process.killProcess(pid);
        }
    }
}
