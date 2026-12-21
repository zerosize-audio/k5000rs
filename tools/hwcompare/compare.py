# Score ref vs emulator renders; write loudness-matched A/B files.
# usage: compare.py jobs.txt out.json
import sys, json, os, subprocess, numpy as np, warnings
warnings.filterwarnings('ignore')
import librosa, soundfile as sf
S = os.environ.get('HWCMP_DIR', '.')
BANDS = [63, 125, 250, 500, 1000, 2000, 4000, 8000, 16000]
def load_mp3(p):
    raw = subprocess.run(['ffmpeg', '-loglevel', 'error', '-i', p, '-f', 'f32le', '-ac', '2', '-ar', '44100', '-'], capture_output=True).stdout
    return np.frombuffer(raw, np.float32).reshape(-1, 2).copy()
def ltas(x):
    m = x.mean(1); S_ = np.abs(librosa.stft(m, n_fft=8192, hop_length=2048)) ** 2
    act = S_.sum(0) > 1e-3 * S_.sum(0).max()
    p = S_[:, act].mean(1); f = librosa.fft_frequencies(sr=44100, n_fft=8192)
    out = []
    for lo in BANDS:
        sel = (f >= lo / 2 ** 0.5) & (f < lo * 2 ** 0.5)
        out.append(10 * np.log10(p[sel].sum() + 1e-20))
    return np.array(out)
def chroma(m):
    return librosa.feature.chroma_cqt(y=m, sr=44100, hop_length=4096)
res = []
for line in open(sys.argv[1]):
    id_, spec, mp3 = line.split()
    out = f"{S}/{os.environ.get('AB_DIR','ab')}/{id_}.wav"
    ref = load_mp3(mp3)
    emu, _ = sf.read(f"{S}/{os.environ.get('EMU_DIR','emu3')}/{id_}.wav", dtype='float32')
    n = min(len(ref), len(emu)); ref, emu = ref[:n], emu[:n]
    rr, er = np.sqrt((ref ** 2).mean()), np.sqrt((emu ** 2).mean())
    g = rr / max(er, 1e-9)
    emu_m = emu * g
    L = ltas(emu_m) - ltas(ref)
    L -= np.median(L[2:7])  # tilt relative to mid bands
    cr, ce = chroma(ref.mean(1)), chroma(emu_m.mean(1))
    k = min(cr.shape[1], ce.shape[1])
    cc = float(np.mean(np.sum(cr[:, :k] * ce[:, :k], 0) / (np.linalg.norm(cr[:, :k], axis=0) * np.linalg.norm(ce[:, :k], axis=0) + 1e-9)))
    hop = 2205
    er_ = librosa.feature.rms(y=emu_m.mean(1), frame_length=4410, hop_length=hop)[0]
    rr_ = librosa.feature.rms(y=ref.mean(1), frame_length=4410, hop_length=hop)[0]
    env = float(np.corrcoef(20 * np.log10(er_ + 1e-4), 20 * np.log10(rr_ + 1e-4))[0, 1])
    gap = np.zeros((int(0.8 * 44100), 2), np.float32)
    peak = max(np.abs(ref).max(), np.abs(emu_m).max(), 1e-9)
    sf.write(out, np.concatenate([ref, gap, emu_m]) / peak * 0.95, 44100, subtype='PCM_16')
    r = dict(id=id_, gain_db=float(20 * np.log10(g)), chroma=cc, env=env, bands=dict(zip(BANDS, map(float, L))))
    res.append(r)
    print(id_, f"gain {r['gain_db']:+.1f} chroma {cc:.2f} env {env:.2f}", ' '.join(f'{v:+.0f}' for v in L), flush=True)
json.dump(res, open(sys.argv[2], 'w'), indent=1)
