use crate::classpath::Classes;
use crate::diagnostics::keys::ExpectedKeys;
use crate::encoding::Encoding;
use crate::syntax::{Class, Lambda, Method, Result, Source, Type, unicode::Translated};
use indexmap::IndexMap;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::PathBuf;

pub(crate) struct LoweredLambda {
    pub expression: Lambda,
    pub method: Method,
    pub captures: usize,
    pub target: Type,
    pub enclosing_span: Option<crate::syntax::MethodSpan>,
}

pub(crate) struct Invocation {
    pub owner: String,
    pub params: Vec<Type>,
    pub result: Type,
    pub erased: Type,
    pub static_member: bool,
}

pub(crate) struct Options {
    pub directory: Option<PathBuf>,
    pub encoding: String,
    pub roots: usize,
    pub bridge_owners: RefCell<HashSet<String>>,
    pub lambdas: RefCell<HashMap<String, IndexMap<usize, LoweredLambda>>>,
    pub calls: RefCell<HashMap<String, HashMap<usize, Invocation>>>,
}

pub(crate) struct Output<'a> {
    options: &'a Options,
    inputs: &'a [PathBuf],
    texts: &'a [Translated],
    sources: &'a [Source<'a>],
    protected: HashSet<PathBuf>,
    raw: bool,
}

impl<'a> Output<'a> {
    pub fn new(
        options: &'a Options,
        inputs: &'a [PathBuf],
        texts: &'a [Translated],
        sources: &'a [Source<'a>],
        raw: bool,
    ) -> Self {
        Self {
            options,
            inputs,
            texts,
            protected: inputs
                .iter()
                .filter_map(|path| path.canonicalize().ok())
                .collect(),
            sources,
            raw,
        }
    }
    pub fn is_root(&self, class: &Class, file: usize) -> bool {
        file < self.options.roots && class.enclosing.is_none() && class.hierarchy_sites.is_some()
    }
    pub fn write<'b>(
        &self,
        roots: impl IntoIterator<Item = (&'b Class, usize)>,
        classes: &Classes<'_>,
        expected: &ExpectedKeys,
    ) -> Result<usize> {
        let mut files = Vec::new();
        let encoding = Encoding::named(&self.options.encoding).unwrap();
        let mut errors = 0;
        for (class, file) in roots.into_iter().filter(|(c, f)| self.is_root(c, *f)) {
            let sites = class.hierarchy_sites.as_ref().unwrap();
            let (package, simple) = class.name.rsplit_once('/').unwrap_or(("", &class.name));
            let path = match &self.options.directory {
                Some(dir) => dir.join(format!("{}.java", class.name)),
                None => format!("{simple}.java").into(),
            };
            if let Ok(target) = path.canonicalize()
                && self.protected.contains(&target)
            {
                let key = "compiler.err.source.cant.overwrite.input.file";
                expected.report(Some(key));
                let (line, column) = self.texts[file].position(sites.declaration);
                let input = &self.inputs[file];
                if self.raw {
                    diagnosticln!(
                        "{}:{line}:{column}: {key}: {}",
                        input.file_name().unwrap_or_default().to_string_lossy(),
                        path.file_name().unwrap_or_default().to_string_lossy()
                    );
                } else {
                    diagnosticln!(
                        "{}:{line}: error: error writing source; cannot overwrite input file {}",
                        input.display(),
                        path.display()
                    );
                    let (original, offset) = self.texts[file].original_position(sites.declaration);
                    if let Some(source) = original.lines().nth(line - 1) {
                        diagnosticln!("{source}");
                        let prefix: String = original
                            .encode_utf16()
                            .take(offset)
                            .collect::<Vec<_>>()
                            .rsplit(|c| matches!(c, 10 | 13))
                            .next()
                            .unwrap_or_default()
                            .iter()
                            .copied()
                            .map(|ch| if ch == 9 { '\t' } else { ' ' })
                            .collect();
                        diagnosticln!("{prefix}^");
                    }
                }
                errors += 1;
                break;
            }
            let printed = self.sources[file]
                .print_erased(class, classes, package, simple)
                .ok_or_else(|| {
                    format!(
                        "source output is not implemented for all declarations in {}",
                        class.name.replace('/', ".")
                    )
                })?;
            let mut escaped = String::with_capacity(printed.len());
            for c in printed.chars() {
                if u32::from(c) <= 255 {
                    escaped.push(c);
                } else {
                    for word in c.encode_utf16(&mut [0; 2]) {
                        write!(escaped, "\\u{word:04x}").unwrap();
                    }
                }
            }
            files.push((path, encoding.encode_source(escaped)));
        }
        super::write_files(&files)?;
        Ok(errors)
    }
}
