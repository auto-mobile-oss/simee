public class Hello {
  public static void main(String[] a) throws Exception {
    long t0 = System.nanoTime();
    java.util.Map<String,Integer> m = new java.util.HashMap<>();
    for (int i = 0; i < 100000; i++) m.merge("k" + (i % 100), 1, Integer::sum);
    System.out.println("hello from simee-built host ART " + System.getProperty("java.vm.version") + " " + m.size() + " " + (System.nanoTime()-t0)/1000000 + " ms");
    System.out.println(String.format(java.util.Locale.FRANCE, "%,.2f", 1234567.891));
  }
}
