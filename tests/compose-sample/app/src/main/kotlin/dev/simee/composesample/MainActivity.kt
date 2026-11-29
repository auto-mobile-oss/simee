package dev.simee.composesample

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp

// What each composable is expected to do when the counter is tapped once:
//   Screen            recomposes (it reads the count)
//   CounterLabel      recomposes (its Int parameter changed)
//   StaticLabel       skips      (same String)
//   StableLabel       skips      (a new StableData that equals the old one)
//   UnstableLabel     recomposes (a new Unstable instance: strong skipping compares it by identity)
//   TapButton         skips      (remembered lambdas, same text)
//   Pulse             recomposes on every frame while the animation is on, else not at all
//   RowItem           composes as rows scroll into view

/** Stable: a data class of vals of stable types. */
data class StableData(val id: Int, val title: String)

/** Unstable: a mutable property, and no `equals`. */
class Unstable(var value: Int)

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent { Screen() }
    }
}

/** Runs in the `:second` process. */
class SecondActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent { SecondScreen() }
    }
}

@Composable
fun Screen() {
    var count by remember { mutableIntStateOf(0) }
    var animate by remember { mutableStateOf(false) }
    Column(Modifier.fillMaxSize().background(Color.White).safeDrawingPadding()) {
        TapButton("count") { count++ }
        TapButton("animate") { animate = !animate }
        CounterLabel(count)
        StaticLabel("static")
        StableLabel(StableData(1, "stable"))
        UnstableLabel(Unstable(count))
        AnimationSlot(animate)
        Rows()
    }
}

@Composable
fun SecondScreen() {
    var count by remember { mutableIntStateOf(0) }
    Column(Modifier.fillMaxSize().background(Color.White).safeDrawingPadding()) {
        TapButton("count") { count++ }
        SecondLabel(count)
    }
}

@Composable
fun TapButton(text: String, onTap: () -> Unit) {
    Box(
        Modifier
            .fillMaxWidth()
            .height(56.dp)
            .background(Color(0xFFDDDDFF))
            .semantics { contentDescription = text }
            .clickable(onClick = onTap),
        contentAlignment = Alignment.Center,
    ) {
        BasicText(text)
    }
}

@Composable
fun CounterLabel(count: Int) {
    BasicText("count: $count", Modifier.height(32.dp))
}

@Composable
fun SecondLabel(count: Int) {
    BasicText("second: $count", Modifier.height(32.dp))
}

@Composable
fun StaticLabel(text: String) {
    BasicText(text, Modifier.height(32.dp))
}

@Composable
fun StableLabel(data: StableData) {
    BasicText(data.title, Modifier.height(32.dp))
}

@Composable
fun UnstableLabel(data: Unstable) {
    BasicText("unstable: ${data.value}", Modifier.height(32.dp))
}

@Composable
fun AnimationSlot(on: Boolean) {
    Box(Modifier.fillMaxWidth().height(32.dp)) {
        if (on) Pulse()
    }
}

@Composable
fun Pulse() {
    val transition = rememberInfiniteTransition(label = "pulse")
    // Read in composition on purpose, so Pulse recomposes on every frame of the animation.
    val width by transition.animateFloat(
        initialValue = 40f,
        targetValue = 300f,
        animationSpec = infiniteRepeatable(tween(1000, easing = LinearEasing), RepeatMode.Reverse),
        label = "width",
    )
    PulseBar(width)
}

@Composable
fun PulseBar(width: Float) {
    Box(Modifier.width(width.dp).height(32.dp).background(Color(0xFF3366CC)))
}

@Composable
fun Rows() {
    LazyColumn(Modifier.fillMaxSize()) {
        items(500) { index -> RowItem(index) }
    }
}

@Composable
fun RowItem(index: Int) {
    BasicText("row $index", Modifier.fillMaxWidth().height(48.dp))
}
