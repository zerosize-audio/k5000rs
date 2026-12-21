# Print spectral peaks (Hz, dB rel. max) of a segment: peaks.py file.wav t0 t1 [n]
import sys, numpy as np
from scipy.io import wavfile
from scipy.signal import find_peaks
sr,x=wavfile.read(sys.argv[1]); x=x.astype(float)/32768
if x.ndim>1: x=x.mean(1)
t0,t1=float(sys.argv[2]),float(sys.argv[3]); n=int(sys.argv[4]) if len(sys.argv)>4 else 40
seg=x[int(t0*sr):int(t1*sr)]; w=np.blackman(len(seg))
S=np.abs(np.fft.rfft(seg*w, 1<<18)); f=np.fft.rfftfreq(1<<18,1/sr)
db=20*np.log10(S/S.max()+1e-12)
pk,_=find_peaks(db, height=-70, distance=int(20/(f[1])))
pk=sorted(pk,key=lambda i:-db[i])[:n]
for i in sorted(pk): print(f"{f[i]:8.1f} Hz {db[i]:6.1f} dB  midi {69+12*np.log2(f[i]/440):6.2f}")
