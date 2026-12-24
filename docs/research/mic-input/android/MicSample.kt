package dev.simee.research.mic

import android.app.Activity
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.os.Bundle
import android.util.Log
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.concurrent.thread

/**
 * Records the microphone with AudioRecord for `seconds` (default 2) at `rate` (default 16000) and
 * writes the samples to files/mic.pcm (mono s16le), logging "MicSample: done <frames>".
 */
class MicSample : Activity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        val rate = intent.getIntExtra("rate", 16_000)
        val seconds = intent.getIntExtra("seconds", 2)
        thread(name = "record") { record(rate, seconds) }
    }

    private fun record(rate: Int, seconds: Int) {
        val out = File(filesDir, "mic.pcm")
        out.delete()
        val mono = AudioFormat.CHANNEL_IN_MONO
        val s16 = AudioFormat.ENCODING_PCM_16BIT
        val size = maxOf(AudioRecord.getMinBufferSize(rate, mono, s16), rate / 5 * 2)
        val recorder = AudioRecord(MediaRecorder.AudioSource.MIC, rate, mono, s16, size)
        val samples = ShortArray(rate * seconds)
        recorder.startRecording()
        var at = 0
        while (at < samples.size) {
            val n = recorder.read(samples, at, minOf(rate / 50, samples.size - at))
            if (n <= 0) {
                Log.e("MicSample", "read: $n")
                break
            }
            at += n
        }
        recorder.stop()
        recorder.release()
        val bytes = ByteBuffer.allocate(at * 2).order(ByteOrder.LITTLE_ENDIAN)
        bytes.asShortBuffer().put(samples, 0, at)
        val part = File(filesDir, "mic.part")
        part.writeBytes(bytes.array())
        part.renameTo(out)
        Log.i("MicSample", "done $at")
        finish()
    }
}
