//! Types in a raw diagnostic that is rendered as plain text, for the where clauses that javac's
//! rich formatter collects from a diagnostic's arguments.

use super::where_clauses::{Declaration, WhereClauses};
use crate::classpath::Classes;
use crate::syntax::unicode::Translated;
use crate::syntax::{Class, Method, Type};
use std::borrow::Cow;
use std::cell::RefCell;

const SCOPE: char = '\u{7}';
const START: char = '\u{4}';
const TEXT: char = '\u{5}';
const END: char = '\u{6}';

/// Where the type variables of a type are declared.
#[derive(Clone, PartialEq)]
enum Scope {
    /// The class and method at the position of the diagnostic.
    Site,
    /// A method, by its address.
    Method(usize),
    Class(String),
}

#[derive(PartialEq)]
enum Subject {
    Type(Type),
    Method,
    /// A method as a member of a type, whose printed signature has other types than the declared.
    Member,
}

#[derive(Default)]
struct Notes {
    subjects: Vec<(Subject, Scope)>,
    by_text: crate::hash::HashMap<String, Vec<usize>>,
    scope: Vec<Scope>,
    member: bool,
    declared: Vec<Scope>,
    /// The classes named, among which are the owners of the methods.
    classes: crate::hash::HashSet<String>,
}

thread_local! {
    static NOTES: RefCell<Notes> = RefCell::default();
}

pub(crate) fn clear() {
    NOTES.take();
}

pub(crate) fn named(binary: &str) {
    NOTES.with_borrow_mut(|notes| {
        if !notes.classes.contains(binary) {
            notes.classes.insert(binary.to_owned());
        }
    });
}

fn note(subject: Subject, text: &str) -> String {
    NOTES.with_borrow_mut(|notes| {
        let Notes { subjects, by_text, scope, .. } = notes;
        let entry = (subject, scope.last().cloned().unwrap_or(Scope::Site));
        let known = by_text.entry(text.to_owned()).or_default();
        let id = known.iter().copied().find(|&i| subjects[i] == entry).unwrap_or_else(|| {
            subjects.push(entry);
            known.push(subjects.len() - 1);
            subjects.len() - 1
        });
        format!("{START}{id}{TEXT}{text}{END}")
    })
}

/// Registers where type variables are declared.
pub(crate) fn declare(declaration: Declaration<'_>) -> u32 {
    let scope = scope_of(declaration);
    NOTES.with_borrow_mut(|n| {
        let i = n.declared.iter().rposition(|s| *s == scope).unwrap_or_else(|| {
            n.declared.push(scope);
            n.declared.len() - 1
        });
        i as u32
    })
}

/// A type variable name that `scoped_variable` splits.
pub(crate) fn scoped_name(scope: u32, name: &str) -> String {
    format!("{SCOPE}{scope}{SCOPE}{name}")
}

pub(crate) fn scoped_variable(name: &str) -> Option<(u32, &str)> {
    let (scope, name) = name.strip_prefix(SCOPE)?.split_once(SCOPE)?;
    Some((scope.parse().ok()?, name))
}

pub(crate) fn declared_in<T>(scope: u32, print: impl FnOnce() -> T) -> T {
    let scope = NOTES.with_borrow(|n| n.declared[scope as usize].clone());
    scoped(scope, print)
}

pub(crate) fn variable(scope: u32, name: &str) -> String {
    let object = Type::Object("java/lang/Object".into());
    declared_in(scope, || of_type(&Type::Variable(name.into(), object.into()), name))
}

pub(crate) fn of_type(ty: &Type, text: &str) -> String {
    note(Subject::Type(ty.clone()), text)
}

/// Runs `print` with the type variables of the types it prints declared by `declaration`.
pub(crate) fn within<T>(declaration: Declaration<'_>, print: impl FnOnce() -> T) -> T {
    scoped(scope_of(declaration), print)
}

fn scope_of(declaration: Declaration<'_>) -> Scope {
    named(&declaration.0.name);
    match declaration.1 {
        Some(method) => Scope::Method(std::ptr::from_ref(method) as usize),
        None => Scope::Class(declaration.0.name.clone()),
    }
}

