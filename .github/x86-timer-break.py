# Mistakes in the timer, one at a time: what the new test and the one before it say, by engine. Arguments: the worktree, the engines.
import subprocess,sys,re,os,concurrent.futures as f
R=sys.argv[1]; engines=sys.argv[2].split(','); T=R+'/crates/emu-lapic/src/timer.rs'; V=R+'/crates/emu-x86soft/src/vcpu.rs'
cases=[
 ('it rings once',T,'self.count = self.current(mode, now.ticks);\n                // Whole','self.count = 0;\n                // Whole'),
 ('its period is half as long',T,'            self.initial = initial;\n            self.count = initial;','            self.initial = initial / 2;\n            self.count = initial / 2;'),
 ('its period is a tenth shorter',T,'            self.initial = initial;\n            self.count = initial;','            self.initial = initial / 10 * 9;\n            self.count = initial / 10 * 9;'),
 ('its period is ten times as long',T,'            self.initial = initial;\n            self.count = initial;','            self.initial = initial * 10;\n            self.count = initial * 10;'),
 ('a halt waits for requests only',V,'let until = self.inner.source.moment(self.deadline);','let until = self.inner.source.moment(NEVER);'),
 ('a halt ends by itself',V,'let until = self.inner.source.moment(self.deadline);','self.regs.get_mut().activity = Activity::Running;\n        let until = Some(std::time::Instant::now());'),
]
def build():
    r=subprocess.run(['cargo','test','--locked','-p','simee-emu-x86soft','--test','guests','--test','guests_old','--no-run'],cwd=R,capture_output=True,text=True)
    bins=dict((os.path.basename(b).rsplit('-',1)[0],b if os.path.isabs(b) else R+'/'+b) for b in re.findall(r'\((\S*/guests\S*)\)',r.stderr))
    if len(bins)!=2: print(r.stderr[-3000:])
    return bins
def one(a):
    name,b,e=a
    try: r=subprocess.run([b,'--exact','a_periodic_timer_ends_every_halt'],env={**os.environ,'SIMEE_X86_ENGINE':e,'RUST_BACKTRACE':'0'},capture_output=True,text=True,timeout=200)
    except subprocess.TimeoutExpired: return name,e,'HANGS',''
    out=r.stdout+r.stderr
    m=re.search(r"panicked at [^\n]*\n(.*?)\nnote",out,re.S)
    return name,e,'passes' if '1 passed' in out else 'NOTICED',(m.group(1).replace('\n',' ')[:230] if m else '')
for name,p,a,b in [('nothing',T,'','')]+cases:
    s=open(p).read()
    if a:
        if s.count(a)!=1: print('MISTAKE',name,': pattern found',s.count(a),'times'); continue
        open(p,'w').write(s.replace(a,b))
    try:
        bins=build()
        if len(bins)!=2: print('MISTAKE',name,': DOES NOT BUILD'); continue
        with f.ThreadPoolExecutor(4) as x:
            for r in x.map(one,[(k,v,e) for k,v in sorted(bins.items()) for e in engines]): print('MISTAKE',name,'|',*r,flush=True)
    finally: open(p,'w').write(s)
