use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::ExitCode;
use std::{env, fs, io};

pub(super) fn read() -> Result<Vec<OsString>, ExitCode> {
    let cli = env::args_os().skip(1);
    let mut args = Vec::with_capacity(cli.len());
    if cli.len() == 0 {
        return Ok(args);
    }
    if let Some(options) = env::var_os("JDK_JAVAC_OPTIONS") {
        for arg in environment(&options.to_string_lossy())? {
            expand(arg.into(), &mut args)?;
        }
    }
    for arg in cli {
        expand(arg, &mut args)?;
    }
    Ok(args)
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
                eprintln!("error: file not found: {}", path.display());
            } else {
                eprintln!("error: cannot read {}: {err}", path.display());
            }
            ExitCode::from(3)
        })?;
        file_arguments(&contents, args);
    }
    Ok(())
}

fn space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n' | '\x0c')
}

fn environment(options: &str) -> Result<Vec<String>, ExitCode> {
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
        eprintln!(
            "error: unmatched quote in environment variable JDK_JAVAC_OPTIONS\nUsage: javac <options> <source files>\nuse --help for a list of possible options"
        );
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