fn scoped<T>(scope: Scope, print: impl FnOnce() -> T) -> T {
    NOTES.with_borrow_mut(|n| n.scope.push(scope));
    let result = print();
    NOTES.with_borrow_mut(|n| n.scope.pop());
    result
}

/// Runs `print` with method symbols as members of a type.
pub(crate) fn members<T>(print: impl FnOnce() -> T) -> T {
    let outer = NOTES.with_borrow_mut(|n| std::mem::replace(&mut n.member, true));
    let result = print();
    NOTES.with_borrow_mut(|n| n.member = outer);
    result
}

/// Prints the symbol of `method`, whose type parameters come before those of its parameters.
pub(crate) fn symbol(method: &Method, print: impl FnOnce() -> String) -> String {
    scoped(Scope::Method(std::ptr::from_ref(method) as usize), || {
        let member = NOTES.with_borrow(|n| n.member);
        let marker = note(if member { Subject::Member } else { Subject::Method }, "");
        marker + &print()
    })
}

/// The type parameter `name`, printed as `label`.
pub(crate) fn parameter(name: &str, label: &str) -> String {
    let object = Type::Object("java/lang/Object".into());
    of_type(&Type::Variable(name.into(), object.into()), label)
}

/// `parameter` where the caller has no class table.
pub(crate) fn name(name: &str) -> String {
    if crate::console::rich() { parameter(name, name) } else { name.to_owned() }
}

fn clause_count(text: &str) -> usize {
    ["(compiler.misc.where.typevar", "(compiler.misc.where.captured", "(compiler.misc.where.fresh"]
        .iter()
        .map(|key| text.matches(key).count())
        .sum()
}

/// `symbol` for the name of a method and a text with its symbol.
pub(crate) fn within_symbol(method: &Method, print: impl FnOnce() -> (String, String)) -> (String, String) {
    scoped(Scope::Method(std::ptr::from_ref(method) as usize), || {
        let marker = note(Subject::Method, "");
        let (name, text) = print();
        (name, text + &marker)
    })
}

enum Piece<'t> {
    Text(&'t str),
    Note(usize, &'t str),
}

fn pieces(text: &str) -> Vec<Piece<'_>> {
    let mut pieces = vec![];
    let mut rest = text;
    while let Some(start) = rest.find(START) {
        let Some((id, tail)) = rest[start + 1..].split_once(TEXT) else { break };
        let mut depth = 0;
        let end = tail.char_indices().find(|&(_, c)| {
            match c {
                START => depth += 1,
                END if depth == 0 => return true,
                END => depth -= 1,
                _ => {}
            }
            false
        });
        let Some((end, _)) = end else { break };
        pieces.push(Piece::Text(&rest[..start]));
        if let Ok(id) = id.parse() {
            pieces.push(Piece::Note(id, &tail[..end]));
        }
        rest = &tail[end + 1..];
    }
    pieces.push(Piece::Text(rest));
    pieces
}

/// `text` without its notes.
pub(crate) fn strip(text: &str) -> Cow<'_, str> {
    if !text.contains(START) {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find([START, END]) {
        out.push_str(&rest[..i]);
        rest = match rest[i..].strip_prefix(START) {
            Some(tail) => tail.split_once(TEXT).map_or("", |(_, tail)| tail),
            None => &rest[i + 1..],
        };
    }
    out.push_str(rest);
    out.into()
}

/// The innermost class and method of `file` around `offset`.
fn site<'a>(classes: &'a Classes<'_>, file: &Translated, offset: usize) -> Option<Declaration<'a>> {
    let class = classes
        .source_classes()
        .filter(|c| {
            classes.diagnostic_sources.get(c.name.as_str()).is_some_and(|f| std::ptr::eq(*f, file))
        })
        .filter_map(|c| {
            let sites = c.hierarchy_sites.as_ref()?;
            (sites.start..=sites.end).contains(&offset).then_some((sites.start, c))
        })
        .max_by_key(|&(start, _)| start)?
        .1;
    let method = class.methods.iter().find(|m| {
        m.source_span.as_deref().is_some_and(|s| (s.start..s.end).contains(&offset))
    });
    Some(Declaration(class, method))
}

