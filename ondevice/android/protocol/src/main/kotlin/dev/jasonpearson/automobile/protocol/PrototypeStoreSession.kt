package dev.jasonpearson.automobile.protocol

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put

/**
 * The fake store around [PrototypePurchaseOutcome] (#4094): what the catalog says, when a
 * subscription ends, what is stored and what the host may change. The Swift twin is
 * `PrototypeStoreSession`; both replay `test/fixtures/prototype-store/`.
 */
object PrototypeStoreSession {
  const val CANCELLED = "cancelled"
  const val PLATFORM_ERROR = "platform_error"

  /**
   * What a purchase or an approved transaction reports as its `change`; the rest are the host's.
   */
  const val PURCHASED = "purchased"
  const val EXPIRE = "expire"
  private const val ACTIVE = "active"
  private const val SUBSCRIPTION = "subscription"
  private const val DAY_MS = 86_400_000L
  private val entitlementStatuses = setOf(ACTIVE, "gracePeriod", "billingRetry")
  private val resolutions = listOf("approved", "declined")

  /** A period has a fixed length, so that both platforms and every test end it at the same time. */
  private class Period(text: String) {
    private val unit = text.last()
    private val count = text.substring(1, text.length - 1).toLong()
    val ms =
      count *
        DAY_MS *
        when (unit) {
          'D' -> 1
          'W' -> 7
          'M' -> 30
          else -> 365
        }
    private val word =
      when (unit) {
        'D' -> "day"
        'W' -> "week"
        'M' -> "month"
        else -> "year"
      }
    val length = if (count == 1L) "1 $word" else "$count ${word}s"
    val every = if (count == 1L) "per $word" else "every $length"
  }

  /** One product of the root `commerce` block. */
  class Item internal constructor(block: JsonObject, val id: String) {
    val title: String = block.text("title").orEmpty()
    val kind: String = block.text("kind").orEmpty()
    private val period = block.text("period")?.let(::Period)
    private val trial = block.text("trialPeriod")?.let(::Period)

    /** How long a renewal holds; null for what does not end by itself. */
    internal val periodMs: Long? = period?.ms?.takeIf { kind == SUBSCRIPTION }

    /** How long a purchase holds: the trial comes before the first paid period. */
    internal val termMs: Long? = periodMs?.let { it + (trial?.ms ?: 0) }

    /** The price in the block's own digits and currency code. */
    val terms: String = run {
      val price = block["price"] as? JsonObject
      val amount = "${price?.text("amount").orEmpty()} ${price?.text("currency").orEmpty()}"
      val paid = listOfNotNull(amount, period?.every).joinToString(" ")
      if (trial == null) paid else "${trial.length} free, then $paid"
    }
  }

  /** The root `commerce` block of a validated spec. */
  class Catalog(block: JsonObject) {
    val items: List<Item> =
      (block["products"] as? JsonArray).orEmpty().mapNotNull {
        val product = it as? JsonObject ?: return@mapNotNull null
        Item(product, product.text("id") ?: return@mapNotNull null)
      }
    internal val products = items.map { PrototypePurchaseOutcome.Product(it.id, it.kind) }

    fun item(id: String): Item? = items.firstOrNull { it.id == id }
  }

  /** [endsAtMs] has the active subscriptions that end by themselves. */
  data class Session(
    val state: PrototypePurchaseOutcome.State = PrototypePurchaseOutcome.State(),
    val endsAtMs: Map<String, Long> = emptyMap(),
  ) {
    /** The text the secure store keeps. */
    fun stored(): String {
      val held =
        state.entitlements.mapValues { (id, status) ->
          buildJsonObject {
            put("status", status)
            endsAtMs[id]?.let { put("endsAtMs", it) }
          }
        }
      return buildJsonObject {
        put("entitlements", JsonObject(held))
        put("lastTransaction", lastTransaction(state))
      }
        .toString()
    }

    /** Every end comes [ms] closer: how the host's step of the prototype's clock reaches them. */
    fun sooner(ms: Long) = copy(endsAtMs = endsAtMs.mapValues { it.value - ms })
  }

