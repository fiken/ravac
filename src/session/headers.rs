//! Name resolution rounds over the source class headers until their supertypes settle.

use super::Declared;
use crate::classpath::{self, Classes, Libraries};
use crate::hash::HashMap;
use crate::syntax::{self, Declaration, ImportPrelude, ImportRoots, Source};
use crate::{diagnostics, options, types};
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

/// Indexes the source headers in `libraries` and refines them until they settle. Returns each
/// file's import prelude where it still holds.
pub fn resolve(
    libraries: &mut Classes<'_>,
    binary: &Libraries,
    sources: &[Source<'_>],
    declarations: &[Vec<Declaration>],
    declared: &Declared<'_>,
    import_roots: &ImportRoots,
    duplicate_names: bool,
) -> Vec<Option<ImportPrelude>> {
    let facts: RefCell<Vec<HeaderFact>> = Default::default();
    let note = |fact| facts.borrow_mut().push(fact);
    let direct_projections = Default::default();
    let bad_classes = libraries.bad_class_count();
    let direct = syntax::Lookup {
        import_roots,
        historical_signatures: libraries.historical_signatures(),
        verify_builtins: binary.fail_complete.is_some(),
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
        check_package: &|p| libraries.check_package(p),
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
            let binary = format!("{owner}${name}");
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
            let binary = format!("{owner}${name}");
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
                import_roots,
                historical_signatures: libraries.historical_signatures(),
                verify_builtins: binary.fail_complete.is_some(),
                bad_class: &|n| libraries.is_bad_class(n),
                bad_sources: &libraries.bad_sources,
                print_type: &|t| diagnostics::TypePrinter::new(libraries).print(t),
                arity: &|_| Ok(None),
                parameters: &|_| Ok(syntax::ClassParameters::None),
                has_package: &|p| libraries.has_package(p, true),
                check_package: &|p| libraries.check_package(p),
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
                static_import_types: &|o, n, package| libraries.static_import_types(o, n, package),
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
                sources[i].hierarchy(&declarations[i], &inherited, &mut refined, &mut preludes[i]);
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
