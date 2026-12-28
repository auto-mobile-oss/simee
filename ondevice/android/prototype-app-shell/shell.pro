# R8 shrinks the template's code (#5729). Names stay, so a stack trace from a stamped app reads as it is.
-dontobfuscate
# simee's host ART calls it by name (#5769); attach_entry_test.py fails when a template lacks it.
-keep class dev.jasonpearson.automobile.prototype.appshell.AppAttachStreams {
  public static void serve(java.lang.String, java.io.InputStream, java.io.OutputStream);
}
