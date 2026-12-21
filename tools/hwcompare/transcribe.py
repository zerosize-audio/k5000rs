# Batch polyphonic transcription of reference recordings with basic-pitch.
# usage: transcribe.py out_dir wav...   -> out_dir/<stem>.notes.json (raw notes + pitch bends)
import sys, os, json, warnings
warnings.filterwarnings('ignore')
from basic_pitch.inference import predict, Model
from basic_pitch import ICASSP_2022_MODEL_PATH
model = Model(ICASSP_2022_MODEL_PATH)
out = sys.argv[1]
for w in sys.argv[2:]:
    stem = os.path.splitext(os.path.basename(w))[0]
    dst = os.path.join(out, stem + '.notes.json')
    if os.path.exists(dst):
        continue
    mo, pm, notes = predict(w, model, onset_threshold=0.45, frame_threshold=0.28,
                            minimum_note_length=60, multiple_pitch_bends=False,
                            melodia_trick=True)
    rows = [[float(s), float(e), int(p), float(a)] for s, e, p, a, _ in notes]
    rows.sort()
    json.dump(rows, open(dst, 'w'))
    print(stem, len(rows), flush=True)
