# Parse STMATE.SYS Bank A (mirrors crates/k5000rs-plugin/src/patch.rs parse_bank_a_catalog)
import sys, json
fw=open(sys.argv[1],'rb').read()
def valid(o):
    if o<40 or o+42>=len(fw): return False
    return all(32<=b<127 for b in fw[o:o+4]) and 1<=fw[o+11]<=6 and fw[o+12]<=0x3F and fw[o+8]<=127
pos=0xC0E2C; out=[]
for idx in range(64):
    c=fw[pos:pos+42]; ns=c[11]; name=bytes(c[0:8]).decode('ascii','replace')
    cur=pos+42; srcs=[]
    for s in range(ns): srcs.append(list(fw[cur:cur+86])); cur+=86
    kits={}
    for s,src in enumerate(srcs):
        if ((src[28]<<7)|src[29])==512:
            b=fw[cur:cur+806]; cur+=806
            env=[]
            for h in range(64):
                o=293+h*8; e=b[o:o+8]
                env.append(dict(r=[e[0]&127,e[2]&127,e[4]&127,e[6]&127], l=[e[1]&63,e[3]&63,e[5]&63,e[7]&63], loop=((e[3]>>6)&1)|(((e[5]>>6)&1)<<1)))
            kits[s]=dict(params=list(b[1:37]), soft=list(b[37:101]), loud=list(b[101:165]), formant=list(b[165:293]), env=env)
    out.append(dict(idx=idx,name=name,common=list(c),fx=list(fw[pos-40:pos]),sources=srcs,kits=kits))
    nxt=cur+40
    if idx<63 and not valid(nxt):
        for d in range(256):
            if valid(cur+d): nxt=cur+d; break
    pos=nxt
json.dump(out,open(sys.argv[2],'w'))
for p in out:
    print(p['idx'],p['name'],[(('ADD' if (s[28]<<7|s[29])==512 else (s[28]<<7|s[29])), s[30]-64, s[31]-64, s[32]) for s in p['sources']])
