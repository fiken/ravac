//! Replays JDK tool runs (`javac`, `java`, `javap`) of Cargo tests whose inputs are unchanged.
//!
//! Each test works in a temporary directory `ravac-<name>-<pid>`. A run is replayed when its
//! arguments, environment and every file in that directory and in other paths it names match a
//! stored run. Its output, exit code and file changes in the directory are replayed. Runs that
//! name a path outside the directory that may be an output, and Java runs that patch modules
//! (ravac's annotation processing host), always run.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::UNIX_EPOCH;

const VERSION: &str = "1";
const LIMIT: u64 = 64 << 20;
const MAX_FILES: usize = 20_000;
const ENV: [&str; 9] = [
    "CLASSPATH",
    "JDK_JAVA_OPTIONS",
    "JDK_JAVAC_OPTIONS",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "JAVA_HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
];

pub fn run(base: &Path, tool: &str, conf: &HashMap<String, String>, arguments: Vec<String>) -> i32 {
    let home = PathBuf::from(&conf["home"]);
    let real = home.join("bin").join(tool);
    let exec = || -> ! {
        let err = Command::new(&real).args(&arguments).exec();
        panic!("exec {tool}: {err}");
    };
    let store = PathBuf::from(&conf["store"]);
    match prepare(base, &home, tool, &arguments) {
        Some(run) => run.go(&real, &arguments, &store, &base.join("tools.jsonl")),
        None => {
            if matches!(tool, "javac" | "java" | "javap") {
                crate::record(&base.join("tools.jsonl"), r#"{"event":"skip"}"#);
            }
            exec()
        }
    }
}

struct Run {
    /// The workspace as the test names it, under `TMPDIR`; tools print paths in this form or below `/private`.
    raw: Vec<u8>,
    root: PathBuf,
    name: Vec<u8>,
    key: String,
}

fn prepare(base: &Path, home: &Path, tool: &str, arguments: &[String]) -> Option<Run> {
    if !matches!(tool, "javac" | "java" | "javap") {
        return None;
    }
    let mut expanded = Vec::new();
    for arg in arguments {
        match arg.strip_prefix('@') {
            Some(file) => expanded.extend(
                fs::read_to_string(file)
                    .ok()?
                    .split_whitespace()
                    .map(String::from),
            ),
            None => expanded.push(arg.clone()),
        }
    }
    if tool == "java"
        && expanded.iter().any(|a| {
            matches!(a.as_str(), "--patch-module" | "-m" | "--module") || a.starts_with("--patch-module=")
        })
    {
        return None;
    }
    let cwd = std::env::current_dir().ok()?;
    let temp = fs::canonicalize(std::env::temp_dir()).ok()?;
    let env: BTreeMap<String, String> = ENV
        .iter()
        .filter_map(|k| Some((k.to_string(), std::env::var(k).ok()?)))
        .collect();
    let workspace = |path: &Path| -> Option<PathBuf> {
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let rel = path.strip_prefix(&temp).ok()?;
        let first = rel.components().next()?.as_os_str().to_str()?;
        first.starts_with("ravac-").then(|| temp.join(first))
    };
    let in_cwd = workspace(&cwd).is_some();
    let mut paths = Vec::new();
    for text in expanded.iter().chain(env.values()) {
        for part in text.split(['=', ':', ',']).filter(|p| !p.is_empty()) {
            if part.starts_with('/') {
                paths.push(part.to_string());
            } else if !in_cwd && !part.starts_with('-') && cwd.join(part).exists() {
                paths.push(cwd.join(part).to_string_lossy().into_owned());
            }
        }
    }
    let root = workspace(&cwd).or_else(|| paths.iter().find_map(|p| workspace(Path::new(p))))?;
    let raw = std::env::temp_dir()
        .join(root.file_name()?)
        .to_string_lossy()
        .into_owned()
        .into_bytes();
    let stem = root
        .file_name()?
        .to_str()?
        .trim_end_matches(|c: char| c.is_ascii_digit());
    let name = format!("<TMP>/{stem}N").into_bytes();
    let normalize = |text: &str| -> Vec<u8> { replace(text.as_bytes(), &raw, &name) };
    let fixed = [home.to_path_buf(), base.to_path_buf()];
    let mut key = Sha256::new();
    let mut field = |data: &[u8]| {
        key.update((data.len() as u64).to_le_bytes());
        key.update(data);
    };
    field(VERSION.as_bytes());
    field(tool.as_bytes());
    field(&fs::read(home.join("release")).ok()?);
    for arg in arguments {
        field(&normalize(arg));
    }
    field(&normalize(&cwd.to_string_lossy()));
    for (k, v) in &env {
        field(k.as_bytes());
        field(&normalize(v));
    }
    let inside = |p: &Path| workspace(p).is_some_and(|r| r == root);
    let mut inputs: Vec<PathBuf> = vec![root.clone()];
    for path in paths.iter().map(PathBuf::from) {
        if inside(&path) || fixed.iter().any(|f| path.starts_with(f)) {
            continue;
        }
        let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if fixed.iter().any(|f| canonical.starts_with(f)) || home.starts_with(&canonical) {
            continue;
        }
        if !(canonical.is_file() || tool == "javap" && canonical.is_dir() || is_input_dir(&expanded, &path))
        {
            return None;
        }
        inputs.push(path);
    }
    for input in inputs {
        field(&normalize(&input.to_string_lossy()));
        let files = walk(&input)?;
        field(&files.len().to_le_bytes());
        for rel in files {
            field(rel.as_bytes());
            field(&Sha256::digest(fs::read(input.join(&rel)).ok()?));
        }
    }
    Some(Run {
        raw,
        root,
        name,
        key: hex(&key.finalize()),
    })
}

/// A directory outside the workspace is only accepted on a search path, which tools only read.
fn is_input_dir(arguments: &[String], path: &Path) -> bool {
    const SEARCH: [&str; 10] = [
        "-cp",
        "-classpath",
        "--class-path",
        "-sourcepath",
        "--source-path",
        "-p",
        "--module-path",
        "--processor-path",
        "-processorpath",
        "--upgrade-module-path",
    ];
    let text = path.to_string_lossy();
    path.is_dir()
        && arguments
            .windows(2)
            .any(|w| SEARCH.contains(&w[0].as_str()) && w[1].split(':').any(|p| p == text))
}

impl Run {
    fn go(&self, real: &Path, arguments: &[String], store: &Path, log: &Path) -> i32 {
        let entry = store.join("tools").join(&self.key[..2]).join(&self.key);
        if let Ok(data) = fs::read(&entry)
            && let Ok(stored) = serde_json::from_slice::<Value>(&data)
            && let Some(code) = self.replay(&stored, store)
        {
            crate::record(log, &json!({"event": "hit", "key": self.key}).to_string());
            return code;
        }
        let before = snapshot(&self.root);
        let output = Command::new(real)
            .args(arguments)
            .stdin(Stdio::inherit())
            .output()
            .unwrap_or_else(|e| panic!("{}: {e}", real.display()));
        let _ = std::io::stdout().write_all(&output.stdout);
        let _ = std::io::stderr().write_all(&output.stderr);
        let Some(code) = output.status.code() else {
            return 128;
        };
        let stored = self
            .save(&entry, store, code, &output.stdout, &output.stderr, &before)
            .unwrap_or(false);
        crate::record(
            log,
            &json!({"event": "miss", "key": self.key, "stored": stored}).to_string(),
        );
        code
    }

    fn denormalize(&self, data: &[u8]) -> Vec<u8> {
        replace(data, &self.name, &self.raw)
    }

    fn replay(&self, entry: &Value, store: &Path) -> Option<i32> {
        let blob = |name: &Value| fs::read(store.join("blobs").join(name.as_str()?)).ok();
        let stdout = blob(&entry["stdout"])?;
        let stderr = blob(&entry["stderr"])?;
        let mut writes = Vec::new();
        for item in entry["effects"].as_array()? {
            writes.push((item[0].as_str()?, blob(&item[1])?, item[2].as_u64()? as u32));
        }
        for rel in entry["deleted"].as_array()? {
            let _ = fs::remove_file(self.root.join(rel.as_str()?));
        }
        for (rel, data, mode) in writes {
            let target = self.root.join(rel);
            fs::create_dir_all(target.parent()?).ok()?;
            fs::write(&target, data).ok()?;
            fs::set_permissions(&target, fs::Permissions::from_mode(mode)).ok()?;
        }
        let _ = std::io::stdout().write_all(&self.denormalize(&stdout));
        let _ = std::io::stderr().write_all(&self.denormalize(&stderr));
        Some(entry["code"].as_i64()? as i32)
    }

    fn save(
        &self,
        entry: &Path,
        store: &Path,
        code: i32,
        stdout: &[u8],
        stderr: &[u8],
        before: &HashMap<String, (u64, i128)>,
    ) -> std::io::Result<bool> {
        let after = snapshot(&self.root);
        let mut changed: Vec<_> = after
            .iter()
            .filter(|(rel, st)| before.get(*rel) != Some(st))
            .collect();
        changed.sort();
        if changed.iter().map(|(_, st)| st.0).sum::<u64>() > LIMIT {
            return Ok(false);
        }
        let put = |data: &[u8]| -> std::io::Result<String> {
            let name = hex(&Sha256::digest(data));
            let path = store.join("blobs").join(&name);
            if !path.exists() {
                atomic_write(&path, data)?;
            }
            Ok(name)
        };
        let normalized = |data: &[u8]| replace(data, &self.raw, &self.name);
        let mut effects = Vec::new();
        for (rel, _) in changed {
            let path = self.root.join(rel);
            let mode = fs::metadata(&path)?.mode() & 0o777;
            effects.push(json!([rel, put(&fs::read(&path)?)?, mode]));
        }
        let mut deleted: Vec<_> = before.keys().filter(|k| !after.contains_key(*k)).collect();
        deleted.sort();
        let data = json!({
            "code": code,
            "stdout": put(&normalized(stdout))?,
            "stderr": put(&normalized(stderr))?,
            "effects": effects,
            "deleted": deleted,
        });
        atomic_write(entry, data.to_string().as_bytes())?;
        Ok(true)
    }
}

fn walk(root: &Path) -> Option<Vec<String>> {
    if root.is_file() {
        return Some(vec![String::new()]);
    }
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let path = entry.path();
            if path.is_dir() {
                stack.push((path, rel));
            } else if path.is_file() {
                out.push(rel);
            }
            if out.len() > MAX_FILES {
                return None;
            }
        }
    }
    out.sort();
    Some(out)
}

fn snapshot(root: &Path) -> HashMap<String, (u64, i128)> {
    walk(root)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|rel| {
            let st = fs::metadata(root.join(&rel)).ok()?;
            let mtime = st.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos() as i128;
            Some((rel, (st.len(), mtime)))
        })
        .collect()
}

fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    let name = path.file_name().unwrap().to_string_lossy();
    let temporary = path.with_file_name(format!(".{name}.{}", std::process::id()));
    fs::write(&temporary, data)?;
    fs::rename(&temporary, path)
}

fn replace(data: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    if from.is_empty() {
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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
