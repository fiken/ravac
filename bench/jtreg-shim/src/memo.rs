//! Replays a test JVM's result when every input it can see under jtreg's work tree is unchanged.
//!
//! The suite, the JDK and jtreg are fixed, so a Java run's outcome depends on the classes ravac wrote.
//! The scratch and test class directories must match exactly. Library class directories are shared
//! by concurrent tests and fill up in varying order, so only files present in both runs must match:
//! a test builds the library classes it needs before it runs. Runs that start ravac are never stored.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::UNIX_EPOCH;

// Bump when the memo key or entry format changes.
const MEMO_VERSION: &str = "4";
// Java runs whose side effects exceed this are not memoized.
const MEMO_LIMIT: u64 = 64 << 20;

type Tree = BTreeMap<String, String>;
type Snapshot = HashMap<(usize, String), (u64, i128, u32)>;

struct Memo {
    work: PathBuf,
    store: PathBuf,
    out_bytes: Vec<u8>,
}

pub fn java(out: &Path, conf: &HashMap<String, String>, arguments: Vec<String>) -> i32 {
    let home = PathBuf::from(&conf["home"]);
    let real = home.join("bin/java");
    let store = conf.get("store").filter(|s| !s.is_empty());
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let memo = Memo {
        work: out.join("work"),
        store: store.map(PathBuf::from).unwrap_or_default(),
        out_bytes: out.as_os_str().as_encoded_bytes().to_vec(),
    };
    let test_run = memo.under_work(&cwd) && cwd.contains("/scratch/");
    let arguments = with_flags(conf, test_run, arguments);
    let exec = || -> ! {
        let err = Command::new(&real).args(&arguments).exec();
        panic!("exec java: {err}");
    };
    if store.is_none() || !test_run {
        exec();
    }
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let classes = arguments
        .iter()
        .find_map(|a| a.strip_prefix("-Dtest.classes="))
        .map(str::to_string)
        .or_else(|| env.get("TESTCLASSES").cloned());
    let roots = [Some(cwd.clone()), classes.filter(|c| memo.under_work(c))];
    let Ok((key, shared, lib)) = memo.prepare(&arguments, &env, &cwd, &roots, conf) else {
        exec()
    };
    let test = arguments
        .iter()
        .find_map(|a| a.strip_prefix("-Dtest.name="))
        .map(str::to_string)
        .or_else(|| env.get("TESTFILE").cloned());
    let log = out.join("memo.jsonl");
    let mut shared = SharedFiles {
        roots: shared,
        hashes: HashMap::new(),
        memo: &memo,
        lib,
    };
    if let Some(entry) = memo.lookup(&key, &mut shared) {
        let code = memo.replay(&entry, &roots);
        crate::record(
            &log,
            &json!({"event": "hit", "test": test, "key": key}).to_string(),
        );
        return code;
    }
    let active = out.join("memo-active");
    let _ = fs::create_dir(&active);
    let marker = active.join(std::process::id().to_string());
    let ravac_marker = active.join(format!("{}.ravac", std::process::id()));
    let _ = fs::File::create(&marker);
    let before = snapshot(&roots);
    let trees = shared.trees().ok().map(|t| (t, shared.lib.clone()));
    let (code, stdout, stderr) = run_teed(&real, &arguments);
    let used_ravac = ravac_marker.exists();
    let _ = fs::remove_file(&marker);
    let _ = fs::remove_file(&ravac_marker);
    let stored = (code == 0 || code == 95)
        && !used_ravac
        && trees.is_some_and(|t| {
            memo.save(&key, code, &stdout, &stderr, &roots, &before, t)
                .unwrap_or(false)
        });
    let test = test.map_or_else(
        || json!(arguments[arguments.len().saturating_sub(3)..]),
        |t| json!(t),
    );
    crate::record(
        &log,
        &json!({"event": "miss", "test": test, "key": key, "stored": stored, "ravac": used_ravac, "code": code})
            .to_string(),
    );
    code
}

