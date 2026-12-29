package dev.jasonpearson.automobile.prototype.appshell

import dev.jasonpearson.automobile.prototype.PrototypePlatformModule

/** The template's name in its `capabilities.json`. Each template has a file like this one. */
internal const val APP_SHELL_TEMPLATE = "base"

/** The modules this template has beside the shell's own: none. */
internal fun templateModules(): List<PrototypePlatformModule> = emptyList()