  data class Failure(val code: String, val message: String)

  /** [failure] leaves the session as it was; [event] is what `entitlementsChanged` carries. */
  class Step(
    val session: Session,
    val result: JsonObject? = null,
    val failure: Failure? = null,
    val event: JsonObject? = null,
  )

  /** Why [productId] can't be bought at all, known before the sheet asks. */
  fun refusal(session: Session, catalog: Catalog, productId: String): Failure? =
    buy(session, catalog, productId, PrototypePurchaseOutcome.Outcome.Result(PURCHASED, "-"), 0)
      .failure

  /** What the sheet or the host answered: `{status, transactionId?}`, with [newId] for the id. */
  fun outcome(result: JsonElement?, newId: String): PrototypePurchaseOutcome.Outcome {
    val fields = result as? JsonObject
    val status = fields?.text("status")
    val id =
      if (fields?.containsKey("transactionId") == true) fields.text("transactionId") else newId
    return when {
      status == null || status !in PrototypePurchaseOutcome.statuses ->
        failed(
          PLATFORM_ERROR,
          "the purchase result's status must be purchased, deferred or pending",
        )
      id == null -> failed(PLATFORM_ERROR, "Invalid transaction id")
      else -> PrototypePurchaseOutcome.Outcome.Result(status, id)
    }
  }

  fun failed(code: String, message: String): PrototypePurchaseOutcome.Outcome =
    PrototypePurchaseOutcome.Outcome.Failure(PrototypePurchaseOutcome.Error(code, message))

  fun buy(
    session: Session,
    catalog: Catalog,
    productId: String,
    outcome: PrototypePurchaseOutcome.Outcome,
    nowMs: Long,
  ): Step {
    val step =
      PrototypePurchaseOutcome.purchase(catalog.products, session.state, productId, outcome)
    return settled(session, step, productId, PURCHASED, nowMs, catalog.item(productId)?.termMs)
  }

  /**
   * The host's `commerce.entitlementsChanged`: `{productId, change}` for a held product, or
   * `{transactionId, resolution}` for the open `deferred` or `pending` transaction.
   */
  fun simulate(session: Session, catalog: Catalog, data: JsonObject, nowMs: Long): Step {
    val productId = data.text("productId")
    val change = data.text("change")
    val transactionId = data.text("transactionId")
    val resolution = data.text("resolution")
    if (
      data.size == 2 &&
        productId != null &&
        change != null &&
        change in PrototypePurchaseOutcome.entitlementChanges
    ) {
      val step =
        PrototypePurchaseOutcome.entitlementChange(
          catalog.products,
          session.state,
          productId,
          change,
        )
      return settled(session, step, productId, change, nowMs, catalog.item(productId)?.periodMs)
    }
    if (
      data.size == 2 && transactionId != null && resolution != null && resolution in resolutions
    ) {
      val open = session.state.lastTransaction?.productId.orEmpty()
      val step =
        PrototypePurchaseOutcome.resolve(
          catalog.products,
          session.state,
          transactionId,
          resolution,
        )
      return settled(session, step, open, PURCHASED, nowMs, catalog.item(open)?.termMs)
    }
    return Step(session, failure = Failure("invalid_args", EVENT_SHAPE))
  }

  /** The contract's closed error codes have no `alreadyOwned`: it is a `platform_error` there. */
  private fun settled(
    session: Session,
    step: PrototypePurchaseOutcome.Step,
    productId: String,
    change: String,
    nowMs: Long,
    termMs: Long?,
  ): Step {
    step.error?.let {
      val code = if (it.code == CANCELLED) CANCELLED else PLATFORM_ERROR
      return Step(session, failure = Failure(code, it.message))
    }
    val ends = session.endsAtMs.toMutableMap()
    if (step.state.entitlements[productId] != ACTIVE) ends.remove(productId)
    else if (step.entitlementsChanged || change == "renew") {
      if (termMs == null) ends.remove(productId) else ends[productId] = nowMs + termMs
    }
    return Step(
      Session(step.state, ends),
      result =
        step.into?.let {
          buildJsonObject {
            put("status", it.status)
            put("transactionId", it.transactionId)
          }
        },
      event = if (step.entitlementsChanged) event(productId, change) else null,
    )
  }

