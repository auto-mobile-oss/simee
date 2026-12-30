package dev.jasonpearson.automobile.demos

import android.graphics.RuntimeShader
import android.os.Build
import androidx.annotation.RequiresApi
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.blur
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.drawWithCache
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ShaderBrush
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTag
import androidx.compose.ui.unit.dp
import dev.chrisbanes.haze.HazeInput
import dev.chrisbanes.haze.HazeSourceSelection
import dev.chrisbanes.haze.blur.HazeBlurStyle
import dev.chrisbanes.haze.blur.HazeColorEffect
import dev.chrisbanes.haze.blur.hazeBlur
import dev.chrisbanes.haze.hazeSource
import dev.chrisbanes.haze.rememberHazeState
import dev.jasonpearson.automobile.design.system.components.AutoMobileTopAppBar
import dev.jasonpearson.automobile.sdk.TrackRecomposition

private val stripes =
  listOf(
    Color(0xFFE53935),
    Color(0xFFFDD835),
    Color(0xFF43A047),
    Color(0xFF1E88E5),
    Color(0xFF8E24AA),
    Color(0xFFFFFFFF),
  )

/** Three bands of color that turn with [step], which stands in for time so that a picture repeats. */
private const val BANDS =
  """
uniform float2 size;
uniform float moved;
half4 main(float2 at) {
  float2 p = at / size;
  float wave = 0.5 + 0.5 * sin(12.0 * p.x + 4.0 * p.y + moved);
  return half4(half(p.x), half(wave), half(1.0 - p.y), 1.0);
}
"""

/**
 * Effects that read pixels already drawn: Haze's glass over a striped background, Compose's own
 * blur, and an AGSL shader. Nothing moves by itself, so two devices can be compared picture by
 * picture; the buttons move the background by one step and turn the glass off.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun GlassEffectsScreen(onNavigateBack: () -> Unit) {
  TrackRecomposition(id = "screen.demo.effects.glass", composableName = "GlassEffectsScreen") {
    var step by rememberSaveable { mutableIntStateOf(0) }
    var glass by rememberSaveable { mutableStateOf(true) }
    Scaffold(
      topBar = {
        AutoMobileTopAppBar(
          title = { Text(text = "Glass Effects") },
          navigationIcon = {
            IconButton(
              onClick = onNavigateBack,
              modifier = Modifier.semantics { testTag = "glass_effects_back" },
            ) {
              Icon(
                imageVector = Icons.AutoMirrored.Filled.ArrowBack,
                contentDescription = "Back",
              )
            }
          },
        )
      },
    ) { paddingValues ->
      Column(
        modifier = Modifier.fillMaxSize().padding(paddingValues).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
      ) {
        GlassOverStripes(step = step, glass = glass)
        Stripes(
          step = step,
          modifier =
            Modifier.fillMaxWidth().height(96.dp).blur(12.dp).semantics {
              testTag = "glass_effects_blur"
            },
        )
        ShaderBands(step = step)
        Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
          Button(onClick = { step++ }) { Text(text = "Move") }
          Button(onClick = { glass = !glass }) {
            Text(text = if (glass) "Turn glass off" else "Turn glass on")
          }
        }
        Text(text = "Step $step", style = MaterialTheme.typography.bodyMedium)
      }
    }
  }
}

@Composable
private fun GlassOverStripes(step: Int, glass: Boolean) {
  val haze = rememberHazeState()
  val style = remember {
    HazeBlurStyle {
      blurRadius(20.dp)
      noiseFactor(0f)
      colorEffects(listOf(HazeColorEffect.tint(Color.White.copy(alpha = 0.3f))))
      fallbackColorEffect(HazeColorEffect.tint(Color.White.copy(alpha = 0.8f)))
    }
  }
  Box(
    modifier = Modifier.fillMaxWidth().height(240.dp),
    contentAlignment = Alignment.Center,
  ) {
    Stripes(step = step, modifier = Modifier.fillMaxSize().hazeSource(haze))
    val panel = Modifier.fillMaxWidth(0.7f).height(120.dp).clip(RoundedCornerShape(24.dp))
    Box(
      modifier =
        (if (glass) panel.hazeBlur(HazeInput.Sources(haze, HazeSourceSelection.All), style)
          else panel)
          .semantics { testTag = "glass_effects_panel" },
      contentAlignment = Alignment.Center,
    ) {
      Text(
        text = if (glass) "Frosted glass" else "No glass",
        color = Color.Black,
        style = MaterialTheme.typography.titleMedium,
      )
    }
  }
}

@Composable
private fun Stripes(step: Int, modifier: Modifier = Modifier) {
  Column(modifier = modifier.clipToBounds()) {
    repeat(STRIPES) { row ->
      Box(
        modifier =
          Modifier.offset(x = (row % 3 * 24).dp)
            .fillMaxWidth()
            .weight(1f)
            .background(stripes[(row + step) % stripes.size])
      )
    }
  }
}

private const val STRIPES = 8

@Composable
private fun ShaderBands(step: Int) {
  val place =
    Modifier.fillMaxWidth().height(96.dp).semantics { testTag = "glass_effects_shader" }
  if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
    Box(modifier = place.shaderBands(step))
  } else {
    Text(text = "Shaders need Android 13", modifier = place)
  }
}

@RequiresApi(Build.VERSION_CODES.TIRAMISU)
private fun Modifier.shaderBands(step: Int): Modifier = drawWithCache {
  val shader = RuntimeShader(BANDS)
  shader.setFloatUniform("size", size.width, size.height)
  shader.setFloatUniform("moved", step.toFloat())
  val brush = ShaderBrush(shader)
  onDrawBehind { drawRect(brush) }
}
