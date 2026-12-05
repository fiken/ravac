import re, sys
from pathlib import Path
from collections import Counter, defaultdict
run = Path(sys.argv[1]); root = run.parent / "openjdk-21/test/langtools"
KEY = re.compile(r"^(?:\S+?:(?:-|\d+):(?:-|\d+): |- )?(compiler\.(?:err|warn|note|misc)\.[\w.]+)")
fails = [l.split()[0] for l in (run/"report/text/summary.txt").read_text().splitlines() if "Output does not match" in l]
groups = Counter(); ex = defaultdict(list)
for t in fails:
    jtr = (run/"work"/t).with_suffix(".jtr").read_text(errors="replace")
    sec = next(s for s in jtr.split("#section:") if "Output does not match" in s and s.startswith("compile"))
    ref = re.search(r"ref=(\S+)", sec).group(1)
    exp = [l for l in ((root/t).parent/ref).read_text(errors="replace").splitlines() if l.strip()]
    m = re.search(r"^(?:error: )?ravac: \S+?: (.*)$", sec, re.M)
    if not m: continue
    msg = m.group(1)
    norm = re.sub(r"'[^']*'", "'X'", msg); norm = re.sub(r"\b[A-Z]\w*\b", "N", norm); norm = re.sub(r"\d+", "#", norm)[:90]
    ek = next((km.group(1) for l in exp if (km := KEY.match(l))), exp[0] if exp else "")
    groups[(ek, norm)] += 1; ex[(ek, norm)].append((t, msg[:140]))
bykey = Counter()
for (k,_),v in groups.items(): bykey[k]+=v
print("== by expected key"); [print(v,k) for k,v in bykey.most_common(40)]
print("\n== by (key, message)")
for k,v in groups.most_common(60): print(v, k, "|", ex[k][0])
