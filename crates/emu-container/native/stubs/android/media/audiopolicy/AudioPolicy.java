package android.media.audiopolicy;

import android.content.Context;
import android.media.AudioTrack;
import android.os.Looper;

public class AudioPolicy {
    public abstract static class AudioPolicyStatusListener {
        public void onStatusChange() {}

        public void onMixStateUpdate(AudioMix mix) {}
    }

    public AudioTrack createAudioTrackSource(AudioMix mix) {
        throw new RuntimeException();
    }

    public static class Builder {
        public Builder(Context context) {}

        public Builder addMix(AudioMix mix) {
            throw new RuntimeException();
        }

        public Builder setLooper(Looper looper) {
            throw new RuntimeException();
        }

        public void setAudioPolicyStatusListener(AudioPolicyStatusListener listener) {}

        public AudioPolicy build() {
            throw new RuntimeException();
        }
    }
}
