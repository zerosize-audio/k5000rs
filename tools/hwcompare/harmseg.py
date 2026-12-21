# Find steady harmonic (single-f0-dominated) segments and print harmonic profile.
# harmseg.py file.wav [minharm=0.85]
import sys, numpy as np
from scipy.io import wavfile
sr,x=wavfile.read(sys.argv[1]); x=x.astype(float)/32768
if x.ndim>1: x=x.mean(1)
thr=float(sys.argv[2]) if len(sys.argv)>2 else 0.85
N=8192; hop=2205; NF=1<<16
w=np.blackman(N); f=np.fft.rfftfreq(NF,1/sr)
cands=440*2**((np.arange(28*4,96*4)/4-69)/12)  # quarter-semitone grid MIDI 24..96
res=[]
for i in range(0,len(x)-N,hop):
    S=np.abs(np.fft.rfft(x[i:i+N]*w,NF))**2; tot=S[(f>40)&(f<8000)].sum()
    if tot<1e-6: continue
    scores=[]
    for f0 in cands:
        hs=f0*np.arange(1,41); hs=hs[hs<8000]
        idx=np.round(hs/f[1]).astype(int)
        e=sum(S[j-10:j+11].sum() for j in idx)
        scores.append((e,f0))
    m=max(s_[0] for s_ in scores)
    e,f0=max([s_ for s_ in scores if s_[0]>=0.97*m], key=lambda s_:s_[1])
    # refine f0 using strongest harmonic peak
    res.append((i/sr, f0, e/tot, 10*np.log10(tot)))
# group runs
runs=[];cur=[]
for r in res:
    if r[2]>thr and cur and abs(np.log2(r[1]/cur[-1][1]))<0.03: cur.append(r)
    else:
        if len(cur)>=6: runs.append(cur)
        cur=[r] if r[2]>thr else []
if len(cur)>=6: runs.append(cur)
for c in runs:
    f0=np.median([r[1] for r in c])
    print(f"{c[0][0]:6.2f}-{c[-1][0]+N/sr:6.2f}s f0={f0:7.2f} midi={69+12*np.log2(f0/440):5.2f} harm={np.mean([r[2] for r in c]):.3f}")
