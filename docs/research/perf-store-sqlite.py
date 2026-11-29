#!/usr/bin/env python3
"""The SQLite side of docs/research/perf-store.md: the perf_bench example's day of samples (the same
generator) inserted into a WITHOUT ROWID table, with its size and the Python driver's insert time.

    python3 -I docs/research/perf-store-sqlite.py [rounds]    # writes bench-<n>.db in the current directory
"""
import sqlite3, os, time, math, sys
M=(1<<64)-1
class R:
    def __init__(s,x): s.x=x
    def next(s):
        x=s.x; x^=(x<<13)&M; x^=x>>7; x^=(x<<17)&M; s.x=x
        return (x%1000000)/1000000.0
def rnd(v): return float(math.floor(v+0.5)) if v>=0 else -float(math.floor(-v+0.5))
def sample(r,i,fp):
    busy=(i//30)%10==0
    fps=rnd(45+15*r.next()) if busy else 60.0
    lng=math.floor(3*r.next()) if busy else 0.0
    cpu=rnd((80 if busy else 12)*(0.8+0.4*r.next())*10)/10
    fp[0]+=rnd((r.next()-0.5)*8)*16384
    en=rnd((2.5 if busy else 0.6)*(0.9+0.2*r.next())*100)/100
    return [fps,lng,cpu,fp[0],en]
res=[]
for rnd_i in range(int(sys.argv[1]) if len(sys.argv)>1 else 3):
    p=f"bench-{rnd_i}.db"
    for f in (p,p+"-wal"):
        if os.path.exists(f): os.remove(f)
    db=sqlite3.connect(p); db.execute("pragma journal_mode=wal"); db.execute("pragma synchronous=normal")
    db.execute("create table s(metric integer, t integer, v real, primary key(metric,t)) without rowid")
    r=R(0x9E3779B97F4A7C15); fp=[800e6]; t0=1764000000000-1764000000000%(7*86400000)
    st=time.perf_counter(); n=0
    for i in range(86401):
        vals=sample(r,i,fp)
        db.executemany("insert into s values(?,?,?)",[(m,t0+i*1000,v) for m,v in enumerate(vals)])
        if i%10==0: db.commit()
        n+=5
    db.commit(); db.execute("pragma wal_checkpoint(truncate)"); el=time.perf_counter()-st
    db.close()
    res.append((el/n*1e9, os.path.getsize(p)))
res.sort()
print("sqlite raw day: %d bytes; insert %.0f ns/sample (python driver, commit every 10 s)"%(res[len(res)//2][1],res[len(res)//2][0]))
print(sqlite3.sqlite_version)
