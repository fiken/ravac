//! Name resolution rounds over the source class headers until their supertypes settle.

use super::{Declared, Session, splittable};
use crate::classpath::{self, Classes, Libraries};
use crate::hash::{HashMap, HashSet};
use crate::lint::Lint;
use crate::syntax::{self, Declaration, ImportPrelude, ImportRoots, Result, Source};
use crate::{console, diagnostics, map_source_files, options, parallel, types};
use std::cell::RefCell;

/// The direct pass counts as the first name resolution round for files whose answers still hold
/// after inherited member types and source headers become available.
enum HeaderFact {
    Member(String, String, Option<String>),
    StaticTypes(String, String, String, Vec<String>),
    InnerDepth(String, usize),
    NoProjection(syntax::Type, String),
    NoPackage(String),
    BadClass(String),
    Failed,
}

#[derive(PartialEq)]
enum HeaderPass {
    Names,
    CompletionOrder,
    Signatures,
}

/// Name resolution rounds record types queried by header projections without answering them.
fn note_projection(
    projections: &RefCell<HashMap<String, Vec<String>>>,
    decl: &str,
    ty: &syntax::Type,
) -> Option<syntax::Type> {
    if let Some(receiver) = ty.class_name() {
        let mut projections = projections.borrow_mut();
        let deps = projections.entry(decl.into()).or_default();
        if !deps.iter().any(|n| *n == receiver) {
            deps.push(receiver.into_owned());
        }
    }
    None
}

/// Tokenized sources and the classes they declare.
pub struct Headers<'s> {
    pub sources: Vec<Source<'s>>,
    pub declarations: Vec<Vec<Declaration>>,
    pub line_starts: Vec<Vec<u32>>,
    pub hidden: HashSet<String>,
    /// Method bodies wait until a forked child or the serial loop reaches the file.
    pub defer: bool,
}

impl<'s> Headers<'s> {
    pub fn read(
        session: &Session<'s>,
        names: &'s elsa::sync::FrozenVec<Box<str>>,
        libraries: &mut Classes<'_>,
        lint: &Lint,
    ) -> Result<Self> {
        let Session {
            inputs,
            texts,
            binary,
            emit_count,
            draw_diagnostics,
            duplicates,
            defer_allowed,
            cache_tokens,
            ..
        } = *session;
        let release = binary.source_level;
        let compiler_release = binary.compiler_level;
        let preview = binary.preview;
        let implicit_str = binary.preview && matches!(release, 21 | 22);
        let doc_comments = (compiler_release >= 23
            && lint.enabled(crate::lint::Category::DanglingDocComments, false))
        .then_some(!lint.disable_line_doc_comments);
        let debug_lines = binary.debug.lines;
        let mut declarations = Vec::with_capacity(inputs.len());
        let mut line_starts = Vec::with_capacity(inputs.len());
        let prefetch = inputs.len() >= 16;
        // Defer bodies only when a fork is expected. Otherwise restart compilation. The analysis
        // for this-escape fills some of the bodies again, which only a forking parent can do.
        let this_escape = libraries.this_escape.is_some();
        let mut defer = splittable(
            binary,
            duplicates,
            draw_diagnostics,
            lint.expected.active(),
            this_escape
                && (parallel::jobs(inputs.len().min(emit_count)) < 2
                    || lint.werror && (!session.ordered_output || binary.sibling_output)),
        ) && lint.formatter.is_none()
            && binary.source_level >= 8
            && binary.policy.is_none()
            && !binary.debug.coverage
            && parallel::defers(inputs.len().min(emit_count))
            && defer_allowed
            && options::env().defer;
        let settled = session.settled.borrow();
        let settled = if defer { &[][..] } else { &settled[..] };
        let imported = std::sync::Mutex::new(HashSet::default());
        let mut sources: Vec<_> = map_source_files(inputs.len(), |i| {
            let mut source = syntax::Source::for_round(
                &texts[i],
                release,
                compiler_release,
                &names,
                doc_comments,
                cache_tokens,
            )
            .map_err(|err| format!("{}: {err}", inputs[i].display()))?;
            source.implicit_str = implicit_str;
            source.preview = preview;
            source.defer_bodies = defer || settled.get(i).is_some_and(Option::is_some);
            source.eager_constructors = this_escape;
            if !duplicates.is_empty() {
                let spans: Vec<_> = duplicates
                    .iter()
                    .filter(|d| d.file == i)
                    .map(|d| &d.span)
                    .collect();
                source.omit_types(&spans);
            }
            let declarations = source.declarations(&inputs[i])?;
            if !source.unnamed_sites.is_empty() || !source.lexical_errors.is_empty() {
                source.defer_bodies = false;
            }
            let starts = if debug_lines {
                texts[i].line_starts()
            } else {
                vec![]
            };
            if prefetch {
                let mut imports = vec![];
                source.import_names(&mut imports);
                imported.lock().unwrap().extend(imports);
            }
            source.seal();
            Ok((source, declarations, starts))
        })?
        .into_iter()
        .map(|(source, decls, starts)| {
            declarations.push(decls);
            line_starts.push(starts);
            source
        })
        .collect();
        console::phase("tokenize");
        if prefetch {
            let imported: Vec<_> = imported.into_inner().unwrap().into_iter().collect();
            let missing = libraries.prefetch(&imported);
            // `Parsed::parse` would find that the load order matters and restart.
            if defer && lint.keeps_load_order() && !missing.is_empty() {
                let declared = |name: &String| declarations.iter().flatten().any(|d| d.name == *name);
                if !missing.iter().all(declared) {
                    defer = false;
                    sources.iter_mut().for_each(|source| source.defer_bodies = false);
                }
            }
        }
        console::phase("prefetch");
        for source in &mut sources {
            if release >= 25 && !source.unnamed_sites.is_empty() {
                source.base_imports = binary.system_modules()?.base_exports.clone();
            }
            for name in source.module_import_names() {
                let found = binary.system_modules()?.module_import(&name);
                source.module_imports.insert(name, found);
            }
        }
        // javac enters classes of a package in another module in the unnamed module, where lookups
        // never find them.
        let mut hidden = HashSet::default();
        if release >= 9 {
            for ((source, decls), path) in sources.iter().zip(&mut declarations).zip(inputs) {
                if let Some((name, _)) = source.package_name()
                    && source.package_offset().is_some()
                    && !binary.system_modules()?.forward_source(path)
                    && binary
                        .system_modules()?
                        .package_in_other_module(&name.replace('.', "/"))
                        .is_some()
                {
                    // Do not let a source header replace a system class. A shadowed
                    // declaration gets a separate identity after parsing.
                    let mut collides = false;
                    for d in decls.iter() {
                        collides |= libraries.find(&d.name)?.is_some();
                    }
                    if collides {
                        hidden.extend(decls.drain(..).map(|d| d.name));
                    } else {
                        let top = decls.iter().filter(|d| d.owner.is_none());
                        libraries.hidden_sources.extend(top.map(|d| d.name.clone()));
                        hidden.extend(decls.iter().map(|d| d.name.clone()));
                    }
                }
            }
        }
        Ok(Self {
            sources,
            declarations,
            line_starts,
            hidden,
            defer,
        })
    }