/// Replays jtreg's compilation of its `@requires` property classes, which only depends on the
/// JDK, the arguments, the named sources and what earlier steps wrote to `extraPropDefns`.
pub fn infrastructure(
    out: &Path,
    home: &Path,
    store: &Path,
    javac: &Path,
    original: &[String],
    arguments: &[String],
    dest: &Path,
) -> i32 {
    let memo = Memo {
        work: out.join("work"),
        store: store.to_path_buf(),
        out_bytes: out.as_os_str().as_encoded_bytes().to_vec(),
    };
    let mut key = Sha256::new();
    let mut field = |data: &[u8]| {
        let data = memo.normalize(data);
        key.update((data.len() as u64).to_le_bytes());
        key.update(&data);
    };
    field(MEMO_VERSION.as_bytes());
    field(home.as_os_str().as_encoded_bytes());
    field(&fs::read(home.join("release")).unwrap_or_default());
    for arg in arguments {
        field(arg.as_bytes());
        if arg.ends_with(".java") {
            field(&fs::read(arg).unwrap_or_default());
        }
    }
    let infra = memo.work.join("extraPropDefns");
    for rel in walk(&infra) {
        field(rel.as_bytes());
        field(&fs::read(infra.join(&rel)).unwrap_or_default());
    }
    let entry = store.join("infrastructure").join(hex(&key.finalize()));
    if let Ok(code) = fs::read_to_string(entry.join("code")) {
        for rel in walk(&entry.join("classes")) {
            let target = dest.join(&rel);
            let _ = fs::create_dir_all(target.parent().unwrap());
            fs::copy(entry.join("classes").join(&rel), target).expect("replay class");
        }
        let _ = std::io::stdout().write_all(&fs::read(entry.join("stdout")).unwrap_or_default());
        let _ = std::io::stderr().write_all(&fs::read(entry.join("stderr")).unwrap_or_default());
        return code.trim().parse().unwrap_or(1);
    }
    let result = Command::new(javac)
        .args(original)
        .stdin(Stdio::inherit())
        .output()
        .expect("spawn javac");
    let _ = std::io::stdout().write_all(&result.stdout);
    let _ = std::io::stderr().write_all(&result.stderr);
    let code = result.status.code().unwrap_or(1);
    if code == 0 {
        let temporary = entry.with_file_name(format!(
            ".{}.{}",
            entry.file_name().unwrap().to_string_lossy(),
            std::process::id()
        ));
        let saved = (|| -> std::io::Result<()> {
            fs::create_dir_all(&temporary)?;
            for rel in walk(dest) {
                let target = temporary.join("classes").join(&rel);
                fs::create_dir_all(target.parent().unwrap())?;
                fs::copy(dest.join(&rel), target)?;
            }
            fs::write(temporary.join("stdout"), &result.stdout)?;
            fs::write(temporary.join("stderr"), &result.stderr)?;
            fs::write(temporary.join("code"), code.to_string())?;
            fs::rename(&temporary, &entry)
        })();
        if saved.is_err() {
            let _ = fs::remove_dir_all(&temporary);
        }
    }
    code
}

/// Prepends `java_flags` to test JVMs that set no VM tuning flags of their own.
fn with_flags(conf: &HashMap<String, String>, test_run: bool, arguments: Vec<String>) -> Vec<String> {
    let flags: Vec<String> = conf
        .get("java_flags")
        .map_or(vec![], |f| f.split_whitespace().map(String::from).collect());
    let tuned = |a: &String| a.starts_with("-XX:") || ["-Xint", "-Xcomp", "-Xmixed"].contains(&a.as_str());
    if flags.is_empty() || !test_run || arguments.iter().any(tuned) {
        return arguments;
    }
    flags.into_iter().chain(arguments).collect()
}

struct SharedFiles<'a> {
    /// Normalized root name → path, for the shared directories this run can see.
    roots: BTreeMap<String, String>,
    hashes: HashMap<(String, String), Option<String>>,
    memo: &'a Memo,
    /// Library classes in the test's own class directory.
    lib: Tree,
}

impl SharedFiles<'_> {
    fn digest(&mut self, root: &str, rel: &str) -> Option<Option<String>> {
        let path = self.roots.get(root)?;
        let memo = self.memo;
        let digest = self
            .hashes
            .entry((root.to_string(), rel.to_string()))
            .or_insert_with(|| {
                let file = if rel.is_empty() {
                    PathBuf::from(path)
                } else {
                    Path::new(path).join(rel)
                };
                fs::read(file).ok().map(|data| memo.hash(&data))
            });
        Some(digest.clone())
    }

    fn trees(&self) -> std::io::Result<BTreeMap<String, Tree>> {
        self.roots
            .iter()
            .map(|(name, path)| Ok((name.clone(), self.memo.tree(path)?)))
            .collect()
    }
}

