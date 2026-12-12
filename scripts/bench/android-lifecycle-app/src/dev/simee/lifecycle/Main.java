package dev.simee.lifecycle;

import android.app.Activity;
import android.os.Bundle;
import android.widget.TextView;

/** The smallest activity that has a launcher entry and a `simeebench://` VIEW filter. */
public class Main extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        TextView text = new TextView(this);
        text.setText("lifecycle");
        setContentView(text);
    }
}
