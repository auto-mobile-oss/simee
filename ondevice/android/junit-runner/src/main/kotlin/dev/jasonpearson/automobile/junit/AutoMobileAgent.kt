package dev.jasonpearson.automobile.junit

import kotlinx.serialization.Serializable
import kotlinx.serialization.decodeFromString
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull

/**
 * The runner's tool client and the seam for AI-assisted recovery of a failed plan step.
 *
 * AutoMobile's recovery agent and plan generation ran on the Koog framework, which simee does not
 * port (#2490). The recovery hook stays so the plan executor's session, heartbeat and held-device
 * flow is unchanged, but recovery is always off: [recoveryConfigProvider] reports it disabled and
 * [attemptAiRecovery] fails without calling a model. The client types ([MCPClient] and its
 * decorators) are what the runner uses.
 */
open class AutoMobileAgent(
  internal val mcpClient: MCPClient = DefaultMCPClient(),
  internal val recoveryConfigProvider: RecoveryConfigProvider =
    StaticRecoveryConfigProvider(enabled = false),
) {

  companion object {
    /** Construct the daemon-backed client without opening a connection. */
    internal fun forDaemon(
      daemon: DaemonToolClient,
      connectivity: DaemonConnectivityChecker = DefaultDaemonConnectivityChecker(daemon),
    ): AutoMobileAgent = AutoMobileAgent(mcpClient = DefaultMCPClient(daemon, connectivity))
  }

  /** No recovery agent exists in this build: reports an unsuccessful recovery at once. */
  internal open fun attemptAiRecovery(
    context: FailedStepContext,
    secretValues: List<String>,
    timings: PlanExecutorTimings,
    heartbeat: DaemonHeartbeatController,
  ): RecoveryOutcome {
    System.err.println(
      "AI-assisted recovery is not available in this build (#2490); " +
        "step ${context.failedStepIndex + 1} (${context.failedTool}) is reported as a failure.",
    )
    return RecoveryOutcome(false, 0)
  }

  // MCP Client interface and implementation
  interface MCPClient {
    fun isConnected(): Boolean

    fun connect(serverUrl: String)

    fun disconnect()

    fun callTool(toolName: String, parameters: Map<String, Any>): String

    fun listAvailableTools(): List<MCPToolDefinition>
  }

  @Serializable data class MCPRequest(val method: String, val params: JsonObject)

  @Serializable
  data class MCPResponse(val result: JsonElement? = null, val error: JsonElement? = null)

  @Serializable
  data class MCPToolDefinition(
    val name: String,
    val description: String,
    val inputSchema: JsonElement,
  )

  @Serializable data class MCPListToolsResponse(val tools: List<MCPToolDefinition>)

  /**
   * Default [MCPClient]: routes every call through [DaemonSocketClientManager], the same daemon
   * socket transport `executePlan` uses (#10089). It previously ran its own HTTP client against
   * `/health` and `/mcp`, neither of which the daemon serves (it serves `/heartbeat` and
   * `/auto-mobile/streamable` only), so recovery could never make a single tool call.
   *
   * The `serverUrl` handed to [connect] is ignored: the daemon is located through the socket paths
   * the runner already resolved. An `isError: true` tool result is thrown, not returned, so neither
   * the model nor the post-recovery liveness gate can mistake a rejected call for a live device.
   */
  class DefaultMCPClient
  internal constructor(
    private val daemon: DaemonToolCaller,
    private val connectivity: DaemonConnectivityChecker,
  ) : MCPClient {
    constructor() : this(DaemonSocketClientManager)

    internal constructor(
      daemon: DaemonToolClient,
      connectivity: DaemonConnectivityChecker = DefaultDaemonConnectivityChecker(daemon),
    ) : this(DaemonToolCaller(daemon::callTool), connectivity)

    @Volatile private var connected = false
    private val mcpJson = Json { ignoreUnknownKeys = true }

    override fun isConnected(): Boolean = connected && connectivity.isDaemonAlive()

    override fun connect(serverUrl: String) {
      if (!connectivity.isDaemonAlive()) {
        throw IllegalStateException(
          "AutoMobile daemon is not reachable on its socket; AI recovery runs through the " +
            "same daemon as the plan (the configured MCP url $serverUrl is not used)",
        )
      }
      connected = true
      println("Connected to the AutoMobile daemon for AI recovery")
    }

    override fun disconnect() {
      connected = false
    }

    override fun callTool(toolName: String, parameters: Map<String, Any>): String {
      check(connected) { "MCP client not connected" }
      val response =
        try {
          val timeoutMs =
            when (toolName) {
              "observe",
              "launchApp" -> OBSERVE_LAUNCH_TIMEOUT_MS
              else -> TOOL_CALL_TIMEOUT_MS
            }
          daemon.call(toolName, buildJsonParameters(parameters), timeoutMs)
        } catch (e: Exception) {
          throw IllegalStateException("Failed to call MCP tool $toolName: ${e.message}", e)
        }
      if (!response.success) {
        throw IllegalStateException(
          "Failed to call MCP tool $toolName: ${response.error ?: "daemon returned failure"}",
        )
      }
      val result = response.result ?: return ""
      val resultText = result.toString()
      if (isToolErrorResult(resultText)) {
        throw IllegalStateException(
          "MCP tool $toolName returned an error: ${toolResultText(result)}",
        )
      }
      return resultText
    }

    /**
     * Tool discovery is not exposed over the daemon socket. The agent's tool surface is fixed and
     * pinned to `schemas/tool-definitions.json` by `RecoveryToolContractTest`.
     */
    override fun listAvailableTools(): List<MCPToolDefinition> =
      throw UnsupportedOperationException(
        "Tool discovery is not available over the daemon socket; the recovery tool surface is fixed",
      )

    /**
     * Parse a tools/list MCP response. A well-formed response with no `error` but a null/absent
     * `result` previously hit `result!!` and produced a misleading `... null` NPE; report an
     * actionable message instead (#3607).
     */
    internal fun parseListToolsResponse(mcpResponse: MCPResponse): List<MCPToolDefinition> {
      if (mcpResponse.error != null) {
        throw IllegalStateException("MCP server error: ${mcpResponse.error}")
      }
      val result =
        mcpResponse.result ?: throw IllegalStateException("MCP tools/list returned no result")
      return mcpJson.decodeFromString<MCPListToolsResponse>(result.toString()).tools
    }

    private fun buildJsonParameters(parameters: Map<String, Any>): JsonObject = buildJsonObject {
      parameters.forEach { (key, value) -> put(key, toJsonElement(value)) }
    }

    private companion object {
      const val TOOL_CALL_TIMEOUT_MS = 30_000L
      // keep in sync with the observe/openLink floor in src/daemon/mcpRequestTimeout.ts
      const val OBSERVE_LAUNCH_TIMEOUT_MS = 90_000L
    }
  }


  /** Seam over [DaemonSocketClientManager.callTool] so the client is testable without a daemon. */
  internal fun interface DaemonToolCaller {
    fun call(toolName: String, arguments: JsonObject, timeoutMs: Long): DaemonResponse
  }
}

