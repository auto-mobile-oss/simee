package dev.jasonpearson.automobile.junit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse

/** AutoMobile's Koog recovery agent is not imported (#2490): recovery is off and fails at once. */
class AutoMobileAgentRecoveryOffTest {
  private val context =
    FailedStepContext(
      failedStepIndex = 1,
      failedTool = "tapOn",
      error = "element not found",
      succeededSteps = emptyList(),
      planContent = "steps: []",
      deviceId = null,
    )

  @Test
  fun `the default agent reports recovery disabled`() {
    assertFalse(AutoMobileAgent().recoveryConfigProvider.isRecoveryEnabled())
  }

  @Test
  fun `attemptAiRecovery fails without calling a model`() {
    val outcome =
      AutoMobileAgent()
        .attemptAiRecovery(context, emptyList(), PlanExecutorTimings(), DaemonHeartbeat)
    assertFalse(outcome.success)
    assertEquals(0L, outcome.recoveryTimeMs)
  }
}
