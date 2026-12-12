// The test app scripts/bench/android-prefs.py measures `prefs_*` against (#179). Debuggable, no
// libraries: SharedPreferences `bench`, and a DataStore stand-in (files/datastore/bench.preferences_pb
// written the way DataStore does, a temp file renamed over the store, with the PreferenceMap protobuf
// encoded by hand: the real Jetpack DataStore is a Maven download, and the file format is what
// `prefs_*` reads). Every line goes to the log with tag PREFBENCH and the guest wall time in ms:
//   LOADED <store> <seq>          at start, the value of key `bench_seq` the store holds (-1: none)
//   WROTE <store> <n> <ms>        a tick written: key `tick` = n (the extras below)
// Start it with `am start -n dev.simee.prefsbench/.Main [--es mode tick --es store sp|ds
// --ei count N --ei gap MS]`; without a mode it only logs LOADED.
package dev.simee.prefsbench;

import android.app.Activity;
import android.content.Intent;
import android.content.SharedPreferences;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.LinkedHashMap;
import java.util.Map;

public class Main extends Activity {
    static final String TAG = "PREFBENCH";
    final Handler handler = new Handler(Looper.getMainLooper());
    File ds;

    static void note(String s) {
        Log.i(TAG, s);
    }

    @Override
    protected void onCreate(Bundle b) {
        super.onCreate(b);
        ds = new File(getFilesDir(), "datastore/bench.preferences_pb");
        ds.getParentFile().mkdirs();
        note("LOADED sp " + getSharedPreferences("bench", MODE_PRIVATE).getLong("bench_seq", -1) + " " + System.currentTimeMillis());
        Object seq = readStore().get("bench_seq");
        note("LOADED ds " + (seq == null ? -1 : seq) + " " + System.currentTimeMillis());
        run(getIntent());
    }

    @Override
    protected void onNewIntent(Intent i) {
        super.onNewIntent(i);
        run(i);
    }

    void run(Intent i) {
        final String mode = i.getStringExtra("mode");
        if (!"tick".equals(mode)) return;
        final String store = i.getStringExtra("store");
        final int count = i.getIntExtra("count", 20);
        final long gap = i.getIntExtra("gap", 1300);
        final int[] n = {0};
        handler.post(new Runnable() {
            public void run() {
                n[0]++;
                long now = System.currentTimeMillis();
                if ("ds".equals(store)) {
                    Map<String, Object> m = readStore();
                    m.put("tick", (long) n[0]);
                    writeStore(m);
                } else {
                    getSharedPreferences("bench", MODE_PRIVATE).edit().putLong("tick", n[0]).apply();
                }
                note("WROTE " + store + " " + n[0] + " " + now);
                if (n[0] < count) handler.postDelayed(this, gap);
            }
        });
    }

    // PreferenceMap: field 1 repeated entries {1: key, 2: Preferences.Value}; Value: 4 = long, 5 = string.
    Map<String, Object> readStore() {
        Map<String, Object> out = new LinkedHashMap<>();
        if (!ds.exists()) return out;
        try (FileInputStream in = new FileInputStream(ds)) {
            byte[] d = new byte[(int) ds.length()];
            int got = 0;
            while (got < d.length) {
                int r = in.read(d, got, d.length - got);
                if (r < 0) break;
                got += r;
            }
            int[] p = {0};
            while (p[0] < d.length) {
                p[0]++; // tag 0x0a
                int end = (int) varint(d, p);
                end += p[0];
                String key = null;
                Object val = null;
                while (p[0] < end) {
                    int tag = d[p[0]++];
                    int len = (int) varint(d, p);
                    if (tag == 0x0a) {
                        key = new String(d, p[0], len, StandardCharsets.UTF_8);
                        p[0] += len;
                    } else {
                        int vend = p[0] + len;
                        int vt = d[p[0]++];
                        if (vt == 0x20) val = varint(d, p);
                        else if (vt == 0x2a) {
                            int sl = (int) varint(d, p);
                            val = new String(d, p[0], sl, StandardCharsets.UTF_8);
                            p[0] += sl;
                        }
                        p[0] = vend;
                    }
                }
                if (key != null && val != null) out.put(key, val);
            }
        } catch (Exception e) {
            note("READFAIL " + e);
        }
        return out;
    }

    static long varint(byte[] d, int[] p) {
        long v = 0;
        for (int s = 0; ; s += 7) {
            byte c = d[p[0]++];
            v |= (long) (c & 0x7f) << s;
            if ((c & 0x80) == 0) return v;
        }
    }

    static void putVarint(ByteArrayOutputStream o, long v) {
        while ((v & ~0x7fL) != 0) {
            o.write((int) ((v & 0x7f) | 0x80));
            v >>>= 7;
        }
        o.write((int) v);
    }

    void writeStore(Map<String, Object> m) {
        try {
            ByteArrayOutputStream all = new ByteArrayOutputStream();
            for (Map.Entry<String, Object> e : m.entrySet()) {
                byte[] k = e.getKey().getBytes(StandardCharsets.UTF_8);
                ByteArrayOutputStream v = new ByteArrayOutputStream();
                if (e.getValue() instanceof Long) {
                    v.write(0x20);
                    putVarint(v, (Long) e.getValue());
                } else {
                    byte[] s = ((String) e.getValue()).getBytes(StandardCharsets.UTF_8);
                    v.write(0x2a);
                    putVarint(v, s.length);
                    v.write(s);
                }
                ByteArrayOutputStream ent = new ByteArrayOutputStream();
                ent.write(0x0a);
                putVarint(ent, k.length);
                ent.write(k);
                ent.write(0x12);
                putVarint(ent, v.size());
                ent.write(v.toByteArray());
                all.write(0x0a);
                putVarint(all, ent.size());
                all.write(ent.toByteArray());
            }
            File tmp = new File(ds.getPath() + ".tmp");
            try (FileOutputStream out = new FileOutputStream(tmp)) {
                out.write(all.toByteArray());
                out.getFD().sync();
            }
            if (!tmp.renameTo(ds)) note("RENAMEFAIL");
        } catch (Exception e) {
            note("WRITEFAIL " + e);
        }
    }
}
