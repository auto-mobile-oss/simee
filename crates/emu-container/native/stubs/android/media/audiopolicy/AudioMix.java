package android.media.audiopolicy;

import android.media.AudioFormat;

public class AudioMix {
    public static final int ROUTE_FLAG_LOOP_BACK = 2;
    public static final int MIX_STATE_MIXING = 1;

    public int getMixState() {
        throw new RuntimeException();
    }

    public static class Builder {
        public Builder(AudioMixingRule rule) {}

        public Builder setFormat(AudioFormat format) {
            throw new RuntimeException();
        }

        public Builder setRouteFlags(int flags) {
            throw new RuntimeException();
        }

        public AudioMix build() {
            throw new RuntimeException();
        }
    }
}