/** Converts a tool parameter value, including nested maps and lists, to JSON. */
internal fun toJsonElement(value: Any?): JsonElement =
  when (value) {
    null -> JsonNull
    is JsonElement -> value
    is String -> JsonPrimitive(value)
    is Number -> JsonPrimitive(value)
    is Boolean -> JsonPrimitive(value)
    is Map<*, *> ->
      JsonObject(value.entries.associate { it.key.toString() to toJsonElement(it.value) })
    is Iterable<*> -> JsonArray(value.map(::toJsonElement))
    else -> JsonPrimitive(value.toString())
  }

/**
 * True when [resultText] is an MCP tool result carrying `isError: true`. A rejected call (for
 * example a strict-schema rejection) arrives as a normal-looking result string, so treating any
 * non-null string as success counted it as a live device (#10089). Non-JSON text is not an error
 * result.
 */
internal fun isToolErrorResult(resultText: String): Boolean {
  if (!resultText.contains("isError")) return false
  val parsed =
    try {
      Json.parseToJsonElement(resultText) as? JsonObject
    } catch (e: kotlinx.serialization.SerializationException) {
      // Not JSON (a plain-text tool result), so it carries no isError flag.
      println("Note: tool result is not JSON, treating it as a non-error: ${e.message}")
      null
    }
  return (parsed?.get("isError") as? JsonPrimitive)?.booleanOrNull == true
}

/** The text content of an MCP tool result, or its JSON when it has none. */
private fun toolResultText(result: JsonElement): String {
  val texts =
    ((result as? JsonObject)?.get("content") as? JsonArray)?.mapNotNull {
      ((it as? JsonObject)?.get("text") as? JsonPrimitive)?.contentOrNull
    }
  return texts?.takeIf { it.isNotEmpty() }?.joinToString("\n") ?: result.toString()
}
