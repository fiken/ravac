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

const USAGE: &str = "usage: ravac [-parameters] [-XDrawDiagnostics] [-d directory] [-cp classpath] [--add-modules modules] [--add-exports module/package=targets] [--system jdk-home] Class.java [Other.java ...]";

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

fn run() -> Result<ExitCode> {
    let mut args = env::args_os().skip(1);
    let mut dest = PathBuf::from(".");
    let mut inputs = vec![];
    let mut draw_diagnostics = false;
    let mut emit_parameters = false;
    let mut module_options = classpath::ModuleOptions::default();
    let mut paths = Vec::new();
    let mut platform = env::var_os("JAVA_HOME").map(PathBuf::from);
    while let Some(arg) = args.next() {
        if arg == "-d" {
            dest = args.next().ok_or(USAGE)?.into();
        } else if arg == "-XDrawDiagnostics" {
            draw_diagnostics = true;
        } else if arg == "-parameters" {
            emit_parameters = true;
        } else if arg == "-cp" || arg == "-classpath" || arg == "--class-path" {
            paths = env::split_paths(&args.next().ok_or(USAGE)?).collect();
        } else if let Some((option, value)) = arg.to_str().and_then(|s| {
            let (key, value) = s.split_once('=').map_or((s, None), |(k, v)| (k, Some(v)));
            matches!(key, "--add-modules" | "--add-exports").then_some((key, value))
        }) {
            let value = match value {
                Some(v) => v.to_owned(),
                None => args.next().ok_or(USAGE)?.into_string().map_err(|_| USAGE)?,
            };
            if option == "--add-modules" {
                module_options.roots.push(value);
            } else {
                module_options.exports.push(value);
            }
        } else if arg == "--system" {
            platform = Some(PathBuf::from(args.next().ok_or(USAGE)?));
        } else if arg == "--help" || arg == "-h" {
            println!("{USAGE}");
            return Ok(ExitCode::SUCCESS);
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
    let system = platform
        .as_deref()
        .map(classpath::platform_paths)
        .transpose()?
        .unwrap_or_default();
    let mut libraries = classpath::Classes::new(
        paths,
        system,
        module_options,
        draw_diagnostics,
        emit_parameters,
    )?;
    let texts = map_source_files(inputs.len(), |i| {
        let path = &inputs[i];
        fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(syntax::unicode::translate)
            .map_err(|err| format!("{}: {err}", path.display()))
    })?;
    let (sources, declarations): (Vec<_>, Vec<_>) = map_source_files(inputs.len(), |i| {
        let source = syntax::Source::new(&texts[i].text)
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
        check_package: &|p| libraries.check_package(p),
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
        check_package: &|p| libraries.check_package(p),
        project: &|ty, owner| compile::as_super(&libraries, ty, owner),
        flags: &|name| type_flags(&libraries, name),
        member: &|o, n| libraries.member_type(o, n),
    };
    let mut units = vec![];
    let mut origins = vec![];
    let mut errors = Vec::new();
    let index_local = |class: &Class| libraries.index_local_parents(class);
    for (i, source) in sources.into_iter().enumerate() {
        let path = &inputs[i];
        match source.parse(&lookup, &index_local).and_then(|group| {
            for top in group.iter().filter(|c| c.enclosing.is_none()) {
                check_filename(path, top)?;
            }
            Ok(group)
        }) {
            Ok(group) => {
                origins.extend(std::iter::repeat_n(i, group.len()));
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
    let classes = libraries.bind(&units)?;
    let mut count = 0;
    annotation::check_cycles(&units, &classes, |unit, offset, name| {
        let file = origins[unit];
        let (line, column) = texts[file].position(offset);
        let path = &inputs[file];
        if draw_diagnostics {
            let basename = path.file_name().unwrap_or_default().to_string_lossy();
            eprintln!("{basename}:{line}:{column}: compiler.err.cyclic.annotation.element: {name}");
        } else {
            eprintln!(
                "{}:{line}:{column}: cyclic annotation element type {name}",
                path.display()
            );
        }
        count += 1;
    })?;
    if count > 0 {
        eprintln!("{count} error{}", if count == 1 { "" } else { "s" });
        return Ok(ExitCode::FAILURE);
    }
    drop(texts);
    compile::resolve_constants(&units, &classes)?;
    let mut files = vec![];
    for (class, file) in units.iter().zip(origins) {
        let path = &inputs[file];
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
    output::write_classes(&files)?;
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("ravac: {error}");
            ExitCode::FAILURE
        }
    }
}
