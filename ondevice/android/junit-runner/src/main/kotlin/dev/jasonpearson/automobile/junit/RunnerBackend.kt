package dev.jasonpearson.automobile.junit

import java.io.Closeable
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** Runs a plan that was found and answers how it went. */
internal fun interface PlanBackend {
  fun execute(
    plan: PlanSource,
    parameters: Map<String, Any>,
    options: AutoMobilePlanExecutionOptions,
  ): AutoMobilePlanExecutionResult
}

/**
 * What runs the plans: simee's server, or with `-Dautomobile.runner.backend=daemon` AutoMobile's
 * daemon (#2490).
 */
internal object RunnerBackend {
  const val PROPERTY = "automobile.runner.backend"

  fun usesDaemon(): Boolean =
    when (val value = SystemPropertyCache.get(PROPERTY, "simee")) {
      "simee" -> false
      "daemon" -> true
      else -> throw IllegalArgumentException("$PROPERTY is `simee` or `daemon`, not `$value`")
    }

  fun planBackend(): PlanBackend =
    if (usesDaemon()) DaemonPlanBackend(PlanExecutorCollaborators()) else SimeePlanBackend()

  /** What [AutoMobileRunner] asks about devices, and heartbeats, on the backend in use. */
  fun collaborators(): PlanExecutorCollaborators =
    if (usesDaemon()) PlanExecutorCollaborators()
    else
      PlanExecutorCollaborators(
        deviceChecker = SimeeDeviceChecker({ SimeeClient() }),
        heartbeat = NoHeartbeat,
      )

  /** simee keeps no JUnit timing history, and the daemon isn't started to ask for one. */
  fun timings(): TestTimingSource = if (usesDaemon()) TestTimingCache else NoTimings
}

/** AutoMobile's daemon, over its MCP client. */
internal class DaemonPlanBackend(private val collaborators: PlanExecutorCollaborators) :
  PlanBackend {
  override fun execute(
    plan: PlanSource,
    parameters: Map<String, Any>,
    options: AutoMobilePlanExecutionOptions,
  ): AutoMobilePlanExecutionResult {
    collaborators.deviceChecker.checkDeviceAvailability()
    return PlanExecutors.default(collaborators).execute(plan, parameters, options)
  }
}

/** simee's sessions are leases with a time limit: nothing beats for them. */
private object NoHeartbeat : DaemonHeartbeatController {
  override fun startBackground(intervalMs: Long): Closeable = Closeable {}

  override fun registerSession(sessionId: String) = Unit

  override fun unregisterSession(sessionId: String) = Unit
}

private object NoTimings : TestTimingSource {
  override fun hasTimings(): Boolean = false

  override fun getTiming(
    testClass: String,
    testMethod: String,
    legacySimpleName: String?,
  ): TestTimingEntry? = null
}

/**
 * The devices simee can give: the booted Android ones, and never none while the server answers, since
 * `session_open` boots or creates one. A server that doesn't answer is a failure, not a skip.
 */
internal class SimeeDeviceChecker(private val api: () -> SimeeApi) : DeviceChecker {
  private val probe: Result<Int> by lazy {
    runCatching {
      val params = JsonObject(mapOf("platform" to JsonPrimitive("android")))
      val devices = api().call("devices", params, PROBE_TIMEOUT_MS) as? JsonArray
      val booted = devices.orEmpty().count {
        (it as? JsonObject)?.get("state") == JsonPrimitive("Booted")
      }
      booted.coerceAtLeast(1)
    }
  }

  override fun checkDeviceAvailability() {
    probe.getOrThrow()
  }

  override fun areDevicesAvailable(): Boolean = probe.isSuccess

  override fun getDeviceCount(): Int = probe.getOrDefault(0)

  override fun getLastError(): String? = probe.exceptionOrNull()?.message

  override fun checkFailed(): Boolean = probe.isFailure

  private companion object {
    private const val PROBE_TIMEOUT_MS = 30_000L
  }
}
