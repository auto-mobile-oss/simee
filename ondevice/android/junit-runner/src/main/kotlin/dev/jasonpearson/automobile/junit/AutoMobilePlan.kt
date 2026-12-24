package dev.jasonpearson.automobile.junit

/**
 * Programmatic interface for executing AutoMobile YAML plans from within test methods.
 *
 * This class allows for dynamic parameter substitution and execution of AutoMobile plans, enabling
 * more flexible test scenarios with AB tests, experiments, and environment-specific values.
 *
 * Example usage:
 * ```kotlin
 * @Test
 * fun `test with parameters`() {
 *   AutoMobilePlan("test-plans/onboarding.yaml") {
 *     "experiment" to "GROUP_A"
 *     "environment" to "QA"
 *   }.execute()
 * }
 * ```
 */
class AutoMobilePlan
internal constructor(
  private val planPath: String,
  private val backend: () -> PlanBackend,
  parameters: ParameterBuilder.() -> Unit = {},
) {
  constructor(
    planPath: String,
    parameters: ParameterBuilder.() -> Unit = {},
  ) : this(planPath, RunnerBackend::planBackend, parameters)

  internal constructor(
    planPath: String,
    collaborators: PlanExecutorCollaborators,
    parameters: ParameterBuilder.() -> Unit = {},
  ) : this(planPath, { DaemonPlanBackend(collaborators) }, parameters)

  private val parameterMap = mutableMapOf<String, Any>()

  init {
    val builder = ParameterBuilder()
    builder.parameters()
    parameterMap.putAll(builder.build())
  }

  /**
   * Execute the AutoMobile plan with the configured parameters.
   *
   * simee runs it (`plan_run` over `simee serve`), on the device the options or `ANDROID_SERIAL`
   * name, else on one a session opens and closes; [RunnerBackend] says how to use AutoMobile's
   * daemon instead.
   *
   * @param options Additional execution options
   * @return ExecutionResult containing the outcome of the plan execution
   */
  fun execute(
    options: AutoMobilePlanExecutionOptions = AutoMobilePlanExecutionOptions(),
  ): AutoMobilePlanExecutionResult {
    // A plan that isn't there is the test's mistake, whatever devices there are.
    val plan = PlanSource.find(planPath) ?: throw AssertionError("YAML plan not found: $planPath")
    return backend().execute(plan, parameterMap, options)
  }

  /** Builder class for constructing parameter maps using a DSL-like syntax. */
  class ParameterBuilder {
    private val parameters = mutableMapOf<String, Any>()

    /** Add a parameter using infix notation. Usage: "key" to "value" */
    infix fun String.to(value: Any) {
      parameters[this] = value
    }

    /** Add a parameter using bracket notation. Usage: this["key"] = "value" */
    operator fun set(key: String, value: Any) {
      parameters[key] = value
    }

    internal fun build(): Map<String, Any> = parameters.toMap()
  }
}
