# Long-term average spectrum compare: ltas.py refdir emudir  -> per-patch 1/3-oct diffs (emu - ref), normalized
import sys, os, glob, numpy as np
from scipy.io import wavfile
from scipy.signal import welch
cent=[63*2**(i/3) for i in range(0,26)]  # 63 Hz .. 20k
def ltas(p):
    sr,x=wavfile.read(p); x=x.astype(float)/32768
    if x.ndim>1: x=x.mean(1)
    f,P=welch(x,sr,nperseg=8192)
    b=[]
    for c in cent:
        m=(f>=c/2**(1/6))&(f<c*2**(1/6)); b.append(10*np.log10(P[m].sum()+1e-20))
    b=np.array(b); return b-10*np.log10(np.sum(10**(b/10)))
refs=sorted(glob.glob(sys.argv[1]+'/A0*.wav'))
emus=sorted(glob.glob(sys.argv[2]+'/[0-9][0-9]_*.wav'))
sel=[int(s) for s in sys.argv[3].split(',')] if len(sys.argv)>3 else range(64)
acc=[]
print('patch      '+' '.join(f'{int(c):>5}' for c in cent[::2]))
for i in sel:
    r=ltas(refs[i]); e=ltas(emus[i]); d=e-r; acc.append(d)
    print(f'{os.path.basename(emus[i])[:10]:10s} '+' '.join(f'{v:5.1f}' for v in d[::2]))
a=np.median(acc,axis=0)
print('MEDIAN     '+' '.join(f'{v:5.1f}' for v in a[::2]))
print('full median diff per 1/3 oct:'); print(' '.join(f'{int(c)}:{v:.1f}' for c,v in zip(cent,a)))
