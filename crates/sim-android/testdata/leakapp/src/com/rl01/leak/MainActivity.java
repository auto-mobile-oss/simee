package com.rl01.leak;

import android.app.Activity;
import android.os.Bundle;
import android.widget.Button;

public class MainActivity extends Activity {
    static { System.loadLibrary("leak"); }
    static native void leakA(int n, int size);
    static native void leakB(int n, int size);

    @Override protected void onCreate(Bundle b) {
        super.onCreate(b);
        Button btn = new Button(this);
        btn.setText("leak");
        btn.setOnClickListener(v -> { leakA(50, 4096); leakB(30, 8192); });
        setContentView(btn);
        // Leak on start so a test needs no tap: 50 x 4 KiB from site A, 30 x 8 KiB from site B.
        leakA(50, 4096);
        leakB(30, 8192);
    }
}