impl Memo {
    fn normalize(&self, data: &[u8]) -> Vec<u8> {
        let replaced = replace_all(data, &self.out_bytes, b"<OUT>");
        let mut numbered = Vec::with_capacity(replaced.len());
        let mut i = 0;
        while i < replaced.len() {
            let prefix = [&b"<OUT>/work/scratch/"[..], b"<OUT>/work/classes/"]
                .into_iter()
                .find(|p| replaced[i..].starts_with(p));
            if let Some(p) = prefix {
                let digits = replaced[i + p.len()..]
                    .iter()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                if digits > 0 {
                    numbered.extend_from_slice(p);
                    numbered.push(b'N');
                    i += p.len() + digits;
                    continue;
                }
            }
            numbered.push(replaced[i]);
            i += 1;
        }
        normalize_jta(&numbered)
    }

    fn hash(&self, data: &[u8]) -> String {
        hex(&Sha256::digest(self.normalize(data)))
    }

    fn under_work(&self, path: &str) -> bool {
        let path = Path::new(path);
        path == self.work || path.starts_with(&self.work)
    }

    fn tree(&self, root: &str) -> std::io::Result<Tree> {
        let root = Path::new(root);
        if root.is_file() {
            return Ok(Tree::from([(String::new(), self.hash(&fs::read(root)?))]));
        }
        let mut tree = Tree::new();
        for rel in walk(root) {
            tree.insert(rel.clone(), self.hash(&fs::read(root.join(&rel))?));
        }
        Ok(tree)
    }

    /// Returns the key of everything but the shared directories, and the shared directories.
    fn prepare(
        &self,
        argv: &[String],
        env: &BTreeMap<String, String>,
        cwd: &str,
        private: &[Option<String>; 2],
        conf: &HashMap<String, String>,
    ) -> std::io::Result<(String, BTreeMap<String, String>, Tree)> {
        let mut shared = BTreeMap::new();
        for text in argv.iter().chain(env.values()) {
            for part in text.split(['=', ':']) {
                if part.starts_with('/')
                    && self.under_work(part)
                    && Path::new(part).exists()
                    && !private.iter().any(|p| p.as_deref() == Some(part))
                {
                    let name = String::from_utf8_lossy(&self.normalize(part.as_bytes())).into_owned();
                    shared.insert(name, part.to_string());
                }
            }
        }
        let home = &conf["home"];
        let release = fs::read(Path::new(home).join("release"))?;
        let mut lib = Tree::new();
        let mut key = Sha256::new();
        let mut field = |data: &[u8]| {
            let data = self.normalize(data);
            key.update((data.len() as u64).to_le_bytes());
            key.update(&data);
        };
        for fixed in [
            MEMO_VERSION.as_bytes(),
            home.as_bytes(),
            &release,
            conf["jtreg_hash"].as_bytes(),
        ] {
            field(fixed);
        }
        field(&argv.len().to_le_bytes());
        argv.iter().for_each(|a| field(a.as_bytes()));
        field(&env.len().to_le_bytes());
        for (k, v) in env {
            field(k.as_bytes());
            field(v.as_bytes());
        }
        field(cwd.as_bytes());
        for (i, root) in private.iter().enumerate() {
            match root.as_deref().filter(|r| Path::new(r).exists()) {
                Some(r) => {
                    let mut tree = self.tree(r)?;
                    if i == 1 {
                        // Ravac writes library classes to the test's own directory when the shared library
                        // directory is not built yet, which depends on concurrent tests. They are checked
                        // like shared files instead.
                        let sources = library_sources(argv);
                        let (own, library) = tree
                            .into_iter()
                            .partition(|(rel, _)| !is_library_class(rel, &sources));
                        tree = own;
                        lib = library;
                    }
                    field(&tree.len().to_le_bytes());
                    for (rel, digest) in tree {
                        field(rel.as_bytes());
                        field(digest.as_bytes());
                    }
                }
                None => field(b"-"),
            }
        }
        Ok((hex(&key.finalize()), shared, lib))
    }

    fn lookup(&self, key: &str, shared: &mut SharedFiles) -> Option<Value> {
        let variants = self.store.join("entries").join(&key[..2]).join(key);
        let mut names: Vec<_> = fs::read_dir(variants).ok()?.flatten().map(|e| e.path()).collect();
        names.sort();
        names.into_iter().find_map(|variant| {
            if variant.file_name()?.to_str()?.starts_with('.') {
                return None;
            }
            let entry: Value = serde_json::from_slice(&fs::read(&variant).ok()?).ok()?;
            matches(&entry, shared).then_some(entry)
        })
    }

