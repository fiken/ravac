import re, sys, json
from pathlib import Path
from collections import Counter, defaultdict
run = Path(sys.argv[1])
root = run.parent / "openjdk-21/test/langtools"
KEY = re.compile(r"^(?:\S+?:(?:-|\d+):(?:-|\d+): |- )?(compiler\.(?:err|warn|note|misc)\.[\w.]+)")
def keys(lines):
    return [m.group(1) for l in lines if (m := KEY.match(l))]
fails = [l.split()[0] for l in (run/"report/text/summary.txt").read_text().splitlines() if "Output does not match" in l]
first = Counter(); missing = Counter(); extra = Counter(); kinds = Counter(); ex = defaultdict(list)
for t in fails:
    jtr = (run/"work"/t).with_suffix(".jtr").read_text(errors="replace")
    secs = jtr.split("#section:")
    sec = next(s for s in secs if "Output does not match" in s and s.startswith("compile"))
    ref = re.search(r"ref=(\S+)", sec).group(1)
    refp = (root/t).parent/ref
    exp = [l for l in refp.read_text(errors="replace").splitlines() if l.strip()]
    def part(name):
        m = re.search(r"----------"+name+r":\(\d+/\d+\)----------\n(.*?)(?=^----------|^result:|\Z)", sec, re.S|re.M)
        return m.group(1) if m else ""
    act = [l for l in (part("System.out")+"\n"+part("System.err")).splitlines() if l.strip()]
    ek, ak = keys(exp), keys(act)
    ce, ca = Counter(ek), Counter(ak)
    for k,v in (ce-ca).items(): missing[k]+=v
    for k,v in (ca-ce).items(): extra[k]+=v
    # classify first diff
    i = next((i for i,(a,b) in enumerate(zip(exp,act)) if a!=b), min(len(exp),len(act)))
    e = exp[i] if i < len(exp) else "<EOF>"; a = act[i] if i < len(act) else "<EOF>"
    if a.removeprefix("error: ").startswith("ravac:") : kind = "ravac-format"
    elif ce == ca: kind = "same-keys(pos/args/order/count-line)"
    elif not ak: kind = "no-diagnostics"
    else: kind = "key-mismatch"
    kinds[kind]+=1
    me = KEY.match(e); ma = KEY.match(a)
    fk = (me.group(1) if me else e[:60], ma.group(1) if ma else a[:60])
    first[fk]+=1
    ex[fk].append(t)
    ex[kind].append(t)
print("TOTAL", len(fails)); print(kinds)
print("\n== first diff (expected, actual)")
for k,v in first.most_common(45): print(v, k, ex[k][:2])
print("\n== missing keys"); [print(v,k) for k,v in missing.most_common(30)]
print("\n== extra keys"); [print(v,k) for k,v in extra.most_common(30)]
json.dump({ "|".join(k):v for k,v in ex.items() if isinstance(k,tuple)}, open("/tmp/ex.json","w"))