fn owner_of<'a>(classes: &'a Classes<'_>, method: usize) -> Option<Declaration<'a>> {
    let declares = |class: &'a Class| {
        let range = class.methods.as_ptr_range();
        (range.start as usize..range.end as usize)
            .contains(&method)
            .then(|| {
                let method = class.methods.iter().find(|m| std::ptr::from_ref(*m) as usize == method);
                Declaration(class, method)
            })
    };
    classes.source_classes().find_map(declares).or_else(|| {
        let mut pending: Vec<String> =
            NOTES.with_borrow(|n| n.classes.iter().cloned().collect());
        let mut seen = crate::hash::HashSet::default();
        while let Some(name) = pending.pop() {
            let Ok(Some(class)) = classes.find(&name) else { continue };
            if !seen.insert(name) {
                continue;
            }
            if let Some(found) = declares(class) {
                return Some(found);
            }
            pending.extend(class.parent.iter().chain(&class.interfaces).cloned());
        }
        None
    })
}

/// Appends the where clauses of the types in `text`, a raw diagnostic at `offset` in `file`,
/// unless it already has them.
pub(crate) fn finish(classes: &Classes<'_>, text: &str, file: &Translated, offset: usize) -> String {
    if !text.contains(START) {
        return text.to_owned();
    }
    let given = text;
    let text = given.split("\n- compiler.misc.where.description.").next().unwrap();
    let made = collected(classes, text, file, offset);
    if given.len() > text.len() && clause_count(given) > clause_count(&made) {
        let text = given;
        let mut intersections = vec![];
        for piece in pieces(text) {
            if let Piece::Note(id, name) = piece && name.starts_with("compiler.misc.intersection.type: ") {
                intersections.push((subject(id).0, name));
            }
        }
        let mut out = String::with_capacity(text.len());
        for piece in pieces(text) {
            match piece {
                Piece::Text(text) => out.push_str(text),
                Piece::Note(id, text) => {
                    let ty = subject(id).0;
                    let name = intersections.iter().find(|(other, _)| *other == ty);
                    out.push_str(&name.map_or_else(|| strip(text), |(_, name)| (*name).into()));
                }
            }
        }
        return out;
    }
    made
}

fn collected(classes: &Classes<'_>, text: &str, file: &Translated, offset: usize) -> String {
    let site = std::cell::OnceCell::new();
    let site = || *site.get_or_init(|| self::site(classes, file, offset));
    let declaration = |scope: &Scope| match scope {
        Scope::Site => site(),
        Scope::Method(method) => owner_of(classes, *method),
        Scope::Class(name) => Some(Declaration(classes.find(name).ok()??, None)),
    };
    let mut clauses = WhereClauses::default();
    for piece in pieces(text) {
        let Piece::Note(id, _) = piece else { continue };
        let (ty, scope) = subject(id);
        let member = NOTES.with_borrow(|n| n.subjects[id].0 == Subject::Member);
        match (ty, declaration(&scope)) {
            (Some(ty), Some(scope)) => clauses.visit(classes, &ty, scope),
            (None, Some(scope @ Declaration(_, Some(method)))) => {
                clauses.formals(classes, scope);
                if !member {
                    clauses.signature(classes, method, scope);
                }
            }
            _ => {}
        }
    }
    let resolve = |text: &str| {
        let mut out = String::with_capacity(text.len());
        for piece in pieces(text) {
            match piece {
                Piece::Text(text) => out.push_str(text),
                Piece::Note(id, text) => {
                    let (ty, scope) = subject(id);
                    let label = ty.and_then(|ty| clauses.type_label(classes, &ty, declaration(&scope)));
                    out.push_str(&label.map_or_else(|| strip(text), Cow::Owned));
                }
            }
        }
        out
    };
    let mut out = resolve(text);
    out.push_str(&resolve(&clauses.render(classes)));
    out
}

fn subject(id: usize) -> (Option<Type>, Scope) {
    NOTES.with_borrow(|notes| match &notes.subjects[id] {
        (Subject::Type(ty), scope) => (Some(ty.clone()), scope.clone()),
        (Subject::Method | Subject::Member, scope) => (None, scope.clone()),
    })
}
