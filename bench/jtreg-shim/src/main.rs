//! Native stand-ins for jtreg's `bin/javac` and `bin/java` (see bench/openjdk_jtreg.py).
//! They live at `<out>/jdk/bin/` and read `<out>/shim.conf`.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

mod memo;
mod tools;

fn main() {
    let exe = std::env::current_exe().expect("current_exe");
    let out = exe.ancestors().nth(3).expect("<out>/jdk/bin/javac").to_path_buf();
    let conf: HashMap<String, String> = fs::read_to_string(out.join("shim.conf"))
        .expect("shim.conf")
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let tool = exe.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    std::process::exit(match tool {
        _ if conf.get("mode").is_some_and(|m| m == "tools") => tools::run(&out, tool, &conf, arguments),
        "java" => memo::java(&out, &conf, arguments),
        _ => compiler(&out, &conf, arguments),
    });
}

fn compiler(out: &Path, conf: &HashMap<String, String>, original: Vec<String>) -> i32 {
    let home = PathBuf::from(&conf["home"]);
    let mut arguments = Vec::new();
    for arg in &original {
        match arg.strip_prefix('@').filter(|f| Path::new(f).is_file()) {
            Some(file) => arguments.extend(read_lines(file)),
            None => arguments.push(arg.clone()),
        }
    }
    let test = arguments
        .iter()
        .filter_map(|a| a.strip_prefix("-J-Dtest.name="))
        .next_back()
        .map(str::to_string);
    if test.is_none()
        && let Some(i) = arguments.iter().position(|a| a == "-d")
        && let Some(dest) = arguments.get(i + 1)
    {
        let dest = fs::canonicalize(dest).unwrap_or_else(|_| PathBuf::from(dest));
        let infrastructure = fs::canonicalize(out)
            .unwrap_or(out.to_path_buf())
            .join("work/extraPropDefns");
        if dest.parent() == Some(infrastructure.as_path()) {
            let javac = home.join("bin/javac");
            if let Some(store) = conf.get("store").filter(|s| !s.is_empty()) {
                return memo::infrastructure(
                    out,
                    &home,
                    Path::new(store),
                    &javac,
                    &original,
                    &arguments,
                    &dest,
                );
            }
            let err = Command::new(javac).args(&original).exec();
            panic!("exec javac: {err}");
        }
    }
    mark_memo_ancestors(&out.join("memo-active"));
    let log = out.join("calls.jsonl");
    let test_json = test.as_deref().map_or("null".to_string(), json_string);
    let args_json = arguments
        .iter()
        .map(|a| json_string(a))
        .collect::<Vec<_>>()
        .join(",");
    record(
        &log,
        &format!("{{\"event\":\"start\",\"test\":{test_json},\"args\":[{args_json}]}}"),
    );
    let before = children_cpu();
    let started = Instant::now();
    let result = Command::new(&conf["ravac"])
        .args(&arguments)
        .env("JAVA_HOME", &home)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn ravac");
    let _ = std::io::stderr().write_all(&result.stderr);
    let diagnostic = String::from_utf8_lossy(&result.stderr);
    let returncode = result
        .status
        .code()
        .unwrap_or_else(|| -result.status.signal().unwrap_or(0));
    let own = diagnostic.strip_prefix("error: ").unwrap_or(&diagnostic);
    let status = if returncode == 1
        && (own.starts_with("ravac: unsupported option") || own.starts_with("ravac: usage:"))
    {
        2
    } else if !(0..=4).contains(&returncode) {
        4
    } else {
        returncode
    };
    let seconds = started.elapsed().as_secs_f64();
    let cpu = children_cpu() - before;
    let diagnostic: String = diagnostic.chars().take(1200).collect();
    record(
        &log,
        &format!(
            "{{\"event\":\"finish\",\"test\":{test_json},\"returncode\":{returncode},\"jtreg_code\":{status},\
             \"diagnostic\":{},\"seconds\":{seconds:.3},\"cpu\":{cpu:.3}}}",
            json_string(&diagnostic)
        ),
    );
    status
}

fn read_lines(file: &str) -> Vec<String> {
    let text = fs::read(file).expect("argument file");
    String::from_utf8_lossy(&text)
        .lines()
        .map(str::to_string)
        .collect()
}

/// Marks every enclosing memoized Java run, whose result now depends on ravac.
fn mark_memo_ancestors(active: &Path) {
    let Ok(mut entries) = fs::read_dir(active) else {
        return;
    };
    if entries.next().is_none() {
        return;
    }
    let mut pid = std::process::id() as i32;
    while pid > 1 {
        if active.join(pid.to_string()).exists() {
            let _ = fs::File::create(active.join(format!("{pid}.ravac")));
        }
        pid = parent(pid).unwrap_or(1);
    }
}

#[cfg(target_os = "macos")]
fn parent(pid: i32) -> Option<i32> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let n = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (n == size).then_some(info.pbi_ppid as i32)
}

#[cfg(target_os = "linux")]
fn parent(pid: i32) -> Option<i32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

fn children_cpu() -> f64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage) };
    let secs = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    secs(usage.ru_utime) + secs(usage.ru_stime)
}

pub(crate) fn record(log: &Path, line: &str) {
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o644)
        .open(log)
        .expect("log");
    let _ = file.write_all(format!("{line}\n").as_bytes());
}

fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' '..='~' => out.push(c),
            _ => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
        }
    }
    out.push('"');
    out
}
