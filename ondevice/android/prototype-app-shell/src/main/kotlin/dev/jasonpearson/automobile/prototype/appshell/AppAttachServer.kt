package dev.jasonpearson.automobile.prototype.appshell

import android.net.LocalServerSocket
import android.os.Build
import android.util.Log
import java.io.IOException
import java.util.Collections
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/** Android-only abstract-namespace listener; all protocol policy lives in [AppAttachAgent]. */
internal class AppAttachServer
private constructor(
  private val listener: LocalServerSocket,
  private val agent: AppAttachAgent,
  private val scope: CoroutineScope,
  private val io: CoroutineDispatcher,
) {
  private val connections = Collections.synchronizedSet(mutableSetOf<StreamConnection>())
  private var acceptJob: Job? = null
  @Volatile private var closed = false

  private fun start() {
    acceptJob =
      scope.launch(io) {
        try {
          while (!closed) {
            val socket = listener.accept()
            val connection = StreamConnection(socket.inputStream, socket.outputStream, socket, io)
            synchronized(connections) {
              if (closed) connection.close()
              else {
                connections.add(connection)
                scope.launch {
                  try {
                    agent.serve(connection)
                  } finally {
                    connections.remove(connection)
                  }
                }
              }
            }
          }
        } catch (error: CancellationException) {
          throw error
        } catch (_: IOException) {
          // A close while accept is blocked is the normal destroy path.
          Log.d(TAG, "Attach listener stopped")
        }
      }
  }

  fun close() {
    closed = true
    synchronized(connections) {
      connections.forEach { it.close() }
      connections.clear()
    }
    try {
      listener.close()
    } catch (_: IOException) {
      Log.d(TAG, "Attach listener already closed")
    }
    acceptJob?.cancel()
  }

  companion object {
    private const val TAG = "PrototypeAppAttach"

    fun start(
      packageName: String,
      agent: AppAttachAgent,
      scope: CoroutineScope,
      io: CoroutineDispatcher = Dispatchers.IO,
      policy: AttachDevicePolicy = AttachDevicePolicy(AndroidAttachDeviceEnvironment),
    ): AppAttachServer? {
      if (!agent.enabled || !policy.allowsListener()) return null
      return try {
        AppAttachServer(LocalServerSocket("automobile-app-$packageName"), agent, scope, io).also {
          it.start()
        }
      } catch (_: IOException) {
        Log.w(TAG, "Cannot open attach listener")
        null
      }
    }
  }
}

/** Build checks cover Android emulator variants; qemu is read without a hidden-API dependency. */
internal object AndroidAttachDeviceEnvironment : AttachDeviceEnvironment {
  override fun isEmulator(): Boolean {
    val qemu =
      try {
        java.io.File("/proc/cmdline").readText().split(' ').any {
          it == "androidboot.qemu=1" || it == "ro.kernel.qemu=1"
        }
      } catch (_: IOException) {
        Log.d("PrototypeAppAttach", "Emulator kernel identity unavailable")
        false
      }
    return qemu ||
      Build.FINGERPRINT.startsWith("generic") ||
      Build.FINGERPRINT.contains("emulator") ||
      Build.HARDWARE in setOf("goldfish", "ranchu", "vbox86")
  }
}