    fn replay(&self, entry: &Value, roots: &[Option<String>; 2]) -> i32 {
        let root = |i: &Value| PathBuf::from(roots[i.as_u64().unwrap() as usize].as_ref().unwrap());
        for item in entry["deleted"].as_array().unwrap() {
            let _ = fs::remove_file(root(&item[0]).join(item[1].as_str().unwrap()));
        }
        for item in entry["effects"].as_array().unwrap() {
            let target = root(&item[0]).join(item[1].as_str().unwrap());
            if let Some(parent) = target.parent() {
                let _ = fs::create_dir_all(parent);
            }
            fs::copy(self.blob(&item[2]), &target).expect("replay blob");
            let mode = item[3].as_u64().unwrap() as u32;
            fs::set_permissions(&target, fs::Permissions::from_mode(mode)).expect("replay mode");
        }
        let _ = std::io::stdout().write_all(&fs::read(self.blob(&entry["stdout"])).expect("stdout blob"));
        let _ = std::io::stderr().write_all(&fs::read(self.blob(&entry["stderr"])).expect("stderr blob"));
        entry["code"].as_i64().unwrap() as i32
    }

    fn blob(&self, name: &Value) -> PathBuf {
        self.store.join("blobs").join(name.as_str().unwrap())
    }

    fn put_blob(&self, data: &[u8]) -> std::io::Result<String> {
        let name = hex(&Sha256::digest(data));
        let path = self.store.join("blobs").join(&name);
        if !path.exists() {
            atomic_write(&path, data)?;
        }
        Ok(name)
    }

    #[allow(clippy::too_many_arguments)]
    fn save(
        &self,
        key: &str,
        code: i32,
        stdout: &[u8],
        stderr: &[u8],
        roots: &[Option<String>; 2],
        before: &Snapshot,
        (shared, lib): (BTreeMap<String, Tree>, Tree),
    ) -> std::io::Result<bool> {
        let after = snapshot(roots);
        let mut changed: Vec<_> = after
            .iter()
            .filter(|(k, st)| before.get(*k).is_none_or(|b| (b.0, b.1) != (st.0, st.1)))
            .collect();
        changed.sort();
        if changed.iter().map(|(_, st)| st.0).sum::<u64>() > MEMO_LIMIT {
            return Ok(false);
        }
        let mut effects = Vec::new();
        for ((i, rel), st) in changed {
            let data = fs::read(Path::new(roots[*i].as_ref().unwrap()).join(rel))?;
            effects.push(json!([i, rel, self.put_blob(&data)?, st.2 & 0o777]));
        }
        let mut deleted: Vec<_> = before.keys().filter(|k| !after.contains_key(*k)).collect();
        deleted.sort();
        let entry = json!({
            "code": code,
            "stdout": self.put_blob(stdout)?,
            "stderr": self.put_blob(stderr)?,
            "effects": effects,
            "deleted": deleted.iter().map(|(i, rel)| json!([i, rel])).collect::<Vec<_>>(),
            "shared": shared,
            "lib": lib,
        });
        let data = entry.to_string().into_bytes();
        let name = hex(&Sha256::digest(&data));
        atomic_write(
            &self.store.join("entries").join(&key[..2]).join(key).join(name),
            &data,
        )?;
        Ok(true)
    }
}

fn matches(entry: &Value, shared: &mut SharedFiles) -> bool {
    let Some(roots) = entry["shared"].as_object() else {
        return false;
    };
    for (root, files) in roots {
        if !shared.roots.contains_key(root) {
            return false;
        }
        for (rel, digest) in files.as_object().into_iter().flatten() {
            match shared.digest(root, rel) {
                Some(Some(current)) if Some(current.as_str()) != digest.as_str() => return false,
                Some(_) => {}
                None => return false,
            }
        }
    }
    // A library class is loaded from the test's directory first, else from a shared directory.
    let recorded = entry["lib"].as_object();
    for (rel, digest) in recorded.into_iter().flatten() {
        let current = match shared.lib.get(rel) {
            Some(own) => Some(own.clone()),
            None => {
                let names: Vec<String> = shared.roots.keys().cloned().collect();
                names.iter().find_map(|root| shared.digest(root, rel).flatten())
            }
        };
        if current.as_deref() != digest.as_str() {
            return false;
        }
    }
    for (rel, digest) in &shared.lib {
        let before = recorded
            .and_then(|r| r.get(rel))
            .or_else(|| roots.values().find_map(|files| files.get(rel)));
        if before.and_then(Value::as_str) != Some(digest.as_str()) {
            return false;
        }
    }
    true
}

