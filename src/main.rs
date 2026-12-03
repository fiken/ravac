mod annotation;
mod classfile;
mod classpath;
mod compile;
mod constant;
mod output;
mod signature;
mod syntax;

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
};
use syntax::{Class, Result};

const USAGE: &str = "usage: ravac [-parameters] [-d directory] [-cp classpath] [--system jdk-home] Class.java [Other.java ...]";

fn check_filename(path: &Path, class: &Class) -> Result<()> {
    if class.flags & syntax::PUBLIC != 0 || class.name.ends_with("/package-info") {
        let name = class.name.rsplit('/').next().unwrap();
        if path.file_name() != Some(std::ffi::OsStr::new(&format!("{name}.java"))) {
            return Err(format!("public class {name} must be in {name}.java"));
        }
    }
    Ok(())
}

fn map_source_files<T: Send>(
    count: usize,
    process: impl Fn(usize) -> Result<T> + Sync,
) -> Result<Vec<T>> {
    let collect = |start, end| (start..end).map(&process).collect::<Result<Vec<_>>>();
    if count < 64 {
        return collect(0, count);
    }
    let workers = thread::available_parallelism().map_or(1, |n| n.get());
    let chunk = count.div_ceil(workers).max(32);
    if chunk >= count {
        return collect(0, count);
    }
    thread::scope(|scope| {
        let mut handles = Vec::new();
        let mut start = 0;
        while count - start > chunk {
            let worker =
                thread::Builder::new().spawn_scoped(scope, move || collect(start, start + chunk));
            let Ok(handle) = worker else { break };
            handles.push(handle);
            start += chunk;
        }
        let tail = collect(start, count);
        let mut output = Vec::with_capacity(count);
        for handle in handles {
            output.extend(handle.join().expect("source worker panicked")?);
        }
        output.extend(tail?);
        Ok(output)
    })
}

fn run() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let mut dest = PathBuf::from(".");
    let mut inputs = vec![];
    let mut emit_parameters = false;
    let mut paths = Vec::new();
    let mut platform = env::var_os("JAVA_HOME").map(PathBuf::from);
    while let Some(arg) = args.next() {
        if arg == "-d" {
            dest = args.next().ok_or(USAGE)?.into();
        } else if arg == "-parameters" {
            emit_parameters = true;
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
    if let Some(home) = platform {
        paths.extend(classpath::platform_paths(&home)?);
    }
    let mut libraries = classpath::Classes::new(paths, emit_parameters);
    let texts = map_source_files(inputs.len(), |i| {
        let path = &inputs[i];
        fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(syntax::unicode::translate)
            .map_err(|err| format!("{}: {err}", path.display()))
    })?;
    let (sources, declarations): (Vec<_>, Vec<_>) = map_source_files(inputs.len(), |i| {
        let source = syntax::Source::new(&texts[i])
            .map_err(|err| format!("{}: {err}", inputs[i].display()))?;
        let declarations = source.declarations();
        Ok((source, declarations))
    })?
    .into_iter()
    .unzip();
    let flags: std::collections::HashMap<_, _> = declarations
        .iter()
        .flatten()
        .map(|d| (d.name.as_str(), d.flags))
        .collect();
    let type_flags = |classes: &classpath::Classes, name: &str| {
        if let Some(&value) = flags.get(name) {
            Ok(Some(value))
        } else {
            Ok(classes.find(name)?.map(|c| c.flags))
        }
    };
    let direct = syntax::Lookup {
        project: &|_, _| Ok(None),
        flags: &|name| type_flags(&libraries, name),
        member: &|owner, name| {
            let binary = format!("{owner}${name}");
            Ok(type_flags(&libraries, &binary)?.map(|_| binary))
        },
    };
    let mut headers = std::collections::HashMap::new();
    for (source, decls) in sources.iter().zip(&declarations) {
        source.hierarchy(decls, &direct, &mut headers);
    }
    libraries.index_sources(&declarations, headers);
    let lookup = syntax::Lookup {
        project: &|ty, owner| compile::as_super(&libraries, ty, owner),
        flags: &|name| type_flags(&libraries, name),
        member: &|o, n| libraries.member_type(o, n),
    };
    let mut units = vec![];
    let mut origins = vec![];
    let mut errors = Vec::new();
    let index_local = |class: &Class| libraries.index_local_parents(class);
    for (source, path) in sources.into_iter().zip(&inputs) {
        match source.parse(&lookup, &index_local).and_then(|group| {
            for top in group.iter().filter(|c| c.enclosing.is_none()) {
                check_filename(path, top)?;
            }
            Ok(group)
        }) {
            Ok(group) => {
                origins.extend(std::iter::repeat_n(path, group.len()));
                units.extend(group);
            }
            Err(err) => errors.push(format!("{}: {err}", path.display())),
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    drop(flags);
    drop(declarations);
    drop(texts);
    let classes = libraries.bind(&units)?;
    compile::resolve_constants(&units, &classes)?;
    let mut files = vec![];
    for (class, path) in units.iter().zip(origins) {
        if class.anonymous.is_some() {
            continue;
        }
        match compile::compile(class, &classes) {
            Ok(bytes) => files.push((dest.join(format!("{}.class", class.name)), bytes)),
            Err(err) => errors.push(format!("{}: {err}", path.display())),
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    for class in units {
        if let Some(anonymous) = class.anonymous {
            let bytes = anonymous
                .bytecode
                .into_inner()
                .ok_or_else(|| format!("uncompiled anonymous class {}", class.name))?;
            files.push((dest.join(format!("{}.class", class.name)), bytes));
        }
    }
    output::write_classes(&files)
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
