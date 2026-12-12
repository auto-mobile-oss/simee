package dev.simee.audioevents;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.media.AudioAttributes;
import android.media.AudioDeviceCallback;
import android.media.AudioDeviceInfo;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.widget.TextView;

/**
 * Observes what `audio_event` changes (#2953): audio focus changes (the listener of a media
 * AUDIOFOCUS_GAIN request made on start), output devices added and removed
 * (AudioDeviceCallback) and the headset plug broadcast. Each is one logcat line under the tag
 * SimeeAudio, also shown on screen.
 */
public class MainActivity extends Activity {
    static final String TAG = "SimeeAudio";
    TextView view;
    final StringBuilder lines = new StringBuilder();

    void log(String line) {
        Log.i(TAG, line);
        lines.append(line).append('\n');
        if (view != null) {
            view.setText(lines);
        }
    }

    static String focus(int change) {
        switch (change) {
            case AudioManager.AUDIOFOCUS_GAIN: return "gain";
            case AudioManager.AUDIOFOCUS_LOSS: return "loss";
            case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT: return "loss_transient";
            case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK: return "loss_transient_can_duck";
            default: return "change " + change;
        }
    }

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        view = new TextView(this);
        setContentView(view);
        AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
        Handler main = new Handler(Looper.getMainLooper());
        AudioFocusRequest request = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(new AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                        .build())
                .setOnAudioFocusChangeListener(change -> log("focus " + focus(change)), main)
                .build();
        int granted = am.requestAudioFocus(request);
        log("focus request " + (granted == AudioManager.AUDIOFOCUS_REQUEST_GRANTED ? "granted" : "result " + granted));
        am.registerAudioDeviceCallback(new AudioDeviceCallback() {
            @Override
            public void onAudioDevicesAdded(AudioDeviceInfo[] devices) {
                for (AudioDeviceInfo d : devices) {
                    log("device added type=" + d.getType() + " sink=" + d.isSink() + " name=" + d.getProductName());
                }
            }

            @Override
            public void onAudioDevicesRemoved(AudioDeviceInfo[] devices) {
                for (AudioDeviceInfo d : devices) {
                    log("device removed type=" + d.getType() + " sink=" + d.isSink() + " name=" + d.getProductName());
                }
            }
        }, main);
        registerReceiver(new BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent i) {
                log("headset_plug state=" + i.getIntExtra("state", -1) + " microphone=" + i.getIntExtra("microphone", -1)
                        + " name=" + i.getStringExtra("name"));
            }
        }, new IntentFilter(AudioManager.ACTION_HEADSET_PLUG));
        registerReceiver(new BroadcastReceiver() {
            @Override
            public void onReceive(Context c, Intent i) {
                log("becoming_noisy");
            }
        }, new IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY));
    }
}
