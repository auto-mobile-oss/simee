package dev.jasonpearson.automobile.junit

import dev.jasonpearson.automobile.validation.ErrorToolResult
import dev.jasonpearson.automobile.validation.ToolResultEntry
import java.util.UUID
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.put
import org.yaml.snakeyaml.LoaderOptions
import org.yaml.snakeyaml.Yaml
import org.yaml.snakeyaml.constructor.SafeConstructor
import org.yaml.snakeyaml.error.YAMLException

/**
 * Runs a plan through simee's `plan_run` (#2490): on the device the options or `ANDROID_SERIAL`
 * name, else on one a `session_open` gives for the plan's `platform` and `requires` and the
 * options' `apps`, closed when the plan ends. A failed step fails: there is no AI recovery. A run
 * whose server went away under it is started again, up to the options' `maxRetries`. An interrupt (a
 * test past its `timeout`) cancels the run and closes the session, and the thread stays interrupted.
 */
internal class SimeePlanBackend(
  private val api: SimeeApi = SimeeClient(),
  private val env: (String) -> String? = System::getenv,
  private val nowMs: () -> Long = { TimeUnit.NANOSECONDS.toMillis(System.nanoTime()) },
  private val sleep: (Long) -> Unit = Thread::sleep,
  private val heartbeatMs: Long = SimeeSessionHeartbeat.EVERY_MS,
) : PlanBackend {

  override fun execute(
    plan: PlanSource,
    parameters: Map<String, Any>,
    options: AutoMobilePlanExecutionOptions,
  ): AutoMobilePlanExecutionResult {
    val started = nowMs()
    val secrets = AutoMobilePlanExecutor.secretValues(plan.text, parameters, options)
    val outcome =
      try {
        run(plan, parameters, options)
      } catch (e: SimeeApiException) {
        Outcome.notRun(e.message)
      } catch (e: SimeeUnavailableException) {
        Outcome.notRun(e.message)
      } catch (e: SimeeTimeoutException) {
        Outcome.notRun(e.message)
      } catch (e: IllegalArgumentException) {
        Outcome.notRun(e.message)
      } catch (_: InterruptedException) {
        Thread.currentThread().interrupt()
        Outcome.notRun("the thread was interrupted while it waited for a device")
      }
    val error = SecretRedactor.redact(outcome.error, secrets)
    if (error.isNotEmpty()) System.err.println(error)
    return AutoMobilePlanExecutionResult(
      success = outcome.exitCode == 0,
      exitCode = outcome.exitCode,
      output = SecretRedactor.redact(outcome.record?.toString() ?: error, secrets),
      errorMessage = error,
      executionTimeMs = nowMs() - started,
      parametersUsed = parameters,
      toolResults = failedSteps(outcome.record, secrets),
    )
  }

  private fun run(
    plan: PlanSource,
    parameters: Map<String, Any>,
    options: AutoMobilePlanExecutionOptions,
  ): Outcome {
    val pinned = PlanDeviceSelection.resolveDeviceId(options.device, plan.text, env)
    if (pinned != null) {
      require(options.apps.isEmpty()) {
        "`apps` are installed on the device a session opens: don't name a device ($pinned) with them"
      }
      return runOn(Target(pinned, null), plan, parameters, options)
    }
    val timeoutMs = options.effectiveExecutePlanTimeoutMs()
    val session = open(requirements(plan.text, options.apps), timeoutMs)
    val id = session.text("session")
    // `owner` may be a name a client gave the session; the lease's is what its calls carry.
    val owner = (session["lease"] as? JsonObject)?.get("owner")?.string() ?: session.text("owner")
    try {
      return SimeeSessionHeartbeat(api, id, heartbeatMs).use {
        runOn(Target(session.text("device"), owner), plan, parameters, options)
      }
    } finally {
      uninterrupted { close(id) }
    }
  }

  /** Runs [block] with the thread's interrupt, which would end its calls, put aside until after it. */
  private fun uninterrupted(block: () -> Unit) {
    val interrupted = Thread.interrupted()
    try {
      block()
    } finally {
      if (interrupted) Thread.currentThread().interrupt()
    }
  }

  /** `session_open`, asked again while simee says the refusal is worth it, for [timeoutMs]. */
  private fun open(requirements: JsonObject, timeoutMs: Long): JsonObject {
    val deadline = nowMs() + timeoutMs
    while (true) {
      val left = (deadline - nowMs()).coerceAtLeast(MIN_OPEN_MS)
      val params = buildJsonObject {
        put("requirements", requirements)
        put("timeout_s", TimeUnit.MILLISECONDS.toSeconds(left).coerceIn(1, MAX_SESSION_S))
      }
      try {
        return api.call("session_open", params, left + CALL_MS) as JsonObject
      } catch (e: SimeeApiException) {
        val wait = retryAfterMs(e)
        if (wait == null || nowMs() + wait >= deadline) throw e
        println("AutoMobile: waiting for a device: ${e.message}")
        sleep(wait)
      }
    }
  }

  private fun close(session: String) {
    val why =
      try {
        val closed =
          api.call("session_close", buildJsonObject { put("session", session) }, CLOSE_MS)
        val left = (closed as? JsonObject)?.get("reset_error") ?: (closed as? JsonObject)?.get("reset_left")
        left?.toString()
      } catch (e: SimeeApiException) {
        e.message
      } catch (e: SimeeUnavailableException) {
        e.message
      } catch (e: SimeeTimeoutException) {
        e.message
      }
    // The plan's verdict stands: what is left on the device is the next session's to know.
    if (why != null) println("AutoMobile: session $session didn't leave its device clean: $why")
  }

  private fun runOn(
    target: Target,
    plan: PlanSource,
    parameters: Map<String, Any>,
    options: AutoMobilePlanExecutionOptions,
  ): Outcome {
    var attempt = 0
    while (true) {
      val last = attempt >= options.maxRetries
      val outcome = runOnce(target, plan, parameters, options, if (last) 0 else RESTART_MS)
      // A plan that failed has failed; one its server stopped under never got to an answer.
      val interrupted = outcome.record?.get("status") == JsonPrimitive("interrupted")
      if (last || !(interrupted || outcome.lost)) return outcome
      attempt++
      println("AutoMobile: the run was interrupted, retrying ($attempt of ${options.maxRetries})")
    }
  }

  private fun runOnce(
    target: Target,
    plan: PlanSource,
    parameters: Map<String, Any>,
    options: AutoMobilePlanExecutionOptions,
    restartMs: Long,
  ): Outcome {
    val run = "junit_${PROCESS}_${RUNS.incrementAndGet()}"
    val params = buildJsonObject {
      put("device", target.device)
      target.owner?.let { put("owner", it) }
      // A file can `include` its neighbours, from its real directory: simee refuses a link that
      // leaves it, as a build's staged resources do. A plan inside a jar goes as text.
      put("plan", plan.file?.canonicalPath ?: "${plan.text.trimEnd()}\n")
      put("params", JsonObject(parameters.mapValues { (_, value) -> primitive(value) }))
      put("run", run)
    }
    if (options.debugMode) println("AutoMobile: running plan as $run on ${target.device}")
    val timeoutMs = options.effectiveExecutePlanTimeoutMs()
    val deadline = nowMs() + timeoutMs
    val record =
      try {
        try {
          api.call("plan_run", params, timeoutMs) as? JsonObject
        } catch (e: SimeeUnavailableException) {
          if (!e.sent) throw e
          println("AutoMobile: lost the server during run $run: ${e.message}")
          afterLoss(run, deadline, restartMs) ?: return Outcome.lost(e.message)
        }
      } catch (e: SimeeTimeoutException) {
        cancel(run)
        return Outcome.notRun(
          "the plan didn't end within $timeoutMs ms (timeoutMs), and was canceled: run $run"
        )
      } catch (e: SimeeInterruptedException) {
        return stopped(run)
      } catch (_: InterruptedException) {
        Thread.currentThread().interrupt()
        return stopped(run)
      }
    val status = record?.get("status")?.string()
    if (status == "passed") return Outcome(0, "", record)
    // `skipped`: the device isn't what the plan `requires`, so the test didn't check anything.
    val why = record?.get("error")?.string() ?: "no error was given"
    return Outcome(1, "AutoMobile plan $status on ${target.device}: $why (run $run)", record)
  }

  /** Cancels [run] for a thread that was interrupted, as JUnit does to a test past its `timeout`. */
  private fun stopped(run: String): Outcome {
    uninterrupted { cancel(run) }
    return Outcome.notRun("the test was interrupted (its `timeout`?), and its plan canceled: run $run")
  }

  /**
   * How [run] ended, after the connection that waited for it broke: only the connection may be gone,
   * or the server, for which this waits [restartMs]. Null when no server answers, or the one that
   * does never heard of the run.
   */
  private fun afterLoss(run: String, deadline: Long, restartMs: Long): JsonObject? {
    val params = buildJsonObject { put("run", run) }
    val back = nowMs() + restartMs
    while (true) {
      val record =
        try {
          api.call("plan_status", params, CALL_MS) as? JsonObject
        } catch (_: SimeeApiException) {
          return null
        } catch (e: SimeeInterruptedException) {
          throw e
        } catch (_: SimeeUnavailableException) {
          if (nowMs() >= back) return null
          null
        }
      if (record != null) {
        if (record["status"] != JsonPrimitive("running")) return record
        if (nowMs() >= deadline) throw SimeeTimeoutException("run $run is still running")
      }
      sleep(POLL_MS)
    }
  }

  /** Stops [run] and waits for it to end, so its session isn't closed under it. */
  private fun cancel(run: String) {
    val params = buildJsonObject { put("run", run) }
    val deadline = nowMs() + STOP_MS
    try {
      api.call("plan_cancel", params, CALL_MS)
      while (nowMs() < deadline) {
        val status = (api.call("plan_status", params, CALL_MS) as? JsonObject)?.get("status")
        if (status != JsonPrimitive("running")) return
        sleep(POLL_MS)
      }
      println("AutoMobile: run $run was still stopping after $STOP_MS ms")
    } catch (e: SimeeApiException) {
      println("AutoMobile: could not cancel run $run: ${e.message}")
    } catch (e: SimeeUnavailableException) {
      println("AutoMobile: could not cancel run $run: ${e.message}")
    } catch (e: SimeeTimeoutException) {
      println("AutoMobile: could not cancel run $run: ${e.message}")
    } catch (_: InterruptedException) {
      Thread.currentThread().interrupt()
      println("AutoMobile: interrupted while run $run was stopping")
    }
  }

  /** The record's steps that failed; it keeps no tool's answer, so the others have no entry. */
  private fun failedSteps(record: JsonObject?, secrets: List<String>): List<ToolResultEntry> =
    (record?.get("steps") as? JsonArray).orEmpty().mapNotNull { step ->
      val fields = step as? JsonObject ?: return@mapNotNull null
      val error = fields["error"]?.string()?.takeIf { fields["status"]?.string() == "failed" }
      val index = (fields["index"] as? JsonPrimitive)?.intOrNull
      if (error == null || index == null) return@mapNotNull null
      ErrorToolResult(index, fields["tool"]?.string(), SecretRedactor.redact(error, secrets))
    }

  private class Target(val device: String, val owner: String?)

  private class Outcome(
    val exitCode: Int,
    val error: String,
    val record: JsonObject?,
    /** The server went away before the run ended, so nobody knows how it went. */
    val lost: Boolean = false,
  ) {
    companion object {
      fun lost(error: String?) = Outcome(-1, "Plan execution failed: $error", null, lost = true)

      fun notRun(error: String?) = Outcome(-1, "Plan execution failed: $error", null)
    }
  }

  internal companion object {
    /** The longest `timeout_s` of `session_open`. */
    private const val MAX_SESSION_S = 3600L
    private const val MIN_OPEN_MS = 1_000L
    private const val CALL_MS = 30_000L
    private const val CLOSE_MS = 180_000L
    private const val STOP_MS = 60_000L
    private const val POLL_MS = 500L
    /** How long a server that went away mid-run has to come back. */
    private const val RESTART_MS = 30_000L
    /** This JVM in its run ids: simee keeps every record, and a container's pids repeat. */
    private val PROCESS =
      "${ProcessHandle.current().pid()}_${UUID.randomUUID().toString().take(8)}"
    private val RUNS = AtomicInteger()
    private val RETRY_AFTER = Regex("""\(retryable, retry_after_ms (\d+)\)""")

    /**
     * How long simee says to wait before asking again, or null when asking again won't help: what the
     * error's detail says, else (a server that sent none) the end of its text.
     */
    fun retryAfterMs(error: SimeeApiException): Long? {
      if (error.retryable == false) return null
      return error.retryAfterMs
        ?: RETRY_AFTER.find(error.message.orEmpty())?.groupValues?.get(1)?.toLongOrNull()
    }

    /** `session_open`'s requirements for a plan: its `platform` (Android's when it has none) and `requires`. */
    fun requirements(planText: String, apps: List<String>): JsonObject {
      val root =
        try {
          Yaml(SafeConstructor(LoaderOptions())).load<Any?>(planText) as? Map<*, *>
        } catch (e: YAMLException) {
          throw IllegalArgumentException("the plan isn't YAML: ${e.message}", e)
        }
      val requires = (root?.get("requires") as? Map<*, *>).orEmpty()
      val fields = mutableMapOf<String, JsonElement>()
      fields["platform"] = json(root?.get("platform") ?: "android")
      for ((key, value) in requires) {
        // `requires` takes both spellings, `session_open` the second.
        val name =
          when (key) {
            "formFactor" -> "form_factor"
            "subPlatform" -> "sub_platform"
            else -> key.toString()
          }
        fields[name] = json(value)
      }
      if (apps.isNotEmpty()) fields["apps"] = json(apps)
      return JsonObject(fields)
    }

    private fun json(value: Any?): JsonElement =
      when (value) {
        null -> JsonNull
        is Map<*, *> -> JsonObject(value.entries.associate { it.key.toString() to json(it.value) })
        is List<*> -> JsonArray(value.map(::json))
        else -> primitive(value)
      }

    private fun primitive(value: Any): JsonPrimitive =
      when (value) {
        is Boolean -> JsonPrimitive(value)
        is Number -> JsonPrimitive(value)
        else -> JsonPrimitive(value.toString())
      }

    private fun JsonElement.string(): String? = (this as? JsonPrimitive)?.contentOrNull

    private fun JsonObject.text(key: String): String =
      get(key)?.string() ?: throw SimeeApiException("`session_open` answered no `$key`")
  }
}
