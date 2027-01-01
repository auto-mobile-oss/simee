package android.media.audiopolicy;

import android.media.AudioAttributes;

public class AudioMixingRule {
    public static final int RULE_MATCH_ATTRIBUTE_CAPTURE_PRESET = 2;

    public static class Builder {
        public Builder() {}

        public Builder addRule(AudioAttributes attributes, int rule) {
            throw new RuntimeException();
        }

        public AudioMixingRule build() {
            throw new RuntimeException();
        }
    }
}
