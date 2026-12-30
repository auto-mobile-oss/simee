package dev.simee.idlebench;

import android.app.Activity;
import android.os.Bundle;
import android.os.SystemClock;
import android.view.Choreographer;
import android.view.Gravity;
import android.view.View;
import android.widget.ArrayAdapter;
import android.widget.LinearLayout;
import android.widget.ListView;
import android.widget.TextView;

/**
 * A screen that is still until it is touched: a tap on the upper half moves its text for {@link #MOVES_MS},
 * a swipe on the lower half scrolls a list. The movement is drawn frame by frame here, so the device's
 * animation scale (0 on many test devices) doesn't end it at once.
 */
public class Main extends Activity {
    /** android-idle-criteria.py's MOVES_MS. */
    private static final long MOVES_MS = 800;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        TextView text = new TextView(this);
        text.setText("tap");
        text.setGravity(Gravity.CENTER);
        text.setOnClickListener(this::move);
        String[] rows = new String[500];
        for (int i = 0; i < rows.length; i++) {
            rows[i] = "row " + i;
        }
        ListView list = new ListView(this);
        list.setVerticalScrollBarEnabled(false);
        list.setAdapter(new ArrayAdapter<>(this, android.R.layout.simple_list_item_1, rows));
        LinearLayout halves = new LinearLayout(this);
        halves.setOrientation(LinearLayout.VERTICAL);
        halves.addView(text, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1));
        halves.addView(list, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1));
        setContentView(halves);
        // android-insets.py: a screen that never stops moving, started with `--ez spin true`.
        if (getIntent().getBooleanExtra("spin", false)) {
            spin(text);
        }
    }

    private void spin(View text) {
        Choreographer.getInstance().postFrameCallback(new Choreographer.FrameCallback() {
            @Override
            public void doFrame(long now) {
                text.setTranslationX(SystemClock.uptimeMillis() % MOVES_MS / 4f);
                Choreographer.getInstance().postFrameCallback(this);
            }
        });
    }

    private void move(View text) {
        long start = SystemClock.uptimeMillis();
        Choreographer.getInstance().postFrameCallback(new Choreographer.FrameCallback() {
            @Override
            public void doFrame(long now) {
                long at = SystemClock.uptimeMillis() - start;
                text.setTranslationX(at < MOVES_MS ? at / 4f : 0);
                if (at < MOVES_MS) {
                    Choreographer.getInstance().postFrameCallback(this);
                }
            }
        });
    }
}
