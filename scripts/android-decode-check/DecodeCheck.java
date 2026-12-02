// Plays an H.264 file on an Android device with no app installed: run by app_process from
// scripts/android-decode-check.sh. It decodes with MediaCodec (the image's own decoder, what
// any player uses) into a SurfaceControl layer of its own above everything at the display's
// top-left corner, at the clip's size, and loops the clip for the given seconds, so what the
// image shows for decoded video can be captured from the host while it plays.
//
// Only SDK API 29 calls: SurfaceControl.Builder, SurfaceControl.Transaction, Surface(SurfaceControl).
//
// Usage: CLASSPATH=decode-check.dex app_process /system/bin DecodeCheck <file.mp4> <seconds>

import android.media.MediaCodec;
import android.media.MediaExtractor;
import android.media.MediaFormat;
import android.view.Surface;
import android.view.SurfaceControl;

public final class DecodeCheck {
    public static void main(String[] args) throws Exception {
        String path = args[0];
        long seconds = args.length > 1 ? Long.parseLong(args[1]) : 10;
        MediaExtractor ex = new MediaExtractor();
        ex.setDataSource(path);
        int track = -1;
        MediaFormat format = null;
        for (int i = 0; i < ex.getTrackCount(); i++) {
            MediaFormat f = ex.getTrackFormat(i);
            String mime = f.getString(MediaFormat.KEY_MIME);
            if (mime != null && mime.startsWith("video/")) {
                track = i;
                format = f;
                break;
            }
        }
        if (format == null) {
            System.out.println("decode-check: no video track in " + path);
            System.exit(2);
        }
        ex.selectTrack(track);
        int w = format.getInteger(MediaFormat.KEY_WIDTH);
        int h = format.getInteger(MediaFormat.KEY_HEIGHT);
        SurfaceControl sc = new SurfaceControl.Builder().setName("simee-decode-check").setBufferSize(w, h).build();
        new SurfaceControl.Transaction().setLayer(sc, Integer.MAX_VALUE).setVisibility(sc, true).apply();
        Surface surface = new Surface(sc);
        MediaCodec codec = MediaCodec.createDecoderByType(format.getString(MediaFormat.KEY_MIME));
        codec.configure(format, surface, null, 0);
        codec.start();
        System.out.println("decode-check: decoder " + codec.getName() + " " + w + "x" + h);
        MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
        long end = System.nanoTime() + seconds * 1_000_000_000L;
        long rendered = 0;
        long start = -1;
        long base = 0;
        long lastPts = 0;
        boolean inputDone = false;
        while (System.nanoTime() < end) {
            if (!inputDone) {
                int in = codec.dequeueInputBuffer(10_000);
                if (in >= 0) {
                    int n = ex.readSampleData(codec.getInputBuffer(in), 0);
                    if (n < 0) {
                        // Loop: start over, with timestamps continuing from the last frame.
                        base = lastPts + 33_333;
                        ex.seekTo(0, MediaExtractor.SEEK_TO_CLOSEST_SYNC);
                        n = ex.readSampleData(codec.getInputBuffer(in), 0);
                    }
                    if (n < 0) {
                        codec.queueInputBuffer(in, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                        inputDone = true;
                    } else {
                        lastPts = base + ex.getSampleTime();
                        codec.queueInputBuffer(in, 0, n, lastPts, 0);
                        ex.advance();
                    }
                }
            }
            int out = codec.dequeueOutputBuffer(info, 10_000);
            if (out >= 0) {
                // Paced to the clip's timestamps, so frames reach the display at its rate.
                long now = System.nanoTime() / 1000;
                if (start < 0) {
                    start = now - info.presentationTimeUs;
                }
                long wait = start + info.presentationTimeUs - now;
                if (wait > 0) {
                    Thread.sleep(wait / 1000, (int) (wait % 1000) * 1000);
                }
                codec.releaseOutputBuffer(out, true);
                rendered++;
                if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) {
                    break;
                }
            }
        }
        System.out.println("decode-check: rendered " + rendered + " frames");
        codec.stop();
        codec.release();
        new SurfaceControl.Transaction().setVisibility(sc, false).apply();
        sc.release();
        System.exit(0);
    }
}
