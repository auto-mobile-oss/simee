package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.MediaRecorder
import android.os.Build
import java.io.File

/** Records mono AAC in an MPEG-4 file with [MediaRecorder]. */
class AndroidPrototypeMicrophone(private val context: Context) : PrototypeMicrophone {
  override fun granted(): Boolean =
    context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) ==
      PackageManager.PERMISSION_GRANTED

  override fun record(file: File, onFailed: () -> Unit): PrototypeMicrophoneRecording {
    val recorder =
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) MediaRecorder(context)
      else @Suppress("DEPRECATION") MediaRecorder()
    try {
      recorder.setAudioSource(MediaRecorder.AudioSource.MIC)
      recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4)
      recorder.setAudioEncoder(MediaRecorder.AudioEncoder.AAC)
      recorder.setAudioChannels(1)
      recorder.setAudioSamplingRate(SAMPLE_RATE)
      recorder.setAudioEncodingBitRate(BIT_RATE)
      recorder.setOutputFile(file.path)
      recorder.setOnErrorListener { _, _, _ -> onFailed() }
      recorder.prepare()
      recorder.start()
    } catch (@Suppress("TooGenericExceptionCaught") error: Exception) {
      recorder.release()
      throw error
    }
    return Recording(recorder)
  }

  private class Recording(private val recorder: MediaRecorder) : PrototypeMicrophoneRecording {
    override fun peak(): Double = recorder.maxAmplitude / FULL_SCALE

    override fun finish() = recorder.stop()

    override fun release() = recorder.release()
  }

  private companion object {
    const val SAMPLE_RATE = 44_100
    /** Five minutes are under 4 MB, far from an item's 32 MiB. */
    const val BIT_RATE = 96_000
    const val FULL_SCALE = 32_767.0
  }
}
