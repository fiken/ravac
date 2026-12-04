import re, sys
from pathlib import Path
from collections import Counter, defaultdict
run = Path(sys.argv[1]); root = run.parent / "openjdk-21/test/langtools"
POS = re.compile(r"^(\S+?:(?:-|\d+):(?:-|\d+)): (compiler\.[\w.]+)(?:: (.*))?$")
MISC = re.compile(r"compiler\.misc\.[\w.]+")
fails = [l.split()[0] for l in (run/"report/text/summary.txt").read_text().splitlines() if "Output does not match" in l]
argdiff = Counter(); ex = defaultdict(set); posdiff = Counter(); pex = defaultdict(set)
onlyline = Counter(); oex = defaultdict(set)
for t in fails:
    jtr = (run/"work"/t).with_suffix(".jtr").read_text(errors="replace")
    sec = next(s for s in jtr.split("#section:") if "Output does not match" in s and s.startswith("compile"))
    ref = re.search(r"ref=(\S+)", sec).group(1)
    exp = [l for l in ((root/t).parent/ref).read_text(errors="replace").splitlines() if l.strip()]
    def part(name):
        m = re.search(r"----------"+name+r":\(\d+/\d+\)----------\n(.*?)(?=^----------|^result:|\Z)", sec, re.S|re.M)
        return m.group(1) if m else ""
    act = [l for l in (part("System.out")+"\n"+part("System.err")).splitlines() if l.strip()]
    E = [m.groups() for l in exp if (m := POS.match(l))]; A = [m.groups() for l in act if (m := POS.match(l))]
    eset = set(E); aset = set(A)
    me = [x for x in E if x not in aset]; ma = [x for x in A if x not in eset]
    # pair same pos+key
    ab = {(p,k): a for p,k,a in ma}
    used=set()
    for p,k,a in me:
        if (p,k) in ab:
            a2 = ab[(p,k)]; used.add((p,k))
            m1 = MISC.findall(a or ""); m2 = MISC.findall(a2 or "")
            key = (k, m1[0] if m1 else "-", m2[0] if m2 else "-")
            if key[1]==key[2]:
                key = (k, "same-misc", ("capture" if "captureof" in (a or "")+ (a2 or "") else "other"))
            argdiff[key]+=1; ex[key].add(t)
    # pair same line+key different column
    bl = defaultdict(list)
    for p,k,a in ma:
        if (p,k) not in used: bl[(p.rsplit(":",1)[0],k,a)].append(p)
    for p,k,a in me:
        if (p,k) in ab: continue
        if (p.rsplit(":",1)[0],k,a) in bl:
            posdiff[k]+=1; pex[k].add(t)
print("== arg diffs (key, exp first misc, act first misc)")
for k,v in argdiff.most_common(40): print(v, len(ex[k]), k, sorted(ex[k])[:3])
print("\n== column-only diffs")
for k,v in posdiff.most_common(20): print(v, len(pex[k]), k, sorted(pex[k])[:3])
