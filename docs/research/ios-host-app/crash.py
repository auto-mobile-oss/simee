# Prints the termination reason and the faulting stack of a .ips crash report.
import json, sys
d = json.loads(open(sys.argv[1]).read().split('\n', 1)[1]); im = d['usedImages']
print(d.get('termination'), d.get('exception'), d.get('asi'))
for fr in d['threads'][d.get('faultingThread', 0)]['frames'][:int(sys.argv[2]) if len(sys.argv) > 2 else 25]:
    print(' ', im[fr['imageIndex']].get('name'), fr.get('symbol'), hex(fr.get('imageOffset', 0)))
