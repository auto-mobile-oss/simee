package dev.simee.composesample

import android.os.Bundle
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.State
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp

// One change of the shared number, and what each composable does with it:
//   FanOut                     once  (it reads the number to provide it)
//   SharedReader        x 24   once each (they read the shared state)
//   LocalReader         x 6    once each (they read it through a CompositionLocal)
//   Parent, Child, Leaf 4,8,16 once each (the number is passed down as a parameter)
//   ParityReader        x 4    once each (they read what is derived from it, which flips each time)
//   TensReader          x 4    on every change (its Cell only when the tens change)
//   Bystander           x 10   never (it takes nothing that changes)

/** How often each composable's body ran, counted by the bodies themselves. */
object Bodies {
  private val counts = sortedMapOf<String, Int>()

  fun ran(name: String) {
    counts[name] = (counts[name] ?: 0) + 1
  }

  fun clear() = counts.clear()

  fun line() = counts.entries.joinToString(" ") { "${it.key}=${it.value}" }
}

private val LocalNumber = compositionLocalOf { 0 }

/**
 * Changes the shared number `changes` times, `interval` ms apart, `wait` ms after it starts, then
 * logs under `SIMEE_FANOUT` how often each composable's body ran. The first composition isn't
 * counted.
 */
class FanOutActivity : ComponentActivity() {
  private val number = mutableIntStateOf(0)

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    val changes = intent.getIntExtra("changes", 20)
    val interval = intent.getIntExtra("interval", 200).toLong()
    val wait = intent.getIntExtra("wait", 4000).toLong()
    setContent { FanOut(number) }
    val view = window.decorView
    view.postDelayed(
      {
        Bodies.clear()
        Log.i(TAG, "begin")
      },
      wait,
    )
    for (i in 1..changes) view.postDelayed({ number.intValue++ }, wait + i * interval)
    view.postDelayed(
      { Log.i(TAG, "end changes=$changes ${Bodies.line()}") },
      wait + (changes + 5) * interval,
    )
  }

  private companion object {
    const val TAG = "SIMEE_FANOUT"
  }
}

@Composable
fun FanOut(number: State<Int>) {
  Bodies.ran("FanOut")
  val parity = remember { derivedStateOf { number.value % 2 } }
  val tens = remember { derivedStateOf { number.value / 10 } }
  CompositionLocalProvider(LocalNumber provides number.value) {
    Column(Modifier.fillMaxSize().background(Color.White).safeDrawingPadding()) {
      repeat(4) { Row { repeat(6) { SharedReader(number) } } }
      Row { repeat(6) { LocalReader() } }
      repeat(4) { Parent(number.value) }
      Row { repeat(4) { ParityReader(parity) } }
      Row { repeat(4) { TensReader(tens) } }
      repeat(2) { Row { repeat(5) { Bystander("still") } } }
    }
  }
}

@Composable
fun SharedReader(number: State<Int>) {
  Bodies.ran("SharedReader")
  Cell("s${number.value}")
}

@Composable
fun LocalReader() {
  Bodies.ran("LocalReader")
  Cell("l${LocalNumber.current}")
}

@Composable
fun Parent(number: Int) {
  Bodies.ran("Parent")
  Row { repeat(2) { Child(number) } }
}

@Composable
fun Child(number: Int) {
  Bodies.ran("Child")
  repeat(2) { Leaf(number) }
}

@Composable
fun Leaf(number: Int) {
  Bodies.ran("Leaf")
  Cell("p$number")
}

@Composable
fun ParityReader(parity: State<Int>) {
  Bodies.ran("ParityReader")
  Cell(if (parity.value == 0) "even" else "odd")
}

@Composable
fun TensReader(tens: State<Int>) {
  Bodies.ran("TensReader")
  Cell("t${tens.value}")
}

@Composable
fun Bystander(text: String) {
  Bodies.ran("Bystander")
  Cell(text)
}

@Composable
fun Cell(text: String) {
  Bodies.ran("Cell")
  BasicText(text, Modifier.width(48.dp).height(24.dp))
}