    /// Indexes the source headers in `libraries` and refines them until they settle. Returns each
    /// file's import prelude where it still holds.
    pub fn resolve(
        &self,
        libraries: &mut Classes<'_>,
        binary: &Libraries,
        declared: &Declared<'_>,
        import_roots: &ImportRoots,
        duplicate_names: bool,
    ) -> Vec<Option<ImportPrelude>> {
        let sources = &self.sources[..];
        let declarations = &self.declarations[..];
        let facts: RefCell<Vec<HeaderFact>> = Default::default();
        let note = |fact| facts.borrow_mut().push(fact);
        let direct_projections = Default::default();
        let bad_classes = libraries.bad_class_count();
        // During the first header pass the package index has not yet been built.
        // Invalidate saved import results if access may change once it is available.
        let retry_access = |access: Result<()>| {
            access.inspect_err(|_| note(HeaderFact::Failed))
        };
        let direct = syntax::Lookup {
            body: None,
            import_roots,
            historical_signatures: libraries.historical_signatures(),
            verify_builtins: binary.no_system || binary.fail_complete.is_some(),
            bad_class: &|n| {
                let bad = libraries.is_bad_class(n);
                if bad {
                    note(HeaderFact::BadClass(n.into()));
                }
                bad
            },
            bad_sources: &libraries.bad_sources,
            print_type: &|t| diagnostics::TypePrinter::new(libraries).print(t),
            arity: &|_| Ok(None),
            parameters: &|_| Ok(syntax::ClassParameters::None),
            has_package: &|p| {
                let found = libraries.has_package(p, true);
                match found {
                    Ok(true) => {}
                    Ok(false) => note(HeaderFact::NoPackage(p.into())),
                    Err(_) => note(HeaderFact::Failed),
                }
                found
            },
            check_package: &|p| retry_access(libraries.check_package(p)),
            check_import: &|p| retry_access(libraries.check_import(p)),
            package_type: &|n, mode| declared.package_type(libraries, n, mode),
            project: &|ty, owner, entering| match entering {
                Some((decl, _)) => Ok(note_projection(&direct_projections, decl, ty)),
                None => {
                    note(HeaderFact::NoProjection(ty.clone(), owner.into()));
                    Ok(None)
                }
            },
            flags: &|name| declared.type_flags(libraries, name),
            superclass: &|n| Ok(libraries.find(n)?.and_then(|c| c.parent.clone())),
            inner_depth: &|name| {
                let depth = declared.inner_depth(libraries, name);
                if !declared.flags.contains_key(name) {
                    note(match depth {
                        Ok(depth) => HeaderFact::InnerDepth(name.into(), depth),
                        Err(_) => HeaderFact::Failed,
                    });
                }
                depth
            },
            static_import_types: &|owner, name, package| {
                let binary = [owner, "$", name].concat();
                let flags = declared
                    .type_flags(libraries, &binary)
                    .inspect_err(|_| note(HeaderFact::Failed))?;
                let types: Vec<_> = flags
                    .filter(|&flags| syntax::statically_importable(flags, &binary, package))
                    .map(|_| binary)
                    .into_iter()
                    .collect();
                note(HeaderFact::StaticTypes(
                    owner.into(),
                    name.into(),
                    package.into(),
                    types.clone(),
                ));
                Ok(types)
            },
            member: &|owner, name| {
                let binary = [owner, "$", name].concat();
                let flags = declared
                    .type_flags(libraries, &binary)
                    .inspect_err(|_| note(HeaderFact::Failed))?;
                let member = flags.map(|_| binary);
                note(HeaderFact::Member(
                    owner.into(),
                    name.into(),
                    member.clone(),
                ));
                Ok(member)
            },
            import_member: None,
        };
        // Reserve space for large tables up front. Blocks they outgrow are never reused.
        let class_count = declarations.iter().map(Vec::len).sum();
        let mut headers = HashMap::with_capacity_and_hasher(class_count, Default::default());
        let mut file_facts = Vec::with_capacity(sources.len());
        let mut preludes = Vec::with_capacity(sources.len());
        for (source, decls) in sources.iter().zip(declarations) {
            let mut prelude = None;
            source.hierarchy(decls, &direct, &mut headers, &mut prelude);
            preludes.push(prelude);
            file_facts.push(facts.take());
        }
        libraries.index_sources(declarations, headers);
        // Each new name resolution round visits readers of headers replaced in the last round. For
        // debugging, `RAVAC_CHECK_INCREMENTAL=1` also checks the other files and stops on a mismatch.
        let mut stale: Option<Vec<usize>> = None;
        let mut projected = direct_projections.into_inner();
        if !duplicate_names && libraries.bad_class_count() == bad_classes {
            let mut differing = vec![];
            for (i, facts) in file_facts.iter().enumerate() {
                libraries.track_header_reads(Some(i));
                let holds = facts.iter().all(|fact| match fact {
                    HeaderFact::Member(owner, name, member) => libraries
                        .member_type(owner, name)
                        .is_ok_and(|m| m == *member),
                    HeaderFact::StaticTypes(owner, name, package, types) => libraries
                        .static_import_types(owner, name, package)
                        .is_ok_and(|t| t == *types),
                    HeaderFact::InnerDepth(name, depth) => declared
                        .inner_depth(libraries, name)
                        .is_ok_and(|d| d == *depth),
                    HeaderFact::NoProjection(ty, owner) => matches!(
                        types::as_super_in_header(libraries, ty, owner, None),
                        Ok(None)
                    ),
                    HeaderFact::NoPackage(package) => {
                        matches!(libraries.has_package(package, true), Ok(false))
                    }
                    HeaderFact::BadClass(name) => libraries.is_bad_class(name),
                    HeaderFact::Failed => false,
                });
                if !holds {
                    // Resolve imports again even if no name resolution round visits this file.
                    preludes[i] = None;
                    differing.push(i);
                }
            }
            libraries.track_header_reads(None);
            stale = Some(differing);
        }
        drop(file_facts);
        let mut files = (0..sources.len()).collect::<Vec<_>>();
        let mut recursive = false;
        let check_incremental = options::env().check_incremental;
        for pass in [
            HeaderPass::Names,
            HeaderPass::CompletionOrder,
            HeaderPass::Signatures,
        ] {
            if files.is_empty() {
                break;
            }
            if pass == HeaderPass::CompletionOrder && !recursive {
                continue;
            }
            for _ in 0..declared.flags.len() {
                let projections: RefCell<HashMap<String, Vec<String>>> = Default::default();
                let inherited = syntax::Lookup {
                    body: None,
                    import_roots,
                    historical_signatures: libraries.historical_signatures(),
                    verify_builtins: binary.no_system || binary.fail_complete.is_some(),
                    bad_class: &|n| libraries.is_bad_class(n),
                    bad_sources: &libraries.bad_sources,
                    print_type: &|t| diagnostics::TypePrinter::new(libraries).print(t),
                    arity: &|_| Ok(None),
                    parameters: &|_| Ok(syntax::ClassParameters::None),
                    has_package: &|p| libraries.has_package(p, true),
                    check_package: &|p| libraries.check_package(p),
                    check_import: &|p| libraries.check_import(p),
                    package_type: &|n, mode| declared.package_type(libraries, n, mode),
                    project: &|ty, owner, entering| {
                        if let Some((decl, _)) = entering
                            && pass == HeaderPass::Names
                        {
                            return Ok(note_projection(&projections, decl, ty));
                        }
                        types::as_super_in_header(libraries, ty, owner, entering)
                    },
                    flags: &|name| declared.type_flags(libraries, name),
                    superclass: &|n| Ok(libraries.find(n)?.and_then(|c| c.parent.clone())),
                    inner_depth: &|name| declared.inner_depth(libraries, name),
                    member: &|o, n| libraries.member_type(o, n),
                    import_member: Some(&|o, n| {
                        Ok(declared.import_visible(o, n, libraries.member_type(o, n)?))
                    }),
                    static_import_types: &|o, n, package| {
                        libraries.static_import_types(o, n, package)
                    },
                };
                if pass == HeaderPass::CompletionOrder {
                    let trace = syntax::Lookup {
                        parameters: &|n| libraries.class_parameters(n),
                        project: &|_, _, _| Ok(None),
                        ..inherited
                    };
                    let mut uses = HashMap::default();
                    for source in sources {
                        classpath::header_uses(source, &trace, &mut uses);
                    }
                    libraries.order_headers(declarations, uses);
                    break;
                }
                let mut refined = HashMap::default();
                // A new invalid class file can change answers without replacing a header.
                let tracked = pass == HeaderPass::Names
                    && !duplicate_names
                    && libraries.bad_class_count() == bad_classes;
                if !tracked {
                    stale = None;
                }
                let run = stale.as_ref().unwrap_or(&files);
                refined.reserve(run.iter().map(|&i| declarations[i].len()).sum());
                for &i in run {
                    libraries.track_header_reads(tracked.then_some(i));
                    declared.parsing.set(i);
                    sources[i].hierarchy(
                        &declarations[i],
                        &inherited,
                        &mut refined,
                        &mut preludes[i],
                    );
                }
                if tracked {
                    for &i in run {
                        for decl in &declarations[i] {
                            projected.remove(&decl.name);
                        }
                    }
                    projected.extend(projections.take());
                    if check_incremental && stale.is_some() {
                        let rest: Vec<_> = files
                            .iter()
                            .filter(|i| run.binary_search(i).is_err())
                            .collect();
                        let reads = Default::default();
                        let full = syntax::Lookup {
                            project: &|ty, owner, entering| match entering {
                                Some((decl, _)) => Ok(note_projection(&reads, decl, ty)),
                                None => types::as_super_in_header(libraries, ty, owner, None),
                            },
                            ..inherited
                        };
                        let mut headers = HashMap::default();
                        for &&i in &rest {
                            libraries.track_header_reads(Some(i));
                            sources[i].hierarchy(&declarations[i], &full, &mut headers, &mut None);
                        }
                        let reads = reads.into_inner();
                        let differing = libraries.differing_headers(&headers);
                        let unprojected: Vec<_> = rest
                            .iter()
                            .flat_map(|&&i| &declarations[i])
                            .filter(|d| reads.get(&d.name) != projected.get(&d.name))
                            .map(|d| &d.name)
                            .collect();
                        assert!(
                            differing.is_empty() && unprojected.is_empty(),
                            "incremental header pass diverged: {differing:?} {unprojected:?}"
                        );
                    }
                }
                libraries.track_header_reads(None);
                let mut readers = vec![];
                let changed =
                    libraries.refine_headers(refined, pass == HeaderPass::Signatures, &mut readers);
                if tracked {
                    readers.sort_unstable();
                    readers.dedup();
                    for &i in &readers {
                        preludes[i] = None;
                    }
                    stale = Some(readers);
                }
                if !changed {
                    if pass == HeaderPass::Names {
                        let projections = if tracked {
                            std::mem::take(&mut projected)
                        } else {
                            projections.into_inner()
                        };
                        files.retain(|&i| {
                            declarations[i]
                                .iter()
                                .any(|d| projections.contains_key(&d.name))
                        });
                        recursive = libraries.recursive_projections(&projections);
                    }
                    break;
                }
            }
        }
        preludes
    }
}
