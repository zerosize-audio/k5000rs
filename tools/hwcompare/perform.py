# Turn basic-pitch notes into a cleaned MIDI performance for render_patch.
# usage: perform.py notes.json events.txt
import sys, json
notes = json.load(open(sys.argv[1]))
notes = [n for n in notes if n[3] >= (0.5 if n[2] > 88 else 0.30) and n[1] - n[0] >= 0.05]
# drop overtone ghosts: weaker note starting with/within a stronger note an octave/12th/2 octaves below
keep = []
for i, (s, e, p, a) in enumerate(notes):
    ghost = False
    for (s2, e2, p2, a2) in notes:
        if p - p2 in (12, 19, 24, 28, 31) and s2 - 0.06 <= s <= e2 and a < 0.85 * a2:
            ghost = True
            break
    if not ghost:
        keep.append([s, e, p, a])
# merge same-pitch fragments separated by < 40 ms
keep.sort(key=lambda n: (n[2], n[0]))
merged = []
for n in keep:
    if merged and merged[-1][2] == n[2] and n[0] - merged[-1][1] < 0.04:
        merged[-1][1] = max(merged[-1][1], n[1]); merged[-1][3] = max(merged[-1][3], n[3])
    else:
        merged.append(n)
ev = []
for s, e, p, a in merged:
    vel = int(round(40 + 87 * min(1.0, max(0.0, (a - 0.3) / 0.55))))
    ev.append((s, f'90 {p:02x} {vel:02x}'))
    ev.append((e, f'80 {p:02x} 00'))
ev.sort(key=lambda x: (x[0], x[1][:2] != '80'))
with open(sys.argv[2], 'w') as f:
    f.write(f'# {len(merged)} notes transcribed from {sys.argv[1]}\n')
    for t, b in ev:
        f.write(f'{t:.4f} {b}\n')
print(len(merged))
