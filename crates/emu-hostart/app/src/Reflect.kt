// Reflection for the framework's private and package-private members.
package simee.host

import java.lang.reflect.Method

fun Any.get(field: String): Any? = field(javaClass, field).get(this)

fun Any.set(field: String, value: Any?) = field(javaClass, field).set(this, value)

fun field(c: Class<*>, name: String): java.lang.reflect.Field =
  // Not by a look through `declaredFields`, which makes one of these for each field of the class, every time.
  generateSequence<Class<*>>(c) { it.superclass }.firstNotNullOf { runCatching { it.getDeclaredField(name) }.getOrNull() }.apply { isAccessible = true }

fun method(c: Class<*>, name: String, args: Int): Method =
  generateSequence<Class<*>>(c) { it.superclass }
    .firstNotNullOf { k -> k.declaredMethods.firstOrNull { it.name == name && it.parameterCount == args } }
    .apply { isAccessible = true }

/** Calls, and throws what the callee threw. */
fun Method.on(receiver: Any?, vararg args: Any?): Any? =
  try {
    invoke(receiver, *args)
  } catch (e: java.lang.reflect.InvocationTargetException) {
    throw e.targetException
  }

val unsafe = field(sun.misc.Unsafe::class.java, "theUnsafe").get(null) as sun.misc.Unsafe

/** One whose constructor didn't run: every field is 0 or null. */
inline fun <reified T> bare(): T = unsafe.allocateInstance(T::class.java) as T
