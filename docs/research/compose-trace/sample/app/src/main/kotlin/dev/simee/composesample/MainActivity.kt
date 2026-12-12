package dev.simee.composesample

import android.os.Bundle
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.delay

/** Ground truth: how often each composable's body ran, counted in the app and printed to logcat. */
object Truth {
    val counter = AtomicInteger()
    val pulse = AtomicInteger()
    val row = AtomicInteger()
    fun line() = "counter=${counter.get()} pulse=${pulse.get()} row=${row.get()}"
}

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val mode = intent.getStringExtra("mode") ?: "idle"
        val ticks = intent.getIntExtra("ticks", 100)
        val interval = intent.getIntExtra("interval", 50)
        val wait = intent.getIntExtra("wait", 3000)
        setContent { MaterialTheme { Screen(mode, ticks, interval.toLong(), wait.toLong()) } }
    }
}

@Composable
fun Screen(mode: String, ticks: Int, interval: Long, wait: Long) {
    var count by remember { mutableIntStateOf(0) }
    LaunchedEffect(mode) {
        Log.i("SIMEE_GT", "start mode=$mode ${Truth.line()}")
        if (mode == "ticker") {
            delay(wait)
            Log.i("SIMEE_GT", "ticker-begin ${Truth.line()}")
            repeat(ticks) { delay(interval); count++ }
            delay(500)
            Log.i("SIMEE_GT", "ticker-end ${Truth.line()}")
        }
        if (mode == "bench") {
            // The cost of one trace section pair on the main thread: the fastest and the median
            // of 300 batches of 1000 pairs (the fastest batch is the one the host didn't preempt).
            delay(wait)
            val batches = LongArray(300) {
                val t0 = System.nanoTime()
                repeat(1000) { android.os.Trace.beginSection("simee:bench"); android.os.Trace.endSection() }
                System.nanoTime() - t0
            }
            batches.sort()
            Log.i("SIMEE_GT", "bench enabled=${android.os.Trace.isEnabled()} min_ns_per_pair=${batches[0] / 1000} median_ns_per_pair=${batches[150] / 1000}")
        }
        while (true) { delay(1000); Log.i("SIMEE_GT", "now ${Truth.line()}") }
    }
    Column(Modifier.fillMaxSize().padding(16.dp)) {
        Row {
            Button(onClick = { count++ }) { Text("Add") }
            CounterText(count)
        }
        if (mode == "anim") PulseBox()
        ItemList(Modifier.fillMaxWidth().weight(1f))
    }
}

@Composable
fun CounterText(count: Int) {
    SideEffect { Truth.counter.incrementAndGet() }
    Text("Count $count", Modifier.padding(16.dp))
}

@Composable
fun PulseBox() {
    val transition = rememberInfiniteTransition(label = "pulse")
    val v by transition.animateFloat(0f, 1f, infiniteRepeatable(tween(1000, easing = LinearEasing), RepeatMode.Reverse), label = "v")
    PulseLabel(v)
}

@Composable
fun PulseLabel(v: Float) {
    SideEffect { Truth.pulse.incrementAndGet() }
    Box(Modifier.size((40 + 80 * v).dp).background(Color(0xFF3366CC)))
    Text("pulse ${(v * 100).toInt()}")
}

@Composable
fun ItemList(modifier: Modifier) {
    val rows = remember { List(500) { "Row $it" } }
    LazyColumn(modifier) { items(rows) { RowItem(it) } }
}

@Composable
fun RowItem(text: String) {
    SideEffect { Truth.row.incrementAndGet() }
    Text(text, Modifier.fillMaxWidth().padding(12.dp))
}
