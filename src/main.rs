mod annotation;
mod classfile;
mod classpath;
mod compile;
mod syntax;

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::ExitCode,
};
use syntax::{Class, Result};

const USAGE: &str =
    "usage: ravac [-d directory] [-cp classpath] [--system jdk-home] Class.java [Other.java ...]";

fn read(path: &Path) -> Result<Class> {
    let source = fs::read_to_string(path).map_err(|err| err.to_string())?;
    let class = syntax::parse(&source)?;
    if class.flags & syntax::PUBLIC != 0 || class.name.ends_with("/package-info") {
        let name = class.name.rsplit('/').next().unwrap();
        if path.file_name() != Some(std::ffi::OsStr::new(&format!("{name}.java"))) {
            return Err(format!("public class {name} must be in {name}.java"));
        }
    }
    Ok(class)
}

fn run() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let mut dest = PathBuf::from(".");
    let mut inputs = vec![];
    let mut paths = Vec::new();
    let mut platform = env::var_os("JAVA_HOME").map(PathBuf::from);
    while let Some(arg) = args.next() {
        if arg == "-d" {
            dest = args.next().ok_or(USAGE)?.into();
        } else if arg == "-cp" || arg == "-classpath" || arg == "--class-path" {
            paths = env::split_paths(&args.next().ok_or(USAGE)?).collect();
        } else if arg == "--system" {
            platform = Some(PathBuf::from(args.next().ok_or(USAGE)?));
        } else if arg == "--help" || arg == "-h" {
            println!("{USAGE}");
            return Ok(());
        } else if arg.to_string_lossy().starts_with('-') {
            return Err(format!(
                "unsupported option '{}'\n{USAGE}",
                arg.to_string_lossy()
            ));
        } else {
            inputs.push(PathBuf::from(arg));
        }
    }
    if inputs.is_empty() {
        return Err(USAGE.into());
    }
    let mut units = vec![];
    for path in &inputs {
        units.push(read(path).map_err(|err| format!("{}: {err}", path.display()))?);
    }
    if let Some(home) = platform {
        paths.extend(classpath::platform_paths(&home)?);
    }
    let classes = classpath::Classes::new(&units, paths)?;
    let mut files = vec![];
    for (class, path) in units.iter().zip(&inputs) {
        let bytes = compile::compile(class, &classes)
            .map_err(|err| format!("{}: {err}", path.display()))?;
        files.push((dest.join(format!("{}.class", class.name)), bytes));
    }
    for (path, bytes) in files {
        let save = || -> std::io::Result<()> {
            fs::create_dir_all(path.parent().unwrap())?;
            let temp = path.with_extension(format!("class.{}.tmp", std::process::id()));
            fs::write(&temp, bytes)?;
            fs::rename(temp, &path)
        };
        save().map_err(|err| format!("{}: {err}", path.display()))?;
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ravac: {error}");
            ExitCode::FAILURE
        }
    }
}
