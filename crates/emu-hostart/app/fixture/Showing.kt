// A screen that decodes four videos of a red picture and a blue one, each twice: into buffers, whose colors it says, and
// onto its surface with callbacks, which leaves the blue one there.
package simee.fixture.broadcasts

import android.app.Activity
import android.media.MediaCodec
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Bundle
import android.util.Base64
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.ViewGroup
import android.widget.LinearLayout
import android.widget.TextView
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class Showing : Activity() {
  /** The format and its two pictures, 64 x 64. */
  private val clips =
    listOf(
      Triple("video/avc", "AAAAAWdCwArcQmwEQAAAAwBAAAADAQPEieAAAAABaM4PyAAAAWWIhDoRigACGPHAAED2OAAIeUnJyddddddddddddeA=",
        "AAAAAWdCwArcQmwEQAAAAwBAAAADAQPEieAAAAABaM4PyAAAAWWIggFaEYoAA6gxwABhyjgACJzJycnXXXXXXXXXXXXg"),
      Triple("video/x-vnd.on2.vp8", "0AMAnQEqQABAAABHCIWFiIWEiAICAnWqA/gD+gIHGkZGAXDHSEvEAP79bvP/45k3MMT/jm3/8WE8DijI//FRAA==",
        "kAMAnQEqQABAAABHCIWFiIWEiAICAnWqA/gCBuhBXDHSEwBVWAD+/00S//xYV/FhX8WFf/FhX/z8zu3F/OYA"),
      Triple("video/x-vnd.on2.vp9", "gkmDQgAD8AP2ADgkHBhKAAAwYAAAE7//+HMQAAj////3FNv////+rHWAAA==",
        "gkmDQgAD8AP2ADgkHBhKAAAwYAAAZz///v9O/////9R2H////V8dRMAA"),
      Triple("video/av01", "EgAKCwIAAAVVf/xq+YBAMhYQALoCCCBBAQAACACV0eJ+rE8EraRw",
        "EgAKCwIAAAVVf/xq+YBAMhYQBLoCCCBBAQAACACVz0t+g56nU2RA"),
    )

  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    val text = TextView(this).apply { text = "VIDEO: waits" }
    val video = SurfaceView(this)
    setContentView(
      LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(0, 300, 0, 0)
        addView(video, ViewGroup.LayoutParams(400, 400))
        addView(text)
      }
    )
    video.holder.addCallback(
      object : SurfaceHolder.Callback {
        override fun surfaceCreated(holder: SurfaceHolder) {
          Thread {
            val said = clips.joinToString("\n", "VIDEO:\n") { (type, red, blue) ->
              val pictures = listOf(red, blue).map { Base64.decode(it, Base64.DEFAULT) }
              val format = MediaFormat.createVideoFormat(type, 64, 64)
              // Android's own in software, which an emulator has beside its host's.
              val name =
                MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.firstOrNull { !it.isEncoder && it.name.startsWith("c2.android.") && type in it.supportedTypes }?.name
              if (name == null) "$type: no decoder" else "$type: " + runCatching { buffers(name, format, pictures) + "; " + surface(name, format, pictures, holder) }.getOrElse { "$it" }
            }
            runOnUiThread { text.text = said }
          }.start()
        }

        override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}

        override fun surfaceDestroyed(holder: SurfaceHolder) {}
      }
    )
  }

  private fun buffers(name: String, format: MediaFormat, pictures: List<ByteArray>): String {
    val codec = MediaCodec.createByCodecName(name)
    codec.configure(format, null, null, 0)
    codec.start()
    val said = ArrayList<String>()
    val info = MediaCodec.BufferInfo()
    var next = 0
    var end = false
    while (!end) {
      if (next <= pictures.size) {
        val i = codec.dequeueInputBuffer(10_000)
        if (i >= 0) {
          val bytes = pictures.getOrNull(next) ?: ByteArray(0)
          codec.getInputBuffer(i)!!.put(bytes)
          codec.queueInputBuffer(i, 0, bytes.size, next * 500_000L, if (next == pictures.size) MediaCodec.BUFFER_FLAG_END_OF_STREAM else 0)
          next++
        }
      }
      val o = codec.dequeueOutputBuffer(info, 10_000)
      if (o == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) said += codec.outputFormat.run { "${getInteger("width")}x${getInteger("height")}" }
      if (o < 0) continue
      end = info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0
      // The first of the planes is brightness, and a blue picture is the darker one.
      if (info.size > 0) said += "${if (codec.getOutputBuffer(o)!!.get(info.offset).toInt() and 255 > 60) "red" else "blue"} at ${info.presentationTimeUs / 1000}"
      codec.releaseOutputBuffer(o, false)
    }
    codec.flush()
    codec.stop()
    val after = runCatching { codec.dequeueInputBuffer(0) }.exceptionOrNull()?.javaClass?.simpleName
    codec.release()
    return said.joinToString() + ", stopped: $after"
  }

  private fun surface(name: String, format: MediaFormat, pictures: List<ByteArray>, holder: SurfaceHolder): String {
    val codec = MediaCodec.createByCodecName(name)
    val done = CountDownLatch(1)
    var next = 0
    var shown = 0
    var failed = ""
    codec.setCallback(
      object : MediaCodec.Callback() {
        override fun onInputBufferAvailable(c: MediaCodec, index: Int) {
          if (next > pictures.size) return
          val bytes = pictures.getOrNull(next) ?: ByteArray(0)
          c.getInputBuffer(index)!!.put(bytes)
          c.queueInputBuffer(index, 0, bytes.size, next * 500_000L, if (next == pictures.size) MediaCodec.BUFFER_FLAG_END_OF_STREAM else 0)
          next++
        }

        override fun onOutputBufferAvailable(c: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
          if (info.size > 0) shown++
          c.releaseOutputBuffer(index, info.size > 0)
          if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) done.countDown()
        }

        override fun onError(c: MediaCodec, e: MediaCodec.CodecException) {
          failed = ", $e"
          done.countDown()
        }

        override fun onOutputFormatChanged(c: MediaCodec, format: MediaFormat) {}
      }
    )
    codec.configure(format, holder.surface, null, 0)
    codec.start()
    done.await(10, TimeUnit.SECONDS)
    codec.release()
    return "shown $shown$failed"
  }
}
