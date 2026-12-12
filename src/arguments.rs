use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::ExitCode;
use std::{env, fs, io};

pub(super) fn read() -> Result<(Vec<OsString>, Vec<OsString>), ExitCode> {
    let mut vm = Vec::new();
    let cli = env::args_os().skip(1);
    let mut compiler = Vec::with_capacity(cli.len());
    let mut argument_files = false;
    let mut class_path = false;
    for mut arg in cli {
        if let Some(option) = arg.as_encoded_bytes().strip_prefix(b"-J") {
            if option.is_empty() {
                eprintln!("Error: The -J option should not be followed by a space.");
                return Err(ExitCode::FAILURE);
            }
            // The ASCII prefix ends at an encoding boundary.
            vm.push(unsafe { OsStr::from_encoded_bytes_unchecked(option) }.to_owned());
        } else {
            argument_files |= arg.as_encoded_bytes().starts_with(b"@");
            if class_path {
                arg = expand_wildcards(&arg);
                class_path = false;
            } else if let Some(value) = arg.to_str().and_then(|s| s.strip_prefix("--class-path=")) {
                let mut option = OsString::from("--class-path=");
                option.push(expand_wildcards(OsStr::new(value)));
                arg = option;
            } else {
                class_path = matches!(arg.to_str(), Some("-cp" | "-classpath" | "--class-path"));
            }
            compiler.push(arg);
        }
    }
    crate::console::configure(&vm);
    crate::messages::configure(&vm);
    if compiler.is_empty() {
        crate::console::usage();
        return Err(ExitCode::from(2));
    }
    let options = env::var_os("JDK_JAVAC_OPTIONS");
    if !argument_files && options.is_none() {
        return Ok((compiler, vm));
    }
    let mut args = Vec::with_capacity(compiler.len());
    if let Some(options) = options {
        for arg in environment("JDK_JAVAC_OPTIONS", &options.to_string_lossy())? {
            expand(arg.into(), &mut args)?;
        }
    }
    for arg in compiler {
        expand(arg, &mut args)?;
    }
    Ok((args, vm))
}

pub(super) fn default_class_path() -> OsString {
    env::var_os("CLASSPATH").map_or_else(|| ".".into(), |value| expand_wildcards(&value))
}

// The JDK launcher expands wildcards before javac reads @files and JDK_JAVAC_OPTIONS.
fn expand_wildcards(value: &OsStr) -> OsString {
    if !value.as_encoded_bytes().contains(&b'*') {
        return value.to_owned();
    }
    let mut paths = vec![];
    for path in env::split_paths(value) {
        let start = paths.len();
        if path.ends_with("*") && !path.exists() {
            let parent = path.parent().unwrap_or(Path::new(""));
            let dir = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let file = parent.join(entry.file_name());
                    // The launcher skips names that would split the path.
                    if matches!(
                        file.extension().and_then(OsStr::to_str),
                        Some("jar" | "JAR")
                    ) && env::join_paths([&file]).is_ok()
                    {
                        paths.push(file);
                    }
                }
            }
        }
        if paths.len() == start {
            paths.push(path);
        }
    }
    env::join_paths(paths).unwrap_or_else(|_| value.to_owned())
}

fn expand(arg: OsString, args: &mut Vec<OsString>) -> Result<(), ExitCode> {
    let bytes = arg.as_encoded_bytes();
    if bytes.len() <= 1 || bytes[0] != b'@' {
        args.push(arg);
        return Ok(());
    }
    // The ASCII prefix ends at an encoding boundary on every platform.
    let rest = unsafe { OsStr::from_encoded_bytes_unchecked(&bytes[1..]) };
    if bytes[1] == b'@' {
        args.push(rest.to_owned());
    } else {
        let path = Path::new(rest);
        let contents = fs::read_to_string(path).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                let key = "compiler.err.file.not.found";
                diagnosticln!("{}", crate::messages::error_line(false, key, &[&path.display()]));
            } else {
                diagnosticln!("error: cannot read {}: {err}", path.display());
            }
            ExitCode::from(3)
        })?;
        file_arguments(&contents, args);
    }
    Ok(())
}

