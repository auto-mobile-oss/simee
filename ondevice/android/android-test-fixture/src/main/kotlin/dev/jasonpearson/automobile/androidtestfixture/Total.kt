package dev.jasonpearson.automobile.androidtestfixture

/** What the suite's tests are about. */
object Total {
  fun of(vararg cents: Int): Int = cents.sum()
}