/// Source directories of jtreg libraries, from `test.src.path` without `test.src`.
fn library_sources(argv: &[String]) -> Vec<PathBuf> {
    let property = |name: &str| argv.iter().find_map(|a| a.strip_prefix(name)).unwrap_or("");
    let own = property("-Dtest.src=");
    property("-Dtest.src.path=")
        .split(':')
        .filter(|d| !d.is_empty() && *d != own)
        .map(PathBuf::from)
        .collect()
}

fn is_library_class(rel: &str, sources: &[PathBuf]) -> bool {
    let Some(stem) = rel.strip_suffix(".class") else {
        return false;
    };
    let top = stem.split('$').next().unwrap_or(stem);
    sources
        .iter()
        .any(|dir| dir.join(format!("{top}.java")).is_file())
}

fn walk(root: &Path) -> Vec<String> {
    fn visit(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                visit(&entry.path(), &rel, out);
            } else if !(kind.is_symlink() && entry.path().is_dir()) {
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    visit(root, "", &mut out);
    out.sort();
    out
}

fn snapshot(roots: &[Option<String>; 2]) -> Snapshot {
    let mut files = Snapshot::new();
    for (i, root) in roots.iter().enumerate() {
        let Some(root) = root.as_deref().filter(|r| Path::new(r).is_dir()) else {
            continue;
        };
        for rel in walk(Path::new(root)) {
            if let Ok(st) = fs::metadata(Path::new(root).join(&rel)) {
                let mtime = st
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos() as i128);
                files.insert((i, rel), (st.len(), mtime, st.mode()));
            }
        }
    }
    files
}

static CHILD: AtomicI32 = AtomicI32::new(0);

extern "C" fn forward(signal: libc::c_int) {
    let pid = CHILD.load(Ordering::SeqCst);
    if pid > 0 {
        unsafe { libc::kill(pid, signal) };
    }
}

fn run_teed(real: &Path, arguments: &[String]) -> (i32, Vec<u8>, Vec<u8>) {
    let mut child = Command::new(real)
        .args(arguments)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn java");
    CHILD.store(child.id() as i32, Ordering::SeqCst);
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        unsafe { libc::signal(signal, forward as *const () as libc::sighandler_t) };
    }
    fn tee(mut source: impl Read, mut sink: impl Write) -> Vec<u8> {
        let mut all = Vec::new();
        let mut buffer = [0; 65536];
        while let Ok(n) = source.read(&mut buffer) {
            if n == 0 {
                break;
            }
            all.extend_from_slice(&buffer[..n]);
            let _ = sink.write_all(&buffer[..n]);
            let _ = sink.flush();
        }
        all
    }
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let out = std::thread::spawn(move || tee(stdout, std::io::stdout()));
    let err = std::thread::spawn(move || tee(stderr, std::io::stderr()));
    let status = child.wait().expect("wait java");
    let (out, err) = (out.join().unwrap(), err.join().unwrap());
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    (code, out, err)
}

fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    let name = path.file_name().unwrap().to_string_lossy();
    let temporary = path.with_file_name(format!(".{name}.{}", std::process::id()));
    fs::write(&temporary, data)?;
    fs::rename(&temporary, path)
}

fn replace_all(data: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    if from.is_empty() || data.len() < from.len() {
        return data.to_vec();
    }
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(data[i]);
            i += 1;
        }
    }
    out
}

/// Rewrites `(\.d/\w+)\.\d+\.jta` to `$1.N.jta`.
fn normalize_jta(data: &[u8]) -> Vec<u8> {
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut out = Vec::with_capacity(data.len());
    let mut copied = 0;
    let mut i = 0;
    while let Some(found) = find(&data[i..], b".jta") {
        let end = i + found;
        let digits = data[..end]
            .iter()
            .rev()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let dot = end - digits;
        if digits > 0 && dot > 0 && data[dot - 1] == b'.' {
            let words = data[..dot - 1].iter().rev().take_while(|b| word(**b)).count();
            let start = dot - 1 - words;
            if words > 0 && start >= 3 && &data[start - 3..start] == b".d/" {
                out.extend_from_slice(&data[copied..dot]);
                out.push(b'N');
                copied = end;
            }
        }
        i = end + 4;
    }
    out.extend_from_slice(&data[copied..]);
    out
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
