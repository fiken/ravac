import re, sys, difflib
from pathlib import Path
run = Path(sys.argv[1]); root = run.parent / "openjdk-21/test/langtools"
KEY = re.compile(r"^(?:\S+?:(?:-|\d+):(?:-|\d+): |- )?(compiler\.(?:err|warn|note|misc)\.[\w.]+)")
want_key = sys.argv[2] if len(sys.argv) > 2 else None  # filter: first diff exp key == act key == this ('same' for same-keys)
limit = int(sys.argv[3]) if len(sys.argv) > 3 else 30
fails = [l.split()[0] for l in (run/"report/text/summary.txt").read_text().splitlines() if "Output does not match" in l]
n = 0
for t in fails:
    jtr = (run/"work"/t).with_suffix(".jtr").read_text(errors="replace")
    sec = next(s for s in jtr.split("#section:") if "Output does not match" in s and s.startswith("compile"))
    ref = re.search(r"ref=(\S+)", sec).group(1)
    exp = [l for l in ((root/t).parent/ref).read_text(errors="replace").splitlines() if l.strip()]
    def part(name):
        m = re.search(r"----------"+name+r":\(\d+/\d+\)----------\n(.*?)(?=^----------|^result:|\Z)", sec, re.S|re.M)
        return m.group(1) if m else ""
    act = [l for l in (part("System.out")+"\n"+part("System.err")).splitlines() if l.strip()]
    ek = [m.group(1) for l in exp if (m := KEY.match(l))]; ak = [m.group(1) for l in act if (m := KEY.match(l))]
    i = next((i for i,(a,b) in enumerate(zip(exp,act)) if a!=b), min(len(exp),len(act)))
    e = exp[i] if i < len(exp) else ""; a = act[i] if i < len(act) else ""
    me, ma = KEY.match(e), KEY.match(a)
    if want_key == "same":
        if sorted(ek) != sorted(ak): continue
    elif want_key:
        if not (me and ma and me.group(1) == want_key and ma.group(1) == want_key): continue
    n += 1
    if n > limit: break
    print("=====", t)
    for l in difflib.unified_diff(exp, act, "exp", "act", n=0, lineterm=""):
        if not l.startswith(("---","+++","@@")): print(l[:260])
