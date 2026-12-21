# hcmp.py ref.wav t0 t1 emu.wav e0 e1 f0 [nh=32]  -> harmonic levels in dB (rel. to strongest) for both
import sys, numpy as np
from scipy.io import wavfile
def prof(p,t0,t1,f0,nh):
    sr,x=wavfile.read(p); x=x.astype(float)/32768
    if x.ndim>1: x=x.mean(1)
    seg=x[int(t0*sr):int(t1*sr)]; NF=1<<18
    S=np.abs(np.fft.rfft(seg*np.blackman(len(seg)),NF)); fr=sr/NF
    # refine f0 from harmonics 1..4
    out=[]
    for h in range(1,nh+1):
        c=h*f0/fr; lo,hi=int(c*0.985)-2,int(c*1.015)+3
        if hi>=len(S): out.append(-200); continue
        out.append(20*np.log10(S[lo:hi].max()+1e-12))
    out=np.array(out); return out-out.max(), 20*np.log10(np.sqrt(np.mean(seg**2))+1e-9)
nh=int(sys.argv[8]) if len(sys.argv)>8 else 32
f0=float(sys.argv[7])
r,rr=prof(sys.argv[1],float(sys.argv[2]),float(sys.argv[3]),f0,nh)
e,er=prof(sys.argv[4],float(sys.argv[5]),float(sys.argv[6]),f0,nh)
print(f"rms ref {rr:.1f} dB  emu {er:.1f} dB")
print(" h   ref   emu  diff")
for h in range(nh): print(f"{h+1:2d} {r[h]:6.1f} {e[h]:6.1f} {e[h]-r[h]:6.1f}")
