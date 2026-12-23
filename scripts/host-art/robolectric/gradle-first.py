"""gradle-first.py RESULTS: when Gradle's test classes started and ended, from the reports: the sum of test time."""
import glob, sys, xml.etree.ElementTree as E

s = sorted((x.get("timestamp"), float(x.get("time"))) for x in (E.parse(f).getroot() for f in glob.glob(sys.argv[1] + "/*.xml")))
print(f"  Gradle report: first class started {s[0][0]}, last {s[-1][0]}, {sum(t for _, t in s):.2f} s inside tests")