  /** Ends every subscription whose time is up, with the event of each. */
  fun expire(session: Session, nowMs: Long): Pair<Session, List<JsonObject>> {
    val over = session.endsAtMs.filterValues { it <= nowMs }.keys.sorted()
    if (over.isEmpty()) return session to emptyList()
    return Session(
      session.state.copy(entitlements = session.state.entitlements - over.toSet()),
      session.endsAtMs - over.toSet(),
    ) to over.map { event(it, EXPIRE) }
  }

  private fun event(productId: String, change: String) = buildJsonObject {
    put("productId", productId)
    put("change", change)
  }

  /** `/platform/commerce`. */
  fun platformState(session: Session): JsonObject = buildJsonObject {
    put("entitlements", entitlements(session))
    put("lastTransaction", lastTransaction(session.state))
  }

  /** What `commerce.restore` answers: the entitlements held, under the state's own name. */
  fun restored(session: Session): JsonObject = buildJsonObject {
    put("entitlements", entitlements(session))
  }

  private fun entitlements(session: Session) =
    JsonObject(session.state.entitlements.mapValues { JsonPrimitive(it.value) })

  private fun lastTransaction(state: PrototypePurchaseOutcome.State): JsonElement =
    state.lastTransaction?.let {
      buildJsonObject {
        put("transactionId", it.transactionId)
        put("productId", it.productId)
        put("status", it.status)
      }
    } ?: JsonNull

  /** The stored session; null when there is none or it can't be read. */
  fun parse(stored: String?): Session? {
    // The parser's exception quotes its input, so it stops here.
    val fields =
      stored?.let { runCatching { Json.parseToJsonElement(it).jsonObject }.getOrNull() }
        ?: return null
    val held = mutableMapOf<String, String>()
    val ends = mutableMapOf<String, Long>()
    for ((id, value) in fields["entitlements"] as? JsonObject ?: return null) {
      val entry = value as? JsonObject ?: return null
      held[id] = entry.text("status")?.takeIf { it in entitlementStatuses } ?: return null
      val end = entry["endsAtMs"] ?: continue
      ends[id] = (end as? JsonPrimitive)?.takeIf { !it.isString }?.longOrNull ?: return null
    }
    val last = fields["lastTransaction"]
    val transaction =
      if (last == null || last is JsonNull) null
      else {
        val entry = last as? JsonObject ?: return null
        PrototypePurchaseOutcome.Transaction(
          entry.text("transactionId") ?: return null,
          entry.text("productId") ?: return null,
          entry.text("status") ?: return null,
        )
      }
    return Session(PrototypePurchaseOutcome.State(held, transaction), ends)
  }

  /**
   * Drops, without an event, what a changed catalog no longer sells or no longer sells that way.
   */
  fun listed(session: Session, catalog: Catalog): Session {
    val held =
      session.state.entitlements.filter { (id, status) ->
        when (catalog.item(id)?.kind) {
          SUBSCRIPTION -> true
          "nonConsumable" -> status == ACTIVE
          else -> false
        }
      }
    return Session(
      PrototypePurchaseOutcome.State(
        held,
        session.state.lastTransaction?.takeIf { catalog.item(it.productId) != null },
      ),
      session.endsAtMs.filterKeys { held[it] == ACTIVE && catalog.item(it)?.kind == SUBSCRIPTION },
    )
  }

  val EVENT_SHAPE =
    "commerce.entitlementsChanged takes {productId, change: " +
      "${PrototypePurchaseOutcome.entitlementChanges.joinToString("|")}} or " +
      "{transactionId, resolution: ${resolutions.joinToString("|")}}"

  private fun JsonObject.text(key: String): String? =
    (get(key) as? JsonPrimitive)?.takeIf { it.isString }?.contentOrNull
}
