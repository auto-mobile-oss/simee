lscpu | grep 'Model name'
t() { echo "## $*"; target/release/x86-diff case "$*" || true; }
for p in "" 66 f2 f3 f2f3 f3f2; do for op in e0 e1 e2; do for f in 202 242; do for c in 1 2; do t "64 user code=${p}${op}10 rcx=$c flags=$f"; done; done; done; done
for p in f2 f3; do for op in e0 e1; do for f in 202 242; do t "32 user code=${p}${op}10 rcx=2 flags=$f"; t "16 user code=${p}${op}10 rcx=2 flags=$f"; done; done; done
t "64 user code=f34190 rax=1 r8=2"
t "64 user code=f3490f1ec0 rax=1 r8=2"
t "64 user code=67f3aa rcx=ff00000000 rdi=ff00004000 rsi=ff00004000"
t "64 user code=67f3aa rcx=ff00000002 rdi=ff00004000 rsi=ff00004000"
t "64 user code=67f3a4 rcx=ff00000002 rdi=ff00003000 rsi=ff00004000"
t "64 user code=67f3a4 rcx=ff00000002 rdi=ff00005fff rsi=ff00004000"
t "64 user code=67f3ac rcx=ff00000000 rdi=ff00004000 rsi=ff00004000"
t "64 user code=67f3ac rcx=ff00000001 rdi=ff00004000 rsi=ff00004000"
t "64 user code=67f3a6 rcx=ff00000002 rdi=ff00004000 rsi=ff00004000"
t "64 user code=67f3ae rcx=ff00000002 rdi=ff00004000 rsi=ff00004000"
t "64 user code=66c3 mem=4800:0011000000000000"
t "64 user code=66eb10"
t "64 user code=66e81000 mem=47f0:00000000000000000000000000000000"
t "64 user code=666303 rbx=4ffe"
t "64 user code=666303 rbx=6ffe"
t "64 user code=666303 rbx=6ffe"
t "64 user at=2ffe code=0fff"
t "64 user at=2ffe code=0fb9"
t "64 user at=2ffd code=660fff"
t "64 user code=0fff03 rbx=7000"