pub(super) fn runtime_module_options(
    launcher: &[OsString],
) -> Result<Vec<(String, String)>, ExitCode> {
    let vm_env = |variable| {
        env::var(variable)
            .ok()
            .map_or_else(|| Ok(Vec::new()), |s| environment(variable, &s))
    };
    let mut options = Vec::new();
    for (args, launcher_options) in [
        (vm_env("JAVA_TOOL_OPTIONS")?, false),
        (
            launcher
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
            true,
        ),
        (vm_env("_JAVA_OPTIONS")?, false),
    ] {
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let (name, inline) = arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(n, v)| (n, Some(v)));
            let key = match name {
                "-p" => "--module-path",
                "--add-modules"
                | "--module-path"
                | "--add-exports"
                | "--patch-module"
                | "--limit-modules"
                | "--upgrade-module-path" => name,
                _ => continue,
            };
            if !launcher_options && inline.is_none() || name == "-p" && inline.is_some() {
                eprintln!(
                    "Unrecognized option: {arg}\nError: Could not create the Java Virtual Machine.\nError: A fatal exception has occurred. Program will exit."
                );
                return Err(ExitCode::FAILURE);
            }
            let value = inline.map(str::to_owned).or_else(|| args.next());
            if launcher_options && value.as_deref().is_none_or(str::is_empty) {
                let expected = if inline.is_none()
                    && matches!(key, "--module-path" | "--upgrade-module-path")
                {
                    "module path specification"
                } else {
                    "modules to be specified"
                };
                eprintln!("Error: {arg} requires {expected}");
                return Err(ExitCode::FAILURE);
            }
            let mut value = value.unwrap();
            if key == "--add-modules" {
                value = value
                    .split(',')
                    .filter(|s| !s.is_empty() && *s != "ALL-DEFAULT")
                    .collect::<Vec<_>>()
                    .join(",");
                if value.is_empty() {
                    continue;
                }
            }
            options.push((key.to_owned(), value));
        }
    }
    Ok(options)
}

fn space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n' | '\x0c')
}

fn environment(variable: &str, options: &str) -> Result<Vec<String>, ExitCode> {
    let mut args = vec![];
    if options.trim_matches(|ch| ch <= ' ').is_empty() {
        return Ok(args);
    }
    let mut chars = options.chars().peekable();
    let mut value = String::new();
    let mut quote = None;
    while let Some(ch) = chars.next() {
        if matches!(ch, '\'' | '"') && quote.is_none() {
            quote = Some(ch);
        } else if quote == Some(ch) {
            quote = None;
        } else if space(ch) && quote.is_none() {
            args.push(std::mem::take(&mut value));
            while chars.next_if(|c| space(*c)).is_some() {}
        } else {
            value.push(ch);
        }
    }
    if quote.is_some() {
        let key = "compiler.err.unmatched.quote";
        let line = crate::messages::error_line(false, key, &[&variable]);
        diagnosticln!("{line}\n{}", crate::messages::usage());
        return Err(ExitCode::from(2));
    }
    if !value.is_empty() {
        args.push(value);
    }
    Ok(args)
}

fn file_arguments(contents: &str, args: &mut Vec<OsString>) {
    let mut chars = contents.chars().peekable();
    while let Some(&first) = chars.peek() {
        if space(first) {
            chars.next();
            continue;
        }
        if first == '#' {
            chars
                .by_ref()
                .take_while(|c| !matches!(c, '\r' | '\n'))
                .for_each(drop);
            continue;
        }
        let mut value = String::new();
        let mut quote = None;
        while let Some(ch) = chars.next() {
            match ch {
                '\n' | '\r' => break,
                _ if space(ch) && quote.is_none() => break,
                '\'' | '"' if quote.is_none() => quote = Some(ch),
                _ if Some(ch) == quote => quote = None,
                '\\' if quote.is_some() => match chars.next() {
                    Some('\r' | '\n') => while chars.next_if(|c| space(*c)).is_some() {},
                    Some('n') => value.push('\n'),
                    Some('r') => value.push('\r'),
                    Some('t') => value.push('\t'),
                    Some('f') => value.push('\x0c'),
                    c => value.push(c.unwrap_or('\u{ffff}')),
                },
                c => value.push(c),
            }
        }
        args.push(value.into());
    }
}

#[test]
fn class_path_wildcards_expand_only_jar_files_in_place() {
    let dir = env::temp_dir().join(format!("ravac-wildcard-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    for name in ["lib.JAR", "other.Jar", "other.zip", "Other.class"] {
        fs::write(dir.join(name), []).unwrap();
    }
    if cfg!(unix) {
        fs::write(dir.join("a:b.jar"), []).unwrap();
    }
    let paths = |middle: &str| {
        env::join_paths([dir.join("before"), dir.join(middle), dir.join("after")]).unwrap()
    };
    let expanded = expand_wildcards(&paths("*"));
    let unmatched = expand_wildcards(&paths("missing/*"));
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(expanded, paths("lib.JAR"));
    assert_eq!(unmatched, paths("missing/*"));
}
