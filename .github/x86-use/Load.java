// A load for ART by app_process: 12 passes of the same work, each timed, so that the first ones show the interpreter and the JIT and the
// last ones compiled code. Prints "java: <what>, <pass><TAB>ms".
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;

public final class Load {
    static long sink;

    static void maps() {
        HashMap<String, Integer> m = new HashMap<>();
        for (int i = 0; i < 20000; i++) m.merge("k" + (i * 7919 % 5003), i, Integer::sum);
        for (int v : m.values()) sink += v;
    }

    static void sorts() {
        ArrayList<String> l = new ArrayList<>();
        long s = 1;
        for (int i = 0; i < 8000; i++) {
            s = s * 6364136223846793005L + 1;
            l.add(Long.toString(s, 36));
        }
        Collections.sort(l);
        sink += l.get(0).hashCode();
    }

    static void numbers() {
        double x = 1;
        int[] a = new int[4096];
        for (int i = 0; i < 400000; i++) {
            a[i & 4095] += i ^ (i >> 3);
            x = x * 1.0000001 + a[(i * 31) & 4095] * 1e-9;
        }
        sink += (long) x;
    }

    static final class Node {
        Node left, right;
    }

    static Node tree(int depth) {
        Node n = new Node();
        if (depth > 0) {
            n.left = tree(depth - 1);
            n.right = tree(depth - 1);
        }
        return n;
    }

    static void garbage() {
        for (int i = 0; i < 6; i++) sink += tree(13).left == null ? 1 : 0;
    }

    public static void main(String[] args) {
        String[] names = {"hash maps and strings", "sorting strings", "arithmetic on arrays", "allocating trees"};
        // The number of one of them and how often: each pass alone.
        if (args.length == 2) {
            for (int pass = 0; pass < Integer.parseInt(args[1]); pass++) {
                long t = System.nanoTime();
                switch (args[0]) {
                    case "0": maps(); break;
                    case "1": sorts(); break;
                    case "2": numbers(); break;
                    default: garbage();
                }
                System.out.println("pass " + pass + "\t" + (System.nanoTime() - t) / 1e6);
            }
            return;
        }
        double[][] ms = new double[names.length][12];
        for (int pass = 0; pass < 12; pass++) {
            for (int w = 0; w < names.length; w++) {
                long t = System.nanoTime();
                switch (w) {
                    case 0: maps(); break;
                    case 1: sorts(); break;
                    case 2: numbers(); break;
                    default: garbage();
                }
                ms[w][pass] = (System.nanoTime() - t) / 1e6;
            }
        }
        for (int w = 0; w < names.length; w++) {
            double[] late = java.util.Arrays.copyOfRange(ms[w], 7, 12);
            java.util.Arrays.sort(late);
            System.out.println("java: " + names[w] + ", first pass\t" + ms[w][0]);
            System.out.println("java: " + names[w] + ", later passes\t" + late[2]);
        }
    }
}
