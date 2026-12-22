mod addresses;
mod analyzers;
mod anonymous;
mod local_classes;
mod liveness;
use crate::diagnostics::{CaptureKind, CaptureSites};
use crate::messages::{diag, frag, msg};
mod calls;
mod class;
pub use calls::MethodOwners as SharedLookups;
use class::*;
pub use class::{ClassOutput, compile, compile_shared, unreachable_initializers};
mod clashes;
pub(crate) use clashes::{bound_conflict, check_duplicate_methods, overloads};
mod conversions;
mod dead_writes;
mod coverage;
use coverage::CoverageRole;
mod enums;
mod erasure;
mod exceptions;
mod expressions;
pub(crate) use exceptions::Thrown;
mod generics;
mod hierarchy;
mod infer;
mod inferred_locals;
mod inner_statics;
mod joint;
use joint::Joint;
mod jumps;
pub(crate) use hierarchy::{
    check_inheritance, check_interface_bounds, object_completion_site, resolve_enum_modifiers,
};
pub(crate) use inner_statics::check_inner_statics;
mod hoisting;
mod memo;
mod missing;
mod merged_cases;
mod operators;
mod patterns;
mod primitive_tests;
use patterns::PatternSite;
mod probes;
mod protected;
mod references;
pub(crate) mod resolution;
mod resources;
mod safe_varargs;
mod serialization;
pub(crate) mod specificity;
mod statements;
mod strings;
mod super_access;
use super_access::SuperReceiver;
mod switches;
use switches::YieldContext;
mod type_access;
use type_access::TypeAccess;
mod updates;
pub(crate) mod wide;

/// Grows when the round has to run again to generate some code differently.
pub(crate) fn regenerated() -> usize {
    wide::count() + joint::count()
}

pub(crate) use joint::enter_module;
use crate::annotation::Annotation;
use crate::classpath::{Classes, FieldSearch, LowerStep};
use crate::diagnostics::{
    AssignmentError, BodyDiagnostic, BodyError, ConstructorPlacement, DeclarationError,
    InitializerReference, VoidTargetError,
};
use crate::hash::{HashMap, HashSet};
pub use strings::{ConcatMode, resolve_constants};

use crate::classfile::{self, AnnotationScope, Code, Held, NO_JUMP, Pool};
use crate::syntax::*;
use crate::types;

fn late_argument(arg: &Expr) -> bool {
    match arg {
        Expr::Call(.., types, _) => types
            .as_deref()
            .and_then(InvocationTypes::explicit)
            .is_none_or(<[Type]>::is_empty),
        _ => arg.uses_diamond(),
    }
}

fn standalone_argument(arg: &Expr) -> bool {
    !late_argument(arg)
        && !matches!(
            arg,
            Expr::Lambda(_) | Expr::MethodReference(..) | Expr::Conditional(..) | Expr::Switch(_)
        )
}

fn check_type(ty: &Type, classes: &Classes<'_>) -> Result<()> {
    let checked = validate_type(ty, classes, &mut [].iter().peekable(), &mut None);
    // javac checks the bounds of written types. An inferred type with a capture was not written.
    if checked.as_ref().is_err_and(|e| e.starts_with("type argument ")) && ty.contains_capture() {
        return Ok(());
    }
    checked
}

fn check_declared_type(
    ty: &Type,
    classes: &Classes<'_>,
    class: &Class,
    site: Option<TypeUseSite>,
    mut diagnostics: Option<&mut Vec<BodyDiagnostic>>,
) -> Result<()> {
    let Some(sites) = site.and_then(|k| class.source.as_ref()?.type_application(&k)) else {
        // Nothing parameterized was written there. javac checks none of the type arguments of an
        // implied qualifier.
        return check_type(ty, classes).or_else(|e| match site {
            Some(_) => check_type(&unqualified(ty), classes),
            None => Err(e),
        });
    };
    validate_type(ty, classes, &mut sites.iter().peekable(), &mut diagnostics)
}

/// A member type with its qualifiers raw.
fn unqualified(ty: &Type) -> Type {
    match ty {
        Type::Member(outer, inner) => {
            let outer = match &**outer {
                Type::Parameterized(name, _) => Type::Object(name.clone()),
                outer => unqualified(outer),
            };
            Type::Member(Box::new(outer), inner.clone())
        }
        Type::Array(element, dims) => Type::Array(Box::new(unqualified(element)), dims.clone()),
        _ => ty.clone(),
    }
}

pub(crate) fn check_header_types(
    headers: &[HeaderType],
    classes: &Classes<'_>,
    raw: bool,
    mut report: impl FnMut(usize, usize, String),
) {
    let mut errors = Vec::new();
    for header in headers {
        let mut report = |offset, message| report(header.anchor, offset, message);
        let checked = validate_type(
            &header.ty,
            classes,
            &mut header.applications.iter().peekable(),
            &mut raw.then_some(&mut errors),
        );
        for e in errors.drain(..) {
            report(e.offset, e.raw_message(classes));
        }
        if let Err(message) = checked {
            report(header.offset, message);
        }
    }
}

fn validate_type(
    ty: &Type,
    classes: &Classes<'_>,
    sites: &mut std::iter::Peekable<std::slice::Iter<'_, TypeApplication>>,
    diagnostics: &mut Option<&mut Vec<BodyDiagnostic>>,
) -> Result<()> {
    let first = diagnostics.as_ref().map_or(0, |d| d.len());
    let leaf = if let Type::Member(outer, inner) = ty {
        // A qualifier projected to the member's owner is checked as written, like javac's
        // `Validator` on the tree.
        let written = sites.peek().map(|site| &site.ty).filter(|written| {
            matches!(written, Type::Parameterized(..))
                && written
                    .class_name()
                    .zip(outer.class_name())
                    .is_some_and(|(w, o)| w != o && classes.is_subtype(&w, &o).unwrap_or(false))
        });
        match written.cloned() {
            Some(written) => validate_type(&written, classes, sites, diagnostics)?,
            // Not written among the applications of a type that has some.
            None if matches!(**outer, Type::Parameterized(..))
                && sites.len() > 0
                && !sites.clone().any(|site| site.ty.class_name() == outer.class_name()) => {}
            None => validate_type(outer, classes, sites, diagnostics)?,
        }
        let inner_name = inner.class_name().ok_or("expected member class")?;
        if classes.recover_missing && classes.find(&inner_name)?.is_none() {
            return Ok(());
        }
        let member = classes.get(&inner_name)?;
        if !outer.type_variable() && member.outer_instance() != outer.class_name().as_deref() {
            return Err(msg!("compiler.err.illegal.qual.not.icls", member.name));
        }
        inner
    } else {
        ty
    };
    if let Type::Array(element, _) | Type::Extends(element) | Type::Super(element) = leaf {
        return validate_type(element, classes, sites, diagnostics);
    }
    if let Type::Parameterized(name, args) = leaf {
        if classes.recover_missing && classes.find(name)?.is_none() {
            return Ok(());
        }
        let class = classes.get(name)?;
        let (formals, _) = class
            .signature
            .as_deref()
            .and_then(crate::signature::formals)
            .ok_or_else(|| format!("{name} has no supported type parameters"))?;
        if formals.len() != args.len() {
            return Err(format!("wrong type argument count for {name}"));
        }
        for arg in args {
            validate_type(arg, classes, sites, diagnostics)?;
        }
        // javac does not check the type a static class is selected from.
        if name.contains('$')
            && let Some(skipped) = sites.clone().position(|application| application.ty == *ty)
        {
            sites.by_ref().take(skipped).for_each(drop);
        }
        let site = sites.next_if(|application| application.ty == *ty);
        // Inside a class, its own type is implied for the types it declares, which javac does not check.
        let implied = site.is_none()
            && formals.iter().zip(args).all(|((formal, _), arg)| {
                matches!(arg, Type::Variable(variable, bound)
                    if **variable == **formal && bound.lexical_owner() == Some(&**name))
            });
        if !implied && class.binary_on_class_path {
            for mut bound in formals.iter().flat_map(|(_, bounds)| bounds.iter().copied()) {
                if let Some(bound) = crate::signature::read_placeholders(&mut bound)
                    && let Some(name) = classes.missing_class_of(&bound)?
                {
                    let name = classes.missing_class_name(&name).to_owned();
                    let (Some(site), Some(errors)) = (site, diagnostics.as_deref_mut()) else {
                        return Err(crate::classpath::completion::unknown_class_error(&name));
                    };
                    errors.push(BodyDiagnostic { offset: site.open, kind: BodyError::BadClass(name) });
                    return Ok(());
                }
            }
        }
        let known = site.filter(|s| s.arguments.contains(&TypeApplication::ERRONEOUS)).map(|site| {
            let any = Type::Wildcard;
            let erroneous = |i: usize| site.arguments.get(i) == Some(&TypeApplication::ERRONEOUS);
            let args = args.iter().enumerate();
            Type::Parameterized(name.clone(), args.map(|(i, arg)| if erroneous(i) { &any } else { arg }.clone()).collect())
        });
        if !implied && let Some(index) = invalid_type_bound(classes, known.as_ref().unwrap_or(ty), &formals) {
            let arg = &args[index];
            let printed = crate::diagnostics::TypePrinter::new(classes).print(arg);
            let (Some(site), Some(errors)) = (site, diagnostics.as_deref_mut()) else {
                let formal = formals[index].0;
                return Err(msg!("compiler.err.not.within.bounds", printed, formal));
            };
            let before = errors.len();
            for (i, ((formal, _), value)) in formals.iter().zip(args).enumerate() {
                if site.arguments[i] == TypeApplication::ERRONEOUS {
                    continue;
                }
                if i == index || matches!(arg, Type::Object(_) | Type::Variable(..)) && arg == value
                {
                    let clauses = if classes.where_clauses.get() {
                        use crate::diagnostics::where_clauses::{Declaration, WhereClauses};
                        let mut clauses = WhereClauses::default();
                        clauses.variable(classes, formal, Declaration(class, None));
                        clauses.visit(classes, arg, Declaration(class, None));
                        clauses.render(classes)
                    } else {
                        String::new()
                    };
                    errors.push(BodyDiagnostic {
                        offset: site.arguments[i],
                        kind: BodyError::MethodDeclaration(format!(
                            "compiler.err.not.within.bounds: {printed}, {formal}{clauses}"
                        )),
                    });
                }
            }
            let count = errors.len() - before;
            errors[first..].rotate_right(count);
        }
    }
    if let Type::Object(name) = ty
        && name != "java/lang/String"
        && !classes.recover_missing
    {
        classes.get(name)?;
    }
    Ok(())
}

/// Positions for the parameterized types `validate_type` visits in `ty`, all at `site`.
fn outer_applications(ty: &Type, site: usize, out: &mut Vec<TypeApplication>) {
    match ty {
        Type::Member(outer, inner) => {
            outer_applications(outer, site, out);
            if let Type::Parameterized(_, args) = &**inner {
                for arg in args {
                    outer_applications(arg, site, out);
                }
                out.push(TypeApplication {
                    ty: ty.clone(),
                    open: site,
                    arguments: vec![site; args.len()],
                });
            }
        }
        Type::Array(element, _) | Type::Extends(element) | Type::Super(element) => {
            outer_applications(element, site, out);
        }
        Type::Parameterized(_, args) => {
            for arg in args {
                outer_applications(arg, site, out);
            }
            out.push(TypeApplication {
                ty: ty.clone(),
                open: site,
                arguments: vec![site; args.len()],
            });
        }
        _ => {}
    }
}

fn invalid_type_bound(
    classes: &Classes<'_>,
    ty: &Type,
    formals: &[(&str, Vec<&str>)],
) -> Option<usize> {
    let leaf = if let Type::Member(_, inner) = ty { inner } else { ty };
    let Type::Parameterized(_, args) = leaf else {
        return None;
    };
    // Most bounds are classes without arguments, which any instantiation of a subclass is within.
    let plain = |arg: &Type, bound: &str| {
        if bound == "Ljava/lang/Object;" {
            return true;
        }
        let Some(bound) = bound.strip_prefix('L').and_then(|b| b.strip_suffix(';')) else {
            return false;
        };
        let within = |ty: &Type| {
            ty.declared_name()
                .is_some_and(|name| matches!(classes.is_subtype(name, bound), Ok(true)))
        };
        !bound.contains(['<', '$'])
            && match arg {
                Type::Variable(_, upper) => within(&upper.resolved()),
                _ => within(arg),
            }
    };
    let checked = formals
        .iter()
        .zip(args)
        .any(|((_, bounds), arg)| !bounds.iter().all(|bound| plain(arg, bound)));
    checked.then(|| types::Relations::new(classes).first_incompatible(ty))?
}

/// An unresolved name or call gets the `null` type in place of javac's error type.
/// javac's preferred diagnostic position of a value expression, where known.
impl Expr {
    /// javac's position of a call or field access, whose value erasure can require a cast of.
    fn read_site(&self) -> Option<usize> {
        value_site(self).filter(|_| matches!(self, Self::Call(..) | Self::Field(..)))
    }
}

pub(crate) fn value_site(expr: &Expr) -> Option<usize> {
    match expr {
        Expr::Call(_, _, _, _, Some(site)) => Some(site.arguments),
        Expr::Binary(.., site)
        | Expr::Compound(.., site)
        | Expr::Compare(.., site)
        | Expr::And(.., site)
        | Expr::Or(.., site)
        | Expr::Unary(_, _, site) => Some(site.operator),
        Expr::Increment(.., offset)
        | Expr::Erroneous(offset, _, _)
        | Expr::Misplaced(_, offset) => Some(*offset),
        Expr::InvalidWrite(.., write) => Some(write.site.operator),
        Expr::Assign(_, _, offset) => Some(*offset),
        Expr::Lambda(lambda) => Some(lambda.offset),
        Expr::Conditional(_, _, _, offsets) => Some(offsets.question),
        Expr::Switch(switch) => Some(switch.offset),
        Expr::Index(_, _, site) => Some(*site),
        Expr::ReferenceCast(.., site, _) => Some(site.cast),
        Expr::New(_, args, _, _) | Expr::Anonymous(_, args) => Some(args.offset),
        Expr::MemberNew(_, new) => Some(new.type_site),
        Expr::MethodReference(_, _, offset, _) | Expr::ArrayConstructor(_, offset, ..) => {
            Some(*offset)
        }
        _ => expr.member_offset(),
    }
}

/// javac attributes standalone arguments first. Checking the deferred
/// arguments requires either a resolved call or a failed receiver lookup.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CallPhase {
    Standalone(usize),
    Receiver,
    Deferred(usize),
}

pub(crate) struct FailedReceiver {
    pub start: usize,
    pub end: usize,
    // Each argument's start position and whether it waits for lookup.
    arguments: Vec<(usize, bool)>,
}

impl FailedReceiver {
    pub fn phase(&self, offset: usize) -> CallPhase {
        let i = self.arguments.partition_point(|&(p, _)| p <= offset);
        if i == 0 {
            CallPhase::Receiver
        } else if self.arguments[i - 1].1 {
            CallPhase::Deferred(i)
        } else {
            CallPhase::Standalone(i)
        }
    }
}

// A call's preferred position can be the opening parenthesis. For
// ordering we need the earlier qualifier too, e.g. `e` in this.e.m.get(i).
fn first_value_site(mut expr: &Expr) -> Option<usize> {
    let mut start = bad_class_site(expr);
    loop {
        match expr {
            Expr::Field(base, ..) | Expr::Index(base, ..)
            | Expr::Call(Some(base), ..) | Expr::Conditional(base, ..)
            | Expr::Binary(base, ..) | Expr::Compare(base, ..)
            | Expr::And(base, ..) | Expr::Or(base, ..) | Expr::Matches(base, ..)
            | Expr::Increment(base, ..) | Expr::InstanceOf(base, ..)
            | Expr::Assign(base, ..) | Expr::Compound(base, ..)
            | Expr::MethodReference(base, ..) | Expr::MemberNew(base, ..) => expr = base,
            _ => return start,
        }
        start = bad_class_site(expr).or(start);
    }
}

fn bad_class_site(expr: &Expr) -> Option<usize> {
    match expr {
        Expr::Call(.., Some(site)) => Some(site.selector),
        _ => value_site(expr),
    }
}

fn erroneous_value(expr: &Expr, ty: &Type) -> bool {
    matches!(ty, Type::Error(_))
        || *ty == Type::Null
            && (matches!(
                expr,
                Expr::Call(..)
                    | Expr::New(..)
                    | Expr::Anonymous(..)
                    | Expr::MemberNew(..)
                    | Expr::Index(..)
                    | Expr::Erroneous(..)
            ) || expr.member_offset().is_some())
}

fn expect(classes: &Classes<'_>, actual: &Type, wanted: &Type) -> Result<()> {
    if !types::assignable(classes, actual, wanted)? {

        return Err(format!(
            "expected {}, found {}",
            wanted.signature(),
            actual.signature()
        ));
    }
    Ok(())
}

#[derive(Clone, Default, PartialEq, Eq)]
struct FinalAssignments {
    /// AssignAnalyzer's dead state: every variable declared so far is both assigned and
    /// unassigned, except the `local_writes` since.
    dead: bool,
    first_repeating_loop: usize,
    local_writes: HashSet<String>,
    definite: HashSet<String>,
    unassigned: HashSet<String>,
    possible: HashSet<String>,
}

// Each nested loop snapshots the exits to enclosing targets. Usually none
// of those jumps has been seen yet. Store the length but omit trailing zeros.
struct ExitCounts {
    len: usize,
    counts: Vec<usize>,
}

impl FromIterator<usize> for ExitCounts {
    fn from_iter<T: IntoIterator<Item = usize>>(iter: T) -> Self {
        let mut counts = Vec::new();
        let mut len = 0;
        for n in iter {
            if n != 0 {
                counts.resize(len, 0);
                counts.push(n);
            }
            len += 1;
        }
        Self { len, counts }
    }
}

impl ExitCounts {
    fn iter(&self) -> impl Iterator<Item = &usize> {
        self.counts.iter().chain(std::iter::repeat(&0)).take(self.len)
    }
}

#[test]
fn loop_exit_snapshots_keep_empty_targets_in_order() {
    for counts in [&[][..], &[0, 0], &[0, 3, 0, 1], &[2, 0, 0, 4, 0, 0]] {
        let snapshot: ExitCounts = counts.iter().copied().collect();
        assert!(snapshot.iter().eq(counts));
        assert_ne!(snapshot.counts.last(), Some(&0));
    }
}

struct LoopWrites {
    /// Jumps to each enclosing label when the loop began.
    label_exits: ExitCounts,
    continue_exits: ExitCounts,
    branch_exits: ExitCounts,
    yield_exits: ExitCounts,
    id: usize,
    first_site: usize,
    flow_errors: usize,
}

struct FinalWriteSite {
    /// The write is inside a loop that has ended: AssignAnalyzer reports it there as an
    /// ordinary write when an enclosing loop repeats.
    in_ended_loop: bool,
    field: bool,
    name: String,
    offset: Option<usize>,
    first_repeating_loop: usize,
}

struct ConditionBranch {
    jumps: Vec<usize>,
    taken: FinalAssignments,
    primitive_boolean: bool,
}

impl FinalAssignments {
    fn resume_after_cleanup(&mut self, path: &Self) {
        self.definite.extend(path.definite.iter().cloned());
        self.unassigned.retain(|n| path.unassigned.contains(n));
        self.possible.extend(path.possible.iter().cloned());
        self.local_writes.extend(path.local_writes.iter().cloned());
    }

    fn differs(&self, other: &Self) -> bool {
        self.unassigned != other.unassigned || self.definite != other.definite
    }

    fn record(&mut self, name: &str) {
        self.definite.insert(name.into());
        self.possible.insert(name.into());
    }
    fn merge(&mut self, other: Self) {
        self.dead &= other.dead;
        self.first_repeating_loop = self.first_repeating_loop.min(other.first_repeating_loop);
        self.definite.retain(|f| other.definite.contains(f));
        self.possible.extend(other.possible);
        self.local_writes.extend(other.local_writes);
        self.unassigned.extend(other.unassigned);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FunctionalUse {
    Assignment,
    DirectArgument,
    NestedArgument,
}

#[derive(Clone, Copy)]
enum ConditionalContext<'a> {
    BranchScopes(&'a infer::BranchScopes),
    Standalone,
    AnonymousQualifier,
    ReturnEvidence,
    Assignment(&'a Type),
    Argument(&'a Type),
    Applicability(&'a Type),
    /// A method argument typed before its target is known.
    PendingArgument,
    /// A poly conditional typed without its target.
    Evidence,
    StringOperand,
    /// javac's `Gen.pt` for a standalone numeric conditional.
    Coerce(&'a Type),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ArrayTarget {
    /// A generic parameter fixed by an enclosing assignment.
    Assignment,
    Inferred,
    Fixed,
    LambdaResult,
    /// A component shared with a conditional array argument.
    Component { array_parameter: bool },
    Dependent,
}

#[derive(Clone, Copy)]
enum CallContext<'a> {
    Cast(&'a Type, &'a CastOperand),
    Discard,
    Standalone(Option<usize>),
    LocalInitializer,
    ResourceClose,
    ReferenceResult(&'a Type),
    Evidence,
    Infer,
    Target(&'a Type),
}

impl CallContext<'_> {
    fn standalone(expr: &Expr) -> Self {
        Self::Standalone(match expr {
            Expr::Call(_, _, _, _, site) => site.map(|s| s.arguments),
            _ => None,
        })
    }
}

/// How a call handled the enclosing cast.
#[derive(Default)]
struct CastOperand {
    polymorphic: std::cell::Cell<bool>,
    /// Erasure of the value on the stack when the enclosing cast handles conversion, as in javac's
    /// `TransTypes`.
    erased: std::cell::Cell<Option<Type>>,
}

#[derive(Clone, Copy)]
enum FieldRef<'a> {
    Direct(u16),
    /// Through an access method on the host, for the target class, via `C.super` if set, for
    /// the access at the source offset.
    Bridged(&'a Class, &'a str, bool, Option<usize>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QualifierMode {
    Probe,
    Diagnose,
    Constructor,
}

enum Qualifier<'a, T = ()> {
    Class(&'a Class),
    Value(T),
    Missing(usize, BodyError),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldUse {
    Read,
    Write,
    Qualifier(usize, usize),
}

enum Member<'a> {
    Type(&'a Class),
    Missing,
    Field(
        FieldRef<'a>,
        &'a Field,
        &'a Class,
        Type,
        Option<&'a Capture>,
    ),
    CapturedConstant(&'a Literal, &'a Field),
    ArrayLength,
}

impl<'a> Member<'a> {
    fn capture(&self) -> Option<&'a Capture> {
        match self {
            Self::Field(_, _, _, _, capture) => *capture,
            _ => None,
        }
    }

    fn writable(self) -> Result<(FieldRef<'a>, &'a Field, &'a Class, Type)> {
        match self {
            Self::Field(index, f, owner, ty, _) => Ok((index, f, owner, ty)),
            Self::CapturedConstant(_, f) => Err(format!("cannot assign final variable {}", f.name)),
            Self::Missing => Err("unresolved assignment target".into()),
            Self::Type(_) => Err("expected field, found member type".into()),
            Self::ArrayLength => Err("array length is read-only".into()),
        }
    }
}

#[derive(Clone, Copy)]
enum BranchTarget {
    Break(usize),
    Continue(usize),
    Label(usize),
    /// A `yield` crossing a cleanup, with its switch expression and value index in `crossing`.
    Yield(usize, usize),
}

struct HiddenBinding {
    alias: Option<usize>,
    name: String,
    ty: Type,
    readonly: Option<(usize, AssignmentError)>,
    captures: Option<CaptureSites>,
    reassigned: bool,
}

struct JumpTarget {
    exits: Vec<usize>,
    /// Whether a reachable `break` targets this point (JLS 6.3.2.3).
    reachable_break: bool,
    /// Whether the target is a `switch` statement rather than a loop.
    switch: bool,
    finals: Option<FinalAssignments>,
    resources: usize,
    /// Enclosing `try` statements with a `catch`.
    tries: usize,
    yields: usize,
}

struct Ungenerated {
    outer: Code,
    /// The gaps and branches of each cleanup.
    cleanups: Vec<(usize, usize)>,
    exits: Vec<usize>,
    yields: Vec<[usize; 2]>,
    scoped_locals: usize,
    locals: usize,
}

struct Label {
    name: String,
    exit: JumpTarget,
    loop_index: Option<usize>,
}

impl JumpTarget {
    fn add(&mut self, edge: usize, state: &FinalAssignments) {
        self.exits.push(edge);
        if let Some(joined) = &mut self.finals {
            joined.merge(state.clone());
        } else {
            self.finals = Some(state.clone());
        }
    }
}

struct ScopedLocal {
    depth: usize,
    start: usize,
    slot: usize,
    declaration: LocalDecl,
    blank_default: Option<usize>,
    /// Where the last statement started that found a blank local unassigned.
    unassigned_at: usize,
}

/// List shared with probes and snapshots until one of them modifies it, with its hash if known.
struct SharedVec<T>(std::rc::Rc<(Vec<T>, std::cell::Cell<Option<u64>>)>);

impl<T> Default for SharedVec<T> {
    fn default() -> Self {
        Self(Default::default())
    }
}

impl<T> Clone for SharedVec<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: PartialEq> PartialEq for SharedVec<T> {
    fn eq(&self, other: &Self) -> bool {
        std::rc::Rc::ptr_eq(&self.0, &other.0) || self.0.0 == other.0.0
    }
}

impl<T: Eq> Eq for SharedVec<T> {}

impl<T: std::hash::Hash> std::hash::Hash for SharedVec<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        use std::hash::BuildHasher;
        let hash = self.0.1.get().unwrap_or_else(|| crate::hash::BuildFx::default().hash_one(&self.0.0));
        self.0.1.set(Some(hash));
        state.write_u64(hash);
    }
}

impl<T> std::ops::Deref for SharedVec<T> {
    type Target = Vec<T>;

    fn deref(&self) -> &Vec<T> {
        &self.0.0
    }
}

impl<T: Clone> std::ops::DerefMut for SharedVec<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        let (list, hash) = std::rc::Rc::make_mut(&mut self.0);
        hash.set(None);
        list
    }
}

impl<T: Clone> SharedVec<T> {
    fn truncate(&mut self, len: usize) {
        if len < self.len() {
            Vec::truncate(self, len);
        }
    }
}

/// Which arguments of a value originated in a class path signature.
/// Only mixed results like Map<A, B>, with A from the receiver and B
/// inferred from the caller, need a list of argument positions.
#[derive(Clone)]
struct ClassPathValue {
    site: usize,
    positions: Option<std::rc::Rc<Vec<usize>>>,
}

impl ClassPathValue {
    fn all(site: usize) -> Self {
        Self { site, positions: None }
    }

    fn includes(&self, index: usize) -> bool {
        self.positions.as_ref().is_none_or(|p| p.contains(&index))
    }

    fn project(&self, receiver: &Type, result: &Type, site: usize) -> Option<Self> {
        let args = receiver.direct_arguments();
        let from_receiver = |ty: &Type| {
            args.iter().enumerate().any(|(i, t)| self.includes(i) && t == ty)
        };
        if from_receiver(result) {
            return Some(Self::all(site));
        }
        let result_args = result.direct_arguments();
        if !result_args.iter().any(from_receiver) {
            return None;
        }
        let positions = (!result_args.iter().all(from_receiver)).then(|| {
            std::rc::Rc::new(result_args.iter().enumerate()
                .filter_map(|(i, t)| from_receiver(t).then_some(i))
                .collect())
        });
        Some(Self { site, positions })
    }
}

struct Context<'a, 'p> {
    class: &'a Class,
    /// `calls::lasting_class(class)`.
    lasting: bool,
    classes: &'a Classes<'a>,
    probes: probes::Shared,
    anonymous_parents: probes::AnonymousParents<'a>,
    diagnostics: Option<&'p mut Vec<BodyDiagnostic>>,
    method: &'p Method,
    lexical_method: &'p Method,
    locals: SharedVec<(String, Type)>,
    scoped_locals: Vec<ScopedLocal>,
    initializing: Option<String>,
    inferring: Option<inferred_locals::InferredLocal>,
    /// Local variable whose initializer is being compiled (javac's `assignedTo` for lambda names).
    declaring: Option<String>,
    initializing_field: Option<&'a Field>,
    attribution_site: Option<usize>,
    in_initializer_block: bool,
    before_super: bool,
    /// The variables a lambda body's captured parameters stand for, by index in `locals`.
    captured_variables: HashMap<usize, String>,
    /// Names the lambda body also declares, with the parameter each means outside their scope. Such
    /// a parameter is named after its variable, which keeps their flow state apart.
    captured_names: HashMap<String, usize>,
    early_return: Option<usize>,
    lambda_receivers: references::ReceiverUses<'p>,
    failed_value_site: Option<usize>,
    /// Where the value converted next starts, if known.
    value_start: Option<usize>,
    /// The read behind the last conversion, if erasure cast it.
    converted_read: Option<usize>,
    /// The reads erasure has cast in this method.
    cast_reads: HashSet<usize>,
    /// Where the code that loads an `abstractLval` address begins, and the operand that Lower
    /// left its position at by converting it.
    parts_start: (usize, Option<usize>),
    /// Where the parentheses of the condition compiled next start.
    condition_start: Option<usize>,
    /// A parameterized class path value can expose an unresolved type argument
    /// through a later selection, such as api.items.get(0).
    class_path_value: Option<ClassPathValue>,
    /// javac resolves an inaccessible field to its symbol, so an assignment checks its value.
    inaccessible_write: Option<Type>,
    /// The next call is cast to its own type rather than to its target, as javac
    /// does for yielded values and arguments.
    own_result: bool,
    /// javac's `defaultSuperCallSite` after a `T.super.f`: field selections report
    /// not.encl.class until a method is checked.
    super_leak: bool,
    captured_calls: Vec<infer::CapturedCall>,
    erased_read: Option<Box<erasure::ErasedRead>>,
    /// The variable type of a compound concatenation, javac's indy result type.
    concat_result: Option<Type>,
    /// The own type of an argument conditional whose arms were coerced to the parameter type.
    coerced_argument: Option<Type>,
    /// TransTypes' `pt` for an intersection cast: the erased type its consumer expects.
    cast_target: Option<Type>,
    /// A string switch's result, declared after Lower's selector temporaries, and then its stash
    /// and slot.
    string_switch_result: Option<(usize, Type)>,
    string_switch_declared: Option<(Vec<switches::Stashed>, usize)>,
    type_test_read: Option<usize>,
    /// Site and erased declared type of the last read left uncast for a type test.
    type_test_declared: Option<(usize, Type)>,
    /// The type test operand's read skipped a cast to its generic type.
    type_test_erased: bool,
    /// javac's binding of an erased operand, `expr instanceof T $temp && $temp instanceof p`: its
    /// slot and the jumps taken when the reference test fails.
    erased_test: Option<(usize, Vec<usize>)>,
    deferred_read: Option<usize>,
    resources: Vec<resources::Cleanup>,
    tries: usize,
    resource_uses: HashMap<String, std::rc::Rc<std::cell::Cell<bool>>>,
    loops: Vec<JumpTarget>,
    yields: Vec<switches::YieldTarget>,
    breaks: Vec<JumpTarget>,
    labels: Vec<Label>,
    catches: Vec<String>,
    lambda_throws: Option<&'p [Type]>,
    lambda_site: Option<usize>,
    lambda_end: Option<usize>,
    /// Argument list of the callback call immediately inside an overloaded identity.
    factory_callback_site: Option<usize>,
    free_callback_site: Option<usize>,
    /// The enclosing generic invocation may still constrain this argument.
    generic_parent: bool,
    joint: Joint,
    generic_arguments: bool,
    /// The argument's parameter type was inferred, so the invocation reports a failure in it.
    inferred_argument: bool,
    /// Parenthesis of a nullary factory supplying the first input to a callback call.
    callback_input_site: Option<std::num::NonZeroUsize>,
    /// Parenthesis of the returned call whose empty varargs array erases to Object[].
    fresh_array_site: Option<std::num::NonZeroUsize>,
    /// Source offset of the outermost lambda being compiled.
    outermost_lambda: Option<usize>,
    /// Access methods of call receivers, numbered once the arguments are, as in `Lower`.
    access_frames: Vec<protected::AccessFrame>,
    lambda_argument: bool,
    /// The type arguments of the invocation whose functional argument is typed are inferred.
    inferred_call: bool,
    /// The lambda is an argument of such an invocation.
    inferred_lambda: bool,
    unchecked_argument: bool,
    /// Selector offset of a call typed as an argument of an enclosing call.
    argument_call: Option<usize>,
    /// Selector of the enclosing invocation while checking a poly argument.
    argument_selector: Option<usize>,
    /// A generic invocation checks an argument against a fixed formal.
    /// The enclosing inference cannot supply a target variable for this argument.
    fixed_generic_argument: bool,
    array_target: ArrayTarget,
    // A generic overload can supply further bounds on a nested callback.
    generic_overload: bool,
    loose_applicability: bool,
    thrown: Option<Vec<Thrown>>,
    /// Exceptions that leave a guard, also from its lambdas, are neither reported nor caught.
    ignore_thrown: bool,
    uncaught: Option<&'p mut Vec<BodyDiagnostic>>,
    inferred_returns: Option<probes::LambdaReturns>,
    /// Records the scope of each lambda result expression for the JLS 18.5.2.2 driver.
    return_scopes: Option<infer::BranchScopes>,
    rethrow_types: HashMap<String, Vec<Type>>,
    protected_writes: Vec<FinalAssignments>,
    final_locals: HashMap<String, (usize, AssignmentError)>,
    local_constants: HashMap<String, Literal>,
    /// Constant locals without a slot, by index in `locals`, as javac's `Gen.visitVarDef` emits
    /// no code for them without `-g`.
    virtual_locals: HashMap<String, usize>,
    probing_types: bool,
    // A missing call never reaches emission of its actual arguments.
    // Its argument probes perform the final check for these warnings.
    argument_warnings: bool,
    /// A probe for the assignments of an expression, which a cached type skips.
    probing_assignments: bool,
    /// Whether a yielded condition, by address and position, assigns in one outcome only.
    one_outcome: HashMap<(usize, Option<usize>), bool>,
    /// The argument parenthesis of a call typed against the formal of an inapplicable
    /// generic method.
    nested_argument_reason: Option<usize>,
    trace_resolution: bool,
    /// The applicable candidates of a call resolved before its arguments are typed, with the
    /// call site and the selected one, for the verbose resolution note.
    preselected_overloads: Option<(Option<usize>, Vec<calls::Candidate<'a>>, usize)>,
    recover_ambiguous_calls: bool,
    /// javac argument positions for calls being resolved, stored consecutively. `argument_frames`
    /// holds each call's start, innermost last.
    argument_positions: Vec<usize>,
    argument_frames: Vec<usize>,
    /// A receiver is attributed without constraints from the surrounding call.
    receiver_depth: usize,
    /// Method lookup classes keyed by class address, shared across contexts for the same class and
    /// their probes.
    method_owners: calls::MethodOwners<'a>,
    /// Opening `(` of the call being resolved, where javac reports errors found during the
    /// post-selection check.
    call_parens: Vec<Option<usize>>,
    branch_call_errors: Option<Vec<BranchError>>,
    /// Inference errors by invocation `(`, reported if the result does not fit the target.
    target_errors: HashMap<usize, (String, String)>,
    /// Invocations whose type cannot be inferred against the target even if the result fits it.
    forced_target_errors: HashSet<usize>,
    /// The function type parameters a reference search reports, when it searches with the
    /// inferred method's own type variables left free.
    reference_display: std::cell::RefCell<Option<Vec<Type>>>,
    /// Function type parameters with the inferred method's own type variables left free.
    reference_search_free: std::cell::RefCell<Option<Vec<Type>>>,
    missing_return_fields: Vec<(String, Option<usize>)>,
    next_loop: usize,
    final_write_sites: Vec<FinalWriteSite>,
    /// First writes to locals that are not final: the name, `next_loop` and the state's
    /// `first_repeating_loop` at the write.
    first_writes: Vec<(String, usize, usize)>,
    reused_addresses: std::rc::Rc<addresses::ReusedAddresses>,
    /// By the end of the block's statements.
    numbered_blocks: HashMap<usize, addresses::NumberedBlock>,
    /// Groups in `reused_addresses` and the local now at their `AssignAnalyzer` address.
    shared_addresses: Vec<(usize, String)>,
    /// `next_loop` when a declaration last made the variables of a group unassigned.
    cleared_addresses: HashMap<usize, usize>,
    /// Groups whose address a declaration has taken in a block that has not ended.
    taken_addresses: Vec<usize>,
    /// `reused_addresses` around the class, and the groups in it whose address a local here has.
    outer_addresses: addresses::OuterAddresses,
    outer_shared: Vec<(usize, String)>,
    /// The `try` statements around the code with an empty `finally`.
    empty_finallies: Vec<addresses::EmptyFinally>,
    finals: FinalAssignments,
    serial_access: Option<crate::lint::serial::AccessScope>,
    capture_context: CaptureKind,
    lambda_inputs: HashMap<String, CaptureSites>,
    /// Write sites among `lambda_inputs`.
    lambda_input_writes: HashSet<usize>,
    capture_uses: HashMap<String, CaptureSites>,
    initializer_static: Option<bool>,
    reassigned: HashSet<String>,
    forbidden_locals: HashSet<String>,
    /// Indices in `locals` of pattern variables within the expression or statement that introduced
    /// them.
    match_bindings: HashSet<usize>,
    /// How the next condition is recorded in the `CharacterRangeTable`.
    coverage_role: CoverageRole,
    /// The lambdas so far that capture values.
    coverage_captures: usize,
    /// Where the switch on the position of a string's label starts.
    coverage_positions: Vec<(usize, coverage::CoverageStart)>,
    /// The role of the condition being compiled.
    coverage_own: CoverageRole,
    /// Whether a part of the condition just compiled took over its role.
    coverage_moved: bool,
    coverage_selector: Option<coverage::CoverageStart>,
    /// The arm that the last jump of a conditional belongs to.
    coverage_arm: Option<(u32, u32)>,
    coverage_cache: coverage::CoverageCache,
    /// The slots of the synthetic locals of the records matched in the current statement.
    wide_records: Vec<(usize, Type)>,
    /// Type and slot of each pattern variable by name offset.
    declared_bindings: HashMap<usize, (Type, usize)>,
    /// Erased static type of the last type test's operand after TransTypes, where a read has its
    /// declared type.
    type_test_source: Option<Type>,
    /// Indices in `locals` of bindings sharing a hoisted placeholder's slot.
    slot_aliases: HashMap<usize, usize>,
    /// The positions of expressions that javac wraps in a `LetExpr` for pattern bindings.
    let_sites: HashSet<usize>,
    /// Expressions not compiled yet whose bindings javac declares right before them.
    binding_roots: Vec<(*const Expr, Option<usize>, usize)>,
    /// Where `TransPatterns` left the last pattern switch.
    switch_site: Option<usize>,
    /// Binding contexts by binding key, as `hoisting` registered them.
    hoist_roots: HashMap<usize, std::rc::Rc<[hoisting::HoistDecl]>>,
    /// Bindings that were declared before the statement whose context they belong to.
    early_bindings: HashSet<usize>,
    /// The slot the next `push_local` aliases.
    pending_alias: Option<usize>,
    /// Keys javac's `processCases` replaces with another case's binding.
    hoist_aliases: HashMap<usize, usize>,
    /// Component tests of a merged record case its nested switches made.
    merged_prefix: Option<Vec<Vec<usize>>>,
    /// Ordinary switch dispatch places case bindings by position.
    hoist_disabled: bool,
    /// Start of javac's innermost scope in `locals` (block, binding environment, `for`, `case` or
    /// record pattern).
    binding_scope: usize,
    /// The first local declared in code that Gen drops, up to the end of its block.
    dead_locals: usize,
    /// Errors of javac's AssignAnalyzer so far.
    flow_errors: usize,
    /// Name positions of bindings that triggered `match.binding.exists` (javac's `CLASH`).
    clashed_bindings: HashSet<usize>,
    /// Whether the current statement is unreachable.
    dead_code: bool,
    /// AliveAnalyzer's `RECOVERY`: the end of the last statement is only reachable from one
    /// reported as unreachable.
    recovering: bool,
    dead_writes: dead_writes::DeadWrites,
    /// The next condition is an `if` condition that javac's `Lower` drops.
    lower_condition: bool,
    /// The next condition is a `?:` condition, which javac's `Lower` folds like an `if` one.
    lower_conditional: bool,
    /// The next condition is an operand, which javac attributes without a target.
    operand_condition: bool,
    /// The value whose state when false is wanted, and that state.
    false_outcome: Option<(usize, Option<FinalAssignments>)>,
    /// Checks the receiver of a constant field read by simple name without using it, as javac's
    /// `Gen.genExpr` loads only the value.
    constant_receiver: bool,
    /// Whether the last method reference became a lambda, as javac 25's `TransTypes` makes it.
    early_lambda: bool,
    discarded_catch: bool,
    /// The code around parts that javac generates nothing for.
    ungenerated: Vec<Ungenerated>,
    /// Whether the last branch of Gen's `CondItem` is `goto_` or `dontgoto`. With no other
    /// outcome, `isTrue` or `isFalse` holds.
    condition_goto: Option<bool>,
    /// The labels of the statement that is about to be compiled.
    statement_labels: Vec<String>,
    /// Number of locals preceding the current `when` guard.
    guard_locals: Option<usize>,
    /// Constructor call (argument position) whose type an analyzer probe requested.
    observe: Option<usize>,
    observed: Option<Type>,
    pool: &'p mut Pool,
    code: Code,
}

impl<'a, 'p> Context<'a, 'p> {
    fn new(
        class: &'a Class,
        classes: &'a Classes<'a>,
        method: &'p Method,
        pool: &'p mut Pool,
    ) -> Self {
        Self {
            class,
            lasting: calls::lasting_class(class),
            classes,
            probes: Default::default(),
            anonymous_parents: Default::default(),
            diagnostics: None,
            method,
            lexical_method: method,
            locals: Default::default(),
            scoped_locals: vec![],
            initializing: None,
            inferring: None,
            declaring: None,
            initializing_field: None,
            attribution_site: method.source_span.as_deref().map(|s| s.body),
            in_initializer_block: false,
            before_super: false,
            captured_variables: Default::default(),
            captured_names: Default::default(),
            early_return: None,
            lambda_receivers: Default::default(),
            failed_value_site: None,
            value_start: None,
            converted_read: None,
            cast_reads: HashSet::default(),
            parts_start: (0, None),
            condition_start: None,
            class_path_value: None,
            inaccessible_write: None,
            own_result: false,
            super_leak: false,
            captured_calls: vec![],
            erased_read: None,
            concat_result: None,
            coerced_argument: None,
            cast_target: None,
            string_switch_result: None,
            string_switch_declared: None,
            type_test_read: None,
            type_test_declared: None,
            type_test_erased: false,
            erased_test: None,
            deferred_read: None,
            resources: vec![],
            tries: 0,
            resource_uses: HashMap::default(),
            loops: vec![],
            yields: vec![],
            breaks: vec![],
            labels: vec![],
            catches: vec![],
            lambda_throws: None,
            lambda_site: None,
            lambda_end: None,
            callback_input_site: None,
            factory_callback_site: None,
            free_callback_site: None,
            generic_parent: false,
            joint: Joint::default(),
            generic_arguments: false,
            inferred_argument: false,
            fresh_array_site: None,
            outermost_lambda: None,
            access_frames: Vec::new(),
            lambda_argument: false,
            inferred_call: false,
            inferred_lambda: false,
            unchecked_argument: false,
            argument_call: None,
            argument_selector: None,
            fixed_generic_argument: false,
            array_target: ArrayTarget::Inferred,
            generic_overload: false,
            loose_applicability: false,
            thrown: None,
            ignore_thrown: class.anonymous.as_ref().is_some_and(|a| a.in_guard.get())
                || class.local.as_ref().is_some_and(|l| l.in_guard.get()),
            uncaught: None,
            inferred_returns: None,
            return_scopes: None,
            rethrow_types: HashMap::default(),
            protected_writes: vec![],
            final_locals: HashMap::default(),
            local_constants: HashMap::default(),
            virtual_locals: HashMap::default(),
            probing_types: false,
            argument_warnings: false,
            probing_assignments: false,
            one_outcome: HashMap::default(),
            nested_argument_reason: None,
            trace_resolution: pool.emitting && classes.resolution_notes.is_some(),
            preselected_overloads: None,
            recover_ambiguous_calls: false,
            argument_positions: vec![],
            argument_frames: vec![],
            receiver_depth: 0,
            method_owners: Default::default(),
            call_parens: vec![],
            branch_call_errors: None,
            target_errors: HashMap::default(),
            forced_target_errors: HashSet::default(),
            reference_display: Default::default(),
            reference_search_free: Default::default(),
            missing_return_fields: vec![],
            next_loop: 0,
            final_write_sites: vec![],
            first_writes: vec![],
            reused_addresses: Default::default(),
            numbered_blocks: HashMap::default(),
            outer_addresses: addresses::outer_addresses(),
            outer_shared: vec![],
            empty_finallies: vec![],
            shared_addresses: vec![],
            cleared_addresses: HashMap::default(),
            taken_addresses: vec![],
            finals: FinalAssignments::default(),
            serial_access: None,
            capture_context: CaptureKind::InnerClass,
            lambda_inputs: HashMap::default(),
            lambda_input_writes: HashSet::default(),
            capture_uses: HashMap::default(),
            initializer_static: match method.name.as_str() {
                "<init>" => Some(false),
                "<clinit>" => Some(true),
                _ => None,
            },
            reassigned: HashSet::default(),
            forbidden_locals: HashSet::default(),
            match_bindings: HashSet::default(),
            wide_records: vec![],
            declared_bindings: HashMap::default(),
            coverage_role: CoverageRole::default(),
            coverage_captures: 0,
            coverage_positions: vec![],
            coverage_own: CoverageRole::default(),
            coverage_moved: false,
            coverage_selector: None,
            coverage_arm: None,
            coverage_cache: Default::default(),
            type_test_source: None,
            slot_aliases: HashMap::default(),
            let_sites: Default::default(),
            binding_roots: vec![],
            switch_site: None,
            hoist_roots: HashMap::default(),
            pending_alias: None,
            hoist_aliases: HashMap::default(),
            early_bindings: Default::default(),
            merged_prefix: None,
            hoist_disabled: false,
            binding_scope: 0,
            dead_locals: usize::MAX,
            flow_errors: 0,
            clashed_bindings: HashSet::default(),
            dead_code: false,
            recovering: false,
            dead_writes: Default::default(),
            lower_condition: false,
            lower_conditional: false,
            operand_condition: false,
            false_outcome: None,
            constant_receiver: false,
            early_lambda: false,
            discarded_catch: false,
            ungenerated: vec![],
            condition_goto: None,
            statement_labels: vec![],
            guard_locals: None,
            observe: None,
            observed: None,
            pool,
            code: Code::default(),
        }
    }

    fn compile_method(mut self, delegates: &mut Delegations) -> Result<Option<Code>> {
        let method = self.method;
        if method.flags & STATIC == 0 {
            self.declare("this", &Type::Object(self.class.name.clone().into()))?;
        }
        if method.name == "<init>"
            && let Some(outer) = self.class.outer_instance()
        {
            self.declare("<outer>", &Type::Object(outer.into()))?;
        }
        let hidden = types::hidden_parameters(self.class, method);
        if let Some(span) = method.source_span.as_deref() {
            for ((name, _), &offset) in method.params.iter().skip(hidden).zip(&span.parameters) {
                self.share_outer_address(offset, name);
            }
        }
        // javac does not validate the parameters of an anonymous class's synthetic constructor.
        let synthetic = method.name == "<init>" && self.class.anonymous.is_some();
        for (index, (name, ty)) in method.params.iter().enumerate() {
            if !synthetic {
                self.check_declared_type(
                    ty,
                    method.source_span.as_deref().and_then(|s| {
                        Some(TypeUseSite::Parameter(s.name, index.checked_sub(hidden)?))
                    }),
                )?;
            }
            let annotations = index
                .checked_sub(hidden)
                .filter(|_| !synthetic && method.source_span.is_some())
                .and_then(|i| method.parameter_annotations.get(i))
                .filter(|a| !a.is_empty());
            match annotations {
                Some(annotations) => {
                    let annotated =
                        crate::annotation::annotate_type(self.classes, ty, annotations, true);
                    self.push_local(name, &annotated)
                }
                None => self.push_local(name, ty),
            };
            // javac gives a declared type it reports inaccessible its error type.
            if !synthetic
                && index >= hidden
                && method.source_span.is_some()
                && !method.name.starts_with("lambda$")
                && self.inaccessible_receiver_class(ty)?.is_some()
            {
                self.mark_erroneous_local(self.locals.len() - 1);
            }
        }
        // Like javac's `Gen.genMethod`, the limit leaves out captured variables.
        let declared_slots = self.local_slots();
        if method.name == "<init>" {
            for c in self.class.local_captures() {
                self.declare_validated(&format!("<capture:{}>", c.local), &c.field.ty)?;
            }
        }
        self.check_declared_type(
            &method.ret,
            method
                .source_span
                .as_deref()
                .map(|s| TypeUseSite::At(s.name)),
        )?;
        if declared_slots > 255 {
            return Err("too many method parameters".into());
        }
        if method.flags & (ABSTRACT | NATIVE) != 0
            && (self.diagnostics.is_none()
                || method.source_span.as_deref().is_none_or(|span| span.body == span.end))
        {
            return Ok(None);
        }
        let parameter_scope = self.locals.len();
        let mut initializer_annotations = None;
        let mut body = method.body.as_slice();
        if method.name == "<init>" {
            self.source_line(method.source_span.as_deref().map(|s| s.body).or_else(|| {
                self.class
                    .hierarchy_sites
                    .as_ref()
                    .map(|sites| sites.declaration)
            }));
        }
        if method.name == "<init>" {
            let Some(rest) =
                self.constructor_prologue(body, delegates, &mut initializer_annotations)?
            else {
                return Ok(None);
            };
            body = rest;
        } else if method.source_span.is_none() && method.name != "<clinit>" {
            self.source_line(self.class_start());
        }
        self.code.record_accessors.get_or_insert_with(Vec::new);
        let falls = self.statements(body)?;
        if let Some(offset) = self.early_return {
            self.constructor_placement(
                offset,
                ConstructorPlacement::Return(
                    method.source_span.as_deref().map_or(offset, |s| s.end),
                ),
            );
        }
        self.finish_record_region(parameter_scope, falls)?;
        if falls {
            if method.ret != Type::Void {
                self.flow_issue(
                    method.source_span.as_deref().map(|s| s.end),
                    BodyError::MissingReturn,
                    || msg!("compiler.err.missing.ret.stmt"),
                )?;
                self.close_scoped_locals(parameter_scope)?;
                return Ok(None);
            }
            self.check_finals(method.source_span.as_deref().map(|s| s.end))?;
            let end = match method.source_span.as_deref() {
                Some(span) => Some(span.end),
                None => self.initializer_end(method),
            };
            self.source_line(end);
            if self.code.alive() {
                self.code.op(0xb1, 0);
            }
            if method.source_span.is_none()
                && method.name == "<init>"
                && self.classes.compiler_level >= 24
                && !self.classes.null_check_outer_this
                && self.class.has_instance_initializers()
                && self.class.local_captures().next().is_none()
            {
                // Only once all classes have compiled is it known whether that block is there.
                let line = self.line_at(self.assigned_end());
                self.code.return_without_outer_this(line);
            }
        }
        for (name, offset) in std::mem::take(&mut self.missing_return_fields) {
            let end = method.source_span.as_deref().map(|s| s.end).or(offset);
            let error = AssignmentError::UninitializedAtReturn(end.unwrap_or_default());
            self.assignment_error(error, &name, offset)?;
        }
        self.close_scoped_locals(parameter_scope)?;
        if let Some((start, end)) = initializer_annotations {
            self.code.move_initializer_annotations_last(start, end);
        }
        if let Some(coverage) = self.class.source.as_ref().and_then(|s| s.coverage.as_ref())
            && let Some(span) = method.source_span.as_deref()
        {
            self.code
                .cover(0, self.code.position(), coverage.range(span.body, span.end + 1).map(Into::into), 2);
        }
        Ok(Some(self.code))
    }
    /// The constructor prologue: the explicit or implicit `this(...)` or `super(...)` call and,
    /// unless it delegates, the field initializers and instance initializer blocks. Returns the
    /// rest of the body, or `None` when the constructor compiles to no code.
    fn constructor_prologue(
        &mut self,
        mut body: &'p [Statement],
        delegates: &mut Delegations,
        initializer_annotations: &mut Option<([usize; 2], [usize; 2])>,
    ) -> Result<Option<&'p [Statement]>> {
        let method = self.method;
        // A hidden java.lang.Object declaration also has no superclass.
        // Do not treat a recovered super() as delegation to this().
        let parent = self.class.parent.as_deref().unwrap_or("java/lang/Object");
        let invocation = body
            .iter()
            .position(|s| matches!(s.kind, Stmt::This(_) | Stmt::Super(..)))
            .filter(|&index| index == 0 || self.classes.compiler_level >= 22);
        if let Some(components) = &self.class.components
            && let Some(span) = method.source_span.as_deref()
            && !method
                .params
                .iter()
                .map(|(_, ty)| ty.erased())
                .eq(components.iter().map(|c| c.ty.erased()))
            && !span.record_delegates
        {
            self.attribution_error(
                span.name,
                BodyError::NonCanonicalConstructor(self.class.name.clone()),
            );
        }
        if let Some(index) = invocation {
            let (prologue, invocation) = body.split_at(index);
            self.before_super = true;
            for stmt in prologue {
                if !self.statement(stmt)? {
                    return Err("unreachable constructor invocation".into());
                }
            }
            if !prologue.is_empty()
                && self.classes.compiler_level >= 23
                && self.classes.source_level < 25
                && !self.classes.preview
                && let Stmt::This(args) | Stmt::Super(_, args) = &invocation[0].kind
            {
                self.attribution_error(args.offset, BodyError::FlexibleConstructorsDisabled);
            }
            self.source_line(method.source_span.as_deref().map(|s| s.body));
            body = invocation;
        }
        let delegate_site = body.first().and_then(|s| match &s.kind {
            Stmt::This(args) => Some(args.offset),
            _ => None,
        });
        let delegating = delegate_site.is_some();
        if !delegating {
            if self.classes.compiler_level < 24 {
                self.store_enclosing_instance();
            }
            for c in self.class.local_captures() {
                let (slot, ty) = self
                    .slot(&format!("<capture:{}>", c.local))
                    .ok_or("missing local class capture parameter")?;
                self.code.op(0x2a, 1);
                self.code.load(slot, &ty)?;
                let field = self
                    .pool
                    .field(&self.class.name, &c.field.name, &ty.descriptor());
                self.code.indexed(0xb5, field, -ty.width() - 1);
            }
            if self.classes.compiler_level >= 24 {
                self.store_enclosing_instance();
            }
        }
        let covered = self.coverage_start().filter(|_| invocation.is_some());
        let call = &body[..usize::from(covered.is_some())];
        if invocation.is_some() {
            self.source_line(body[0].offset);
        }
        if self.class.name == "java/lang/Object" && !delegating {
            // The root class has no superclass, so its constructor calls none.
            if let Some(Statement {
                kind: Stmt::Super(..),
                offset: Some(offset),
            }) = body.first()
            {
                let raw = self.diagnostics.is_some();
                let message = diag!(raw, "compiler.err.no.superclass", "java.lang.Object");
                self.case_error(*offset, BodyError::MethodDeclaration(message))?;
                body = &body[1..];
            }
        } else if self.class.is_enum_declaration() && !delegating {
            if let Some(Statement {
                kind: Stmt::Super(..),
                offset,
            }) = body.first()
            {
                let offset = offset.ok_or("explicit super(...) in an enum constructor")?;
                self.attribution_error(offset, BodyError::EnumSuperCall(self.class.name.clone()));
                body = &body[1..];
                self.before_super = false;
            }
            self.load_this()?;
            self.code.local(0x19, 1, 1)?;
            self.code.local(0x15, 2, 1)?;
            let init = self.pool.method(parent, "<init>", "(Ljava/lang/String;I)V");
            self.code.indexed(0xb7, init, -3);
        } else if parent == "java/lang/Enum"
            && !delegating
            && self.diagnostics.is_some()
            && !matches!(
                body.first().map(|s| &s.kind),
                Some(Stmt::Super(_, args)) if !args.values.is_empty()
            )
        {
            // javac prepends the name and ordinal to the arguments of a `java.lang.Enum`
            // constructor call; the class already has `enum.no.subclassing`.
            if matches!(body.first().map(|s| &s.kind), Some(Stmt::Super(..))) {
                body = &body[1..];
            }
            self.before_super = false;
        } else if let Some(super_init) = self
            .class
            .anonymous
            .as_ref()
            .and_then(|a| a.super_constructor.get())
        {
            self.code.op(0x2a, 1);
            let mut width = 1;
            if super_init.outer.is_some() && super_init.qualifier.is_none() {
                let parent = self.classes.superclasses(&self.class.name)?[0];
                let before_super = std::mem::replace(&mut self.before_super, true);
                let site = self.class.hierarchy_sites.as_ref().map(|s| s.declaration);
                self.load_enclosing_instance_at(parent, site)?;
                self.before_super = before_super;
                width += 1;
            }
            let mut slot = 1 + usize::from(self.class.outer_instance().is_some());
            if super_init.qualifier.is_some() {
                self.code.local(0x19, slot, 1)?;
                self.check_not_null(None);
                width += 1;
                slot += 1;
            }
            for (_, ty) in &super_init.params {
                self.code.load(slot, ty)?;
                slot += ty.width() as usize;
                width += ty.width();
            }
            for local in &super_init.captures {
                let own = self.class.local_captures().find(|c| c.variable == *local);
                if let Some((slot, ty)) =
                    own.and_then(|c| self.slot(&format!("<capture:{}>", c.local)))
                {
                    self.code.load(slot, &ty)?;
                    width += ty.width();
                    continue;
                }
                // A superclass declared later, whose free variables javac 25 did not know.
                let parent = self.classes.superclasses(&self.class.name)?[0];
                let capture = parent
                    .local_captures()
                    .find(|c| c.variable == *local)
                    .ok_or("missing superclass capture")?;
                let before_super = std::mem::replace(&mut self.before_super, true);
                self.load_captured(capture)?;
                self.before_super = before_super;
                width += capture.field.ty.width();
            }
            let descriptor = if let Some((bridge, index)) = &super_init.bridge {
                self.code.constructor_access(parent, *index);
                width += 1;
                bridge
            } else {
                &super_init.descriptor
            };
            let index = self.pool.method(parent, "<init>", descriptor);
            self.code.indexed(0xb7, index, -width);
        } else {
            let constructor_site = match body.first() {
                Some(Statement {
                    kind: Stmt::Super(_, args),
                    ..
                }) if args.explicit_selector.is_some() => args.explicit_selector,
                first => first.and_then(|s| s.offset),
            };
            let explicit_super = matches!(body.first().map(|s| &s.kind), Some(Stmt::Super(..)));
            let this_call = matches!(body.first().map(|s| &s.kind), Some(Stmt::This(..)));
            let access_site = match body.first().map(|s| &s.kind) {
                Some(Stmt::This(args) | Stmt::Super(_, args)) => Some(args.offset),
                _ => self
                    .method
                    .source_span
                    .as_deref()
                    .map(|span| span.body)
                    .or_else(|| self.class.hierarchy_sites.as_ref().map(|s| s.declaration)),
            };
            let explicit = match body.first().map(|s| &s.kind) {
                Some(Stmt::Super(_, args) | Stmt::This(args)) => args.constructor_types.as_deref(),
                _ => None,
            };
            let call_end = match body.first().map(|s| &s.kind) {
                Some(Stmt::Super(_, args) | Stmt::This(args)) => Some(args.end),
                _ => None,
            };
            let call_paren = match body.first().map(|s| &s.kind) {
                Some(Stmt::Super(_, args) | Stmt::This(args)) => Some(args.offset),
                _ => None,
            };
            let explicit_call = body
                .first()
                .filter(|s| matches!(s.kind, Stmt::Super(..) | Stmt::This(_)));
            let mut invoked = None;
            let (owner_name, qualifier, args, last_arg, positions) = match body {
                [
                    Statement {
                        kind: Stmt::Super(qualifier, args),
                        ..
                    },
                    rest @ ..,
                ] => {
                    body = rest;
                    (
                        parent,
                        qualifier.as_ref(),
                        args.values.as_slice(),
                        Some(args.last.into()),
                        Some(&*args.positions),
                    )
                }
                [
                    Statement {
                        kind: Stmt::This(args),
                        ..
                    },
                    rest @ ..,
                ] => {
                    body = rest;
                    (
                        self.class.name.as_str(),
                        None,
                        args.values.as_slice(),
                        Some(args.last.into()),
                        Some(&*args.positions),
                    )
                }
                _ => (parent, None, &[][..], None, None),
            };
            let scope = self.locals.len();
            self.before_super = true;
            if let Some(call) = explicit_call {
                self.hoist_statement(call);
            }
            if let Some(types) = explicit {
                self.instruction_annotations(&types.annotations)?;
            }
            let invalid_parent = !delegating
                && (self.class.parent.is_none()
                    || self.class.hierarchy_sites.as_ref().is_some_and(|s| s.invalid_parent));
            let (args, qualifier) = if invalid_parent {
                for arg in args.iter().filter(|arg| !calls::deferred_argument(arg)) {
                    self.diagnose_argument_expressions(std::slice::from_ref(arg), false);
                }
                if let Some(qualifier) = qualifier {
                    self.diagnose_argument_expressions(std::slice::from_ref(qualifier), false);
                }
                (&[][..], None)
            } else {
                (args, qualifier)
            };
            // javac attributes the rest of the body after a failed constructor call.
            let mut failed = false;
            macro_rules! abandoned {
                ($call:lifetime) => {{
                    if self.diagnostics.is_none() {
                        return Ok(None);
                    }
                    failed = true;
                    self.code.op(0x2a, 1);
                    break $call (String::from("()V"), 0);
                }};
            }
            let (desc, arity) = if owner_name == "java/lang/Object"
                && args.is_empty()
                && qualifier.is_none()
            {
                self.code.op(0x2a, 1);
                ("()V".into(), 0)
            } else {
                'call: {
                    let owner = self.classes.get(owner_name)?;
                    // Enter reported an inaccessible superclass. javac treats it as erroneous and
                    // skips constructor lookup.
                    if !self.type_accessible(owner)? {
                        if self.diagnostics.is_none() && !self.classes.entered_with_errors {
                            return Err(format!("inaccessible superclass '{owner_name}'"));
                        }
                        abandoned!('call);
                    }
                    if self.crosses_static_member(owner, false)? {
                        self.case_error(
                            if explicit_super {
                                constructor_site
                            } else {
                                access_site
                            }
                            .unwrap_or_default(),
                            BodyError::LocalInStatic(owner.local.as_ref().unwrap().name.clone()),
                        )?;
                        abandoned!('call);
                    }
                    let implicit_outer = if qualifier.is_none()
                        && let Some(required) = owner.outer_instance()
                    {
                        let site = if explicit_super {
                            constructor_site
                        } else {
                            access_site
                        }
                        .unwrap_or_default();
                        match self.enclosing_instance_from(owner, true)? {
                            None => {
                                self.attribution_error(
                                    site,
                                    BodyError::EnclosingInstanceRequired(owner_name.to_owned()),
                                );
                                abandoned!('call);
                            }
                            Some((_, true)) => {
                                self.missing_instance(owner, required, site)?;
                                if owner.local.is_none() || self.classes.compiler_level < 24 {
                                    abandoned!('call);
                                }
                                None
                            }
                            Some(_) if self.class.flags & STATIC != 0 => {
                                self.classes.lower_errors.borrow_mut().push(BodyDiagnostic {
                                    offset: access_site.unwrap_or_default(),
                                    kind: BodyError::NoEnclosingInstance(required.to_owned()),
                                });
                                None
                            }
                            Some((scope, false)) => Some(scope),
                        }
                    } else {
                        None
                    };
                    let receiver = self.lexical_instance_type(self.class)?;
                    let qualified_outer = if let Some(base) = qualifier
                        && owner.outer_instance().is_none()
                        && self.diagnostics.is_some()
                    {
                        self.attribution_error(
                            constructor_site.unwrap_or_default(),
                            BodyError::IllegalQualifiedSuper(owner.name.clone()),
                        );
                        // javac attributes the qualifier against the superclass type.
                        let site = types::as_super(self.classes, &receiver, &owner.name)?
                            .unwrap_or_else(|| Type::Object(owner.name.clone().into()));
                        if let Some(at) = erasure::read_site(base) {
                            let depth = self.code.stack_depth();
                            self.checked_assignment_at(base, &site, Some(at))?;
                            while self.code.stack_depth() > depth {
                                self.code.op(0x57, -1);
                            }
                        } else {
                            self.diagnose_argument_expressions(std::slice::from_ref(base), false);
                        }
                        None
                    } else if let Some(base) = qualifier {
                        let outer = owner.outer_instance().ok_or_else(|| {
                            format!("{} does not take an enclosing instance", owner.name)
                        })?;
                        let required = match types::as_super(self.classes, &receiver, &owner.name)?
                        {
                            Some(Type::Member(enclosing, _)) => *enclosing,
                            _ => Type::Object(outer.to_owned().into()),
                        };
                        let qualify = |this: &mut Self| -> Result<()> {
                            // javac attributes the qualifier against the enclosing type.
                            if this.diagnostics.is_some()
                                && let Some(at) = erasure::read_site(base)
                            {
                                let actual =
                                    this.deferring_read(base, |s| s.target_expr(base, &required))?;
                                this.coerce_erased_read(base, &required)?;
                                let actual = types::capture_conversion(this.classes, actual, base);
                                this.convert_assignment_at(&actual, &required, base, Some(at))?;
                                this.check_not_null(this.tree_site(base));
                                return Ok(());
                            }
                            let context = CallContext::standalone(base);
                            let actual = this.invocation_expr(base, context)?;
                            if actual.class_name().is_none() {
                                return Err("a superclass constructor qualifier requires an \
                                        enclosing object"
                                    .into());
                            }
                            this.convert(&actual, &required)?;
                            // Attr.makeNullCheck skips a `new` instance.
                            if !matches!(
                                base,
                                Expr::New(..) | Expr::Anonymous(..) | Expr::MemberNew(..)
                            ) {
                                this.check_not_null(this.tree_site(base));
                            }
                            Ok(())
                        };
                        // Lower passes the qualifier as the first argument, after `this`.
                        if base.contains_switch() {
                            self.code.op(0x2a, 1);
                            self.code.hold(Held::UninitializedThis);
                            let result = qualify(self);
                            self.code.release(1);
                            result?;
                            Some((None, required))
                        } else {
                            let (result, code) = self.nested_code_ahead(1, qualify);
                            result?;
                            Some((Some(code), required))
                        }
                    } else {
                        None
                    };
                    let Some(mut candidates) = self.constructor_candidates(
                        owner,
                        Some(&receiver),
                        args,
                        explicit,
                        if explicit.is_some() {
                            constructor_site
                        } else {
                            access_site
                        },
                        calls::ConstructorUse::Super { raw: false },
                    )?
                    else {
                        abandoned!('call);
                    };
                    let mut saved = SavedCallArguments::default();
                    let input_args = args;
                    let params = if args.iter().any(Expr::branches) {
                        let Some(params) =
                            self.with_argument_positions((positions, call_paren), |this| {
                                this.branch_parameters(
                                    owner,
                                    calls::ReceiverType::Lexical(Some(&receiver)),
                                    &mut candidates,
                                    args,
                                    (constructor_site, last_arg),
                                    None,
                                    None,
                                )
                            })?
                        else {
                            abandoned!('call);
                        };
                        Some(params)
                    } else {
                        None
                    };
                    let stashing = args.iter().any(Expr::contains_switch);
                    if let Some(params) = &params
                        && !stashing
                    {
                        saved = self.save_call_arguments(
                            args, params, ArgumentStorage::Buffers, &candidates, Some(&receiver),
                        )?;
                    }
                    if !matches!(qualified_outer, Some((None, _))) {
                        self.code.op(0x2a, 1);
                    }
                    let mut below = vec![Held::UninitializedThis];
                    if let Some((qualifier, ty)) = qualified_outer {
                        if let Some(code) = qualifier {
                            self.append_qualifier(code, &below)?;
                        }
                        below.push(Held::Value(ty));
                    } else if let Some(scope) = implicit_outer {
                        self.load_lexical_this(scope)?;
                        below.push(Held::Value(Type::Object(scope.name.clone().into())));
                    } else if owner.outer_instance().is_some() {
                        self.code.op(0x01, 1);
                        below.push(Held::Value(Type::Null));
                    }
                    if let Some(params) = &params
                        && stashing
                    {
                        saved = self.hold_call_arguments(
                            args, params, &below, &candidates, Some(&receiver),
                        )?;
                    }
                    let args = match params {
                        Some(_) => saved.names.as_slice(),
                        None => args,
                    };
                    let Some(mut call) =
                        self.with_argument_positions((positions, call_paren), |this| {
                            // javac reports an implicit `super()` at the constructor body.
                            let site = if explicit_super || this_call {
                                constructor_site.or(access_site)
                            } else {
                                access_site
                            };
                            let selected = this.select(
                                owner,
                                calls::ReceiverType::Lexical(Some(&receiver)),
                                &mut candidates,
                                args,
                                CallContext::Infer,
                                site,
                                calls::ArgumentCheck::Invocation {
                                    originals: Some(input_args),
                                    unchecked: saved.unchecked,
                                    explicit: None,
                                },
                            );
                            match selected {
                                Err(error) if this.report_missing_class(&error, access_site) => Ok(None),
                                selected => selected,
                            }
                        })?
                    else {
                        if self.diagnostics.is_none() {
                            return Ok(None);
                        }
                        failed = true;
                        break 'call (String::from("()V"), below.len() as i32 - 1);
                    };
                    if last_arg.is_some() {
                        self.source_call(access_site, &call, &Type::Void);
                    }
                    let method = call.method;
                    call.check_varargs_access(self, access_site, None, &saved.types)?;
                    call.warn_identity(&self, explicit, positions.unwrap_or_default());
                    call.warn_unsafe_varargs(&self, args, positions.unwrap_or_default());
                    if call.method.infers(self) {
                        self.check_inferred_creations(input_args)?;
                    }
                    if self.pool.emitting
                        && let (Some(at), Some(end), Some(positions)) =
                            (access_site, call_end, positions)
                        && (!call.errors.invalid_value() && !saved.errors.invalid_value()
                            || call.recovered_names())
                    {
                        call.report_warnings(self, at, end, args, positions, false);
                    }
                    // javac's Flow reports at the explicit call's parenthesis.
                    let offset = call_paren
                        .or(constructor_site.filter(|_| explicit_super || this_call))
                        .or(access_site);
                    if self.pool.emitting {
                        crate::lint::api::method(
                            self.classes,
                            self.class,
                            owner,
                            method,
                            if last_arg.is_some() {
                                constructor_site
                            } else {
                                access_site
                            },
                            None,
                        );
                    }
                    call.packed = saved.packed;
                    call.stack_arguments(std::mem::take(&mut saved.code), below);
                    call.emit_arguments(self, offset, last_arg)?;
                    invoked = Some((method.method, owner));
                    self.constructor_call(owner, method)?
                }
            };
            self.truncate_locals(scope);
            self.before_super = false;
            if owner_name == self.class.name && !failed {
                delegates.push((
                    self.class.binary_descriptor(method),
                    desc.clone(),
                    constructor_site,
                ));
            }
            let init = self.pool.method(owner_name, "<init>", &desc);
            self.source_line(call_paren);
            self.code.indexed(0xb7, init, -1 - arity);
            if let Some((method, owner)) = invoked {
                self.note_missing_parameters(method, owner, access_site)?;
            }
        }
        self.code.initialized_this_at = self.code.position();
        if let (Some(start), [call]) = (covered, call) {
            self.cover_statement(start, call);
        }
        if delegating {
            for f in &self.class.fields {
                if self.tracks_final(f) {
                    if self.finals.possible.contains(&f.name) {
                        self.assignment_error(
                            AssignmentError::AlreadyAssigned,
                            &f.name,
                            delegate_site,
                        )?;
                    }
                    self.finals.record(&f.name);
                }
            }
        }
        // Without another constructor, only the errors of the initializers count.
        let sole = || {
            let mut constructors = self.class.methods.iter().filter(|m| m.name == "<init>");
            self.diagnostics.is_some()
                && constructors.clone().next().is_some_and(|first| std::ptr::eq(first, method))
                && constructors.all(|m| m.body.iter().any(|s| matches!(s.kind, Stmt::This(_))))
        };
        if self.class.has_instance_initializers() && (!delegating || sole()) {
            self.code.record_accessors = Some(Vec::new());
            let start = self.code.annotation_counts();
            // Reserved slots keep their names: frames record unassigned bindings as `top`.
            let mut hidden = vec![];
            for i in 1..self.locals.len() {
                if !self.reserved_slot(i) {
                    hidden.push((i, self.rename_local(i, format!("<constructor:{i}>"))));
                }
            }
            let state = (
                std::mem::take(&mut self.reassigned),
                std::mem::take(&mut self.capture_uses),
                std::mem::take(&mut self.final_locals),
                std::mem::take(&mut self.local_constants),
                std::mem::take(&mut self.finals.unassigned),
                std::mem::take(&mut self.finals.local_writes),
            );
            let mut blocks = self.class.initializer_blocks.iter().peekable();
            let mut falls = true;
            for index in 0..=self.class.fields.len() {
                while let Some(block) = blocks.next_if(|b| b.before_field == index) {
                    if !falls {
                        self.unreachable_statement(Some(block.offset))?;
                    }
                    let covered = self.coverage_start();
                    falls = self.initializer(&block.body, block.offset, block.end)?;
                    self.cover_block(covered, Some(block.end), 3);
                }
                let Some(field) = self.class.fields.get(index) else {
                    break;
                };
                if let Some(init) = &field.initializer {
                    if !std::mem::replace(&mut falls, true) {
                        self.unreachable_statement(field.offset)?;
                    }
                    let before = self.analyzing().then(|| self.snapshot());
                    let covered = self.coverage_start();
                    self.source_line(self.field_start(field).or(init.offset));
                    self.attribution_at(field.offset, |ctx| {
                        ctx.initialize_field_value(field, init)
                    })?;
                    self.wide_records.clear();
                    if let Some(before) = before {
                        let stmt = Statement {
                            offset: init.offset,
                            kind: Stmt::InitStatic(index, (**init).clone()),
                        };
                        self.analyze(&stmt, &before);
                    }
                    let reference =
                        self.pool
                            .field(&self.class.name, &field.name, &field.ty.descriptor());
                    self.code.indexed(0xb5, reference, -field.ty.width() - 1);
                    self.cover_field(covered, index);
                }
            }
            *initializer_annotations = Some((start, self.code.annotation_counts()));
            for (i, name) in hidden {
                self.rename_local(i, name);
            }
            (
                self.reassigned,
                self.capture_uses,
                self.final_locals,
                self.local_constants,
                self.finals.unassigned,
                self.finals.local_writes,
            ) = state;
        }
        Ok(Some(body))
    }
    /// javac's `TreeInfo.endPos` for the final statement in `<clinit>` and constructors without a
    /// source body. Use the end of an initializer block or the field position.
    fn initializer_end(&self, method: &Method) -> Option<usize> {
        if method.name == "<clinit>" {
            let last = method.body.iter().rfind(|stmt| {
                !matches!(stmt.kind, Stmt::InitStatic(index, _)
                    if self.class.fields[index].constant.get().is_some())
            })?;
            return match &last.kind {
                Stmt::StaticBlock(_, end, _) => Some(*end),
                _ => self.statement_position(last),
            };
        }
        if method.name != "<init>" {
            return None;
        }
        if self.classes.compiler_level >= 24 {
            let declaration = self.class.hierarchy_sites.as_ref().map(|s| s.declaration);
            if !self.class.has_instance_initializers() {
                return declaration;
            }
            // Lower's block with the captures around the super() call comes last.
            if self.class.outer_instance().is_some() || self.class.local_captures().next().is_some() {
                return declaration;
            }
            return self.assigned_end();
        }
        let field = self
            .class
            .fields
            .iter()
            .rposition(|f| f.initializer.is_some());
        match (self.class.initializer_blocks.last(), field) {
            (Some(block), Some(index)) if block.before_field > index => Some(block.end),
            (Some(block), None) => Some(block.end),
            (_, Some(index)) => self.field_start(&self.class.fields[index]),
            (None, None) => None,
        }
    }
    /// javac 24's position of Gen's block: the last field that it turned into an assignment.
    fn assigned_end(&self) -> Option<usize> {
        let fields = &self.class.fields;
        let instance = fields.iter().rposition(|f| f.initializer.is_some());
        let assigned = self.class.methods.iter().find(|m| m.name == "<clinit>");
        let assigned = assigned.and_then(|clinit| {
            clinit.body.iter().rev().find_map(|stmt| match stmt.kind {
                Stmt::InitStatic(index, _)
                    if !fields[index].hidden_synthetic()
                        && fields[index].constant.get().is_none() =>
                {
                    Some(index)
                }
                _ => None,
            })
        });
        if assigned > instance {
            assigned.and_then(|index| fields[index].offset)
        } else {
            // Without one, the position is still where desugaring began, unless Lower or Gen
            // moved it for another class in the same top level class.
            let alone = || self.class.enclosing.is_none() && self.class.nested.is_empty();
            match instance {
                Some(index) => self.field_start(&fields[index]),
                None => alone().then_some(0),
            }
        }
    }
    /// Where the declaration of an instance field with an initializer starts.
    fn field_start(&self, field: &Field) -> Option<usize> {
        let starts = &self.class.hierarchy_sites.as_ref()?.initialized_fields;
        let start = starts.binary_search_by_key(&field.offset?, |f| f.0);
        start.map_or(field.offset, |index| Some(starts[index].1))
    }
    fn flow_issue(
        &mut self,
        offset: Option<usize>,
        kind: BodyError,
        plain: impl FnOnce() -> String,
    ) -> Result<()> {
        if self.probing_types {
            return Ok(());
        }
        if let Some(offset) = offset {
            if let Some(errors) = &mut self.diagnostics {
                errors.push(BodyDiagnostic { offset, kind });
                return Ok(());
            }
            // Raw diagnostics without a collector (as in method reference adapters) still fail
            // directly.
            if !crate::console::raw()
                || self.classes.entered_with_errors
                || self.locals.iter().any(|(_, ty)| ty.is_error())
                || self.classes.stop.defer_flow()
            {
                let mut message = crate::diagnostics::keys::Message::from(plain());
                message.attribution_order = Some(kind.flow_order(offset));
                if let BodyError::FlowBadClass(name) = kind {
                    message.bad_class = Some(name.into());
                }
                self.classes.plain_flow.borrow_mut().push((offset, message));
                return Ok(());
            }
        }
        Err(plain())
    }
    fn assignment_error(
        &mut self,
        error: AssignmentError,
        name: &str,
        offset: Option<usize>,
    ) -> Result<()> {
        if self.probing_types {
            return Ok(());
        }
        let name = local_classes::variable_name(name);
        if error.requires_flow() {
            self.flow_errors += 1;
        }
        if error.requires_flow() && self.diagnostics.is_none() {
            return self.flow_issue(offset, BodyError::Assignment(error, name.into()), || {
                error.message(name, false)
            });
        }
        if let (Some(errors), Some(offset)) = (&mut self.diagnostics, offset) {
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::Assignment(error, name.into()),
            });
            return Ok(());
        }
        Err(error.message(name, false))
    }

    fn check_finals(&mut self, offset: Option<usize>) -> Result<()> {
        for field in &self.class.fields {
            if self.tracks_final(field) && !self.finals.definite.contains(&field.name) {
                let error = if self.method.name == "<init>"
                    && self.method.source_span.as_deref().is_none()
                {
                    AssignmentError::DefaultConstructor
                } else {
                    AssignmentError::Uninitialized
                };
                self.assignment_error(error, &field.name, offset.or(field.offset))?;
            }
        }
        Ok(())
    }
    fn tracks_final(&self, f: &Field) -> bool {
        f.flags & FINAL != 0
            && f.constant.get().is_none()
            && f.initializer.is_none()
            && self.initializer_static == Some(f.flags & STATIC != 0)
    }
    /// Whether javac's `env.enclMethod` is a compact constructor. The initializers of a class
    /// have the method around it.
    fn in_compact_constructor(&self) -> bool {
        let compact = |m: &Method| m.source_span.as_deref().is_some_and(|s| s.compact_constructor);
        if !self.in_initializer_block && self.initializing_field.is_none() {
            return compact(self.lexical_method);
        }
        let mut class = self.class;
        while let Some(outer) = class.enclosing.as_deref().and_then(|c| self.classes.source_class(c)) {
            if let Some(method) = class.declaring_method_in(outer) {
                return compact(method);
            }
            class = outer;
        }
        false
    }
    fn blank_final_target(
        &self,
        field: &Field,
        receiver: Option<&Expr>,
        offset: Option<usize>,
    ) -> bool {
        self.tracks_final(field)
            && matches!(receiver, None | Some(Expr::This(_)))
            && self.class.fields.iter().any(|f| std::ptr::eq(f, field))
            && self.class.field_initializer(field).is_none()
            && !(offset.is_some() && self.in_compact_constructor())
            && !(field.flags & STATIC != 0
                && self.initializing_field.is_some()
                && self.lambda_site.is_some())
    }
    fn slot(&self, name: &str) -> Option<(usize, Type)> {
        let index = self.local_index(name)?;
        Some((self.slot_at(index), self.locals[index].1.clone()))
    }
    fn local_index(&self, name: &str) -> Option<usize> {
        let index = self.locals.iter().rposition(|(n, _)| n == name);
        index.or_else(|| match name.contains('@') {
            true => {
                let mut captured = self.captured_variables.iter();
                captured.find(|(_, v)| *v == name).map(|(index, _)| *index)
            }
            false => self.captured_names.get(name).copied(),
        })
    }
    /// The name that holds the flow state of the local `name`.
    fn local_key<'n>(&self, name: &'n str) -> std::borrow::Cow<'n, str> {
        if self.captured_variables.is_empty() {
            return name.into();
        }
        match self.local_index(name).map(|index| &self.locals[index].0) {
            Some(key) if key != name => key.clone().into(),
            _ => name.into(),
        }
    }
    /// The local a declaration of `name` would duplicate, not a variable that a lambda here
    /// captures from outside the class.
    fn own_local(&self, name: &str) -> Option<usize> {
        let index = self.local_index(name)?;
        let captured = self.captured_variables.get(&index);
        let outside = captured.is_some_and(|v| self.outside_variable(v));
        (!outside).then_some(index)
    }
    /// Whether an enclosing class's method declares the variable.
    fn outside_variable(&self, variable: &str) -> bool {
        let class = variable.split_once('@').map(|(_, class)| class);
        class.is_some_and(|class| class != self.class.name)
    }
    fn local_width(&self, index: usize) -> usize {
        let (name, ty) = &self.locals[index];
        if self.virtual_locals.get(name) == Some(&index) {
            0
        } else {
            ty.width() as usize
        }
    }
    /// javac's `Gen.visitVarDef` emits nothing for a constant variable without `-g:vars`.
    /// `LambdaToMethod` copies a lambda body's locals without their constant values.
    fn slotless_constant(
        &mut self,
        local: &LocalDecl,
        ty: &Type,
        init: &LocatedExpr,
    ) -> Result<bool> {
        if self.classes.debug.vars
            || self.lambda_site.is_some()
            || !local.readonly
            || !local.annotations.is_empty()
            || !(ty.numeric()
                || *ty == Type::Boolean
                || *ty == Type::Object("java/lang/String".into()))
        {
            return Ok(false);
        }
        Ok(self
            .constant(&init.expr)?
            .and_then(|v| v.into_field(ty))
            .is_some())
    }
    /// Declares a constant local without a slot.
    fn push_virtual_local(&mut self, local: &LocalDecl, ty: &Type) {
        let max_locals = self.code.max_locals;
        self.push_declared_local(local, ty, true);
        self.code.max_locals = max_locals;
        self.virtual_locals
            .insert(local.name.clone(), self.locals.len() - 1);
    }
    fn truncate_locals(&mut self, scope: usize) {
        self.code.close_locals(scope);
        self.locals.truncate(scope);
        self.revive_locals(scope);
        self.forget_aliases_from(scope);
        self.close_hoisted_scopes();
    }
    fn close_hoisted_scopes(&mut self) {
        if self.code.has_scopes() {
            self.code.close_scopes(self.local_slots());
        }
    }
    fn revive_locals(&mut self, scope: usize) {
        if self.dead_locals >= scope {
            self.dead_locals = usize::MAX;
        }
    }
    fn local_slots(&self) -> usize {
        self.positional_slots()
    }
    fn parameter_slots(&self) -> usize {
        self.method.parameter_slots() as usize + usize::from(self.method.flags & STATIC == 0)
    }
    fn scratch_slot(&self) -> usize {
        self.local_slots().max(self.parameter_slots())
    }
    fn declare(&mut self, name: &str, ty: &Type) -> Result<usize> {
        check_type(ty, self.classes)?;
        self.declare_validated(name, ty)
    }
    fn declare_validated(&mut self, name: &str, ty: &Type) -> Result<usize> {
        self.declare_validated_at(name, ty, None)
    }
    fn duplicate_local(&mut self, name: &str, offset: usize) -> Result<()> {
        let method = self.lexical_method;
        let init = self.in_initializer_block || method.name == "<clinit>";
        let raw = self.diagnostics.is_some();
        let (kind, symbol, initializer) = if init {
            let (kind, owner) = crate::diagnostics::variable_owner(self.classes, self.class, raw);
            (kind, owner, Some(self.initializer_static == Some(true)))
        } else {
            let constructor;
            let (kind, method_name) = if method.name == "<init>" {
                constructor = self.classes.display_name(&self.class.name, raw);
                ("constructor", constructor.as_str())
            } else {
                ("method", method.name.as_str())
            };
            (
                kind,
                crate::diagnostics::display_method_symbol(self.classes, method, method_name, raw),
                None,
            )
        };
        let message = crate::diagnostics::duplicate_variable(name, kind, &symbol, initializer, raw);
        if let Some(errors) = &mut self.diagnostics {
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::MethodDeclaration(message),
            });
        } else if self.pool.emitting && !self.probing_types {
            self.classes.plain_attr_error(offset, message, || {
                crate::diagnostics::duplicate_variable(name, kind, &symbol, initializer, true)
            });
        } else {
            self.classes.hidden_duplicates.set(self.classes.hidden_duplicates.get() + 1);
        }
        Ok(())
    }
    fn declare_validated_at(
        &mut self,
        name: &str,
        ty: &Type,
        offset: Option<usize>,
    ) -> Result<usize> {
        self.check_unique_local(name, offset, false)?;
        Ok(self.push_local(name, ty))
    }
    /// Like javac's `Check.checkUnique`, a pattern variable shadowing another produces
    /// `match.binding.exists`. Other duplicates produce `already.defined`.
    fn check_unique_local(
        &mut self,
        name: &str,
        offset: Option<usize>,
        binding: bool,
    ) -> Result<()> {
        let existing = self.own_local(name);
        // Like javac's `duplicateError`, an existing variable with an error type suppresses the
        // duplicate error.
        let erroneous = match existing {
            Some(index) => {
                self.locals[index].1.is_error()
                    || !self.classes.resolved_type(&self.locals[index].1)?
            }
            None => false,
        };
        if existing.is_none() && !self.forbidden_locals.contains(name) || erroneous {
            return Ok(());
        }
        // A probe redeclares the variable like the body that reports the duplicate.
        let Some(offset) = offset else {
            return Ok(());
        };
        if self.probing_types {
            self.classes.hidden_duplicates.set(self.classes.hidden_duplicates.get() + 1);
            return Ok(());
        }
        if binding
            && existing.is_some_and(|index| {
                index >= self.binding_scope && self.match_bindings.contains(&index)
            })
        {
            self.clashed_bindings.insert(offset);
            return self.match_binding_exists(offset);
        }
        self.duplicate_local(name, offset)
    }
    /// Gives a local javac's error type, standing for its declared type.
    fn mark_erroneous_local(&mut self, index: usize) {
        let ty = &mut self.locals[index].1;
        *ty = Type::erroneous_type(std::mem::replace(ty, Type::Null));
    }
    /// Gives a binding of an erroneous pattern javac's `noType`.
    fn mark_none_local(&mut self, index: usize) {
        self.locals[index].1 = Type::None;
    }
    fn push_local(&mut self, name: &str, ty: &Type) -> usize {
        self.push_local_at(name, ty, None)
    }
    fn push_local_at(&mut self, name: &str, ty: &Type, next: Option<usize>) -> usize {
        let mut element = ty;
        while let Type::Array(component, _) = element {
            element = component;
        }
        if *element == Type::Void {
            self.pool.invalid_parameters = true;
        }
        self.match_bindings.remove(&self.locals.len());
        self.forget_aliases_from(self.locals.len());
        self.reassigned.remove(name);
        self.capture_uses.remove(name);
        self.final_locals.remove(name);
        self.local_constants.remove(name);
        self.virtual_locals.remove(name);
        // A variable declared in dead code is not unassigned like the earlier ones.
        if self.finals.dead {
            self.finals.local_writes.insert(name.into());
        } else {
            self.finals.local_writes.remove(name);
        }
        self.finals.unassigned.remove(name);
        let slot = match self.pending_alias.take() {
            Some(alias) => {
                self.slot_aliases.insert(self.locals.len(), alias);
                alias
            }
            None => next.unwrap_or_else(|| self.local_slots()),
        };
        self.locals.push((name.into(), ty.clone()));
        self.code.max_locals = self.code.max_locals.max(slot + ty.width() as usize);
        slot
    }
    fn store_enclosing_instance(&mut self) {
        if self.class.outer_instance().is_some() {
            let start = self.code.position();
            let max_stack = self.code.max_stack;
            self.code.op(0x2a, 1);
            self.code.op(0x2b, 1);
            self.null_check_outer_instance();
            self.code.store_outer_this(self.pool, start, max_stack);
        }
    }

    /// javac null-checks the enclosing instance passed to an inner class
    /// constructor (JDK-8164714) before storing it.
    fn null_check_outer_instance(&mut self) {
        if self.classes.null_check_outer_this {
            self.code.op(0x59, 1);
            let check = self.pool.method(
                "java/util/Objects",
                "requireNonNull",
                "(Ljava/lang/Object;)Ljava/lang/Object;",
            );
            self.code.indexed(0xb8, check, 0);
            self.code.op(0x57, -1);
        }
    }

    pub(super) fn non_static_variable(&mut self, name: &str, offset: Option<usize>) -> Result<()> {
        if self.probing_types {
            return Ok(());
        }
        let kind = BodyError::NonStaticVariable(name.into());
        let Some(offset) = offset else {
            return Err(kind.plain_message(self.classes));
        };
        self.attribution_error(offset, kind);
        Ok(())
    }

    fn attribution_error(&mut self, offset: usize, kind: BodyError) {
        let order = match kind {
            BodyError::IncompatibleLambdaParameters(after_body) => after_body,
            _ => offset,
        };
        self.ordered_attribution_error(order, offset, kind);
    }

    fn ordered_attribution_error(&mut self, order: usize, offset: usize, kind: BodyError) {
        if let Some(errors) = &mut self.diagnostics {
            errors.push(BodyDiagnostic { offset, kind });
        } else if self.pool.emitting {
            // javac reports a class it cannot load where attribution first needs it.
            if let BodyError::BadClass(name) = &kind
                && let attr = self.classes.plain_attr.borrow()
                && attr.iter().any(|(.., m)| m.bad_class.as_deref() == Some(name))
            {
                return;
            }
            let mut message =
                crate::diagnostics::keys::Message::from(kind.plain_message(self.classes));
            message.source_feature = kind.source_feature();
            if let BodyError::BadClass(name) = &kind {
                message.bad_class = Some(name.as_str().into());
            }
            if self.classes.track_keys {
                message = message.with_raw(&kind.raw_message(self.classes));
            }
            self.classes
                .plain_attr
                .borrow_mut()
                .push((order, kind.position(offset), message));
        }
    }

    fn lexical_instance_type(&self, class: &Class) -> Result<Type> {
        let scope =
            crate::diagnostics::where_clauses::Declaration(self.class, Some(self.lexical_method));
        types::instance_type_in(self.classes, class, Some(scope))
    }

    fn constructor_placement(&mut self, offset: usize, error: ConstructorPlacement) {
        // From JDK 22, javac checks placement after attributing the whole class.
        let end = if matches!(error, ConstructorPlacement::First(_)) {
            offset
        } else {
            self.class
                .hierarchy_sites
                .as_ref()
                .map_or(offset, |s| s.end)
        };
        self.ordered_attribution_error(end, offset, BodyError::ConstructorPlacement(error, end));
    }

    fn misplaced_constructor(
        &mut self,
        args: &InvocationArgs,
        own: bool,
        qualifier: Option<&Expr>,
    ) -> Result<()> {
        let offset = args.offset;
        let selector = args.explicit_selector.unwrap_or(offset);
        let error = if self.classes.compiler_level < 22 {
            ConstructorPlacement::First(own)
        } else if self.method.name != "<init>"
            || self.lambda_site.is_some()
            || self.in_initializer_block
        {
            ConstructorPlacement::Outside
        } else if self.method.body.iter().any(|s| {
            matches!(&s.kind,
            Stmt::Super(_, a) | Stmt::This(a) if a.offset == offset)
        }) {
            ConstructorPlacement::Redundant
        } else {
            ConstructorPlacement::Nested
        };
        self.constructor_placement(offset, error);
        if let Some(base) = qualifier {
            self.diagnose_argument_expressions(std::slice::from_ref(base), false);
        }
        let owner = if own {
            self.class
        } else if let Some(parent) = self.class.parent.as_ref() {
            self.classes.get(parent)?
        } else {
            return Ok(());
        };
        let receiver = self.lexical_instance_type(self.class)?;
        if let Some(mut candidates) = self.constructor_candidates(
            owner,
            Some(&receiver),
            &args.values,
            args.constructor_types.as_deref(),
            Some(selector),
            calls::ConstructorUse::Super { raw: false },
        )? {
            self.with_argument_positions((Some(&args.positions), None), |ctx| {
                ctx.select(
                    owner,
                    calls::ReceiverType::Lexical(Some(&receiver)),
                    &mut candidates,
                    &args.values,
                    CallContext::Infer,
                    Some(selector),
                    calls::ArgumentCheck::Invocation {
                        originals: None,
                        unchecked: false,
                        explicit: None,
                    },
                )
                .map(|_| ())
            })?;
        }
        Ok(())
    }

    // A nested lambda may temporarily use an instance method while probing. Only
    // receiver reads from its body count, not the load creating that lambda.
    fn observe_constructor_receiver(&self, owner: &Class, site: Option<usize>) -> bool {
        if self.probing_types
            && !self.before_super
            && self.lambda_site.is_some()
            && let references::ReceiverUses::Observe(receivers) = self.lambda_receivers
        {
            let offset = site.or(self.attribution_site).unwrap_or_default();
            receivers.borrow_mut().push((offset, owner.name.clone()));
            return true;
        }
        false
    }

    /// Lower may remove all reads of an instance field before LambdaToMethod.
    /// Check the source receiver when attributing those paths in the static method.
    fn omitted_lambda_receiver(&self, owner: &Class) -> Result<bool> {
        if self.classes.compiler_level < 24
            || self.lambda_site.is_none()
            || self.before_super && self.class.name == owner.name
            || self.method.flags & STATIC == 0
            || self.lexical_method.flags & STATIC != 0
        {
            return Ok(false);
        }
        let mut scope = self.class;
        while scope.name != owner.name {
            let Some(outer) = scope.outer_instance() else {
                return Ok(false);
            };
            scope = self.classes.get(outer)?;
        }
        Ok(true)
    }

    fn load_this(&mut self) -> Result<Type> {
        self.observe_constructor_receiver(self.class, None);
        self.load_this_slot()
    }

    fn load_this_slot(&mut self) -> Result<Type> {
        if self.before_super {
            return Err("cannot use this before calling the superclass constructor".into());
        }
        if self.method.flags & STATIC != 0 {
            return Err("this requires an instance".into());
        }
        self.code.op(0x2a, 1);
        self.lexical_instance_type(self.class)
    }
    fn checked_expr(&mut self, expr: &Expr, ty: &Type) -> Result<()> {
        let actual = self.deferring_read(expr, |s| s.target_expr(expr, ty))?;
        self.coerce_erased_read(expr, ty)?;
        self.convert_value(&actual, ty, expr, None)
    }
    fn checked_index(&mut self, index: &Expr) -> Result<Type> {
        self.checking_operand(|s| {
            let actual = s.deferring_read(index, |s| s.target_expr(index, &Type::Int))?;
            s.coerce_erased_read(index, &Type::Int)?;
            s.start_value(&actual, Some(&Type::Int), index, None);
            s.convert_at(&actual, &Type::Int, value_site(index), Some(index))?;
            Ok(actual)
        })
    }
    /// Checks an operand against its own type, not the one an enclosing lambda or conditional
    /// is checked against.
    fn checking_operand<T>(&mut self, check: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let first = self.diagnostic_count();
        let result = check(self);
        let classes = self.classes;
        for error in self.diagnostics.iter_mut().flat_map(|d| d.iter_mut()).skip(first) {
            if let BodyError::TypeMismatch(..) = error.kind {
                error.kind = BodyError::Invocation(error.raw_message(classes));
            }
        }
        result
    }
    fn checked_assignment(&mut self, expr: &Expr, ty: &Type) -> Result<()> {
        self.checked_assignment_at(expr, ty, None)
    }
    fn checked_assignment_at(&mut self, expr: &Expr, ty: &Type, at: Option<usize>) -> Result<()> {
        self.recover_missing_value(expr, ty, |s| {
            let actual = s.deferring_read(expr, |s| s.target_expr(expr, ty))?;
            s.coerce_erased_read(expr, ty)?;
            s.convert_assignment_at(&actual, ty, expr, at)
        })
    }
    /// Reports a class that is missing when `assign` checks `expr` against `ty`.
    fn recover_missing_value(
        &mut self,
        expr: &Expr,
        ty: &Type,
        assign: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let operands = self.code.operands();
        match assign(self) {
            Err(error) if self.report_missing_class(&error, bad_class_site(expr)) => {
                self.code.reset_operands(operands);
                self.code.default_value(ty);
                Ok(())
            }
            Err(error) => Err(crate::classpath::completion::locate(error, bad_class_site(expr))),
            result => result,
        }
    }
    fn return_value(&mut self, value: &LocatedExpr, ty: &Type) -> Result<()> {
        self.recover_missing_value(&value.expr, ty, |s| s.checked_return_value(value, ty))
    }
    fn checked_return_value(&mut self, value: &LocatedExpr, ty: &Type) -> Result<()> {
        let argument = self.lambda_argument;
        if !argument && !(self.inferred_lambda && matches!(value.expr, Expr::Call(..))) {
            return self.located_assignment(value, ty);
        }
        let actual = self.deferring_read(&value.expr, |s| {
            if !argument {
                return s.target_expr(&value.expr, ty);
            }
            // The lambda's descriptor fixes the erasure of an intersection array
            // even if inference on the call in its body yields a fresh type.
            let previous = s.array_target;
            // A nested callback can still depend on the enclosing call's
            // inference, so its provisional descriptor is not a fixed target.
            if s.lambda_site == s.outermost_lambda && matches!(ty, Type::Array(..)) {
                s.array_target = ArrayTarget::LambdaResult;
            }
            let result = s.conditional_arm(&value.expr, ConditionalContext::Argument(ty));
            s.array_target = previous;
            result
        })?;
        self.coerce_erased_read(&value.expr, ty)?;
        let actual = if self.inferred_lambda {
            infer::projected_result(self, &value.expr, actual)
        } else {
            actual
        };
        let actual = types::capture_value(self.classes, actual, &value.expr);
        self.record_unchecked(&actual, ty, value.offset, None, true)?;
        self.convert_assignment(&actual, ty, &value.expr)
    }
    fn check_local_annotations(
        &mut self,
        local: &LocalDecl,
        init: Option<&LocatedExpr>,
    ) -> Result<()> {
        if local.annotations.is_empty() || self.probing_types {
            return Ok(());
        }
        let Some(source) = self.class.source.as_deref() else {
            return Ok(());
        };
        // Skip borrowing an empty table. Its borrow counter is on a page inherited by forked
        // children. SAFETY: nothing mutates the table while reading its length.
        if unsafe { (*source.local_annotation_values.as_ptr()).is_empty() } {
            return Ok(());
        }
        let deferred = source.local_annotation_values.borrow();
        let Some(values) = deferred.get(&local.name_offset) else {
            return Ok(());
        };
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        // The variable is in scope in its annotation before an inferred type is available.
        let mut ty = local.ty.clone().unwrap_or(Type::Null);
        probe.push_local(&local.name, &ty);
        if local.readonly
            && let Some(init) = init
            && let Ok(Some(value)) = probe.constant(&init.expr)
        {
            if local.ty.is_none() {
                ty = value.ty();
                probe.locals.last_mut().unwrap().1 = ty.clone();
            }
            if let Some(literal) = value.into_field(&ty) {
                probe.local_constants.insert(local.name.clone(), literal);
            }
        }
        let mut errors = vec![];
        for value in values {
            if !value.references_local(|name| probe.local_index(name).is_some()) {
                continue;
            }
            let constant = probe.constant(&value.expr).unwrap_or(None);
            let found = if let Some(c) = &constant {
                Some(c.ty())
            } else if ty == Type::Null
                && matches!(value.expr.as_ref(), Expr::Name(name, _) if name == &local.name)
            {
                None
            } else if let Ok(ty) = probe.expr(&value.expr) {
                Some(ty)
            } else {
                let variable = |name: &str| probe.slot(name).map(|(_, ty)| ty);
                if let Some((offset, error)) = value.missing_member(self.classes, variable)? {
                    errors.push(BodyDiagnostic {
                        offset,
                        kind: BodyError::AnnotationValue(error),
                    });
                }
                continue;
            };
            if let Some(error) = value.check(self.classes, found, constant)? {
                errors.push(BodyDiagnostic {
                    offset: value.offset,
                    kind: BodyError::AnnotationValue(error),
                });
            }
        }
        for error in errors {
            self.attribution_error(error.offset, error.kind);
        }
        Ok(())
    }

    fn check_erroneous_initializer(&mut self, expr: &Expr) -> Result<()> {
        match expr {
            Expr::Lambda(lambda) => self.recover_lambda_body(lambda, &[]),
            Expr::MethodReference(..) | Expr::ArrayConstructor(..) => (),
            Expr::Conditional(test, yes, no, _) => {
                self.checked_expr(test, &Type::Boolean)?;
                self.discard(&Type::Boolean);
                self.check_erroneous_initializer(yes)?;
                self.check_erroneous_initializer(no)?;
            }
            Expr::ArrayInit(_, items, _, _, false, _) => {
                for item in items {
                    self.check_erroneous_initializer(item)?;
                }
            }
            _ => {
                let ty = self.expr(expr)?;
                self.discard(&ty);
            }
        }
        Ok(())
    }

    /// javac's `visitNewArray` without an array target: nested initializers have no type.
    fn illegal_initializer(&mut self, ty: Option<&Type>, values: &[Expr], offset: usize) {
        self.attribution_error(offset, BodyError::IllegalInitializer(ty.cloned()));
        let mut elements = vec![];
        for value in values {
            if let Expr::ArrayInit(_, nested, _, offset, ..) = value {
                self.illegal_initializer(None, nested, *offset);
            } else {
                elements.push(value.clone());
            }
        }
        self.diagnose_argument_expressions(&elements, false);
    }

    fn located_assignment(&mut self, value: &LocatedExpr, ty: &Type) -> Result<()> {
        self.recover_missing_value(&value.expr, ty, |s| {
            s.field_assignment_value(value, ty, ty).map(|_| ())
        })?;
        self.report_passed_bad_class(bad_class_site(&value.expr).or(value.offset))
    }
    fn initialize_field_value(&mut self, field: &'a Field, value: &LocatedExpr) -> Result<()> {
        let instance = field.flags & STATIC == 0;
        let branching = instance && value.expr.branches();
        if instance {
            self.load_this()?;
            if branching {
                self.code
                    .hold_field_receiver(self.pool.class(&self.class.name));
            }
        }
        self.initializing_field = Some(field);
        // javac's TransPatterns wraps no record accessors of field initializers in MatchException.
        let accessors = self.code.record_accessors.replace(Vec::new());
        let lower = field
            .offset
            .map(|offset| protected::enter_lower_member(self.classes, self.class, offset));
        let result = self.located_assignment(value, &field.ty);
        drop(lower);
        self.code.record_accessors = accessors;
        result?;
        self.initializing_field = None;
        if branching {
            self.code.release_field_receiver();
        }
        Ok(())
    }
    fn field_assignment_value(
        &mut self,
        value: &LocatedExpr,
        ty: &Type,
        erased_target: &Type,
    ) -> Result<Type> {
        let actual = self.deferring_read(&value.expr, |s| s.target_expr(&value.expr, ty))?;
        let stacked = match self.take_erased_read(&value.expr) {
            Some(read) => self.coerce_read(&read, erased_target)?,
            None if actual == Type::Null => erased_target.clone(),
            None if actual.reference() => actual.erased(),
            None => ty.erased(),
        };
        let actual = types::capture_value(self.classes, actual, &value.expr);
        self.convert_assignment_at(&actual, ty, &value.expr, value.offset)?;
        Ok(stacked)
    }

    fn target_expr(&mut self, expr: &Expr, ty: &Type) -> Result<Type> {
        crate::check_stack();
        if !self.solved()
            && let Some(target) = infer::own_capture_target(self, expr, ty)
        {
            // The call on its own has `Object` where the inferred type keeps a capture of it.
            let fitted = types::without_object_captures(ty);
            if self.fits_typed_against(expr, &target, &fitted) || !self.fits_typed_against(expr, ty, ty) {
                let actual = self.target_expr(expr, &target)?;
                let actual = types::capture_conversion(self.classes, actual, expr);
                return Ok(if fitted != *ty && actual == fitted { ty.clone() } else { actual });
            }
        }
        self.warn_unsafe_varargs_use(expr, ty, false, None);
        // Speculative typing has no observable effect besides its result and the value
        // it leaves on the stack, so a nested generic call is typed once per target
        // instead of once per probe.
        if self.probing_types
            && self.thrown.is_none()
            && self.observe.is_none()
            && !matches!(self.lambda_receivers, references::ReceiverUses::Observe(_))
            && matches!(expr, Expr::Call(..) | Expr::New(_, _, true, _))
        {
            let key = self.probe_key(std::ptr::from_ref(expr) as usize, ty);
            let probes = self.probes.get_or_init(Default::default).clone();
            let cached = probes.borrow().typed.get(&key).cloned();
            if let Some(cached) = cached {
                self.own_result = false;
                if let Ok(ty) = &cached
                    && *ty != Type::Void
                {
                    self.code.default_value(ty);
                }
                return cached;
            }
            let result = self.target_expr_uncached(expr, ty, FunctionalUse::Assignment);
            probes.borrow_mut().typed.insert(key, result.clone());
            return result;
        }
        self.target_expr_uncached(expr, ty, FunctionalUse::Assignment)
    }

    /// Whether `expr` fits `ty` when typed against `target`. Bypasses the cached probes, which do
    /// not keep why a call does not fit its target.
    fn fits_typed_against(&self, expr: &Expr, target: &Type, ty: &Type) -> bool {
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        probe.target_expr_uncached(expr, target, FunctionalUse::Assignment).is_ok_and(|actual| {
            let actual = types::capture_value(self.classes, actual, expr);
            probe.convert_assignment(&actual, ty, expr).is_ok()
        })
    }

    fn probe_key(&self, site: usize, ty: &Type) -> (usize, u64) {
        use std::hash::{Hash, Hasher};
        let mut hasher = crate::hash::FxHasher::default();
        self.method.name.hash(&mut hasher);
        ty.hash(&mut hasher);
        // A call typed for its own result keeps its inferred type and cast.
        self.own_result.hash(&mut hasher);
        (self.fixed_generic_argument, self.generic_overload, self.array_target, self.nested_inference()).hash(&mut hasher);
        self.locals.hash(&mut hasher);
        (site, hasher.finish())
    }

    fn target_expr_uncached(
        &mut self,
        expr: &Expr,
        ty: &Type,
        usage: FunctionalUse,
    ) -> Result<Type> {
        match expr {
            Expr::Switch(s) => self.switch_value(s, YieldContext::Assignment(ty.clone())),
            Expr::Conditional(condition, yes, no, offsets) => self.conditional_value(
                condition,
                yes,
                no,
                Some(offsets),
                ConditionalContext::Assignment(ty),
            ),
            Expr::Lambda(lambda) => self
                .lambda(lambda, ty, usage != FunctionalUse::Assignment)
                .map(|_| ty.clone()),
            Expr::ArrayConstructor(array, offset, annotations) => {
                if !array.reifiable() {
                    self.case_error(*offset, BodyError::GenericArray)?;
                    self.code.default_value(ty);
                    return Ok(ty.clone());
                }
                if usage != FunctionalUse::DirectArgument
                    && self.diagnostics.is_some()
                    && !self.probing_types
                    && let Ok((_, params, result)) = self.functional_signature(ty)
                {
                    let reason = match self.array_constructor_mismatch(&params)? {
                        Some(reason) => Some(reason),
                        None if result != Type::Void
                            && !self.convertible(array, &result, true)? =>
                        {
                            self.conversion_reason(array, &result)?.map(|why| {
                                format!("(compiler.misc.incompatible.ret.type.in.mref: {why})")
                            })
                        }
                        None => None,
                    };
                    if let Some(reason) = reason {
                        self.case_error(*offset, BodyError::FunctionalTarget(reason))?;
                        self.code.op(0x01, 1);
                        return Ok(ty.clone());
                    }
                }
                self.array_constructor(
                    array,
                    ty,
                    *offset,
                    usage != FunctionalUse::Assignment,
                    annotations,
                )
                .map(|_| ty.clone())
            }
            Expr::MethodReference(base, name, offset, types) => self
                .method_reference(base, name, types.as_deref(), ty, *offset, usage)
                .map(|_| ty.clone()),
            Expr::Anonymous(name, args) => self.new_anonymous(name, args, Some(ty), None),
            Expr::Call(receiver, name, args, types, offset) => self.target_call(
                receiver.as_deref(),
                name,
                args,
                types.as_deref(),
                *offset,
                CallContext::Target(ty),
            ),
            Expr::MemberNew(base, new) => self.member_new(base, new, Some(ty), CaptureSite::of(expr)),
            Expr::New(owner, args, true, annotations) => {
                let actual = self.new_object(owner, args, Some(ty), annotations)?;
                // javac gives a failed diamond an erroneous type.
                if self.failed_value_site.is_some() && self.discard_failed_value(expr, &actual) {
                    self.code.default_value(ty);
                    Ok(ty.clone())
                } else {
                    Ok(actual)
                }
            }
            _ => {
                if let Expr::ReferenceCast(Type::Intersection(_), ..) = expr {
                    self.cast_target = Some(ty.erased());
                }
                let actual = self.outermost(|s| s.expr(expr))?;
                if self.failed_value_site.is_some() && self.discard_failed_value(expr, &actual) {
                    self.code.default_value(ty);
                    Ok(ty.clone())
                } else {
                    Ok(actual)
                }
            }
        }
    }
    fn conditional_arm(&mut self, expr: &Expr, context: ConditionalContext<'_>) -> Result<Type> {
        if matches!(context, ConditionalContext::Argument(_))
            && matches!(expr, Expr::Call(..))
            && let Some(call) = self
                .captured_calls
                .iter()
                .rev()
                .find(|c| c.site == std::ptr::from_ref(expr) as usize)
        {
            let (target, actual) = (call.target.clone(), call.actual.clone());
            self.checked_expr(expr, &target)?;
            return Ok(actual);
        }
        match (context, expr) {
            (ConditionalContext::BranchScopes(scopes), Expr::Switch(switch)) => {
                // Inference revisits the switch itself before reducing its
                // yields. Keep bindings introduced by the enclosing arm.
                scopes.record(self, expr);
                self.switch_value(switch, YieldContext::BranchScopes(scopes.clone()))
            }
            (ConditionalContext::BranchScopes(scopes), Expr::Conditional(c, a, b, site)) => {
                // A nested conditional can depend on a pattern or local in a surrounding arm.
                scopes.record(self, expr);
                self.conditional_value(c, a, b, Some(site), context)
            }
            (ConditionalContext::BranchScopes(scopes), _) => {
                scopes.record(self, expr);
                self.code.default_value(&Type::Null);
                Ok(Type::Null)
            }
            (ConditionalContext::Applicability(target), _) => {
                self.applicability_argument(expr, target)
            }
            (ConditionalContext::Argument(ty), Expr::Switch(switch)) => {
                self.switch_value(switch, YieldContext::Argument(ty.clone()))
            }
            (
                ConditionalContext::Argument(_) | ConditionalContext::Coerce(_),
                Expr::Conditional(condition, yes, no, offsets),
            ) => self.conditional_value(condition, yes, no, Some(offsets), context),
            (
                ConditionalContext::Argument(target),
                Expr::Lambda(_) | Expr::MethodReference(..) | Expr::ArrayConstructor(..),
            ) => self.target_expr_uncached(expr, target, FunctionalUse::NestedArgument),
            (ConditionalContext::Argument(target), Expr::Call(.., Some(site))) => {
                let outer = self.argument_call.replace(site.selector);
                let actual = self.target_expr(expr, target);
                self.argument_call = outer;
                actual
            }
            (ConditionalContext::Argument(target) | ConditionalContext::Assignment(target), _) => {
                self.target_expr(expr, target)
            }
            (ConditionalContext::AnonymousQualifier, _) => self.anonymous_qualifier(expr),
            (ConditionalContext::ReturnEvidence, _) => self.probe_return(expr),
            (ConditionalContext::Evidence, _) => {
                self.invocation_expr(expr, CallContext::Evidence)
            }
            _ => self.expr(expr),
        }
    }
    /// The state on an edge that a constant condition never takes.
    fn unreachable_state(&mut self, state: FinalAssignments) -> FinalAssignments {
        let finals = std::mem::replace(&mut self.finals, state);
        let unreachable = self.enter_condition_arm(Some(true), false);
        self.finals = finals;
        unreachable
    }
    fn enter_condition_arm(&mut self, value: Option<bool>, reverse: bool) -> FinalAssignments {
        let mut other = self.finals.clone();
        if let Some(value) = value {
            let blank_fields = self
                .class
                .fields
                .iter()
                .filter(|f| self.tracks_final(f))
                .map(|f| f.name.clone())
                .collect::<Vec<_>>();
            let kept = self.beyond_next_address();
            let unreachable = if value == reverse {
                &mut self.finals
            } else {
                &mut other
            };
            // Only loops entered after this impossible edge can repeat a subsequent assignment.
            unreachable.dead = true;
            unreachable.first_repeating_loop = self.next_loop;
            unreachable.unassigned.retain(|name| kept.contains(name));
            unreachable.possible.clear();
            unreachable.local_writes.retain(|name| kept.contains(name));
            unreachable.definite.extend(blank_fields);
        }
        other
    }

    fn conditional_value(
        &mut self,
        condition: &Expr,
        yes: &Expr,
        no: &Expr,
        offsets: Option<&ConditionalSite>,
        context: ConditionalContext<'_>,
    ) -> Result<Type> {
        if !self.code.empty_stack() {
            return Err("conditional expression requires an empty operand stack".into());
        }
        if let Some(scope) = offsets.and_then(|o| self.start_binding_conditional(o.question)) {
            let ty = self.conditional_value(condition, yes, no, offsets, context);
            self.end_bindings(scope);
            return ty;
        }
        // JLS 15.25: a numeric or boolean conditional is standalone; its arms ignore the target.
        let argument = matches!(context, ConditionalContext::Argument(_));
        // A reference conditional with a reference target is a poly expression.
        let targeted = match context {
            ConditionalContext::Assignment(target)
            | ConditionalContext::Argument(target)
            | ConditionalContext::Applicability(target) => target.reference(),
            ConditionalContext::PendingArgument => true,
            _ => false,
        };
        let true_bindings = condition.recovered_bindings(true);
        let false_bindings = condition.recovered_bindings(false);
        let numeric_calls = !targeted || self.pattern_call_numeric(yes, &true_bindings) != Some(false)
            && self.pattern_call_numeric(no, &false_bindings) != Some(false);
        let mut pt = None;
        let context = match context {
            ConditionalContext::Assignment(target) | ConditionalContext::Argument(target)
                if numeric_calls && infer::standalone_conditional(self, yes, no) =>
            {
                pt = Some(target);
                ConditionalContext::Standalone
            }
            ConditionalContext::Coerce(target) => {
                pt = Some(target);
                ConditionalContext::Standalone
            }
            _ => context,
        };
        // Gen passes the type on to a nested conditional without parentheses.
        // `Lower` keeps only the arm a constant condition takes, unless the other declares a class.
        let lowered = self
            .lowered_condition(condition, offsets.map(|o| o.start))?
            .filter(|&value| self.droppable_arm(if value { no } else { yes }));
        let decided = match lowered {
            None => self.folded_boolean(condition, None, false)?,
            decided => decided,
        };
        let unreached = decided.map(|value| !value);
        // `Lower` casts the arm it keeps if the type differs.
        let nested_pt = pt.filter(|pt| {
            pt.numeric()
                && !argument
                && self.pool.emitting
                && !self.probing_types
                && offsets.is_none_or(|s| {
                    !self.let_sites.contains(&s.question)
                        && if unreached.is_some() {
                            self.probe_value_type(yes) == self.probe_value_type(no)
                        } else {
                            !s.grouped
                        }
                })
        });
        let arm_context = |arm: &Expr| match (nested_pt, arm) {
            (Some(pt), Expr::Conditional(_, _, _, site)) if !site.grouped => ConditionalContext::Coerce(pt),
            _ => context,
        };
        let first_error = self.diagnostic_count();
        let scope = self.locals.len();
        let reverse = false;
        let kept = lowered;
        let line = self.code.pending_line();
        if kept.is_some() {
            self.code.set_pending_line(None);
        } else {
            let lowered = self.lowered_site(condition);
            self.source_line(lowered.or(offsets.map(|o| o.condition)));
        }
        self.lower_conditional = decided.is_some();
        self.coverage_role = if kept.is_none() { CoverageRole::LEFT } else { Default::default() };
        let alive = self.code.alive();
        let otherwise = self.checking_operand(|s| {
            s.condition_jumps_at(condition, reverse, offsets.map(|o| o.start))
        })?;
        if kept.is_some() {
            self.code.set_pending_line(line);
        }
        let landed = !otherwise.jumps.is_empty();
        // javac generates no code for an arm that the condition's jumps never reach.
        let skipped = unreached.or_else(|| match (alive, self.code.alive()) {
            (true, false) => Some(true),
            (true, true) if !landed => Some(false),
            _ => None,
        });
        let before = otherwise.taken;
        if let Some(value) = lowered {
            self.omit_dropped_arm(if value { no } else { yes });
        }
        let pruned = lowered.map(|value| !value);
        // A nested conditional would otherwise rescan each of its
        // descendants once per enclosing arm.
        let attach_yes = offsets.is_none_or(|s| s.arms[0].may_have_switch) && yes.contains_switch();
        let attach_no = offsets.is_none_or(|s| s.arms[1].may_have_switch) && no.contains_switch();
        // The arms go to buffers until the conditional's type places the conversion of each.
        let lambdas = self.pool.lambda_mark();
        let split = self.false_outcome(condition).is_some();
        let mut captures = [self.coverage_captures; 2];
        let (mut yes_false, mut no_false) = (None, None);
        let errors = self.diagnostic_count();
        let (left, mut left_code) = self.arm_code(attach_yes, skipped == Some(true), 0, |s| {
            s.code.pruned += u32::from(pruned == Some(true));
            if kept.is_none() {
                let site = offsets.map(|o| o.arms[usize::from(reverse)].position());
                s.source_line(s.lowered_site(yes).or(site));
            }
            // TransTypes casts an erased arm to the conditional's erasure.
            let left = s.scoped(scope, |s| {
                s.deferring_read(yes, |s| {
                    if split {
                        let (ty, state) =
                            s.value_outcomes(yes, |s| s.conditional_arm(yes, arm_context(yes)))?;
                        yes_false = Some(state);
                        return Ok(ty);
                    }
                    s.conditional_arm(yes, arm_context(yes))
                })
            });
            s.truncate_locals(scope);
            left
        });
        if pruned == Some(true) {
            self.drop_pruned_lambdas(lambdas);
        }
        let lambdas = self.pool.lambda_mark();
        let mut left = left?;
        captures[1] = self.coverage_captures;
        let missing = self.missing_class_path_argument(yes, &left, false)?;
        if self.classes.missing_type(&left) {
            left = Type::Error(None);
        }
        let left_failed = self.failed_value(yes) || erroneous_value(yes, &left);
        let left_errors = self.diagnostic_count() > errors;
        let mut left_erased = self.take_erased_read(yes);
        let mut yes_state = std::mem::replace(&mut self.finals, before);
        let errors = self.diagnostic_count();
        // The right arm follows the left one and its `goto`.
        let ahead = left_code.position() + 3;
        let (right, mut right_code) = self.arm_code(attach_no, skipped == Some(false), ahead, |s| {
            s.code.pruned += u32::from(pruned == Some(false));
            // The condition's jumps land here, also after the `goto` of a constant one.
            if landed {
                s.code.set_alive(alive);
            }
            if kept.is_none() {
                let site = offsets.map(|o| o.arms[usize::from(!reverse)].position());
                s.source_line(s.lowered_site(no).or(site));
            }
            s.push_outcome_bindings(&false_bindings, true);
            let right = s.scoped(scope, |s| {
                s.deferring_read(no, |s| {
                    if split {
                        let (ty, state) =
                            s.value_outcomes(no, |s| s.conditional_arm(no, arm_context(no)))?;
                        no_false = Some(state);
                        return Ok(ty);
                    }
                    s.conditional_arm(no, arm_context(no))
                })
            });
            s.truncate_locals(scope);
            right
        });
        if pruned == Some(false) {
            self.drop_pruned_lambdas(lambdas);
        }
        let mut right = right?;
        if self.classes.missing_type(&right) {
            right = Type::Error(None);
        }
        if let Some(yes) = skipped {
            let code = if yes { &mut left_code } else { &mut right_code };
            (code.max_stack, code.max_locals) = (0, 0);
            self.code.max_locals = self.code.max_locals.max(self.local_slots());
        }
        if let Some(offsets) = offsets
            && let Some(missing) = missing.or(self.missing_class_path_argument(no, &right, false)?)
        {
            self.case_error(offsets.question, BodyError::BadClass(missing))?;
        }
        if let Some(offsets) = offsets {
            self.check_unboxing(&left, offsets.question)?;
            if !left.reference() || types::unboxed(&left).is_some() {
                self.check_unboxing(&right, offsets.question)?;
            }
        }
        let right_failed = self.failed_value(no) || erroneous_value(no, &right);
        let right_errors = self.diagnostic_count() > errors;
        // javac's `condType` gives a conditional the type of its first arm if the other is erroneous.
        let untargeted = matches!(
            context,
            ConditionalContext::Standalone | ConditionalContext::StringOperand
        );
        if untargeted && left != Type::Void && right != Type::Void {
            if left_failed {
                self.within_code(&mut left_code, |s| {
                    s.discard(&left);
                    s.code.default_value(&right);
                });
                left = right.clone();
                left_erased = None;
            } else if right_failed {
                self.within_code(&mut right_code, |s| {
                    s.discard(&right);
                    s.code.default_value(&left);
                });
                self.take_erased_read(no);
                right = left.clone();
            }
        }
        if let (Some(yes_false), Some(mut no_false)) = (yes_false, no_false) {
            if left == Type::Boolean && right == Type::Boolean {
                no_false.merge(yes_false);
                *self.false_outcome(condition).unwrap() = Some(no_false);
            } else {
                yes_state.merge(yes_false);
                self.finals.merge(no_false);
            }
        }
        let context = match context {
            ConditionalContext::Applicability(target) => ConditionalContext::Argument(target),
            _ => context,
        };
        let (first_arm, last_arm) = if reverse { (no, yes) } else { (yes, no) };
        if let Some(offsets) = offsets {
            self.conditional_binding_clashes(condition, first_arm, last_arm, offsets.question)?;
        }
        let wrap_errors = |s: &mut Self| {
            if let Some(site) = offsets
                && matches!(
                    context,
                    ConditionalContext::Argument(_) | ConditionalContext::Assignment(_)
                )
                && s.diagnostic_count() > first_error
                && !infer::standalone_conditional(s, yes, no)
            {
                for (expr, arm) in [first_arm, last_arm].into_iter().zip(site.arms) {
                    s.wrap_arm_mismatches(
                        first_error,
                        expr,
                        Some(arm.value),
                        site.question,
                        "conditional",
                    );
                }
                if let Some(errors) = s.diagnostics.as_deref_mut() {
                    errors[first_error..].sort_by_key(|e| e.offset >= site.arms[1].start);
                }
            }
        };
        if left == Type::Void || right == Type::Void {
            self.append_arm(left_code, kept == Some(false), None)?;
            self.discard(&left);
            let end = self.code.jump(0xa7, 0);
            self.land_with_bindings(otherwise.jumps, &false_bindings)?;
            self.append_arm(right_code, kept == Some(true), None)?;
            self.discard(&right);
            self.land(end)?;
            self.finals.merge(yes_state);
            let argument = matches!(
                context,
                ConditionalContext::Argument(_) | ConditionalContext::PendingArgument
            );
            let assignment = match context {
                ConditionalContext::Assignment(target) => Some(target),
                _ => None,
            };
            if left == right && !argument && assignment.is_none() {
                return Ok(Type::Void);
            }
            let offsets = offsets.ok_or("conditional arm has no value")?;
            let types = if reverse {
                [&right, &left]
            } else {
                [&left, &right]
            };
            for ((ty, expr), arm) in types
                .into_iter()
                .zip([first_arm, last_arm])
                .zip(offsets.arms)
            {
                let pos = if arm.grouped && !argument && assignment.is_none() {
                    arm.start
                } else {
                    arm.value
                };
                if let Some(target) = assignment {
                    if !self.convertible(ty, target, true)?
                        && !(ty == &Type::Int && self.int_constant_fits(expr, target)?)
                    {
                        let found = types::capture_conversion(self.classes, ty.clone(), expr);
                        self.report_body_error(
                            pos,
                            BodyError::TypeMismatch(found, target.clone()),
                        )?;
                    }
                } else if *ty == Type::Void {
                    self.report_body_error(pos, BodyError::VoidNotAllowed)?;
                }
            }
            let result = match context {
                ConditionalContext::Assignment(t) | ConditionalContext::Argument(t) => t.clone(),
                ConditionalContext::PendingArgument if left != Type::Void => left,
                ConditionalContext::PendingArgument if right != Type::Void => right,
                _ => Type::Null,
            };
            self.failed_value_site = Some(offsets.question);
            self.code.default_value(&result);
            wrap_errors(self);
            return Ok(result);
        }
        let right_erased = self
            .erased_read
            .as_ref()
            .is_some_and(|r| Some(r.offset) == erasure::read_site(no));
        let ty = match context {
            ConditionalContext::Argument(target) if left_erased.is_some() || right_erased => {
                target.clone()
            }
            ConditionalContext::Assignment(target) | ConditionalContext::Argument(target)
                if numeric_calls && (left_errors || right_errors
                    || matches!(yes, Expr::Call(..)) && !true_bindings.is_empty()
                    || matches!(no, Expr::Call(..)) && !false_bindings.is_empty())
                    && self.recovered_standalone(
                        &left,
                        yes,
                        target,
                        left_errors && !left_failed,
                        &true_bindings,
                    )
                    && self.recovered_standalone(
                        &right,
                        no,
                        target,
                        right_errors && !right_failed,
                        &false_bindings,
                    ) =>
            {
                self.conditional_type(&left, yes, &right, no, ConditionalContext::Standalone)?
            }
            _ => self.conditional_type(&left, yes, &right, no, context)?,
        };
        if untargeted && left_failed && !reverse && let Some(offsets) = offsets {
            self.failed_value_site = Some(offsets.question);
        }
        // Lower replaces a conditional on a constant by the arm it takes, cast to the type of a
        // standalone conditional.
        if ty.reference()
            && !targeted
            && let Some(crate::constant::Constant::Bool(value)) = self.constant(condition)?
        {
            let (code, arm) = if value {
                (&mut left_code, &left)
            } else {
                (&mut right_code, &right)
            };
            if *arm == Type::Null && ty.erased().class_name().is_some() {
                let erased = ty.erased();
                self.within_code(code, |s| s.checkcast(&erased))?;
            }
        }
        let arm_range = |index: bool, arm| {
            let at = offsets.map(|o| o.arms[usize::from(index)].value);
            self.expression_range(arm, at, true, pt.unwrap_or(&ty).reference())
        };
        let left_range = arm_range(reverse, yes).filter(|_| kept.is_none());
        let right_range = arm_range(!reverse, no).filter(|_| kept.is_none());
        let left_range = left_range.map(|r| self.merge_captures(captures[1] - captures[0], r));
        let right_range =
            right_range.map(|r| self.merge_captures(self.coverage_captures - captures[1], r));
        // Gen normally widens each arm to the consumer's type. Parentheses
        // and a LetExpr keep the conditional at its own precision first, so
        // a long or int must round to float before widening to double.
        if let Some(pt) =
            pt.filter(|pt| !self.probing_types && *pt != &ty && types::widens(&ty, pt))
            && !offsets.is_some_and(|s| {
                s.grouped && lowered.is_none() || self.let_sites.contains(&s.question)
            })
        {
            let cast = lowered.map(|_| &ty);
            self.within_code(&mut right_code, |s| {
                s.coerce_erased_read(no, &ty)?;
                s.coerce_arm(no, &right, pt, cast)
            })?;
            self.finals.merge(yes_state);
            self.within_code(&mut left_code, |s| {
                if let Some(read) = left_erased {
                    s.coerce_read(&read, &ty)?;
                }
                s.coerce_arm(yes, &left, pt, cast)
            })?;
            self.append_arm(left_code, kept == Some(false), left_range)?;
            let end = self.code.jump(0xa7, -pt.width());
            if skipped == Some(false) && end != NO_JUMP {
                // Nothing follows the arm.
                self.code.blank_jump(end);
            }
            self.land_with_bindings(otherwise.jumps, &false_bindings)?;
            self.append_arm(right_code, kept == Some(true), right_range)?;
            self.code.land_value(end, pt, self.frame_locals())?;
            wrap_errors(self);
            if argument {
                self.coerced_argument = Some(ty);
            }
            return Ok(pt.clone());
        }
        if matches!(context, ConditionalContext::Argument(_)) {
            self.record_unchecked(
                &left,
                &ty,
                offsets.map(|o| o.arms[usize::from(reverse)].value),
                Some(yes),
                true,
            )?;
            self.record_unchecked(
                &right,
                &ty,
                offsets.map(|o| o.arms[usize::from(!reverse)].value),
                Some(no),
                true,
            )?;
        }
        // javac 25 joins the arms in the frame instead of forcing the conditional's type.
        let joined = match (&left, &right) {
            (Type::Null, Type::Null) => None,
            (arm, Type::Null) if left_erased.is_none() => Some(arm),
            (Type::Null, arm) if !right_erased => Some(arm),
            _ => None,
        }
        .filter(|arm| self.classes.compiler_level >= 25 && arm.reference() && ty.reference());
        let joined = match joined {
            Some(arm) if self.needless_checkcast(arm, &ty)? => Some(arm.erased()),
            _ => None,
        };
        let joins = !matches!(context, ConditionalContext::Assignment(_) | ConditionalContext::Argument(_));
        let arm_site = |index| {
            offsets
                .filter(|_| matches!(context, ConditionalContext::Assignment(_)))
                .map(|s| s.arms[usize::from(index)].value)
        };
        // `Item.coerce` also narrows a `byte` to `short`.
        let narrows = |arm: &Type| {
            ty == Type::Short
                && *arm == Type::Byte
                && (pt.is_some_and(|pt| *pt == ty || pt.reference()) || offsets.is_some_and(|s| s.grouped))
        };
        self.within_code(&mut right_code, |s| {
            let read = s.take_erased_read(no);
            if right != Type::Byte || ty != Type::Short {
                return s.convert_arm(read, &right, &ty, no, joins, arm_site(!reverse));
            }
            if narrows(&right) && s.constant(no)?.is_none() {
                s.narrow_integer(&ty);
            }
            Ok(())
        })?;
        self.finals.merge(yes_state);
        if left_erased.is_some()
            || matches!(yes, Expr::Call(.., Some(site)) if self.forced_target_errors.contains(&site.arguments))
            || left.intersection_bounds().is_some() && !self.needless_checkcast(&left, &ty)?
            || left != ty
                && (left.reference() != ty.reference()
                    || left.numeric_kind() != ty.numeric_kind()
                    || ty.reference() && !self.needless_checkcast(&left, &ty)?
                    || !types::assignable(self.classes, &left, &ty)?)
        {
            self.within_code(&mut left_code, |s| {
                s.convert_arm(left_erased, &left, &ty, yes, joins, arm_site(reverse))
            })?;
        }
        if narrows(&left) && self.constant(yes)?.is_none() {
            self.within_code(&mut left_code, |s| s.narrow_integer(&ty));
        }
        // Lower leaves a constant arm as a literal, which the consumer converts at once.
        let literal = kept == Some(true) && ty.numeric() && left_code.ends_with_constant();
        self.append_arm(left_code, kept == Some(false), left_range)?;
        if literal {
            self.code.keep_class_references(&right_code);
        } else {
            let end = self.code.jump(0xa7, -ty.width());
            if skipped == Some(false) && end != NO_JUMP {
                // Nothing follows the arm.
                self.code.blank_jump(end);
            }
            self.land_with_bindings(otherwise.jumps, &false_bindings)?;
            self.append_arm(right_code, kept == Some(true), right_range)?;
            self.code
                .land_value(end, &joined.unwrap_or_else(|| ty.clone()), self.frame_locals())?;
        }
        if kept.is_none() {
            // Gen loads the arm it takes before it converts the conditional.
            self.code.forget_constant_push();
        }
        wrap_errors(self);
        if left_failed && untargeted {
            self.failed_value_site = offsets.map(|o| o.question);
        }
        Ok(ty)
    }
    /// Appends a conditional's arm. Lower leaves nothing of a `dropped` one, not even a position.
    fn append_arm(
        &mut self,
        mut arm: Code,
        dropped: bool,
        range: Option<classfile::CoverageRange>,
    ) -> Result<()> {
        if dropped {
            arm.drop_lines();
        } else if range.is_some() {
            arm.resolve_pending();
            arm.cover(0, arm.position(), range, coverage::TARGET);
        }
        self.code.append_expression(arm)
    }
    /// Converts a conditional arm already on the stack to the conditional's type.
    fn convert_arm(
        &mut self,
        read: Option<Box<erasure::ErasedRead>>,
        actual: &Type,
        ty: &Type,
        expr: &Expr,
        joins: bool,
        site: Option<usize>,
    ) -> Result<()> {
        if let Some(read) = read {
            self.coerce_read(&read, ty)?;
        }
        let actual = types::capture_conversion(self.classes, actual.clone(), expr);
        if joins {
            let target = self.joined_target(&actual, ty)?;
            return self.convert_assignment_at(&actual, &target, expr, site);
        }
        self.convert_assignment_at(&actual, ty, expr, site)
    }

    /// javac's `genExpr(arm, pt)` for a conditional arm already on the stack. `Lower` replaces a
    /// conditional on a constant with a `cast` of the arm.
    fn coerce_arm(&mut self, expr: &Expr, ty: &Type, pt: &Type, cast: Option<&Type>) -> Result<()> {
        if let Some(cast) = cast.filter(|&cast| types::unboxed(ty).as_ref().unwrap_or(ty) != cast) {
            self.coerce_arm(expr, ty, cast, None)?;
            self.convert_numeric(cast, pt);
            return Ok(());
        }
        if self.constant(expr)?.is_some()
            && let Some(value) = self.code.take_constant_push()
        {
            self.code.numeric_constant(value, pt, self.pool);
            return Ok(());
        }
        let primitive = types::unboxed(ty).unwrap_or_else(|| ty.clone());
        if primitive != *ty {
            self.convert_value(ty, &primitive, expr, None)?;
        }
        if primitive != *pt {
            self.convert_numeric(&primitive, pt);
            self.narrow_integer(pt);
        }
        Ok(())
    }
    fn object(&self, ty: Type) -> Result<&'a Class> {
        if !matches!(ty, Type::Array(..))
            && let Some(name) = ty.class_name()
        {
            return self.classes.get(&name);
        }
        Err(format!("expected object, found {}", ty.descriptor()))
    }
    fn type_name(&self, name: &str) -> Result<String> {
        let package = self.class.name.rsplit_once('/').map_or("", |p| p.0);
        self.classes
            .resolve_type(&self.class.imports, package, name)
    }
    fn named_class(&self, name: &str) -> Result<&'a Class> {
        let key = std::ptr::from_ref(self.class) as usize;
        if let Some(known) = self
            .method_owners
            .borrow_mut()
            .enter(key)
            .constructed
            .get(name)
        {
            return Ok(known);
        }
        let class = self.classes.get(&self.type_name(name)?)?;
        self.method_owners
            .borrow_mut()
            .enter(key)
            .constructed
            .insert(name.to_owned(), class);
        Ok(class)
    }
    fn class_qualifier(&self, base: &Expr) -> Result<Option<&'a Class>> {
        Ok(match self.qualifier(base, QualifierMode::Probe)? {
            Qualifier::Class(class) => Some(class),
            _ => None,
        })
    }

    fn declared_variable_type(&self, expr: &Expr) -> Option<&'a Type> {
        match expr {
            Expr::Field(base, name, offset) => {
                let member = self
                    .type_probe(&mut Pool::default())
                    .field_access(Some(base), name, offset.map(|s| s.selector), FieldUse::Read)
                    .ok()?;
                match member {
                    Member::Field(_, field, ..) => Some(&field.ty),
                    _ => None,
                }
            }
            Expr::Name(name, _) | Expr::ScopedName(name, ..) if self.slot(name).is_none() => self
                .lexical_field(name)
                .ok()?
                .map(|scoped| &scoped.field.ty),
            _ => None,
        }
    }

    fn report_missing_field(
        &mut self,
        name: &str,
        owner: &Class,
        receiver: Option<&Expr>,
        actual: Option<&Type>,
        offset: usize,
        usage: FieldUse,
    ) -> Result<()> {
        // A branch probe may be the only attribution of a lambda body.
        // Carry its diagnostic back to the emitting context.
        if self.diagnostics.is_none() && self.branch_call_errors.is_some() {
            let message = self.missing_variable(name, owner, receiver, actual, false);
            let raw = if self.classes.track_keys {
                self.missing_variable(name, owner, receiver, actual, true)
            } else {
                String::new()
            };
            return self.plain_call_error(offset, message, &raw);
        }
        let raw = self.diagnostics.is_some() || !self.pool.emitting || self.probing_types;
        let message = self.missing_variable(name, owner, receiver, actual, raw);
        if !raw {
            let key = || self.missing_variable(name, owner, receiver, actual, true);
            // A missing read has an error type. Keep attributing the consuming
            // expression and the rest of the body, as in raw diagnostics.
            if usage == FieldUse::Write {
                return Err(self.classes.plain_error(offset, message, key));
            }
            self.classes.plain_attr_error(offset, message, key);
        } else {
            self.case_error(offset, BodyError::Invocation(message))?;
        }
        Ok(())
    }

    fn missing_variable(
        &self,
        name: &str,
        owner: &Class,
        receiver: Option<&Expr>,
        actual: Option<&Type>,
        raw: bool,
    ) -> String {
        if receiver.is_none() && actual.is_none() {
            return crate::diagnostics::missing_lexical_variable(self.classes, owner, name, raw);
        }
        let key = format!("kindname.variable, {name}, , ");
        if matches!(
            receiver,
            Some(Expr::This(_) | Expr::Super(..) | Expr::EnclosingThis(..))
        ) || receiver.is_none() && owner.anonymous.is_some()
        {
            return if raw {
                format!("compiler.err.cant.resolve: {key}")
            } else {
                crate::diagnostics::missing_symbol("variable", name, None)
            };
        }
        let mut printer = crate::diagnostics::TypePrinter::new(self.classes).qualified(raw);
        if let (
            Some(expr @ (Expr::Name(var, _) | Expr::Field(_, var, _) | Expr::ScopedName(var, ..))),
            Some(ty),
        ) = (receiver, actual)
        {
            let ty = types::printed_receiver(ty);
            let printed = printer.print(self.declared_variable_type(expr).unwrap_or(&ty));
            if !raw {
                let variable = crate::messages::kind(false, "variable");
                let location = msg!("compiler.misc.location.1", variable, var, printed);
                let key = "compiler.err.cant.resolve.location";
                return msg!(key, variable, name, "", "", location);
            }
            return format!(
                "compiler.err.cant.resolve.location: {key}, (compiler.misc.location.1: kindname.variable, {var}, {printed})"
            );
        }
        if actual.is_some_and(|ty| ty.intersection_bounds().is_some()) {
            return if raw {
                format!("compiler.err.cant.resolve: {key}")
            } else {
                crate::diagnostics::missing_symbol("variable", name, None)
            };
        }
        let ty = match actual {
            // javac's array creation carries the annotations of its element type.
            Some(ty @ Type::Array(..))
                if let Some(levels) = match receiver {
                    Some(Expr::NewArray(_, _, levels)) => Some(&levels[..]),
                    Some(Expr::ArrayInit(_, _, levels, ..)) => Some(&levels[..]),
                    _ => None,
                } =>
            {
                let mut dimensions = 0;
                let mut element = ty;
                while let Type::Array(inner, _) = element {
                    dimensions += 1;
                    element = inner;
                }
                let mut printed = vec![];
                if matches!(element, Type::Object(_)) {
                    for annotation in levels {
                        if annotation.type_use.as_ref().is_some_and(|t| {
                            t.path.len() == dimensions && t.path.iter().all(|s| *s == [0, 0])
                        }) {
                            printed.push(format!(
                                "@{}",
                                self.classes.qualified_name(&annotation.name)
                            ));
                        }
                    }
                }
                printed.push(printer.print(ty));
                let ty = printed.pop().unwrap_or_default();
                if printed.is_empty() {
                    ty
                } else {
                    format!("{} {ty}", printed.join(","))
                }
            }
            Some(ty) => printer.print(ty.member_lookup_bound()),
            None if raw => {
                crate::diagnostics::location_name(self.classes, owner, receiver.is_some())
            }
            None => crate::diagnostics::TypePrinter::new(self.classes)
                .qualified(false)
                .print(&owner.declaration_type()),
        };
        if !raw {
            return crate::diagnostics::missing_symbol(
                "variable",
                name,
                Some((owner.location_kind(), &ty)),
            );
        }
        format!(
            "compiler.err.cant.resolve.location: {key}, (compiler.misc.location: kindname.{}, {ty}, null)",
            owner.location_kind()
        )
    }

    fn qualifier(&self, base: &Expr, mode: QualifierMode) -> Result<Qualifier<'a>> {
        let mut components = vec![];
        let mut root = base;
        let mut restricted = false;
        while let Expr::Field(parent, name, _) = root {
            restricted |= matches!(name.as_str(), "var" | "yield");
            components.push(name.as_str());
            root = parent;
        }
        let (Expr::Name(first, _)
        | Expr::ScopedName(first, ..)
        | Expr::StaticTypeVariable(first, _)) = root
        else {
            return Ok(Qualifier::Value(()));
        };
        if mode != QualifierMode::Constructor && self.bound_name(first)? {
            return Ok(Qualifier::Value(()));
        }
        if let Expr::StaticTypeVariable(name, site) = root {
            return Ok(Qualifier::Missing(
                *site,
                BodyError::StaticTypeVariable(name.clone()),
            ));
        }
        // Report a self-reference in a `var` initializer when compiling the name as a value.
        if mode != QualifierMode::Constructor
            && components.is_empty()
            && self.slot(first).is_none()
            && self
                .inferring
                .as_ref()
                .is_some_and(|local| local.name() == first)
        {
            return Ok(Qualifier::Value(()));
        }
        let package = self.class.name.rsplit_once('/').map_or("", |p| p.0);
        let resolve = |path: &str| {
            let key = std::ptr::from_ref(self.class) as usize;
            if let Some(known) = self
                .method_owners
                .borrow_mut()
                .enter(key)
                .qualifiers
                .get(path)
            {
                return Ok(*known);
            }
            let class = self
                .classes
                .resolve_class(&self.class.imports, package, path)?;
            self.method_owners
                .borrow_mut()
                .enter(key)
                .qualifiers
                .insert(path.to_owned(), class);
            Ok(class)
        };
        let path = if components.is_empty() {
            std::borrow::Cow::Borrowed(first.as_str())
        } else {
            components.push(first);
            components.reverse();
            std::borrow::Cow::Owned(components.join("/"))
        };
        if self.classes.hides_imports() && !matches!(root, Expr::ScopedName(..)) {
            let imports = &self.class.imports;
            let (binary, found) =
                self.classes.resolve_type_with(imports, package, first, &|_| Ok(()))?;
            if self.classes.hidden_import(&binary)
                || !found && self.classes.hidden_on_demand(imports, first)?
            {
                let offset = base.member_offset().unwrap_or_default();
                return Ok(Qualifier::Missing(offset, BodyError::HiddenImport));
            }
        }
        let class = if let Expr::ScopedName(_, ty, _) = root {
            let mut class = Some(self.object(ty.clone())?);
            for (index, part) in components.iter().enumerate().skip(1) {
                let Some(owner) = class else { break };
                class = match self.classes.member_type(&owner.name, part)? {
                    Some(member) => self.classes.find(&member)?,
                    None => None,
                };
                // Attr.selectSym reports a private member of a type variable's bound.
                if index == 1
                    && matches!(ty, Type::Variable(..))
                    && let Some(member) = class
                    && member.flags & PRIVATE != 0
                {
                    let mut node = base;
                    while let Expr::Field(parent, ..) = node
                        && !std::ptr::eq(parent.as_ref(), root)
                    {
                        node = parent;
                    }
                    if let Some(offset) = node.member_offset() {
                        return Ok(Qualifier::Missing(
                            offset,
                            BodyError::inaccessible_type(self.classes, member),
                        ));
                    }
                }
            }
            class
        } else {
            match resolve(&path) {
                Ok(class) => class,
                Err(crate::syntax::TypeLookupError::Ambiguous(name, candidates))
                    if let Some(site) = root.member_offset() =>
                {
                    return Ok(Qualifier::Missing(
                        site,
                        BodyError::AmbiguousTypes(name, candidates),
                    ));
                }
                Err(error) => return Err(error.into()),
            }
        };
        // javac's `findIdentInType` prefers an accessible field to a member type.
        if class.is_some() && !matches!(root, Expr::ScopedName(..)) {
            for k in 1..components.len() {
                if let Some(owner) = resolve(&components[..k].join("/"))?
                    && matches!(
                        self.classes
                            .search_field_from(owner, components[k], self.class)?,
                        FieldSearch::Found(..)
                    )
                {
                    return Ok(Qualifier::Value(()));
                }
            }
        }
        if let Some(class) = class {
            if mode == QualifierMode::Diagnose
                && self.classes.is_bad_class(&class.name)
                && let Some(offset) = base.member_offset()
            {
                return Ok(Qualifier::Missing(
                    offset,
                    BodyError::BadClass(class.name.clone()),
                ));
            }
            if mode != QualifierMode::Probe
                && (restricted || matches!(first.as_str(), "var" | "yield"))
            {
                let mut end = 0;
                for (index, name) in path.split('/').enumerate() {
                    end += name.len();
                    let prefix = &path[..end];
                    end += 1;
                    if !matches!(name, "yield" | "var")
                        || prefix != path && resolve(prefix)?.is_none()
                    {
                        continue;
                    }
                    let mut node = base;
                    for _ in index + 1..components.len() {
                        let Expr::Field(parent, ..) = node else { break };
                        node = parent;
                    }
                    let Some(offset) = node.member_offset() else {
                        continue;
                    };
                    if crate::syntax::restricted_reference(name, self.classes.source_level) {
                        return Ok(Qualifier::Missing(
                            offset,
                            BodyError::RestrictedTypeReference(name.into()),
                        ));
                    }
                    if name == "yield" && self.pool.emitting && !self.probing_types {
                        self.classes
                            .warnings
                            .borrow_mut()
                            .push(crate::lint::Warning {
                                offset,
                                kind: crate::lint::WarningKind::YieldReference,
                            });
                    }
                }
            }
            if self.pool.emitting && !self.probing_types {
                crate::lint::api::qualifier(self.classes, self.class, class, base.member_offset());
            }
            self.mark_qualifier(base);
            return Ok(Qualifier::Class(class));
        }
        // javac's `findIdentInternal` keeps an inaccessible variable over a missing type or package.
        if mode != QualifierMode::Constructor
            && !matches!(root, Expr::ScopedName(..))
            && (components.is_empty() || resolve(first)?.is_none())
        {
            let mut denied = None;
            if self.lookup_lexical_field(first, &mut denied)?.is_none() && denied.is_some() {
                return Ok(Qualifier::Value(()));
            }
        }
        if mode == QualifierMode::Diagnose
            && let Some(offset) = base.member_offset()
        {
            if matches!(root, Expr::ScopedName(..)) {
                return Ok(Qualifier::Value(()));
            }
            let mut prefix = path.as_ref();
            while let Some((parent, _)) = prefix.rsplit_once('/') {
                if resolve(parent)?.is_some() {
                    return Ok(Qualifier::Value(()));
                }
                prefix = parent;
            }
            let package = self.class.name.rsplit_once('/').map_or("", |p| p.0);
            if let Some((binary, segment, _)) =
                self.class
                    .imports
                    .bad_source(&self.classes.bad_sources, package, &path, false)
            {
                let mut site = base;
                for _ in segment..path.bytes().filter(|b| *b == b'/').count() {
                    if let Expr::Field(parent, ..) = site {
                        site = parent;
                    }
                }
                return Ok(Qualifier::Missing(
                    site.member_offset().unwrap_or(offset),
                    BodyError::BadSource(binary.into()),
                ));
            }
            use crate::diagnostics::MissingQualifier;
            let hidden = crate::syntax::invisible_package(
                &path,
                &|p| self.classes.check_package(p),
                &|n| {
                    let mode = crate::syntax::PackageLookup::Simple;
                    Ok(self.classes.package_type_flags(n, mode)?.is_some())
                },
            )?;
            if let Some(i) = hidden {
                let names: Vec<&str> = path.split('/').collect();
                let mut site = base;
                for _ in i + 1..names.len() {
                    if let Expr::Field(parent, ..) = site {
                        site = parent;
                    }
                }
                return Ok(Qualifier::Missing(
                    site.member_offset().unwrap_or(offset),
                    BodyError::MissingQualifier(MissingQualifier::Package(names[..=i].join("/"))),
                ));
            }
            let missing = match path.rsplit_once('/') {
                Some((package, name)) => MissingQualifier::Type {
                    package: package.into(),
                    name: name.into(),
                },
                None => MissingQualifier::Variable {
                    owner: self.class.name.clone(),
                    name: first.clone(),
                },
            };
            return Ok(Qualifier::Missing(
                offset,
                BodyError::MissingQualifier(missing),
            ));
        }
        Ok(Qualifier::Value(()))
    }

    fn materialized_qualifier(
        &mut self,
        expr: &Expr,
        context: CallContext,
        selector: Option<usize>,
    ) -> Result<Qualifier<'a, Type>> {
        match self.qualifier(expr, QualifierMode::Diagnose)? {
            Qualifier::Class(owner) => return Ok(Qualifier::Class(owner)),
            Qualifier::Missing(site, error) => return Ok(Qualifier::Missing(site, error)),
            Qualifier::Value(()) => {}
        }
        let ty = if let Expr::Field(receiver, name, Some(site)) = expr {
            let member = self.field_access(
                Some(receiver),
                name,
                Some(site.selector),
                FieldUse::Qualifier(site.receiver, selector.unwrap_or(site.receiver)),
            )?;
            if let Some(error) = self.leaked_super_error(Some(receiver), &member) {
                return Ok(Qualifier::Missing(error.offset, error.kind));
            }
            if let Member::Type(owner) = member {
                self.mark_qualifier(expr);
                return Ok(Qualifier::Class(owner));
            }
            self.load_field(member, Some(receiver), name, Some(site.selector))?
        } else if matches!(context, CallContext::Infer) {
            self.expr(expr)?
        } else {
            self.invocation_expr(expr, context)?
        };
        self.coerce_erased_read(expr, &ty)?;
        Ok(Qualifier::Value(ty))
    }

    fn failed_value(&self, expr: &Expr) -> bool {
        let Some(failed) = self.failed_value_site else {
            return false;
        };
        if let Expr::Binary(left, BinaryOp::Add, right, op) = expr {
            return failed == op.operator || self.failed_value(left) || self.failed_value(right);
        }
        value_site(expr) == Some(failed)
    }

    /// Whether a value computed after `failed` was saved has javac's error type.
    fn failed_since(&self, ty: &Type, failed: Option<usize>) -> bool {
        matches!(ty, Type::Error(_)) || *ty == Type::Null && self.failed_value_site != failed
    }

    fn discard_failed_value(&mut self, expr: &Expr, ty: &Type) -> bool {
        if self.failed_value(expr) {
            if ty.width() > 0 {
                self.code
                    .op(if ty.width() == 2 { 0x58 } else { 0x57 }, -ty.width());
            }
            return true;
        }
        false
    }

    /// Whether `ty` names a class that javac recovered as missing; members on it are erroneous.
    fn none_receiver(&self, expr: &Expr) -> bool {
        matches!(expr, Expr::Name(name, _) if self
            .local_index(name)
            .is_some_and(|index| self.locals[index].1 == Type::None))
    }

    fn discard_missing_receiver(&mut self, expr: &Expr, ty: &Type) -> Result<bool> {
        if self.discard_failed_value(expr, ty) {
            return Ok(true);
        }
        if ty.is_error() {
            if self.pool.emitting && !self.probing_types {
                self.erroneous_receiver(expr);
            }
            self.code.op(0x57, -1);
            return Ok(true);
        }
        if !self.classes.recover_missing || matches!(ty, Type::Array(..)) {
            return Ok(false);
        }
        let Some(name) = ty.member_lookup_bound().class_name() else {
            return Ok(false);
        };
        if self.classes.find(&name)?.is_some() {
            return Ok(false);
        }
        self.code.op(0x57, -1);
        Ok(true)
    }

    /// javac accepts members of a capture whose bounds have no common subclass, but crashes when it
    /// erases them.
    fn erroneous_receiver(&self, expr: &Expr) {
        let error = BodyError::Dereference(Type::Object("<captured wildcard>".into()));
        let message = if self.diagnostics.is_some() {
            error.raw_message(self.classes)
        } else {
            error.plain_message(self.classes)
        };
        let offset = expr.member_offset().or(self.attribution_site).unwrap_or_default();
        self.classes.erasure_errors.borrow_mut().push((offset, message));
    }

    fn mark_qualifier(&self, mut base: &Expr) {
        if !self.probing_types
            && let Some(source) = &self.class.source
            && !source.name_parens.is_empty()
        {
            loop {
                if let Some(group) = base
                    .member_offset()
                    .and_then(|p| source.name_parens.get(&p))
                {
                    group.used_as_type.set(true);
                }
                let Expr::Field(parent, ..) = base else { break };
                base = parent;
            }
        }
    }
    fn field_access(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        offset: Option<usize>,
        usage: FieldUse,
    ) -> Result<Member<'a>> {
        crate::check_stack();
        let member = self.selected_field(receiver, name, offset, usage)?;
        if let Some(error) = self.leaked_super_error(receiver, &member)
            && !matches!(usage, FieldUse::Qualifier(..))
        {
            if !self.probing_types {
                self.attribution_error(error.offset, error.kind);
            }
            return Ok(Member::Missing);
        }
        Ok(member)
    }
    /// javac's error for a field selected while `defaultSuperCallSite` is set.
    fn leaked_super_error(
        &self,
        receiver: Option<&Expr>,
        member: &Member<'a>,
    ) -> Option<BodyDiagnostic> {
        if !self.super_leak || matches!(receiver, None | Some(Expr::Super(..))) {
            return None;
        }
        let Member::Field(_, _, class, ..) = member else {
            return None;
        };
        Some(BodyDiagnostic {
            offset: receiver?.member_offset()?,
            kind: BodyError::NotEnclosingClass(class.name.clone()),
        })
    }
    // For a simple static name found in an enclosing class, javac
    // references the declaration directly. A later version of an
    // intermediate superclass may hide the member. Keep the accessible
    // qualifier when the declaring class cannot be referenced directly.
    fn lexical_binary_owner<'b>(
        &self, scope: &'b Class, declaring: &'b Class, flags: u16,
    ) -> Result<&'b Class> {
        if flags & STATIC != 0 && scope.name != self.class.name && scope.name != declaring.name
            // Cross-package protected access needs a bridge in the subclass.
            && (flags & PROTECTED == 0 || self.class.name.rsplit_once('/').map(|p| p.0)
                == declaring.name.rsplit_once('/').map(|p| p.0))
            && self.type_accessible(declaring)?
        {
            return Ok(declaring);
        }
        Ok(scope)
    }

    fn selected_field(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        offset: Option<usize>,
        usage: FieldUse,
    ) -> Result<Member<'a>> {
        if let Some(Expr::Super(qualifier, site)) = receiver {
            let target = self.super_receiver(qualifier.as_deref(), *site, &[])?;
            return self.super_field(target, name, offset, usage);
        }
        let mut denied = None;
        if receiver.is_none()
            && let Some(scoped) = self.lookup_lexical_field(name, &mut denied)?
        {
            let owner = scoped.owner;
            let field = scoped.field;
            if usage != FieldUse::Write
                && !self.probing_types
                && self.method.name == "<init>"
                && let Some((creator, unassigned)) = self
                    .class
                    .anonymous
                    .as_ref()
                    .and_then(|a| a.unassigned_fields.get())
                && *creator == scoped.receiver.name
            {
                let reported = unassigned.borrow_mut().remove(name);
                let anon = self
                    .class
                    .anonymous
                    .as_ref()
                    .ok_or("missing anonymous class")?;
                let mut reads = anon.outer_reads.borrow_mut();
                if let Some(offset) = offset
                    && !reads.iter().any(|(n, ..)| n == name)
                {
                    reads.push((name.into(), offset, reported));
                }
                drop(reads);
                if reported {
                    self.assignment_error(AssignmentError::Uninitialized, name, offset)?;
                }
            }
            if let Some(other) = scoped.ambiguous_with {
                let search = FieldSearch::Ambiguous([(owner, field), (other, field)]);
                self.unique_field(search, name, offset)?;
                if self.method.flags & STATIC != 0 && field.flags & STATIC == 0 {
                    return Ok(Member::Missing);
                }
            }
            if usage != FieldUse::Write
                && let Some(value) = self.capture_constant(&scoped)?
            {
                return Ok(Member::CapturedConstant(value, field));
            }
            let checkpoint = self.pool.checkpoint();
            let qualifier = self.lexical_binary_owner(scoped.receiver, owner, field.flags)?;
            let (reference, address_type) =
                self.field_reference(owner, qualifier, field, offset)?;
            let pruned = !std::ptr::eq(scoped.receiver, self.class);
            self.drop_constant_reference(reference, field, usage, checkpoint, Some(owner), pruned);
            let mut capture = scoped.capture;
            if field.flags & STATIC == 0 {
                let constant = usage != FieldUse::Write && field.constant.get().is_some();
                let code = constant.then(|| std::mem::take(&mut self.code));
                let saved = std::mem::replace(&mut self.constant_receiver, constant);
                let loaded = self.try_load_lexical_this(scoped.receiver, offset);
                self.constant_receiver = saved;
                if let Some(code) = code {
                    self.code = code;
                }
                if loaded? {
                    if let Some(c) = capture
                        && !constant
                        && !self.probing_types
                    {
                        c.used.set(true);
                    }
                } else {
                    if self.uninitialized_receiver(scoped.receiver)? {
                        let error = BodyError::BeforeConstructor(name.into());
                        self.attribution_error(
                            offset.ok_or_else(|| error.plain_message(self.classes))?,
                            error,
                        );
                    } else if !self.omitted_lambda_receiver(scoped.receiver)? {
                        // Even a dead branch must not cross a static boundary.
                        self.non_static_variable(name, offset)?;
                    }
                    if !constant {
                        self.code.op(0x01, 1);
                    }
                    capture = None;
                }
            }
            let ty = self.accessed_field_type(
                owner,
                &self.lexical_instance_type(scoped.receiver)?,
                field,
                usage,
                offset,
            )?;
            return Ok(Member::Field(reference, field, address_type, ty, capture));
        }
        let mut receiver_type = None;
        let mut imported = None;
        let (owner, qualified, loaded) = match receiver {
            None => match self.classes.imported_field_with_site(self.class, name)? {
                (FieldSearch::Missing, _) => {
                    if let Some((declaring, field)) = denied {
                        let site = self.lexical_instance_type(self.class)?;
                        return self.inaccessible_field(
                            declaring,
                            field,
                            offset,
                            usage,
                            Some(&site),
                        );
                    }
                    (self.class, false, false)
                }
                (search, site) => {
                    let (declaring, field) = self.unique_field(search, name, offset)?.unwrap();
                    imported = Some(FieldSearch::Found(declaring, field));
                    (site.unwrap_or(declaring), true, false)
                }
            },
            Some(base) => match self.materialized_qualifier(base, CallContext::Infer, offset)? {
                Qualifier::Missing(offset, error) => {
                    self.case_error(offset, error)?;
                    return Ok(Member::Missing);
                }
                Qualifier::Class(owner) => {
                    receiver_type = base.qualifier_variable().cloned();
                    (owner, true, false)
                }
                Qualifier::Value(ty) => {
                    if let Some(offset) = offset
                        && self.none_receiver(base)
                    {
                        self.case_error(offset, none_dereference())?;
                        self.code.op(0x57, -1);
                        return Ok(Member::Missing);
                    }
                    if self.discard_missing_receiver(base, &ty)? {
                        return Ok(Member::Missing);
                    }
                    if ty == Type::Null
                        && let Some(offset) = offset
                    {
                        self.case_error(offset, BodyError::Dereference(Type::Null))?;
                        self.code.op(0x57, -1);
                        return Ok(Member::Missing);
                    }
                    if let Some(offset) = offset
                        && let Some(error) = self.inaccessible_site(&ty, name)?
                    {
                        self.recover_access_error(offset, error)?;
                        self.code.op(0x57, -1);
                        return Ok(Member::Missing);
                    }
                    if !ty.reference()
                        && ty != Type::Null
                        && let Some(offset) = offset
                    {
                        self.case_error(offset, BodyError::Dereference(ty.clone()))?;
                        self.discard(&ty);
                        return Ok(Member::Missing);
                    }
                    let ty = types::capture_receiver(self.classes, ty, base);
                    let owner = if matches!(ty.member_lookup_bound(), Type::Array(..)) {
                        if name == "length" {
                            return Ok(Member::ArrayLength);
                        }
                        self.classes.get("java/lang/Object")?
                    } else {
                        self.object(ty.clone())?
                    };
                    receiver_type = Some(ty);
                    (owner, false, true)
                }
            },
        };
        // javac's findIdentInType reports an inaccessible member type qualifier.
        if qualified
            && let Some(site) = receiver.and_then(Expr::member_offset)
            && owner.enclosing.is_some()
            && offset.is_some()
            && !self.type_accessible(owner)?
        {
            self.case_error(site, BodyError::inaccessible_type(self.classes, owner))?;
            return Ok(Member::Missing);
        }
        // A missing field of an inaccessible class is reported as missing.
        if receiver.is_some()
            && !self.type_accessible(owner)?
            && (offset.is_none()
                || matches!(
                    self.classes.search_field(owner, name)?,
                    FieldSearch::Found(..)
                ))
        {
            return Err(format!("inaccessible receiver type '{}'", owner.name));
        }
        let qualifier = owner;
        let search = match imported {
            Some(selected) => selected,
            None => self.qualified_field(owner, name, receiver_type.as_ref())?,
        };
        if let Some(site) = offset
            && let Some(name) = self.classes.bad_member_owner(owner)?
        {
            self.case_error(site, BodyError::BadClass(name))?;
            if loaded {
                self.code.op(0x57, -1);
            }
            return Ok(Member::Missing);
        }
        if let FieldSearch::Inaccessible(declaring, field) = search {
            if loaded {
                self.code.op(0x57, -1);
            }
            if matches!(receiver_type, Some(Type::Capture(_)))
                && matches!(receiver, Some(Expr::Call(..)))
                && let Some(offset) = offset
            {
                // javac's isAccessible(env, site) fails for a captured site. A qualifying field
                // is not captured.
                let owner = crate::diagnostics::TypePrinter::new(self.classes)
                    .qualified(true)
                    .class_name(&declaring.name);
                let kind = BodyError::InaccessibleEnclosingType(field.name.clone(), owner);
                self.recover_access_error(offset, kind)?;
                return Ok(Member::Missing);
            }
            return self.inaccessible_field(
                declaring,
                field,
                offset,
                usage,
                receiver_type.as_ref(),
            );
        }
        let Some((owner, field)) = self.unique_field(search, name, offset)? else {
            if let FieldUse::Qualifier(site, _) = usage
                && let Some(base) = receiver
            {
                let candidates = self.classes.member_types(&owner.name, name)?;
                if let [(first, _), others @ ..] = candidates.as_slice() {
                    if loaded {
                        self.code.op(0x57, -1);
                    }
                    let member = self.classes.get(first)?;
                    if let Some((other, _)) = others.first() {
                        self.attribution_error(
                            offset.unwrap_or(site),
                            BodyError::AmbiguousTypes(
                                name.into(),
                                [(*first).into(), (*other).into()],
                            ),
                        );
                        return Ok(Member::Missing);
                    }
                    if !self.type_accessible(member)? {
                        self.attribution_error(
                            offset.unwrap_or(site),
                            BodyError::InaccessibleMember(
                                self.classes.symbol_name(first),
                                self.classes.symbol_name(
                                    member.enclosing.as_deref().unwrap_or(&owner.name),
                                ),
                                member.flags,
                            ),
                        );
                        return Ok(Member::Missing);
                    }
                    if loaded {
                        let kind = base.constructor_value_kind().unwrap_or("variable");
                        self.attribution_error(site, BodyError::MemberTypeQualifier(kind));
                    }
                    return Ok(Member::Type(member));
                }
            }
            // javac finds nothing in an erroneous bound and reports nothing.
            if let Some(Type::Variable(var, bound)) = receiver_type.as_ref()
                && (bound.incomplete() || types::erroneous_class_formal(self.classes, var, bound))
                && self.diagnostics.is_some()
            {
                if loaded {
                    self.code.op(0x57, -1);
                }
                return Ok(Member::Missing);
            }
            let Some(offset) = offset else {
                return Err(format!("unknown field '{}.{name}'", owner.name));
            };
            self.report_missing_field(name, owner, receiver, receiver_type.as_ref(), offset, usage)?;
            if loaded {
                self.code.op(0x57, -1);
            }
            return Ok(Member::Missing);
        };
        if let Some(site) = offset
            && field.flags & STATIC != 0
            && receiver_type
                .as_ref()
                .and_then(Type::intersection_bounds)
                .is_some()
            && !self.classes.is_subtype(&qualifier.name, &owner.name)?
            && !self.type_accessible(owner)?
        {
            let at = receiver.and_then(Expr::member_offset).unwrap_or(site);
            self.case_error(at, BodyError::inaccessible_type(self.classes, owner))?;
        }
        if owner.source.is_none()
            && let Some(site) = offset
            && let Some(name) = self.classes.bad_signature_type(&field.ty)?
        {
            self.case_error(site, BodyError::BadClass(name))?;
        }
        if loaded && field.flags & STATIC != 0 {
            self.warn_static_by_expression(owner, "variable", offset);
        }
        let qualifier = if receiver_type
            .as_ref()
            .and_then(Type::intersection_bounds)
            .is_some()
            && !self.classes.is_subtype(&qualifier.name, &owner.name)?
        {
            owner
        } else {
            qualifier
        };
        let ty = match receiver_type.as_ref() {
            Some(actual) => self.accessed_field_type(owner, actual, field, usage, offset)?,
            None => types::declared_field_type(self.classes, field).into_owned(),
        };
        // Selecting a field can expose a class path argument just like
        // invoking an accessor, e.g. Box<Missing>.item of type T.
        let projected = self.class_path_value.as_ref()
            .filter(|v| !matches!(ty, Type::Array(..)) && receiver.and_then(value_site) == Some(v.site))
            .and_then(|v| {
                let receiver = receiver_type.as_ref()?;
                let projected = v.project(receiver, &ty, offset?)?;
                if v.positions.is_some()
                    && let Some(class) = self.classes.find(receiver.declared_name()?).ok()?
                {
                    let declared = class.declaration_type();
                    let (member, _) = types::field_type(self.classes, owner, &declared, field).ok()?;
                    return v.project(&declared, &member, offset?);
                }
                Some(projected)
            });
        if (owner.binary_on_class_path || projected.is_some())
            && let Some(site) = offset
            && let Some(missing) = self.classes.missing_binary_result(
                if projected.is_some() { &ty } else { &field.ty }
            )?
        {
            if loaded {
                self.code.op(0x57, -1);
            }
            let site = match usage {
                FieldUse::Qualifier(_, selector) => selector,
                _ => site,
            };
            self.case_error(site, BodyError::BadClass(missing))?;
            return Ok(Member::Missing);
        }
        if !ty.direct_arguments().is_empty() {
            if owner.binary_on_class_path && !field.ty.direct_arguments().is_empty()
                && !field.ty.contains_variable(&|_| true)
            {
                self.class_path_value = offset.map(ClassPathValue::all);
            } else if projected.is_some() {
                self.class_path_value = projected;
            }
        }
        let checkpoint = self.pool.checkpoint();
        let (reference, address_type) = self.field_reference(owner, qualifier, field, offset)?;
        let class = (!loaded).then_some(qualifier);
        self.drop_constant_reference(reference, field, usage, checkpoint, class, receiver.is_none());
        if field.flags & STATIC != 0 {
            if loaded {
                // javac's TransTypes coerces an intersection-typed selector to the member's owner.
                if let Some(actual) = &receiver_type
                    && actual.intersection_bounds().is_some()
                    && !self.needless_checkcast(
                        &self.code.stack_type(actual),
                        &Type::Object(owner.name.clone().into()),
                    )?
                {
                    self.checkcast(&Type::Object(owner.name.clone().into()))?;
                }
                self.code.op(0x57, -1);
            }
        } else if qualified {
            if let Some(offset) = offset
                && self.diagnostics.is_some()
                && !self.probing_types
            {
                self.case_error(
                    offset,
                    BodyError::Invocation(format!(
                        "compiler.err.non-static.cant.be.ref: kindname.variable, {name}"
                    )),
                )?;
                if loaded {
                    self.code.op(0x57, -1);
                }
                return Ok(Member::Missing);
            }
            return Err(format!("field '{name}' needs an instance"));
        } else if !loaded {
            self.load_this()?;
        }
        Ok(Member::Field(reference, field, address_type, ty, None))
    }
    fn accessed_field_type(
        &self,
        owner: &Class,
        receiver: &Type,
        field: &Field,
        usage: FieldUse,
        offset: Option<usize>,
    ) -> Result<Type> {
        let (ty, erased) = types::field_type(self.classes, owner, receiver, field)?;
        if erased
            && usage == FieldUse::Write
            && self.pool.emitting
            && let Some(offset) = offset
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::RawField {
                        name: field.name.clone(),
                        owner: owner.name.clone(),
                    },
                });
        }
        Ok(ty)
    }

    fn qualified_field(
        &self,
        owner: &'a Class,
        name: &str,
        receiver_type: Option<&Type>,
    ) -> Result<FieldSearch<'a>> {
        match receiver_type {
            Some(ty @ (Type::Variable(..) | Type::Capture(_) | Type::Intersection(_)))
                if !matches!(ty.member_lookup_bound(), Type::Array(..)) =>
            {
                self.classes.search_bound_field(ty, name, self.class, owner)
            }
            _ => self.classes.search_field_from(owner, name, self.class),
        }
    }

    fn inaccessible_field(
        &mut self,
        owner: &Class,
        field: &Field,
        offset: Option<usize>,
        usage: FieldUse,
        site: Option<&Type>,
    ) -> Result<Member<'a>> {
        let name = &field.name;
        let offset = offset.ok_or_else(|| format!("'{}.{name}' is inaccessible", owner.name))?;
        let kind = self.member_access_diagnostic(name.clone(), &owner.name, field.flags);
        self.recover_access_error(offset, kind)?;
        if usage == FieldUse::Write && self.diagnostics.is_some() {
            self.inaccessible_write = match site {
                Some(site) => Some(types::field_type(self.classes, owner, site, field)?.0),
                None => Some(field.ty.clone()),
            };
        }
        Ok(Member::Missing)
    }

    fn member_access_diagnostic(&self, name: String, owner: &str, flags: u16) -> BodyError {
        let qualified = self.diagnostics.is_some() || self.classes.simple_names().is_some();
        let owner = crate::diagnostics::TypePrinter::new(self.classes)
            .qualified(qualified)
            .class_name(owner);
        BodyError::InaccessibleMember(name, owner, flags)
    }

    fn method_access_diagnostic(&self, method: &calls::Candidate<'_>) -> BodyError {
        let qualified = self.diagnostics.is_some() || self.classes.simple_names().is_some();
        let symbol = crate::diagnostics::display_method_symbol(
            self.classes,
            method,
            &method.name,
            qualified,
        );
        self.member_access_diagnostic(symbol, &method.owner.name, method.flags)
    }

    fn recover_access_error(&mut self, offset: usize, kind: BodyError) -> Result<()> {
        if self.pool.emitting && !self.probing_types {
            self.attribution_error(offset, kind);
            Ok(())
        } else {
            self.case_error(offset, kind)
        }
    }

    /// javac's `static.not.qualified.by.type` at the dot preceding the member.
    fn warn_static_by_expression(&self, owner: &Class, kind: &'static str, offset: Option<usize>) {
        if self.pool.emitting
            && let Some(offset) = offset
        {
            let owner = owner.anonymous.is_none().then(|| owner.name.clone());
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::StaticByExpression(kind, owner),
                });
        }
    }
    fn initializer_reference(
        &self,
        field: &Field,
        offset: Option<usize>,
    ) -> Option<InitializerReference> {
        if self.initializing_field.is_none() && !self.in_initializer_block
            || self.initializer_static != Some(field.flags & STATIC != 0)
        {
            return None;
        }
        if self
            .initializing_field
            .is_some_and(|f| std::ptr::eq(f, field))
        {
            return Some(InitializerReference::SameField);
        }
        (field.offset? > offset? && self.class.fields.iter().any(|f| std::ptr::eq(f, field)))
            .then_some(InitializerReference::LaterField)
    }

    fn warn_initializer_read(
        &self,
        kind: InitializerReference,
        field: &Field,
        offset: Option<usize>,
    ) {
        if self.classes.warn_forward_reference
            && self.pool.emitting
            && let Some(offset) = offset
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::InitializerReference(kind, field.name.clone()),
                });
        }
    }

    fn check_initializer_read(
        &mut self,
        field: &Field,
        offset: Option<usize>,
        qualified: bool,
    ) -> Result<bool> {
        let Some(kind) = self.initializer_reference(field, offset) else {
            return Ok(true);
        };
        if qualified
            && !(self.class.is_enum_declaration()
                && field.flags & STATIC != 0
                && field.constant.get().is_none())
        {
            self.warn_initializer_read(kind, field, offset);
            return Ok(true);
        } else if let Some((errors, offset)) = self.diagnostics.as_deref_mut().zip(offset) {
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::InitializerReference(kind),
            });
        } else {
            return Err(kind.description(&field.name));
        }
        Ok(false)
    }
    /// javac's Gen loads a constant variable without a field reference, but its
    /// `ClassReferenceVisitor` adds the class of the qualifying type or of a simple name's owner,
    /// for a constant expression.
    fn drop_constant_reference(
        &mut self,
        reference: FieldRef<'_>,
        field: &Field,
        usage: FieldUse,
        checkpoint: crate::classfile::PoolCheckpoint,
        class: Option<&Class>,
        pruned: bool,
    ) {
        if usage != FieldUse::Write
            && field.constant.get().is_some()
            && matches!(reference, FieldRef::Direct(_))
        {
            self.pool.discard_unused(checkpoint);
            if let Some(class) = class {
                let class = self.pool.class(&class.name);
                if pruned {
                    self.pool.pruned_classes.push(class);
                } else {
                    self.code.refer_to_class(class);
                }
            }
        }
    }

    fn read_field(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        offset: Option<usize>,
    ) -> Result<Type> {
        let field = self.field_access(receiver, name, offset, FieldUse::Read)?;
        let ty = self.load_field(field, receiver, name, offset)?;
        self.missing_value(ty, offset)
    }
    /// Resolving a parameterized type alone leaves the classes in its
    /// arguments lazy. Inference and expression checks can require them.
    fn missing_class_path_argument(&self, expr: &Expr, ty: &Type, bounds: bool) -> Result<Option<String>> {
        let Some(value) = &self.class_path_value else { return Ok(None) };
        if Some(value.site) != value_site(expr) {
            return Ok(None);
        }
        // Inferring a local projects captured types, so it also needs the
        // bounds of wildcards that other expression checks leave unresolved.
        fn missing(classes: &Classes<'_>, mut arg: &Type, bounds: bool) -> Result<Option<String>> {
            if bounds && let Type::Extends(t) | Type::Super(t) = arg {
                arg = t;
            }
            while let Type::Array(t, _) = arg {
                arg = t;
            }
            if let Some(name) = classes.missing_binary_result(arg)? {
                return Ok(Some(name));
            }
            for nested in arg.direct_arguments() {
                if let Some(name) = missing(classes, nested, bounds)? {
                    return Ok(Some(name));
                }
            }
            Ok(None)
        }
        for (i, arg) in ty.direct_arguments().iter().enumerate() {
            if value.includes(i) && let Some(name) = missing(self.classes, arg, bounds)? {
                return Ok(Some(name));
            }
        }
        Ok(None)
    }

    /// javac's error type for a value whose declared class is missing: later uses stay silent.
    fn missing_value(&mut self, ty: Type, site: Option<usize>) -> Result<Type> {
        if self.classes.recover_missing
            && !matches!(ty, Type::Array(..))
            && let Some(name) = ty.class_name()
            && self.classes.find(&name)?.is_none()
        {
            self.failed_value_site = site;
            return Ok(Type::Error(None));
        }
        Ok(ty)
    }
    fn load_field(
        &mut self,
        member: Member<'a>,
        receiver: Option<&Expr>,
        name: &str,
        offset: Option<usize>,
    ) -> Result<Type> {
        if matches!(member, Member::Missing) {
            self.failed_value_site = offset;
            self.code.default_value(&Type::Null);
            return Ok(Type::Error(None));
        }
        if let Member::CapturedConstant(value, field) = member {
            self.emit_literal(value);
            return Ok(field.ty.clone());
        }
        let Member::Field(index, field, _, ty, capture) = member else {
            self.code.op(0xbe, 0);
            return Ok(Type::Int);
        };
        if let Some(c) = capture {
            self.capture_access(c, offset, false, true);
            if c.erroneous {
                self.emit_field(index, field, false, offset);
                self.failed_value_site = offset;
                return Ok(Type::Error(None));
            }
        }
        self.check_initializer_read(field, offset, receiver.is_some())?;
        if self.initializer_static == Some(field.flags & STATIC != 0)
            && field.flags & FINAL != 0
            && field.constant.get().is_none()
            && self.class.fields.iter().any(|f| std::ptr::eq(f, field))
            && field.initializer.is_none()
            && matches!(receiver, None | Some(Expr::This(_)))
            && !self.finals.definite.contains(name)
        {
            self.assignment_error(AssignmentError::Uninitialized, name, offset)?;
            self.finals.definite.insert(name.into());
        }
        if let Some(value) = field.constant.get() {
            if self.lambda_site.is_some()
                && self.pool.emitting
                && self.classes.deduplicate_lambdas
                && field.flags & STATIC != 0
                && let Some(pos) = offset
                && (receiver.is_none()
                    || receiver.is_some_and(|e| self.class_qualifier(e).ok().flatten().is_some()))
            {
                self.pool.lambda_constant(pos, &field.ty, value);
            }
            // javac's `Gen.visitSelect` null-checks a constant field's selector, even `this`.
            if field.flags & STATIC == 0
                && let Some(receiver) = receiver
            {
                self.source_line(self.tree_site(receiver));
                let check = self.pool.method(
                    "java/util/Objects",
                    "requireNonNull",
                    "(Ljava/lang/Object;)Ljava/lang/Object;",
                );
                self.code.indexed(0xb8, check, 0);
                self.code.op(0x57, -1);
            }
            if let Literal::String(text) = value {
                self.check_string_constant(text, offset)?;
            }
            self.emit_literal(value);
        } else {
            self.emit_field(index, field, false, offset);
        }
        let result = ty.read_type();
        if result.descriptor() != field.ty.descriptor() {
            self.read_cast(&result, &field.ty, offset, None)?;
        }
        Ok(result)
    }
    fn inaccessible_receiver_class(&self, site: &Type) -> Result<Option<&'a Class>> {
        let mut leaf = site.member_lookup_bound();
        while let Type::Array(component, _) = leaf {
            leaf = component.member_lookup_bound();
        }
        let Some(name) = leaf.class_name() else {
            return Ok(None);
        };
        let Some(class) = self.classes.find(&name)? else {
            return Ok(None);
        };
        Ok((!self.type_accessible(class)?).then_some(class))
    }
    fn inaccessible_site(&self, site: &Type, name: &str) -> Result<Option<BodyError>> {
        let Some(class) = self.inaccessible_receiver_class(site)? else {
            return Ok(None);
        };
        if matches!(site.member_lookup_bound(), Type::Array(..)) {
            return Ok((name == "length").then(|| BodyError::ReceiverMember(name.into(), "Array".into())));
        }
        Ok(match self.classes.search_field(class, name)? {
            FieldSearch::Found(owner, _) => Some(BodyError::ReceiverMember(name.into(), owner.name.clone())),
            _ => None,
        })
    }
    /// javac's `AccessError` for a method selected through a type inaccessible from here.
    fn inaccessible_method(
        &mut self,
        method: &Method,
        declaring: &Class,
        name: &str,
        site: CallSite,
    ) -> Result<()> {
        let symbol = crate::diagnostics::method_symbol(self.classes, method, name);
        self.recover_access_error(site.selector, BodyError::ReceiverMember(symbol, declaring.name.clone()))
    }
    fn cast_call_receiver(
        &mut self,
        ty: &Type,
        owner: &Class,
        receiver: Option<&Expr>,
        site: Option<CallSite>,
    ) -> Result<Option<Type>> {
        self.cast_intersection_receiver(ty, owner, |ctx| {
            site.and_then(|s| ctx.class.source.as_ref()?.grouped_argument(s.selector))
                .copied()
                .or_else(|| receiver.and_then(value_site))
                .or(site.map(|s| s.selector))
        })
    }
    fn drop_static_receiver(&mut self, super_target: Option<SuperReceiver<'_>>) {
        // javac's Gen loads no `super` for a static method.
        let unloaded =
            super_target.is_some_and(|t| t.site.is_none()) && self.code.retract_push(0x2a);
        if !unloaded {
            self.code.op(0x57, -1);
        }
    }
    fn cast_intersection_receiver(
        &mut self,
        receiver: &Type,
        owner: &Class,
        offset: impl FnOnce(&Self) -> Option<usize>,
    ) -> Result<Option<Type>> {
        if receiver.intersection_bounds().is_none()
            || receiver.erased().class_name().as_deref() == Some(&owner.name)
            || owner.name == "java/lang/Object"
        {
            return Ok(None);
        }
        if !self.type_accessible(owner)? {
            let message = crate::syntax::imports::access_message(
                self.classes,
                &owner.name,
                self.diagnostics.is_some(),
            )?;
            let pos = offset(self).ok_or_else(|| message.clone())?;
            self.case_error(pos, BodyError::Invocation(message))?;
        }
        let ty = Type::Object(owner.name.clone().into());
        if self.code.stack_type(receiver) != ty {
            self.checkcast(&ty)?;
        }
        Ok(Some(ty))
    }

    fn type_accessible(&self, receiver: &Class) -> Result<bool> {
        self.classes.type_accessible(receiver, self.class)
    }
    fn access(&self, owner: &Class, flags: u16, name: &str) -> Result<()> {
        self.classes.check_access(self.class, owner, flags, name)
    }
    fn find_field(&self, owner: &'a Class, name: &str) -> Result<Option<(&'a Class, &'a Field)>> {
        self.classes
            .search_field_from(owner, name, self.class)?
            .unique(name)
    }
    /// Selects the field from a lookup. Report ambiguity and continue with the first candidate.
    fn unique_field(
        &mut self,
        search: FieldSearch<'a>,
        name: &str,
        offset: Option<usize>,
    ) -> Result<Option<(&'a Class, &'a Field)>> {
        let FieldSearch::Ambiguous([(first, field), (second, _)]) = search else {
            return search.unique(name);
        };
        let Some(offset) = offset else {
            return search.unique(name);
        };
        self.report_body_error(
            offset,
            BodyError::AmbiguousField(name.into(), [first.name.clone(), second.name.clone()]),
        )?;
        Ok(Some((first, field)))
    }
    fn bound_name(&self, name: &str) -> Result<bool> {
        Ok(self.slot(name).is_some()
            || self.lexical_field(name)?.is_some()
            || !matches!(
                self.classes.search_imported_field(self.class, name)?,
                FieldSearch::Missing
            ))
    }
    fn call(&mut self, receiver: Option<&Expr>, name: &str, args: &[Expr]) -> Result<Type> {
        self.target_call(receiver, name, args, None, None, CallContext::Infer)
    }
    // Only the nearest overload set can constrain the target of
    // this argument. A nested single call keeps the enclosing context.
    fn has_generic_overload(&self, candidates: &[calls::Candidate<'_>]) -> bool {
        if candidates.len() > 1 {
            candidates.iter().any(|m| m.generic())
        } else {
            self.generic_overload
        }
    }

    fn branch_parameters(
        &mut self,
        owner: &'a Class,
        receiver_type: calls::ReceiverType,
        candidates: &mut [calls::Candidate<'a>],
        args: &[Expr],
        (offset, last): (Option<usize>, Option<calls::VarargsSite>),
        explicit: Option<&[Type]>,
        target: Option<&Type>,
    ) -> Result<Option<BranchParameters>> {
        if self.pool.emitting && !self.probing_types && self.fixed_input_branch(owner, receiver_type, candidates, args)? {
            return Ok(None);
        }
        let check = calls::ArgumentCheck::Invocation {
            originals: None,
            unchecked: false,
            explicit,
        };
        let rejected = self.reject_cyclic_arguments(candidates, receiver_type.ty(), args);
        if rejected != 0 {
            if rejected == candidates.len() {
                if self.report_inapplicable(
                    owner,
                    receiver_type,
                    check.rejected(candidates),
                    args,
                    None,
                    offset,
                )? {
                    return Ok(None);
                }
                let failure = candidates[0].capture_mismatch.as_ref().unwrap();
                let mut printer = crate::diagnostics::TypePrinter::new(self.classes).plain();
                let detail = msg!(
                    "compiler.misc.inconvertible.types",
                    printer.print(&failure.actual),
                    printer.print(&failure.formal)
                );
                let text = msg!("compiler.err.prob.found.req", detail);
                if let Some(pos) = self.argument_position(failure.index).or(offset)
                    && !self.probing_types
                {
                    return Err(self
                        .classes
                        .plain_error(pos, text, || "compiler.err.prob.found.req".into()));
                }
                return Err(text);
            }
            candidates.sort_by_key(|m| m.capture_mismatch.is_some());
        }
        let applicable = candidates.len() - rejected;
        let result = match self.branch_parameter_types(
            owner,
            receiver_type,
            &mut candidates[..applicable],
            args,
            (offset, last),
            check,
            target,
        ) {
            Ok(Some(params)) => Ok(params),
            Ok(None) => return Ok(None),
            Err(error) => Err(error),
        };
        if !self.probing_types
            && (rejected != 0
                || self.diagnostics.is_some()
                || self.locals.iter().any(|(_, ty)| ty.is_error())
                || self.class.local_captures().any(|capture| capture.erroneous))
        {
            let fails = result.as_ref().map_or(true, |params| {
                params.params.len() < args.len()
                    || args.iter().zip(&params.params).any(|(expr, ty)| {
                        let mut pool = Pool::default();
                        let mut ctx = self.type_probe(&mut pool);
                        ctx.generic_overload = self.has_generic_overload(candidates);
                        ctx.captured_calls.extend(params.captured.iter().cloned());
                        let target = params.forwarded_target.as_deref().unwrap_or(ty);
                        ctx.checked_argument(expr, target, None).is_err()
                    })
            });
            if fails
                && self.report_inapplicable(
                    owner,
                    receiver_type,
                    check.rejected(candidates),
                    args,
                    None,
                    offset,
                )?
            {
                return Ok(None);
            }
            if result.is_err() {
                let before = self.diagnostic_count();
                self.diagnose_argument_expressions(args, false);
                if self.diagnostic_count() > before {
                    return Ok(None);
                }
            }
        }
        let mut result = result?;
        if let Some(method) = result.selected.and_then(|i| candidates.get(i)) {
            self.merge_variables(receiver_type, std::slice::from_ref(method), args, target, offset);
            if let Some(merged) = self.merged(matches!(receiver_type, calls::ReceiverType::Diamond(_)), offset) {
                for (index, (ty, arg)) in result.params.iter_mut().zip(args).enumerate() {
                    if let Some(formal) = method.generic_formal(index) {
                        *ty = merged.apply(&formal, ty, Some(arg));
                    }
                }
                for (index, ty) in &mut result.casts {
                    if let Some(formal) = method.generic_formal(*index) {
                        *ty = merged.cast(&formal, ty, &args[*index]);
                    }
                }
            }
        }
        Ok(Some(result))
    }

    fn branch_parameter_types(
        &mut self,
        owner: &'a Class,
        receiver_type: calls::ReceiverType,
        candidates: &mut [calls::Candidate<'a>],
        args: &[Expr],
        (offset, last): (Option<usize>, Option<calls::VarargsSite>),
        check: calls::ArgumentCheck,
        target: Option<&Type>,
    ) -> Result<Option<BranchParameters>> {
        if candidates.iter().all(|m| {
            m.params.len() == args.len()
                && m.flags & VARARGS == 0
                && m.params == candidates[0].params
                && (m.fixed_parameters
                    || !m
                        .binary_signature
                        .as_ref()
                        .is_some_and(|s| s.starts_with('<')))
        }) {
            return Ok(Some(BranchParameters {
                params: candidates[0].params.clone(),
                casts: vec![],
                captured: vec![],
                uncaptured: vec![],
                forwarded_target: None,
                selected: None,
                shared_component: None,
                expand: false,
            }));
        }
        // For standalone conditionals, applicability can settle fixed numeric
        // parameter types. Running select here would emit each nested branch
        // once in the probe and again when saving the arguments.
        if self.diagnostics.is_none()
            && self.classes.resolution_notes.is_none()
            && candidates.len() > 1
            && candidates.iter().all(|m| {
                !m.generic()
                    && m.flags & VARARGS == 0
                    && m.params.len() == args.len()
                    && m.params.iter().all(Type::numeric)
            })
            && args.iter().all(|arg| {
                matches!(arg, Expr::Conditional(_, yes, no, _)
                    if infer::standalone_conditional(self, yes, no))
            })
            && let Ok(Some((index, _, None))) =
                self.applicable_overload(receiver_type.ty(), candidates, args)
        {
            return Ok(Some(BranchParameters {
                params: candidates[index].params.clone(),
                casts: vec![],
                captured: vec![],
                uncaptured: vec![],
                forwarded_target: None,
                selected: Some(index),
                shared_component: None,
                expand: false,
            }));
        }
        let mut pool = Pool::default();
        let mut diagnostics = vec![];
        let mut probe = self.type_probe(&mut pool);
        if self.diagnostics.is_some() {
            probe.diagnostics = Some(&mut diagnostics);
        }
        if self.diagnostics.is_none()
            && (self.branch_call_errors.is_some() || self.pool.emitting && !self.probing_types)
        {
            probe.branch_call_errors = Some(Vec::new());
        }
        probe
            .call_parens
            .push(self.call_parens.last().copied().flatten().or(offset));
        let overloaded = candidates.len() > 1;
        let base = candidates.as_ptr();
        let call = probe.select(
            owner,
            receiver_type,
            candidates,
            args,
            target.map_or(CallContext::Infer, CallContext::Target),
            offset,
            check,
        );
        if let Some(errors) = probe.branch_call_errors.take()
            && !errors.is_empty()
        {
            for error in errors {
                self.record_branch_error(error);
            }
            return Ok(None);
        }
        let diagnosed = !diagnostics.is_empty();
        if let Some(errors) = &mut self.diagnostics {
            errors.extend(diagnostics);
        }
        let call = match call {
            Ok(Some(call)) => call,
            _ if diagnosed => return Ok(None),
            other => other?.ok_or("inapplicable invocation")?,
        };
        if self.pool.emitting
            && let Some(last) = last
            && !matches!(args.last(), Some(Expr::Conditional(..) | Expr::Switch(_)))
        {
            call.warn_inexact(self, last)?;
        }
        let index = (std::ptr::from_ref(call.method).addr() - base.addr())
            / std::mem::size_of::<calls::Candidate>();
        // Recovery may select a varargs overload even though no phase
        // accepted the original arguments. Check them before saving the arms.
        if overloaded && !self.probing_types && call.method.generic()
            && call.method.flags & VARARGS != 0 && !call.method.fixed_parameters
            && let Some(at) = offset
            && args.iter().any(|arg| matches!(arg, Expr::Conditional(..) | Expr::Switch(_)))
            && [infer::Phase::Loose, infer::Phase::Varargs].into_iter().all(|phase| {
                infer::applicable(self, call.method, receiver_type.ty(), args, phase) == Some(false)
            })
            && let Some((reason, plain)) = infer::varargs_branch_conflict(
                self, call.method, receiver_type.ty(), args,
            )
        {
            if self.diagnostics.is_none() {
                self.plain_call_error(at, plain, "compiler.err.cant.apply.symbols")?;
            } else {
                candidates[index].driver_inapplicable = Some(reason);
                self.report_inapplicable(owner, receiver_type, check.rejected(candidates), args, None, offset)?;
            }
            return Ok(None);
        }
        let mut params = call
            .method
            .parameters_for(args.len(), call.expand)?
            .ok_or("inconsistent invocation arity")?
            .into_owned();
        // A nested generic call is typed against the target its result is inferred for,
        // which keeps the captures of its result.
        let mut casts = vec![];
        if call.method.generic() && !call.method.fixed_parameters && call.unchecked.is_none() {
            for (index, arg) in args.iter().enumerate() {
                if matches!(arg, Expr::Call(..))
                    && call.method.inferred_parameter(index)
                    && let Some(prefix) = call.actual.get(..index)
                    && let Some(own) = infer::argument_target(
                        self,
                        call.method,
                        receiver_type.ty(),
                        prefix,
                        &args[index..],
                        target,
                    )
                {
                    // A forwarding call can carry a capture from a branch through
                    // several invocations. Keep the original capture when the
                    // inferred target only projects it back to its wildcard.
                    if params[index].contains_capture()
                        && let Some(input) = Self::forwarded_branch(arg)
                        && params[index].captures_from(input)
                        && infer::uncapture(&params[index], input) == own
                    {
                        // A target for the `lub` of the branches takes more than the capture,
                        // also from the other arguments of the same variable.
                        if !self.accepts_target(arg, &params[index]) {
                            let captured = params[index].clone();
                            params.iter_mut().filter(|t| **t == captured).for_each(|t| *t = own.clone());
                        }
                        continue;
                    }
                    // Without captures the call fits the parameter, which the branches also bound.
                    // A call that creates an array takes the component from its own type.
                    if own != params[index] && !own.contains_capture() && !matches!(own, Type::Array(..))
                        && self.accepts_target(arg, &params[index])
                    {
                        continue;
                    }
                    let instantiated = std::mem::replace(&mut params[index], own);
                    casts.push((index, instantiated));
                }
            }
        }
        let shared = infer::shared_array_target(self, receiver_type.ty(), call.method, args, target, overloaded);
        let shared_component = if let Some(shared) = shared {
            casts.retain(|(i, _)| !shared.positions.contains(i));
            for &index in &shared.positions {
                params[index] = shared.ty.clone();
            }
            shared.component.map(|kind| (shared.positions, kind))
        } else {
            None
        };
        if self.pool.emitting && !self.probing_types && call.method.generic()
            && matches!(args, [Expr::Conditional(..) | Expr::Switch(_)])
            && let Some(at) = self.call_parens.last().copied().flatten()
            && let Some(reason) = infer::branch_input_conflict(self, receiver_type.ty(), call.method, args, owner)
        {
            self.diagnose_branch_inputs(&args[0]);
            if self.diagnostics.is_none() {
                self.classes.plain_inferred_error(at, reason);
            } else {
                self.case_error(at, BodyError::Inference(reason, String::new()))?;
            }
            return Ok(None);
        }
        let uncaptured = (0..args.len())
            .filter(|&i| self.uncaptured_argument(call.method, i, &args[i]))
            .collect();
        let selected = Some(index);
        // A branch can yield Box<? super T> while the outer inference only
        // retains Box<?>. Check the argument against the wildcard before
        // naming the saved value by the capture of the enclosing invocation.
        // An invariant formal or a fixed target must still enforce equality.
        let lower_or_unbounded = |t: &Type| matches!(t.direct_arguments(),
            [bound] if bound.unbounded_wildcard() || matches!(bound, Type::Super(_)));
        let forwarded_target = if let ([arg @ Expr::Call(..)], [ty]) = (args, params.as_slice())
            && ty.contains_capture()
            && target.is_none_or(|t| matches!(t, Type::Object(n) if n == "java/lang/Object")
                || lower_or_unbounded(t))
            && let Some(input) = Self::forwarded_branch(arg)
            && ty.captures_from(input)
            && matches!(call.method.generic_formal(0), Some(Type::Variable(..)))
            && self.method_variable_result(arg)
            && let projected = infer::uncapture(ty, input)
            && lower_or_unbounded(&projected)
        {
            Some(Box::new(projected))
        } else {
            None
        };
        Ok(Some(BranchParameters {
            params,
            casts,
            captured: call.captured,
            uncaptured,
            forwarded_target,
            selected,
            shared_component,
            expand: call.expand,
        }))
    }

    fn forwarded_branch(mut arg: &Expr) -> Option<&Expr> {
        while let Expr::Call(_, _, args, None, _) = arg {
            let [next] = args.as_slice() else { return None };
            arg = next;
        }
        matches!(arg, Expr::Conditional(..) | Expr::Switch(_)).then_some(arg)
    }

    fn checked_argument(&mut self, arg: &Expr, ty: &Type, offset: Option<usize>) -> Result<Type> {
        // The arms of a conditional are typed before its result is captured.
        let uncaptured = matches!(arg, Expr::Conditional(..) | Expr::Switch(_))
            .then(|| infer::uncapture(ty, arg))
            .filter(|t| t != ty);
        self.coerced_argument = None;
        let actual = self.conditional_arm(
            arg,
            ConditionalContext::Argument(uncaptured.as_ref().unwrap_or(ty)),
        )?;
        if let Some(own) = self.coerced_argument.take() {
            return Ok(own);
        }
        if actual == Type::Void
            && let Some(pos) = offset
        {
            self.report_body_error(pos, BodyError::VoidNotAllowed)?;
            self.code.default_value(ty);
            return Ok(ty.clone());
        }
        let actual = if ty.captures_from(arg) {
            types::capture_conversion(self.classes, actual, arg)
        } else {
            actual
        };
        self.convert_value(&actual, ty, arg, offset)?;
        Ok(actual)
    }

    fn track_unchecked<T>(&mut self, check: impl FnOnce(&mut Self) -> T) -> (T, bool) {
        let outer = std::mem::take(&mut self.unchecked_argument);
        let checked = check(self);
        (
            checked,
            std::mem::replace(&mut self.unchecked_argument, outer),
        )
    }

    // Both overload selection and branch emission need the same callback
    // target when the generic fallback places no bound on its argument.
    fn record_free_callback(
        &mut self, receiver: Option<&Type>, methods: &[calls::Candidate<'_>], args: &[Expr],
    ) {
        if self.generic_overload
            && let Some(arg @ Expr::Call(_, _, _, None, Some(site))) = infer::free_result_argument(self, args)
            && infer::free_result_overload(self, receiver, methods, arg)
            && infer::free_callback_parent(self, arg)
        {
            self.free_callback_site = Some(site.arguments);
            self.generic_overload = false;
        }
    }

    /// Compiles the arguments into `storage`. Held arguments stay held.
    fn save_call_arguments(
        &mut self,
        args: &[Expr],
        parameters: &BranchParameters,
        storage: ArgumentStorage,
        candidates: &[calls::Candidate<'_>],
        receiver: Option<&Type>,
    ) -> Result<SavedCallArguments> {
        let start = self.captured_calls.len();
        self.captured_calls
            .extend(parameters.captured.iter().cloned());
        let previous = self.generic_overload;
        self.generic_overload = self.has_generic_overload(candidates);
        let fixed = self.fixed_generic_argument;
        // Preserve the context used by select_at while emitting a
        // branch against the selected generic parameter.
        if self.generic_overload && candidates.len() > 1
            && parameters.selected.is_some_and(|i| candidates[i].generic() && candidates[i].fixed_parameters)
        {
            self.fixed_generic_argument = true;
        }
        // Branch arguments are emitted before select sees their saved
        // values. Use the same callback target as the overload probe.
        let callback = self.factory_callback_site;
        let free = self.free_callback_site;
        if matches!(args, [Expr::Conditional(..) | Expr::Switch(_)]) {
            self.record_free_callback(receiver, candidates, args);
        }
        self.record_factory_callback(candidates, args);
        let result = self.spill_call_arguments(args, parameters, storage, candidates);
        self.free_callback_site = free;
        self.factory_callback_site = callback;
        self.fixed_generic_argument = fixed;
        self.generic_overload = previous;
        self.captured_calls.truncate(start);
        result
    }
    /// Compiles the arguments on the stack above `below`.
    fn hold_call_arguments(
        &mut self,
        args: &[Expr],
        parameters: &BranchParameters,
        below: &[Held],
        candidates: &[calls::Candidate<'_>],
        receiver: Option<&Type>,
    ) -> Result<SavedCallArguments> {
        let held = self.code.held_count();
        self.code.hold_below(below.to_vec())?;
        let saved = self.save_call_arguments(
            args, parameters, ArgumentStorage::Held, candidates, receiver,
        )?;
        self.code.release(self.code.held_count() - held);
        Ok(saved)
    }
    fn spill_call_arguments(
        &mut self,
        args: &[Expr],
        parameters: &BranchParameters,
        storage: ArgumentStorage,
        candidates: &[calls::Candidate<'_>],
    ) -> Result<SavedCallArguments> {
        let stacked = storage == ArgumentStorage::Buffers;
        if parameters.params.len() < args.len() {
            return Err("inconsistent invocation arity".into());
        }
        let mut saved = SavedCallArguments::default();
        let mut declared = Vec::with_capacity(args.len());
        let packed = match parameters.selected {
            Some(index) if storage == ArgumentStorage::Held && parameters.expand => {
                let method = &candidates[index];
                let fixed = method.params.len() - 1;
                let array = match self.allocated_varargs(method)? {
                    Some(array) => array,
                    None => method.params[fixed].clone(),
                };
                Some((fixed, array))
            }
            _ => None,
        };
        let allocate = |ctx: &mut Self, array: &Type, length: usize| -> Result<()> {
            ctx.code.integer(length as i32, ctx.pool);
            ctx.code.new_array(&array.descriptor(), ctx.pool)?;
            ctx.code.hold_value(array);
            Ok(())
        };
        for (index, (arg, ty)) in args.iter().zip(&parameters.params).enumerate() {
            let element = packed.as_ref().filter(|(fixed, _)| index >= *fixed);
            if let Some((fixed, array)) = element {
                if index == *fixed {
                    allocate(self, array, args.len() - fixed)?;
                }
                self.code.op(0x59, 1);
                self.code.integer((index - fixed) as i32, self.pool);
                self.code
                    .hold_below(vec![Held::value(array), Held::Value(Type::Int)])?;
            }
            let selected = match candidates {
                [method] => Some(method),
                _ => parameters.selected.and_then(|i| candidates.get(i)),
            };
            let first_error = self.diagnostic_count();
            let evaluate = |ctx: &mut Self| {
                let previous = ctx.array_target;
                // A saved argument already has its instantiated parameter.
                // Retain enclosing dependencies but scope fixed targets to
                // the immediate argument that supplies the array.
                ctx.array_target = if let Some((positions, target)) = &parameters.shared_component
                    && positions.contains(&index)
                {
                    *target
                } else {
                    match ArrayTarget::for_argument(ctx, index, ty, arg, candidates) {
                        target @ (ArrayTarget::Fixed | ArrayTarget::Assignment) => target,
                        _ if previous == ArrayTarget::Dependent => previous,
                        _ => ArrayTarget::Inferred,
                    }
                };
                let target = parameters.forwarded_target.as_deref().unwrap_or(ty);
                let inferred = std::mem::replace(
                    &mut ctx.inferred_argument,
                    selected.is_some_and(|m| m.inferred_parameter(index)),
                );
                let (actual, unchecked) = ctx.track_unchecked(|ctx| {
                    // The conversion to a primitive type needs the read's own type.
                    if target.reference() {
                        ctx.deferring_read(arg, |ctx| ctx.checked_argument(arg, target, None))
                    } else {
                        ctx.checked_argument(arg, target, None)
                    }
                });
                ctx.array_target = previous;
                ctx.inferred_argument = inferred;
                let actual = actual.and_then(|actual| {
                    let cast = parameters.casts.iter().find(|(i, _)| *i == index).map_or(ty, |(_, t)| t);
                    ctx.coerce_erased_read(arg, cast)?;
                    Ok(actual)
                });
                (actual, unchecked)
            };
            let ((actual, unchecked), code) = if stacked {
                let (result, code) = self.nested_code(evaluate);
                (result, Some(code))
            } else {
                (evaluate(self), None)
            };
            let actual = actual?;
            saved.unchecked |= unchecked
                || selected.is_some_and(|m| self.unchecked_branch(m, index, arg, ty));
            saved.errors.record(self, index, arg, &actual, first_error);
            // A target with the wildcards of the argument's own captures names the saved value by
            // those captures, as the enclosing inference saw them.
            // javac checks an argument by its cvarUpperBound.
            let captured = types::capture_conversion(self.classes, actual.capture_upper_bound(), arg);
            let own = if captured != *ty
                && infer::uncapture(&captured, arg) == *ty
                && !parameters.uncaptured.contains(&index)
            {
                captured
            } else if actual == Type::Null
                || types::unchecked_warning(self.classes, &actual, ty)?
                    // javac types an anonymous diamond by its inferred superclass.
                    && !arg.anonymous_allocation().is_some_and(|(name, _)| self.classes.get(name)
                        .is_ok_and(|c| c.anonymous.as_ref().is_some_and(|a| a.diamond)))
            {
                // The raw type makes the invocation unchecked.
                actual.clone()
            } else {
                ty.clone()
            };
            if self.diagnostics.is_some() {
                saved.types.push(actual);
            }
            if let Some(code) = code {
                saved.code.push(code);
            } else if element.is_some() {
                self.code.release(2);
                self.code.array_store(ty);
            } else {
                self.code.hold_value(ty);
            }
            declared.push(own);
        }
        if let Some((fixed, array)) = &packed
            && *fixed == args.len()
        {
            allocate(self, array, 0)?;
        }
        saved.packed = packed.is_some();
        // Names for operands on the stack, without slots.
        let max_locals = self.code.max_locals;
        for ty in &declared {
            let name = format!("{STACKED_ARGUMENT}{}>", self.locals.len());
            // Inference has checked the types it gives an argument.
            self.declare_validated(&name, ty)?;
            self.virtual_locals
                .insert(name.clone(), self.locals.len() - 1);
            saved.names.push(Expr::Name(name, None));
        }
        self.code.max_locals = max_locals;
        Ok(saved)
    }

    fn invocation_expr(&mut self, expr: &Expr, context: CallContext) -> Result<Type> {
        let operands = self.code.operands();
        let result = match self.invocation_key(expr, context) {
            Some(key) => self.typed_once(key, |ctx| ctx.invocation_value(expr, context)),
            None => self.invocation_value(expr, context),
        };
        self.recover_missing_class(result, expr, context, operands)
    }

    /// javac's `attribTree` reports a class that is missing at the innermost tree that needs it.
    fn recover_missing_class(
        &mut self,
        result: Result<Type>,
        expr: &Expr,
        context: CallContext,
        operands: (i32, usize),
    ) -> Result<Type> {
        match result {
            Err(error) if self.report_missing_class(&error, bad_class_site(expr)) => {
                self.code.reset_operands(operands);
                let ty = self.failed_call_value(context, &Type::Null, None, None);
                self.failed_value_site = value_site(expr);
                Ok(ty)
            }
            Err(error) => Err(crate::classpath::completion::locate(error, bad_class_site(expr))),
            result => result,
        }
    }

    /// javac's `Gen` completes the parameter classes of the called method.
    fn note_missing_parameters(&mut self, method: &Method, owner: &Class, site: Option<usize>) -> Result<()> {
        if !owner.binary_on_class_path || self.probing_types || !self.pool.emitting
            || !self.classes.missing_in_signature(method)?
        {
            return Ok(());
        }
        let Some(offset) = site else { return Ok(()) };
        for (_, ty) in &method.params {
            if let Some(name) = self.classes.missing_class_of(&ty.erased())? {
                let name = self.classes.missing_class_name(&name).to_owned();
                self.code.missing_parameter(name, offset);
                break;
            }
        }
        Ok(())
    }

    /// Whether `error` comes from a missing class, which is reported.
    fn report_missing_class(&mut self, error: &str, site: Option<usize>) -> bool {
        if self.probing_types || self.diagnostics.is_none() {
            return false;
        }
        let Some((name, at)) = crate::classpath::completion::unknown_class(error) else { return false };
        if self.classes.recover_missing && !self.classes.hidden_import(name) {
            return false;
        }
        let Some(offset) = at.or(site).or(self.attribution_site) else { return false };
        let name = self.classes.missing_class_name(name);
        self.attribution_error(offset, BodyError::BadClass(name.to_owned()));
        true
    }

    fn invocation_value(&mut self, expr: &Expr, context: CallContext) -> Result<Type> {
        match (expr, context) {
            (Expr::Call(receiver, name, args, types, offset), _) => self.target_call(
                receiver.as_deref(),
                name,
                args,
                types.as_deref(),
                *offset,
                context,
            ),
            (Expr::Switch(switch), CallContext::Infer) => {
                self.switch_value(switch, YieldContext::PendingArgument)
            }
            (Expr::Conditional(c, y, n, offsets), CallContext::Infer) => {
                self.conditional_value(c, y, n, Some(offsets), ConditionalContext::PendingArgument)
            }
            (Expr::Switch(switch), CallContext::Evidence) => {
                self.switch_value(switch, YieldContext::Evidence)
            }
            (Expr::Conditional(c, y, n, offsets), CallContext::Evidence)
                if !infer::standalone_conditional(self, y, n) =>
            {
                self.conditional_value(c, y, n, Some(offsets), ConditionalContext::Evidence)
            }
            _ => self.expr(expr),
        }
    }

    // Record calls inside out, once both receiver and argument errors
    // are known. The body loop merges these with missing-type diagnostics.
    fn failed_receiver_order(&self, expr: &Expr, site: Option<CallSite>, args: &[Expr]) {
        if self.probing_types || (self.diagnostics.is_none() && !self.pool.emitting) || args.is_empty() {
            return;
        }
        let Some(site) = site else { return };
        let start = first_value_site(expr).unwrap_or(site.selector);
        let mut arguments = Vec::with_capacity(args.len());
        for (i, arg) in args.iter().enumerate() {
            let Some(p) = self.argument_position(i) else { return };
            let deferred = !standalone_argument(arg) || self.grouped_argument(i)
                || matches!(arg, Expr::Erroneous(_, _, true) | Expr::ArrayConstructor(..));
            let position = if i == 0 {
                site.arguments
            } else {
                first_value_site(arg).map_or(p, |s| s.min(p))
            };
            arguments.push((position, deferred));
        }
        self.classes.failed_receivers.borrow_mut().push(FailedReceiver {
            start, end: site.end, arguments,
        });
    }

    fn unresolved_call_receiver(&mut self, error: BodyDiagnostic, args: &[Expr]) -> Result<()> {
        if self.diagnostics.is_none() && self.pool.emitting && !self.probing_types
            && matches!(error.kind, BodyError::MissingQualifier(_))
        {
            self.attribution_error(error.offset, error.kind);
            self.diagnose_argument_expressions(args, false);
            return Ok(());
        }
        if args.is_empty() || self.diagnostics.is_none() {
            return self.case_error(error.offset, error.kind);
        }
        let mut eager = vec![];
        let mut deferred = vec![];
        for arg in args {
            let delay = match arg {
                Expr::Call(..) => !self.standalone_call(arg)?,
                Expr::Conditional(_, yes, no, _) => !infer::standalone_conditional(self, yes, no),
                Expr::Lambda(_)
                | Expr::MethodReference(..)
                | Expr::ArrayConstructor(..)
                | Expr::Switch(_) => true,
                _ => false,
            };
            let errors = if delay { &mut deferred } else { &mut eager };
            let mut pool = Pool::default();
            let mut probe = self.type_probe(&mut pool);
            probe.probing_types = false;
            probe.diagnostics = Some(errors);
            probe.argument_warnings = self.pool.emitting && !self.probing_types;
            if !probe.report_reference_argument_errors(arg) {
                let _ = probe.check_erroneous_initializer(arg);
            }
        }
        let errors = self.diagnostics.as_deref_mut().unwrap();
        errors.append(&mut eager);
        errors.push(error);
        errors.append(&mut deferred);
        Ok(())
    }

    fn failed_call_value(
        &mut self,
        context: CallContext,
        fallback: &Type,
        site: Option<CallSite>,
        has_instance: Option<bool>,
    ) -> Type {
        self.failed_value_site = site.map(|s| s.arguments);
        if has_instance == Some(true) {
            self.code.op(0x57, -1);
        }
        let result = match context {
            CallContext::Target(ty)
            | CallContext::ReferenceResult(ty)
            | CallContext::Cast(ty, _) => ty.clone(),
            CallContext::Discard => Type::Void,
            _ => fallback.clone(),
        };
        if result != Type::Void {
            self.code.default_value(&result);
        }
        result
    }
    fn source_call(&self, site: Option<usize>, call: &calls::SelectedCall<'_, '_>, result: &Type) {
        if let Some(calls) = &self.classes.this_escape
            && self.pool.emitting
            && !self.probing_types
            && let Some(site) = site
        {
            calls
                .borrow_mut()
                .record(self.class, site, false, call.method.owner, call.method);
        }
        if let Some(output) = &self.classes.source_output
            && self.pool.emitting
            && !self.probing_types
            && let Some(site) = site
            && !call.expand
            && call.unchecked.is_none()
        {
            let method = call.method;
            output
                .calls
                .borrow_mut()
                .entry(self.class.name.clone())
                .or_default()
                .insert(
                    site,
                    crate::output::source::Invocation {
                        owner: method.qualifier.name.clone(),
                        params: method.params.iter().map(Type::erased).collect(),
                        result: result.clone(),
                        erased: method.ret.erased(),
                        static_member: method.flags & STATIC != 0,
                    },
                );
        }
    }

    fn resolved_call(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        args: &[Expr],
        types: Option<&InvocationTypes>,
        site: Option<CallSite>,
        context: CallContext,
    ) -> Result<Type> {
        if let (
            Some(Expr::TemplateProcessor {
                receiver: processor,
                bare_name: true,
            }),
            [Expr::TemplateLiteral(fragments, values)],
        ) = (receiver, args)
            && self.is_implicit_str(processor)?
        {
            return self.str_template(fragments, values, site.map_or(0, |s| s.arguments));
        }
        let positions = site.and_then(|s| {
            let source = self.class.source.as_ref()?;
            source.call_argument_sites(s.arguments).map(|p| &**p)
        });
        let _position = (self.pool.emitting && receiver.is_some() && self.classes.target_level < 11)
            .then(|| {
                let at = LowerStep::Position(self.classes.access_sequence.get());
                protected::call_position(self.classes, at)
            });
        let frames = self.access_frames.len();
        let leak = self.super_leak;
        let result = self.with_argument_positions((positions, site.map(|s| s.arguments)), |this| {
            this.attribution_at(site.map(|s| s.arguments), |ctx| {
                ctx.resolve_target_call(receiver, name, args, types, site, context)
            })
        });
        self.super_leak = leak;
        while self.access_frames.len() > frames {
            self.number_receiver_accesses();
        }
        result.and_then(|ty| self.missing_value(ty, site.map(|s| s.arguments)))
    }
    /// Makes argument positions available for diagnostics during call resolution.
    fn with_argument_positions<T>(
        &mut self,
        (positions, paren): (Option<&[usize]>, Option<usize>),
        resolve: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let start = self.argument_positions.len();
        self.argument_frames.push(start);
        self.argument_positions
            .extend_from_slice(positions.unwrap_or_default());
        self.call_parens.push(paren);
        let result = resolve(self);
        self.argument_positions.truncate(start);
        self.argument_frames.pop();
        self.call_parens.pop();
        result
    }
    /// The invocation is the outermost call of an expression or its receiver.
    fn top_level_call(&self) -> bool {
        self.argument_frames.len() == self.receiver_depth + 1
    }

    /// Argument positions for the call currently being resolved.
    fn call_positions(&self) -> &[usize] {
        let start = self.argument_frames.last().copied();
        &self.argument_positions[start.unwrap_or(self.argument_positions.len())..]
    }
    fn argument_position(&self, index: usize) -> Option<usize> {
        self.call_positions().get(index).copied()
    }
    // The receiver compiles in this small frame, so that a long chain of calls fits on the stack.
    fn resolve_target_call(
        &mut self,
        receiver: Option<&Expr>,
        name: &str,
        args: &[Expr],
        types: Option<&InvocationTypes>,
        site: Option<CallSite>,
        context: CallContext,
    ) -> Result<Type> {
        let access_frames = self.access_frames.len();
        let own_result = std::mem::take(&mut self.own_result);
        if types.is_none()
            && let Some(Expr::Field(base, field, _)) = receiver
            && matches!(base.as_ref(), Expr::Name(n, _) if n == "System" && !self.bound_name(n)?)
            && field == "out"
            && name == "println"
            && self.classes.find("java/lang/System")?.is_none()
            && self.type_name("System")? == "java/lang/System"
        {
            return self.bootstrap_println(args);
        }
        // javac's Gen.visitApply sets the offset before generating the receiver
        // and arguments. A synthetic checkcast may update it after the call.
        let annotations = if let Some(types) = types.filter(|t| !t.annotations.is_empty()) {
            let start = self.code.annotation_counts();
            self.instruction_annotations(&types.annotations)?;
            let end = self.code.annotation_counts();
            Some(Box::new(std::array::from_fn(|i| start[i]..end[i])))
        } else {
            None
        };
        let qualifier = match receiver {
            None | Some(Expr::Super(..)) => None,
            Some(expr) => {
                // javac attributes the arguments first: a `T.super.f` among them reaches the
                // receiver.
                let outer = self.super_leak;
                self.super_leak = outer || args.iter().any(|arg| self.selects_default_super(arg));
                let outer_depth = self.receiver_depth;
                self.receiver_depth = self.argument_frames.len();
                let qualifier = self.outermost(|s| s.receiver_qualifier(expr, site.map(|s| s.selector)));
                self.receiver_depth = outer_depth;
                self.super_leak = outer;
                if qualifier.is_err() && matches!(expr, Expr::Call(..)) && self.classes.discovering() {
                    self.discover_arguments(args);
                }
                Some(qualifier?)
            }
        };
        self.received_call(
            (receiver, qualifier),
            name,
            args,
            types,
            site,
            context,
            (access_frames, own_result),
            annotations,
        )
    }
    // A missing source in the receiver already forces a restart. Resolve simple
    // field arguments as the chain unwinds so each link need not start a new round.
    // Use ordinary name lookup to respect local variables shadowing source types.
    #[inline(never)]
    fn discover_arguments(&self, args: &[Expr]) {
        for arg in args {
            if matches!(arg, Expr::Field(base, _, _) if matches!(base.as_ref(), Expr::Name(..))) {
                let _ = self.evidence(arg);
            }
        }
    }
    #[inline(never)]
    fn bootstrap_println(&mut self, args: &[Expr]) -> Result<Type> {
        let [arg] = args else {
            return Err("println expects one argument".into());
        };
        let out = self
            .pool
            .field("java/lang/System", "out", "Ljava/io/PrintStream;");
        self.code.indexed(0xb2, out, 1);
        let ty = if arg.branches_on_stack() {
            self.code.hold_below(vec![Held::Value(Type::Object(
                "java/io/PrintStream".into(),
            ))])?;
            let result = self.expr(arg);
            self.code.release(1);
            result?
        } else {
            self.expr(arg)?
        };
        let descriptor = match &ty {
            Type::Char => "(C)V",
            Type::Byte | Type::Short | Type::Int => "(I)V",
            Type::Float => "(F)V",
            Type::Double => "(D)V",
            Type::Long => "(J)V",
            Type::Boolean => "(Z)V",
            Type::Object(s) if s == "java/lang/String" => "(Ljava/lang/String;)V",
            _ => return Err("unsupported println argument type".into()),
        };
        let println = self
            .pool
            .method("java/io/PrintStream", "println", descriptor);
        self.code.indexed(0xb6, println, -1 - ty.width());
        Ok(Type::Void)
    }
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn received_call(
        &mut self,
        (receiver, qualifier): (Option<&Expr>, Option<Qualifier<'a, Type>>),
        name: &str,
        args: &[Expr],
        types: Option<&InvocationTypes>,
        site: Option<CallSite>,
        context: CallContext,
        (access_frames, own_result): (usize, bool),
        annotations: Option<erasure::InvocationAnnotations>,
    ) -> Result<Type> {
        crate::check_stack();
        let class_path_receiver = self.class_path_value.as_ref()
            .filter(|v| receiver.and_then(value_site) == Some(v.site))
            .cloned();
        let super_target = match receiver {
            Some(Expr::Super(qualifier, offset)) => {
                Some(self.super_receiver(qualifier.as_deref(), *offset, args)?)
            }
            _ => None,
        };
        if super_target.is_some_and(|target| target.state == super_access::SuperState::Unresolved) {
            return Ok(self.failed_call_value(context, &Type::Null, site, None));
        }
        let diagnose_lookup = self.diagnostics.is_some()
            || types.is_some() && self.pool.emitting && !self.probing_types;
        let super_call = super_target.is_some();
        let mut inaccessible_array = false;
        let mut receiver_type = None;
        let mut imported = None;
        let (owner, has_instance) = match receiver {
            Some(_) if let Some(target) = super_target => {
                receiver_type = Some(self.load_super_receiver(target)?);
                (target.owner, Some(true))
            }
            None => {
                if let Some(scope) = self.lexical_method_owner(name)? {
                    receiver_type = Some(self.lexical_instance_type(scope)?);
                    (scope, None)
                } else {
                    let mut methods = self.imported_methods(name, Some(args.len()))?;
                    if methods.is_empty() && diagnose_lookup {
                        methods = self.imported_methods(name, None)?;
                    }
                    let owner = methods.first().map_or(self.class, |m| m.qualifier);
                    imported = Some(methods);
                    (owner, Some(false))
                }
            }
            Some(expr) => match qualifier.ok_or("receiver without a qualifier")? {
                Qualifier::Class(owner) => {
                    receiver_type = expr.qualifier_variable().cloned();
                    (owner, Some(false))
                }
                Qualifier::Missing(offset, kind) => {
                    self.unresolved_call_receiver(BodyDiagnostic { offset, kind }, args)?;
                    self.failed_receiver_order(expr, site, args);
                    return Ok(self.failed_call_value(context, &Type::Null, site, None));
                }
                Qualifier::Value(ty) => {
                    if let Some(site) = site
                        && self.none_receiver(expr)
                    {
                        self.unresolved_call_receiver(
                            BodyDiagnostic {
                                offset: site.selector,
                                kind: none_dereference(),
                            },
                            args,
                        )?;
                        self.failed_receiver_order(expr, Some(site), args);
                        self.code.op(0x57, -1);
                        return Ok(self.failed_call_value(context, &Type::Null, Some(site), None));
                    }
                    if self.discard_missing_receiver(expr, &ty)? {
                        self.diagnose_argument_expressions(args, false);
                        self.failed_receiver_order(expr, site, args);
                        return Ok(self.failed_call_value(context, &Type::Null, site, None));
                    }
                    if (ty == Type::Null || !ty.reference())
                        && let Some(site) = site
                    {
                        self.unresolved_call_receiver(
                            BodyDiagnostic {
                                offset: site.selector,
                                kind: BodyError::Dereference(ty.clone()),
                            },
                            args,
                        )?;
                        self.failed_receiver_order(expr, Some(site), args);
                        if ty.width() > 0 {
                            self.code
                                .op(if ty.width() == 2 { 0x58 } else { 0x57 }, -ty.width());
                        }
                        return Ok(self.failed_call_value(context, &Type::Null, Some(site), None));
                    }
                    let ty = types::capture_receiver(self.classes, ty, expr);
                    let owner = if matches!(ty.member_lookup_bound(), Type::Array(..)) {
                        inaccessible_array = self.inaccessible_receiver_class(&ty)?.is_some();
                        if name == "clone" && args.is_empty() {
                            if inaccessible_array && let Some(site) = site {
                                self.case_error(site.selector, BodyError::Invocation(
                                    "compiler.err.not.def.access.class.intf.cant.access: clone(), Array".into()
                                ))?;
                                return Ok(self.failed_call_value(
                                    context,
                                    &Type::Null,
                                    Some(site),
                                    Some(true),
                                ));
                            }
                            if let Some(types) = types {
                                self.check_type_arguments(types)?;
                            }
                            // TransTypes casts the erased `Object` result to the array type
                            // only where the target needs it.
                            self.source_line(site.map(|s| s.arguments));
                            let result = self.code.clone_array(ty, self.pool);
                            if matches!(context, CallContext::Discard) {
                                return Ok(Type::Object("java/lang/Object".into()));
                            }
                            if matches!(result, Type::Array(..)) {
                                let object = Type::Object("java/lang/Object".into());
                                self.read_cast(
                                    &result,
                                    &object,
                                    site.map(|s| s.arguments),
                                    annotations,
                                )?;
                            }
                            return Ok(result);
                        }
                        self.classes.get("java/lang/Object")?
                    } else {
                        self.object(ty.clone())?
                    };
                    receiver_type = Some(ty);
                    (owner, Some(true))
                }
            },
        };
        let inaccessible = inaccessible_array
            || receiver.is_some() && !super_call && !self.type_accessible(owner)?;
        // javac gave a variable declared here with an inaccessible type its error type.
        if inaccessible
            && !inaccessible_array
            && let Some(Expr::Name(name, _)) = receiver
            && match self.local_index(name) {
                Some(index) => self.locals[index].1.is_error(),
                None => self
                    .class
                    .fields
                    .iter()
                    .any(|f| f.name == *name && f.offset.is_some()),
            }
        {
            self.diagnose_argument_expressions(args, false);
            return Ok(self.failed_call_value(context, &Type::Null, site, has_instance));
        }
        if inaccessible && has_instance != Some(true) {
            return Err(format!("inaccessible receiver type '{}'", owner.name));
        }
        let mut candidates = match imported {
            Some(methods) => methods,
            None if let Some(target) = super_target => {
                let mut methods =
                    self.lookup_super_methods(target, receiver_type.as_ref(), name, args.len())?;
                if methods.is_empty() && diagnose_lookup {
                    methods = self.lookup_class_methods_from(
                        Some(target.host),
                        owner,
                        receiver_type.as_ref(),
                        name,
                        None,
                    )?;
                }

                methods
            }
            None => {
                let methods = match self.call_candidates(
                    owner,
                    receiver_type.as_ref(),
                    name,
                    Some(args.len()),
                    calls::MethodAccess::Invocation,
                ) {
                    Ok(methods) => methods,
                    Err(crate::classpath::HierarchyError::Missing(missing, interface))
                        if let Some(site) = site
                            && self.pool.emitting
                            && !self.probing_types =>
                    {
                        self.classes.recover_supertype(&missing, interface);
                        self.attribution_error(site.selector, BodyError::BadClass(missing));
                        return Ok(self.failed_call_value(
                            context,
                            &Type::Null,
                            Some(site),
                            has_instance,
                        ));
                    }
                    Err(error) => return Err(error.into()),
                };
                if methods.is_empty() && diagnose_lookup {
                    self.lookup_candidates(owner, receiver_type.as_ref(), name, None)?
                } else {
                    methods
                }
            }
        };
        if inaccessible && candidates.is_empty() {
            // Private methods are ineligible, but javac reports the type before the method.
            let mut declared = owner.methods.iter().filter(|m| m.name == name);
            if let (Some(site), Some(method), None) = (site, declared.next(), declared.next())
                && method.params.len() == args.len()
            {
                self.inaccessible_method(method, owner, name, site)?;
                return Ok(self.failed_call_value(context, &Type::Null, Some(site), has_instance));
            }
        }
        let missing_access = candidates.is_empty()
            && (self.diagnostics.is_some()
                || site.is_some() && self.pool.emitting && !self.probing_types);
        if missing_access {
            candidates = self.inaccessible_call_candidates(owner, receiver_type.as_ref(), name)?;
        }
        if candidates.is_empty() {
            if let Some(site) = site
                && let Some(bad) = self.classes.bad_member_owner(owner)?
            {
                self.case_error(site.selector, BodyError::BadClass(bad))?;
                return Ok(self.failed_call_value(context, &Type::Null, Some(site), has_instance));
            }
            if let Some(site) = site
                && (self.diagnostics.is_some() || self.pool.emitting && !self.probing_types)
                && self.missing_call(
                    (owner, receiver_type.as_ref()),
                    receiver,
                    name,
                    args,
                    types,
                    site,
                )?
            {
                return Ok(self.failed_call_value(context, &Type::Null, Some(site), has_instance));
            }
            return Err(format!(
                "no method '{}.{name}' with {} supported parameters",
                owner.name,
                args.len()
            ));
        }
        if !missing_access
            && receiver.is_some()
            && matches!(
                owner.name.as_str(),
                "java/lang/invoke/MethodHandle" | "java/lang/invoke/VarHandle"
            )
            && let [method] = candidates.as_slice()
            && method.flags & (NATIVE | VARARGS) == NATIVE | VARARGS
            && (has_instance == Some(true) || method.flags & STATIC != 0)
        {
            if method.flags & STATIC != 0 && has_instance == Some(true) {
                self.warn_static_by_expression(method.owner, "method", site.map(|s| s.selector));
                self.code.op(0x57, -1);
            }
            if let Some(types) = types {
                self.check_type_arguments(types)?;
            }
            return self.polymorphic_call(method, args, site, context);
        }
        let selection_receiver = match receiver {
            None | Some(Expr::This(_) | Expr::Super(..) | Expr::EnclosingThis(..)) => {
                calls::ReceiverType::Lexical(receiver_type.as_ref())
            }
            _ => calls::ReceiverType::Explicit(receiver_type.as_ref()),
        };
        if missing_access
            && candidates.len() > 1
            && self.report_inapplicable(
                owner,
                selection_receiver,
                calls::RejectedCandidates::Inaccessible(&candidates),
                args,
                None,
                site.map(|s| s.selector),
            )?
        {
            return Ok(self.failed_call_value(context, &Type::Null, site, has_instance));
        }
        self.retain_solved_overload(&mut candidates, site);
        self.prune_overloads(&mut candidates, args);
        if let Some(types) = types {
            self.check_type_arguments(types)?;
            let rejected = candidates
                .extract_if(.., |m| {
                    !m.fixed_parameters
                        && generics::explicit_arguments(
                            self.classes,
                            receiver_type.as_ref(),
                            m,
                            &types.args,
                        )
                        .is_err()
                })
                .last();
            if let Some(rejected) = rejected.filter(|_| candidates.is_empty()) {
                if self.report_inapplicable(
                    owner,
                    selection_receiver,
                    calls::RejectedCandidates::Explicit(
                        std::slice::from_ref(&rejected),
                        &types.args,
                    ),
                    args,
                    None,
                    site.map(|s| s.selector),
                )? {
                    return Ok(self.failed_call_value(context, &Type::Null, site, has_instance));
                }
                return Err(format!(
                    "no overload of {name} accepts the given type arguments"
                ));
            }
        } else {
            if let CallContext::Target(target) = context {
                let branches = args
                    .iter()
                    .any(|arg| matches!(arg, Expr::Conditional(..) | Expr::Switch(_)));
                for candidate in candidates.iter_mut().filter(|m| !m.fixed_parameters) {
                    candidate.inference_target = Some(target.clone());
                    candidate.branch_arguments = branches;
                }
            }
        }
        let scope = self.locals.len();
        let mut saved = SavedCallArguments::default();
        let mut branch_selected = None;
        let mut stacked_receiver = None;
        let mut preloaded_this = false;
        let mut settled_receiver = false;
        let input_args = args;
        let args = if !matches!(context, CallContext::Evidence) && args.iter().any(Expr::branches) {
            let Some(parameter_types) = self.branch_parameters(
                owner,
                selection_receiver,
                &mut candidates,
                args,
                (site.map(|s| s.selector), site.map(|s| s.last.into())),
                types.map(|t| t.args.as_slice()),
                match context {
                    CallContext::Target(target) => Some(target),
                    _ => None,
                },
            )?
            else {
                return Ok(self.failed_call_value(
                    context,
                    &candidates[0].result,
                    site,
                    has_instance,
                ));
            };
            let storage = if args.iter().any(Expr::contains_switch) {
                ArgumentStorage::Held
            } else {
                ArgumentStorage::Buffers
            };
            let held = self.code.held_count();
            let candidate = &candidates[parameter_types.selected.unwrap_or(0)];
            if has_instance == Some(true) {
                let mut ty = super_target
                    .map(|target| Type::Object(target.host.name.clone().into()))
                    .or_else(|| receiver_type.clone())
                    .unwrap_or_else(|| Type::Object(self.class.name.clone().into()));
                if storage == ArgumentStorage::Buffers {
                    stacked_receiver = Some(ty);
                } else if candidate.flags & STATIC != 0 {
                    self.drop_static_receiver(super_target);
                    settled_receiver = true;
                } else {
                    if let Some(receiver_type) = &receiver_type
                        && let Some(cast) =
                            self.cast_call_receiver(receiver_type, candidate.qualifier, receiver, site)?
                    {
                        ty = cast;
                    }
                    self.code.hold_value(&ty);
                    settled_receiver = true;
                }
            } else {
                // javac loads the implicit receiver before the arguments.
                if storage == ArgumentStorage::Held
                    && has_instance.is_none()
                    && candidate.flags & STATIC == 0
                {
                    let qualifier = candidate.qualifier;
                    if self.try_load_lexical_this(qualifier, site.map(|s| s.selector))? {
                        self.code
                            .hold_value(&Type::Object(qualifier.name.clone().into()));
                        preloaded_this = true;
                    }
                }
            }
            saved = self.save_call_arguments(
                args, &parameter_types, storage, &candidates, selection_receiver.ty(),
            )?;
            self.code.release(self.code.held_count() - held);
            branch_selected = parameter_types.selected;
            saved.names.as_slice()
        } else {
            args
        };
        // The overload chosen for the branch arguments is the one their values were typed for.
        let selectable = match branch_selected {
            Some(index) => &mut candidates[index..=index],
            None => &mut candidates[..],
        };
        let reported = self.diagnostic_count();
        let Some(call) = self.select(
            owner,
            selection_receiver,
            selectable,
            args,
            context,
            site.map(|s| s.selector),
            calls::ArgumentCheck::Invocation {
                originals: Some(input_args),
                unchecked: saved.unchecked,
                explicit: types.map(|t| t.args.as_slice()),
            },
        )?
        else {
            self.truncate_locals(scope);
            return Ok(self.failed_call_value(context, &candidates[0].result, site, has_instance));
        };
        if !call.method.fixed_parameters
            && call.method.generic()
            // An argument already reported its own error.
            && self.diagnostic_count() == reported
            && input_args
                .iter()
                .any(|arg| matches!(arg, Expr::Call(_, _, _, None, _)))
            && let Some(site) = site
            && let Some(reason) = infer::nested_capture_error(
                self,
                call.method,
                receiver_type.as_ref(),
                input_args,
                match context {
                    CallContext::Target(ty) => Some(ty),
                    _ => None,
                },
            )
        {
            self.case_error(site.arguments, BodyError::Inference(reason, String::new()))?;
            self.truncate_locals(scope);
            return Ok(self.failed_call_value(
                context,
                &call.method.result,
                Some(site),
                has_instance,
            ));
        }
        let private_on_bound = call.method.flags & PRIVATE != 0
            && matches!(receiver_type, Some(Type::Variable(..) | Type::Capture(_)));
        if (missing_access || private_on_bound)
            && let Some(site) = site
        {
            let mut kind = self.method_access_diagnostic(&call.method);
            // javac's isAccessible(env, site) fails for a captured site. A qualifying field
            // is not captured.
            if let (
                Some(Type::Capture(_)),
                Some(Expr::Call(..)),
                BodyError::InaccessibleMember(name, owner, _),
            ) = (&receiver_type, receiver, &kind)
            {
                kind = BodyError::InaccessibleEnclosingType(name.clone(), owner.clone());
            }
            self.recover_access_error(site.selector, kind)?;
        }
        if inaccessible {
            // javac's `AccessError` when the method matches but the receiver type is inaccessible
            // here.
            let overloads =
                self.lookup_class_methods_from(None, owner, receiver_type.as_ref(), name, None)?;
            let Some(site) = site else {
                return Err(format!("inaccessible receiver type '{}'", owner.name));
            };
            let method = &call.method;
            if overloads.len() > 1 {
                let rejected = calls::RejectedCandidates::InaccessibleReceiver(
                    &overloads,
                    types.map(|t| t.args.as_slice()),
                );
                if !self.report_inapplicable(
                    owner,
                    selection_receiver,
                    rejected,
                    input_args,
                    None,
                    Some(site.selector),
                )? {
                    return Err(format!("inaccessible receiver type '{}'", owner.name));
                }
            } else {
                self.inaccessible_method(method, method.owner, name, site)?;
            }
            self.truncate_locals(scope);
            let result = method.result.clone();
            return Ok(self.failed_call_value(context, &result, Some(site), has_instance));
        }
        let invalid_arguments = call.errors.invalid_value() || saved.errors.invalid_value();
        if call.check_varargs_access(self, site.map(|s| s.arguments), None, &saved.types)?
            && (!invalid_arguments || call.recovered_names())
            && self.pool.emitting
            && let Some(site) = site
        {
            let positions = self.call_positions();
            call.report_warnings(self, site.arguments, site.end, args, positions, own_result);
            call.warn_identity(self, types, positions);
            call.warn_unsafe_varargs(self, args, positions);
        }
        let method = call.method;
        if method.owner.source.is_none()
            && let Some(site) = site
        {
            if let Some(name) = self.classes.bad_member_owner(owner)? {
                self.case_error(site.selector, BodyError::BadClass(name))?;
            } else if let Some(name) = method.bad_signature(self.classes)? {
                self.case_error(site.arguments, BodyError::BadClass(name))?;
            }
        }
        if self.classes.lint_try
            && self.pool.emitting
            && method.name == "close"
            && method.params.is_empty()
            && let Some(site) = site
            && let Some(Expr::Name(name, _) | Expr::ScopedName(name, ..)) = receiver
            && self.is_resource_variable(name)?
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset: site.selector,
                    kind: crate::lint::WarningKind::ExplicitClose,
                });
        }
        if has_instance == Some(true) && method.flags & STATIC != 0 {
            self.warn_static_by_expression(method.owner, "method", site.map(|s| s.selector));
        }
        if self.pool.emitting {
            if let Some(scope) = self.serial_access {
                scope.method(
                    self.classes,
                    method.owner,
                    method,
                    site.map(|s| s.selector),
                    self.diagnostics.is_some(),
                );
            }
            // javac's `visitApply` attributes the arguments before the qualifier.
            if let Some(site) = site
                && let Some(first) = receiver.and_then(Expr::leftmost_name)
            {
                for warning in self.classes.warnings.borrow_mut().iter_mut() {
                    let order = match &mut warning.kind {
                        crate::lint::WarningKind::Deprecated(usage) => &mut usage.order,
                        crate::lint::WarningKind::Proprietary(usage) => &mut usage.order,
                        _ => continue,
                    };
                    if order.is_none() && (first..site.selector).contains(&warning.offset) {
                        *order = Some((site.end, 0, warning.offset));
                    }
                }
            }
        }
        if self.pool.emitting || self.argument_warnings {
            crate::lint::api::method(
                self.classes,
                self.class,
                method.owner,
                method,
                site.map(|s| s.selector),
                site.map(|s| s.end),
            );
        }
        let owner = method.qualifier;
        let result = if method.name == "getClass"
            && method.owner.name == "java/lang/Object"
            && let Some(actual) = &receiver_type
        {
            actual.runtime_class_type()
        } else if let Some((result, _)) = &call.unchecked {
            result.clone()
        } else {
            method.result.clone().read_type()
        };
        // A method like <T> T id(T x) does not introduce the actual
        // argument's type into the unnamed module. Check its declaration,
        // and follow concrete receiver arguments through generic accessors.
        let projected = class_path_receiver.and_then(|v| {
            let receiver = receiver_type.as_ref()?;
            let offset = site?.arguments;
            let projected = v.project(receiver, &result, offset)?;
            // Receiver and inferred method arguments can have the same
            // binary name while only one belongs to the class path.
            if (method.generic() || v.positions.is_some())
                && let Some(class) = self.classes.find(receiver.declared_name()?).ok()?
            {
                let declared = class.declaration_type();
                if let Some(signature) = types::shared_signature(
                    self.classes, method.owner, method.method, &declared,
                ) {
                    return v.project(&declared, &signature.result, offset);
                }
            }
            Some(projected)
        });
        // A class file can give the type arguments of a platform supertype.
        let inherited = !method.owner.binary_on_class_path
            && matches!(&receiver_type, Some(Type::Object(name))
                if self.classes.find(name)?.is_some_and(|c| c.binary_on_class_path));
        if (projected.is_some() || inherited || method.owner.binary_on_class_path)
            && let Some(site) = site
            && let Some(missing) = self.classes.missing_binary_result(
                if projected.is_some() || inherited { &result } else { &method.ret }
            )?
        {
            self.case_error(site.arguments, BodyError::BadClass(missing))?;
            self.truncate_locals(scope);
            return Ok(self.failed_call_value(context, &Type::Null, Some(site), has_instance));
        }
        if !result.direct_arguments().is_empty() {
            if method.owner.binary_on_class_path
                && method.binary_signature.as_deref()
                    .and_then(|sig| sig.split_once(')'))
                    .is_some_and(|(_, ret)| !crate::signature::names_variable(ret))
            {
                self.class_path_value = site.map(|s| ClassPathValue::all(s.arguments));
            } else if projected.is_some() {
                self.class_path_value = projected;
            }
        }
        self.source_call(site.map(|s| s.selector), &call, &result);
        let is_static = method.flags & STATIC != 0;
        let argument_errors = if saved.names.is_empty() {
            &call.errors
        } else {
            &saved.errors
        };
        match (has_instance, is_static) {
            (Some(false) | None, false) => {
                if !preloaded_this
                    && (has_instance == Some(false)
                        || !self.try_load_lexical_this(owner, site.map(|s| s.selector))?)
                {
                    if has_instance.is_some() || !argument_errors.erroneous {
                        let early = has_instance.is_none() && self.uninitialized_receiver(owner)?;
                        let symbol =
                            || crate::diagnostics::method_symbol(self.classes, method, name);
                        let error = match (
                            early,
                            self.classes.compiler_level,
                            self.class.name == owner.name,
                        ) {
                            (false, _, _) => BodyError::NonStaticMethod(symbol()),
                            (true, ..=21, _) => BodyError::BeforeConstructor("this".into()),
                            (true, _, true) => BodyError::BeforeConstructor(symbol()),
                            (true, _, false) => {
                                BodyError::NoEnclosingInstance(method.owner.name.clone())
                            }
                        };
                        let site = site.ok_or_else(|| error.plain_message(self.classes))?;
                        if matches!(error, BodyError::NoEnclosingInstance(_)) {
                            if self.pool.emitting && !self.probing_types {
                                let mut errors = self.classes.lower_errors.borrow_mut();
                                if !errors.iter().any(|e| e.offset == site.selector) {
                                    errors.push(BodyDiagnostic {
                                        offset: site.selector,
                                        kind: error,
                                    });
                                }
                            }
                        } else {
                            argument_errors.report_receiver(self, site.selector, error)?;
                        }
                    }
                    self.code.op(0x01, 1);
                }
            }
            (Some(true), true) => {
                if owner.flags & INTERFACE != 0 {
                    let selected = receiver_type
                        .as_ref()
                        .map(|ty| types::as_super(self.classes, ty, &owner.name))
                        .transpose()?
                        .flatten()
                        .unwrap_or_else(|| Type::Object(owner.name.clone().into()));
                    let message = format!(
                        "compiler.err.illegal.static.intf.meth.call: {}",
                        crate::diagnostics::TypePrinter::new(self.classes).print(&selected)
                    );
                    match site {
                        Some(site) => {
                            self.case_error(site.arguments, BodyError::Invocation(message))?
                        }
                        None => return Err(message),
                    }
                }
                if !settled_receiver {
                    self.drop_static_receiver(super_target);
                }
            }
            (Some(true), false) if !settled_receiver => {
                if let Some(ty) = &receiver_type {
                    self.cast_call_receiver(ty, owner, receiver, site)?;
                }
            }
            _ => {}
        }
        if let Some(target) = super_target
            && (self.classes.compiler_level >= 25
                || method.flags & ABSTRACT != 0
                || !invalid_arguments)
            && let Some(message) = self.check_super_method(target, method, args.len())?
        {
            let site = site.ok_or_else(|| message.clone())?;
            let error = BodyError::Invocation(message);
            if method.flags & ABSTRACT != 0 {
                argument_errors.report_receiver(self, site.selector, error)?;
            } else if invalid_arguments {
                argument_errors.report_receiver(self, site.arguments, error)?;
            } else {
                self.case_error(site.arguments, error)?;
            }
        }
        if invalid_arguments {
            self.truncate_locals(scope);
            return Ok(self.failed_call_value(context, &Type::Null, site, Some(!is_static)));
        }
        let below = match (has_instance, is_static) {
            (_, true) => vec![],
            (Some(true), false) => stacked_receiver.into_iter().map(Held::Value).collect(),
            _ => vec![Held::Value(Type::Object(owner.name.clone().into()))],
        };
        if call.method.infers(self) {
            self.check_inferred_creations(input_args)?;
        }
        let mut call = call;
        call.packed = saved.packed;
        call.stack_arguments(std::mem::take(&mut saved.code), below);
        call.emit_arguments(self, site.map(|s| s.arguments), site.map(|s| s.last.into()))?;
        self.truncate_locals(scope);
        let binary_owner = if receiver.is_none() && !method.imported {
            self.lexical_binary_owner(method.binary_owner(), method.owner, method.flags)?
        } else {
            method.binary_owner()
        };
        let interface = binary_owner.flags & INTERFACE != 0;
        let bridge = if let Some(target) = super_target
            && target.bridged(self.class)
            && !self.private_access_needed(method)
        {
            Some(self.super_call_index(target, method, site.map(|s| s.selector)))
        } else {
            (method.access_from.name != self.class.name).then(|| {
                while self.access_frames.len() > access_frames {
                    self.number_receiver_accesses();
                }
                let _position = (self.pool.emitting && receiver.is_some() && self.classes.target_level < 11)
                    .then(|| protected::call_position(self.classes, LowerStep::Method));
                self.protected_call_index(method, site.map(|s| s.selector))
            })
        };
        let index = if let Some(index) = bridge {
            index
        } else if interface {
            self.pool
                .interface_method(&binary_owner.name, name, &method.descriptor())
        } else {
            self.pool
                .method(&binary_owner.name, name, &method.descriptor())
        };
        // Like javac's `visitApply`, assign the line of the opening `(` immediately before invoke.
        self.source_line(site.map(|s| s.arguments));
        let delta = method.ret.width() - method.parameter_slots() - i32::from(!is_static);
        let special = super_call || self.classes.target_level < 11 && method.flags & PRIVATE != 0;
        if interface && !is_static && !special && bridge.is_none() {
            self.code
                .invoke_interface(index, method.parameter_slots() as usize, delta)?;
        } else {
            self.code.indexed(
                if is_static || bridge.is_some() {
                    0xb8
                } else if special {
                    0xb7
                } else {
                    0xb6
                },
                index,
                delta,
            );
        }
        self.note_missing_parameters(method.method, method.owner, site.map(|s| s.arguments))?;
        if result.descriptor() != method.ret.descriptor() {
            if matches!(context, CallContext::Discard) && !own_result {
                return Ok(method.ret.erased());
            }
            if let CallContext::Cast(target, operand) = context
                && !own_result
                && result.reference()
                && target.reference()
            {
                operand.erased.set(Some(method.ret.erased()));
                return Ok(result);
            }
            // Like javac, a generic result is cast to what its context expects
            // rather than to the type inferred for it.
            if let CallContext::Target(target) = context
                && !own_result
                && target.reference()
                && result.reference()
                && !matches!(
                    target,
                    Type::Variable(..) | Type::Capture(_) | Type::Intersection(_)
                )
                && target.erased().descriptor() != result.erased().descriptor()
                && types::assignable(self.classes, &result, target)?
            {
                if !types::assignable(self.classes, &method.ret.erased(), &target.erased())? {
                    self.read_cast(target, &method.ret, site.map(|s| s.arguments), annotations)?;
                }
                return Ok(target.clone());
            }
            self.read_cast(&result, &method.ret, site.map(|s| s.arguments), annotations)?;
        }
        if own_result && result.reference() && self.code.read_type().is_none() {
            self.code.set_read_type(result.erased());
        }
        Ok(result)
    }
    /// Like javac's `TransTypes.coerce` between erased types, cast only if `from` is not a subtype.
    /// Otherwise use normal conversion.
    fn coerce(&mut self, from: &Type, to: &Type) -> Result<()> {
        if from.reference() && to.reference() {
            if !self.needless_checkcast(from, to)? {
                self.checkcast(&to.erased())?;
            }
            Ok(())
        } else {
            self.convert(from, to)
        }
    }
    /// Like javac, skip checkcast when the static type is already a subtype.
    fn needless_checkcast(&self, from: &Type, to: &Type) -> Result<bool> {
        let (from, to) = (from.erased(), to.erased());
        // javac's `Types.asSuper` answers any type for Object.
        Ok(from == to
            || match (&from, &to) {
                (_, Type::Object(to)) if to == "java/lang/Object" => true,
                (Type::Object(from), Type::Object(to)) => self.classes.is_subtype(from, to)?,
                (Type::Array(..), Type::Object(to)) => {
                    matches!(to.as_ref(), "java/io/Serializable" | "java/lang/Cloneable")
                }
                _ => false,
            })
    }

    /// Intersection cast as in javac's `TransTypes`. Cast to each component after the first that
    /// the consumer (`target`) does not expect as an inner cast, then to the first (the
    /// intersection's erasure).
    fn intersection_casts(
        &mut self,
        from: &Type,
        bounds: &[Type],
        target: Option<&Type>,
        annotations: &[Annotation],
    ) -> Result<()> {
        let head = bounds[0].erased();
        let mut current = from.erased();
        for bound in bounds
            .iter()
            .map(Type::erased)
            .filter(|b| *b != head && Some(b) != target)
        {
            if current != Type::Null && !self.needless_checkcast(&current, &bound)? {
                self.checkcast(&bound)?;
                current = bound;
            }
        }
        // All components share the position of the outermost cast.
        // When the consumer needs a different erasure, its checkcast
        // follows the cast to the head of the intersection.
        let outer = match target {
            Some(t) if !annotations.is_empty() && t.reference() => !self.needless_checkcast(&head, t)?,
            _ => false,
        };
        if !outer {
            self.instruction_annotations(annotations)?;
        }
        if !self.needless_checkcast(&current, &head)? {
            self.checkcast(&head)?;
        }
        if outer {
            self.instruction_annotations(annotations)?;
        }
        Ok(())
    }
    fn checkcast(&mut self, ty: &Type) -> Result<()> {
        // Code with javac's error type is never written.
        if matches!(ty.erased(), Type::Error(_) | Type::None) {
            return Ok(());
        }
        let name = ty.class_name().ok_or("expected reference cast")?;
        self.code.indexed(0xc0, self.pool.class(&name), 0);
        Ok(())
    }
    fn allocation_arguments<'m>(
        &mut self,
        binary: &str,
        owner: &'a Class,
        receiver: Option<&Type>,
        candidates: &'m mut [calls::Candidate<'a>],
        allocation_args: &InvocationArgs,
        outer: AllocationOuter,
    ) -> Result<Option<(&'m calls::Candidate<'a>, Vec<Type>)>> {
        let positions = Some(&*allocation_args.positions);
        self.with_argument_positions((positions, None), |this| {
            this.resolve_allocation_arguments(
                binary,
                owner,
                receiver,
                candidates,
                allocation_args,
                outer,
            )
        })
    }
    fn resolve_allocation_arguments<'m>(
        &mut self,
        binary: &str,
        owner: &'a Class,
        receiver: Option<&Type>,
        candidates: &'m mut [calls::Candidate<'a>],
        allocation_args: &InvocationArgs,
        outer: AllocationOuter,
    ) -> Result<Option<(&'m calls::Candidate<'a>, Vec<Type>)>> {
        let args = allocation_args.values.as_slice();
        let call_receiver =
            calls::ReceiverType::allocation(receiver, allocation_args.diamond.is_some());
        let last = calls::VarargsSite {
            offset: allocation_args.last,
            order: match outer {
                AllocationOuter::Anonymous { body_end, .. } => body_end,
                _ => allocation_args.last,
            },
        };
        let scope = self.locals.len();
        let allocation = self.code.position();
        self.code.indexed(0xbb, self.pool.class(binary), 1);
        let mut saved = SavedCallArguments::default();
        let stashing = args.iter().any(Expr::contains_switch);
        let params = if args.iter().any(Expr::branches) {
            if allocation_args.diamond.is_some() {
                args.iter().for_each(|arg| self.propagate_calls(arg, true, true));
            }
            let Some(params) = self.branch_parameters(
                owner,
                call_receiver,
                candidates,
                args,
                (Some(allocation_args.offset), Some(last)),
                None,
                None,
            )?
            else {
                self.code.op(0x57, -1);
                self.code.op(0x01, 1);
                return Ok(None);
            };
            if !stashing {
                saved = self.save_call_arguments(args, &params, ArgumentStorage::Buffers, candidates, call_receiver.ty())?;
            }
            Some(params)
        } else {
            None
        };
        self.code.op(0x59, 1);
        let mut below = vec![Held::Uninitialized(allocation); 2];
        let pushed_outer = match outer {
            AllocationOuter::Qualified(code, ty) => {
                self.append_qualifier(code, &below)?;
                below.push(Held::value(&ty));
                1
            }
            AllocationOuter::Anonymous {
                enclosing,
                qualifier,
                ..
            } => {
                let anonymous = self.classes.get(binary)?;
                if enclosing {
                    self.load_anonymous_outer(anonymous, allocation_args.offset)?;
                    let scope = self
                        .enclosing_instance(anonymous)?
                        .ok_or("missing enclosing instance")?;
                    below.push(Held::Value(Type::Object(scope.name.clone().into())));
                }
                let qualified = qualifier.is_some();
                if let Some((code, ty)) = qualifier {
                    self.append_qualifier(code, &below)?;
                    below.push(Held::value(&ty));
                }
                u8::from(enclosing) + u8::from(qualified)
            }
            AllocationOuter::Enclosing if owner.outer_instance().is_some() => {
                self.load_enclosing_instance_at(owner, Some(allocation_args.offset))?;
                let scope = match self.enclosing_instance(owner)? {
                    Some(scope) => scope.name.clone(),
                    None => owner.outer_instance().unwrap_or_default().to_owned(),
                };
                below.push(Held::Value(Type::Object(scope.into())));
                1
            }
            AllocationOuter::Enclosing => 0,
        };
        if let Some(params) = &params
            && stashing
        {
            saved =
                self.hold_call_arguments(args, params, &below, candidates, call_receiver.ty())?;
        }
        let args = match params {
            Some(_) => saved.names.as_slice(),
            None => args,
        };
        let Some(mut call) = self.attribution_at(Some(allocation_args.offset), |ctx| {
            ctx.select(
                owner,
                call_receiver,
                candidates,
                args,
                CallContext::Infer,
                Some(allocation_args.offset),
                calls::ArgumentCheck::Invocation {
                    originals: Some(&allocation_args.values),
                    unchecked: saved.unchecked,
                    explicit: None,
                },
            )
        })?
        else {
            self.truncate_locals(scope);
            for _ in 0..pushed_outer {
                self.code.op(0x57, -1);
            }
            self.code.op(0x58, -2);
            self.code.op(0x01, 1);
            return Ok(None);
        };
        self.source_call(Some(allocation_args.offset), &call, &Type::Void);
        let method = call.method;
        if self.pool.emitting {
            crate::lint::api::constructor(
                self.classes,
                self.class,
                owner,
                method,
                Some(allocation_args.offset),
                allocation_args.diamond.is_some(),
            );
        }
        call.check_varargs_access(
            self,
            Some(allocation_args.offset),
            allocation_args.diamond,
            &saved.types,
        )?;
        // javac reports anonymous classes and raw enclosing instances differently.
        let raw_outer = matches!(receiver, Some(Type::Member(outer, _))
            if matches!(**outer, Type::Object(_)) && self.classes.get(&outer.class_name().unwrap_or_default()).is_ok_and(|c| c.signature.as_deref().is_some_and(|s| s.starts_with('<'))));
        if self.pool.emitting
            && binary == owner.name
            && !raw_outer
            && (call.recovered_names()
                || !call.errors.invalid_value() && !saved.errors.invalid_value())
        {
            method.report_raw_call_at(
                self.classes,
                allocation_args.offset,
                if call.recovered_names() {
                    allocation_args.end
                } else {
                    // The class name comes first.
                    let arguments = &allocation_args.values;
                    let first = arguments.first().and_then(first_value_site);
                    let end = allocation_args.end;
                    calls::raw_call_order(arguments, first.unwrap_or(end), end)
                },
                None,
            );
            // A diamond checks its arguments against the uninstantiated formals.
            let positions = match allocation_args.diamond {
                Some(_) if !call.recovered_names() => &[][..],
                _ => &allocation_args.positions[..],
            };
            call.report_unchecked(
                self,
                allocation_args.offset,
                allocation_args.end,
                positions,
            );
            call.warn_varargs_creation(self, allocation_args.offset, allocation_args.end);
        } else if self.pool.emitting
            && binary != owner.name
            && !raw_outer
            && allocation_args.diamond.is_none()
            && (matches!(receiver, Some(Type::Parameterized(..) | Type::Member(..)))
                || !owner
                    .signature
                    .as_deref()
                    .is_some_and(|s| s.starts_with('<')))
            && !call.errors.invalid_value()
            && !saved.errors.invalid_value()
        {
            // javac checks the anonymous class's constructor, which takes the superclass
            // constructor's parameters.
            let start = self.classes.warnings.borrow().len();
            call.report_unchecked(
                self,
                allocation_args.offset,
                allocation_args.end,
                &allocation_args.positions,
            );
            call.warn_varargs_creation(self, allocation_args.offset, allocation_args.end);
            for warning in &mut self.classes.warnings.borrow_mut()[start..] {
                if let crate::lint::WarningKind::UncheckedCall { owner, kind, .. } =
                    &mut warning.kind
                {
                    binary.clone_into(owner);
                    *kind = "class";
                }
            }
        }
        call.warn_identity(
            self,
            allocation_args.constructor_types.as_deref(),
            &allocation_args.positions,
        );
        call.warn_unsafe_varargs(self, args, &allocation_args.positions);
        if allocation_args.diamond.is_some() || call.method.infers(self) {
            self.check_inferred_creations(&allocation_args.values)?;
        }
        call.packed = saved.packed;
        call.stack_arguments(std::mem::take(&mut saved.code), below);
        let actual = call.emit_arguments(self, Some(allocation_args.offset), Some(last))?;
        self.truncate_locals(scope);
        Ok(Some((method, actual)))
    }

    /// Appends a qualifier compiled in advance above `below`.
    fn append_qualifier(&mut self, code: Code, below: &[Held]) -> Result<()> {
        if !code.has_frames() {
            return self.code.append_expression(code);
        }
        let held = self.code.held_count();
        self.code.hold_below(below.to_vec())?;
        self.code.append_expression(code)?;
        self.code.release(self.code.held_count() - held);
        Ok(())
    }

    /// Emits a qualifier still waiting in `code`, for paths that evaluate it in place.
    fn flush_qualifier(&mut self, code: &mut Option<Code>) -> Result<()> {
        match code.take() {
            Some(code) => self.code.append_expression(code),
            None => Ok(()),
        }
    }

    /// Like javac's `genNullCheck`, `offset` gives the call's line.
    fn check_not_null(&mut self, offset: Option<usize>) {
        self.code.op(0x59, 1);
        self.source_line(offset);
        let check = self.pool.method(
            "java/util/Objects",
            "requireNonNull",
            "(Ljava/lang/Object;)Ljava/lang/Object;",
        );
        self.code.indexed(0xb8, check, 0);
        self.code.op(0x57, -1);
    }

    fn missing_member_class(&self, receiver: &Type, kind: &str, member: &str) -> String {
        // javac's intersection class symbol has no name to locate.
        if matches!(receiver, Type::Intersection(_)) {
            return format!("compiler.err.cant.resolve: kindname.class, {member}, , ");
        }
        format!(
            "compiler.err.cant.resolve.location: kindname.class, {member}, , , (compiler.misc.location: kindname.{kind}, {}, null)",
            crate::diagnostics::print_types(self.classes, std::slice::from_ref(receiver))
        )
    }

    fn anonymous_qualifier(&mut self, expr: &Expr) -> Result<Type> {
        match expr {
            Expr::Index(..) => self.expr(expr),
            Expr::Conditional(c, y, n, offsets) => self.conditional_value(
                c,
                y,
                n,
                Some(offsets),
                ConditionalContext::AnonymousQualifier,
            ),
            Expr::Switch(switch) => self.switch_value(switch, YieldContext::AnonymousQualifier),
            _ => {
                let ty = self.expr(expr)?;
                Ok(types::capture_conversion(self.classes, ty, expr))
            }
        }
    }

    fn resolved_anonymous_parent(&self, class: &Class, binary: &str, ty: &Type) -> Result<bool> {
        if class.anonymous_parent() == binary {
            return Ok(true);
        }
        if !self.probing_types {
            let parents = self
                .classes
                .qualified_parents
                .as_ref()
                .ok_or_else(|| format!("cannot resolve anonymous superclass {binary}"))?;
            parents.borrow_mut().insert(class.name.clone(), ty.clone());
        }
        Ok(false)
    }

    /// javac attributes the qualified-new receiver as a type, from the outside in.
    /// A hidden top-level class fails at member selection instead.
    fn hidden_qualifier(&self, mut class: &'a Class) -> Result<Option<&'a Class>> {
        let mut hidden = None;
        while class.member_name.is_some()
            && let Some(name) = &class.enclosing
            && name.len() < class.name.len()
        {
            if !self.type_accessible(class)? {
                hidden = Some(class);
            }
            let Some(parent) = self.classes.find(name)? else { break };
            class = parent;
        }
        if hidden.is_none() && !self.type_accessible(class)? {
            hidden = Some(class);
        }
        Ok(hidden)
    }

    fn member_new(
        &mut self,
        base: &Expr,
        new: &QualifiedNew,
        target: Option<&Type>,
        site: CaptureSite,
    ) -> Result<Type> {
        let QualifiedNew {
            anonymous,
            base_site,
            grouped,
            member,
            name_site,
            type_site,
            types,
            type_positions,
            args,
            annotations,
        } = new;
        let (name_site, types) = (*name_site, types.as_deref());
        // javac evaluates the qualifier after `new` and `dup`, as the first constructor argument.
        if let Some(name) = anonymous
            && self.pool.emitting
            && !base.contains_switch()
        {
            self.pool.class(name);
        }
        let (receiver, base_code) = self.nested_code(|s| {
            if anonymous.is_some() {
                s.anonymous_qualifier(base)
            } else {
                s.expr(base)
            }
        });
        let receiver = receiver?;
        let mut base_code = Some(base_code);
        if base.contains_switch() || self.failed_value(base) {
            self.flush_qualifier(&mut base_code)?;
        }
        if self.discard_missing_receiver(base, &receiver)? {
            self.diagnose_argument_expressions(&args.values, false);
            self.failed_value_site = Some(*type_site);
            self.code.default_value(&Type::Null);
            return Ok(Type::Error(None));
        }
        let error = match &receiver {
            Type::Null if matches!(base, Expr::Null) => Some((
                *base_site,
                "compiler.err.type.found.req: compiler.misc.type.null, (compiler.misc.type.req.ref)"
                    .to_owned(),
            )),
            Type::Array(..) => Some((name_site, self.missing_member_class(&receiver, "class", member))),
            ty if !ty.reference() => Some((
                *base_site,
                format!(
                    "compiler.err.type.found.req: {}, (compiler.misc.type.req.ref)",
                    crate::diagnostics::print_types(self.classes, std::slice::from_ref(ty))
                ),
            )),
            _ => None,
        };
        let mut found = None;
        let mut inaccessible_site = None;
        let mut invalid_arguments = false;
        let error = match error {
            Some(error) => Some(error),
            None => {
                let owner = self.object(receiver.clone())?;
                if let Some(hidden) = self.hidden_qualifier(owner)? {
                    let error = if hidden.member_name.is_some() {
                        Some(BodyError::inaccessible_type(self.classes, hidden))
                    } else if matches!(receiver, Type::Parameterized(..) | Type::Member(..))
                        && let Some(enclosing) = &owner.enclosing
                    {
                        Some(BodyError::InaccessibleEnclosingType(
                            self.classes.symbol_name(&owner.name),
                            self.classes.symbol_name(enclosing),
                        ))
                    } else {
                        inaccessible_site = Some(owner);
                        None
                    };
                    if let Some(error) = error {
                        self.flush_qualifier(&mut base_code)?;
                        self.recover_access_error(*type_site, error)?;
                        self.diagnose_argument_expressions(&args.values, false);
                        self.failed_value_site = Some(*type_site);
                        self.code.op(0x57, -1);
                        self.code.op(0x01, 1);
                        return Ok(Type::Error(None));
                    }
                }
                if !self.probing_types
                    && matches!(receiver, Type::Parameterized(..) | Type::Member(..))
                {
                    let captured = types::capture_conversion(self.classes, receiver.clone(), base);
                    if let Some(error) = self.qualifier_argument_error(&captured)? {
                        self.recover_access_error(*type_site, error)?;
                        invalid_arguments = true;
                    }
                }
                found = self.classes.member_type(&owner.name, member)?;
                if let Type::Intersection(parts) = &receiver {
                    for part in parts {
                        if found.is_none()
                            && let Some(name) = part.class_name()
                        {
                            found = self.classes.member_type(&name, member)?;
                        }
                    }
                    // javac selects the class from the intersection's tree, which has no symbol.
                    if found.is_some() {
                        let error = BodyError::MemberTypeQualifier("value");
                        self.ordered_attribution_error(*base_site, name_site, error);
                    }
                }
                found.is_none().then(|| {
                    if inaccessible_site.is_some() {
                        let name = self.classes.symbol_name(&owner.name);
                        return (*type_site, format!("compiler.err.doesnt.exist: {name}"));
                    }
                    let kind = if owner.flags & INTERFACE != 0 {
                        "interface"
                    } else {
                        "class"
                    };
                    // javac's annotated type starts with its annotations.
                    (
                        name_site.min(*type_site),
                        self.missing_member_class(&receiver, kind, member),
                    )
                })
            }
        };
        let Some(binary) = found else {
            self.flush_qualifier(&mut base_code)?;
            let (offset, message) = error.ok_or("unresolved qualified new")?;
            if !invalid_arguments {
                self.case_error(offset, BodyError::Invocation(message))?;
            }
            self.failed_value_site = Some(*type_site);
            self.code.op(0x57, -1);
            self.code.op(0x01, 1);
            return Ok(Type::Error(None));
        };
        let inner = self.classes.get(&binary)?;
        if inner.outer_instance().is_none() {
            self.flush_qualifier(&mut base_code)?;
        }
        if !self.type_accessible(inner)? {
            self.flush_qualifier(&mut base_code)?;
            let msg = crate::syntax::imports::access_message(
                self.classes,
                &binary,
                self.diagnostics.is_some(),
            )?;
            self.case_error(name_site, BodyError::Invocation(msg))?;
            self.code.op(0x57, -1);
            self.code.op(0x01, 1);
            return Ok(Type::Object(binary.into()));
        }
        // javac's `isAccessible(env, site, sym)` also needs the qualifier's class.
        if let Some(site) = inaccessible_site {
            self.flush_qualifier(&mut base_code)?;
            let error = BodyError::InaccessibleEnclosingType(
                self.classes.symbol_name(&binary),
                self.classes.symbol_name(inner.enclosing.as_deref().unwrap_or(&site.name)),
            );
            self.recover_access_error(*type_site, error)?;
            self.diagnose_argument_expressions(&args.values, false);
            self.code.op(0x57, -1);
            self.code.op(0x01, 1);
            return Ok(Type::Object(binary.into()));
        }
        if self.pool.emitting && !self.probing_types {
            crate::lint::api::qualifier(self.classes, self.class, inner, Some(name_site));
        }
        if let Some(types) = types.filter(|types| !types.is_empty())
            && let Some(error) =
                crate::diagnostics::bounds::TypeArity::check(&binary, inner.arity(), types.len())
        {
            self.flush_qualifier(&mut base_code)?;
            self.recover_access_error(args.offset, BodyError::TypeArity(error))?;
            self.diagnose_argument_expressions(&args.values, false);
            self.code.op(0x57, -1);
            self.code.op(0x01, 1);
            return Ok(Type::Null);
        }
        if args.diamond.is_some()
            && self.reject_nongeneric_diamond(
                inner,
                args,
                Some(&receiver),
                anonymous
                    .as_ref()
                    .map(|name| self.classes.get(name))
                    .transpose()?,
            )?
        {
            self.flush_qualifier(&mut base_code)?;
            self.code.op(0x57, -1);
            self.code.op(0x01, 1);
            return Ok(Type::Null);
        }
        if self.reject_explicit_diamond(inner, args, Some(&receiver))? {
            self.flush_qualifier(&mut base_code)?;
            self.code.op(0x57, -1);
            self.code.op(0x01, 1);
            return Ok(target
                .filter(|t| t.reference())
                .cloned()
                .unwrap_or(Type::Object(binary.into())));
        }
        if inner.outer_instance().is_none() {
            self.code.op(0x57, -1);
            if matches!(receiver, Type::Parameterized(..) | Type::Member(..)) {
                self.attribution_error(*type_site, BodyError::StaticMemberOfParameterizedType);
            }
            let parent = if let Some(types) = types.filter(|types| !types.is_empty()) {
                Type::Parameterized(binary.clone().into(), types.to_vec())
            } else {
                Type::Object(binary.clone().into())
            };
            let interface = inner.flags & INTERFACE != 0;
            self.attribution_error(
                *base_site,
                if interface && anonymous.is_some() {
                    BodyError::AnonymousInterfaceQualifier
                } else {
                    BodyError::QualifiedNewOfStatic(binary.clone())
                },
            );
            if let Some(name) = anonymous {
                let class = self.classes.get(name)?;
                if !self.resolved_anonymous_parent(class, &binary, &parent)? {
                    self.code.op(0x01, 1);
                    return Ok(parent);
                }
                let result = self.new_anonymous(name, args, target, None)?;
                if !interface
                    && class
                        .anonymous
                        .as_ref()
                        .unwrap()
                        .super_constructor
                        .get()
                        .is_some()
                    && let Some(sites) = &class.hierarchy_sites
                {
                    self.attribution_error(
                        sites.declaration,
                        BodyError::IllegalQualifiedSuper(binary),
                    );
                }
                return Ok(result);
            }
            let target = args.diamond.and(target.or(Some(&Type::Wildcard)));
            return self.new_object(&parent, args, target, annotations);
        }
        let scope = self.locals.len();
        let mut base_code = match base_code {
            Some(code) => code,
            None => {
                // A switch qualifier runs first, like other operands that need an empty stack.
                self.check_not_null(self.tree_site(base).or(Some(*base_site)));
                let slot = self.declare(&format!("<qualifier:{scope}>"), &receiver)?;
                self.code.store(slot, &receiver)?;
                let (loaded, code) = self.nested_code(|s| s.code.load(slot, &receiver));
                loaded?;
                code
            }
        };
        let known_instance = base.contains_switch()
            || !grouped
                && match base {
                    Expr::New(..) | Expr::Anonymous(..) | Expr::MemberNew(..) | Expr::This(_) => {
                        true
                    }
                    Expr::EnclosingThis(name, _) => anonymous.is_some() || *name == self.class.name,
                    _ => false,
                };
        if !known_instance {
            // javac's TransTypes casts the null-checked qualifier to its unerased type.
            if anonymous.is_some() && matches!(receiver, Type::Variable(..)) {
                self.within_code(&mut base_code, |s| {
                    let name = receiver.class_name().ok_or("expected reference cast")?;
                    let [high, low] = s.pool.class(&name).to_be_bytes();
                    // A generic call or field read is already cast.
                    if !matches!(base, Expr::ReferenceCast(..)) && s.code.ends_with(&[0xc0, high, low]) {
                        return Ok(());
                    }
                    s.checkcast(&receiver.erased())
                })?;
            }
            self.within_code(&mut base_code, |s| {
                s.check_not_null(s.tree_site(base).or(Some(*base_site)))
            });
            if anonymous.is_some()
                && matches!(receiver, Type::Capture(_))
                && self.pool.emitting
                && !self.probing_types
            {
                let offset = match base {
                    Expr::Conditional(_, _, _, site) => Some(site.question),
                    Expr::Switch(switch) => Some(switch.offset),
                    _ => erasure::read_site(base),
                };
                let error =
                    BodyError::InaccessibleMember("<captured wildcard>".into(), "null".into(), 0);
                let message = if self.diagnostics.is_some() {
                    error.raw_message(self.classes)
                } else {
                    error.plain_message(self.classes)
                };
                self.classes
                    .erasure_errors
                    .borrow_mut()
                    .push((offset.unwrap_or(*base_site), message));
            }
        }
        let parent = if anonymous.is_none() {
            types::capture_qualifier(self.classes, &receiver, inner.outer_instance().unwrap(), base, site)?
        } else {
            types::enclosing_type(self.classes, &receiver, inner.outer_instance().unwrap())?
        };
        let leaf = match types {
            Some(args) if !args.is_empty() => {
                Type::Parameterized(binary.clone().into(), args.to_vec())
            }
            _ => Type::Object(binary.clone().into()),
        };
        let diamond = types == Some(&[]);
        // javac's erroneous qualifier gives the creation an erroneous type.
        let error = if self.failed_value(base) {
            None
        } else if types.is_some()
            && let Some(Type::Object(owner)) = &parent
            && self.classes.class_parameters(owner)? != ClassParameters::None
        {
            Some((args.offset, DeclarationError::RawEnclosingType))
        } else if receiver.enclosed_by_variable(types.is_none()) {
            // javac writes the qualifier's type as a tree, where no type variable encloses a class.
            let offset = if types.is_some() { args.offset } else { name_site };
            Some((offset, DeclarationError::RawEnclosingType))
        } else if types.is_none()
            && matches!(receiver, Type::Parameterized(..) | Type::Member(..))
            && inner
                .signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
        {
            Some((name_site, DeclarationError::MissingMemberArguments))
        } else {
            None
        };
        // javac's Validator checks the qualifier's arguments before the missing ones.
        let (error, missing_arguments) = match error {
            Some((offset, DeclarationError::MissingMemberArguments)) => (None, Some(offset)),
            error => (error, None),
        };
        let erroneous_qualifier = error.is_some();
        if let Some((offset, error)) = error
            && !self.probing_types
        {
            if let Some(errors) = &mut self.diagnostics {
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::Invocation(error.message(true)),
                });
            } else {
                return Err(error.message(false));
            }
        }
        let anonymous_diamond = diamond && anonymous.is_some();
        if diamond
            && anonymous.is_none()
            && erroneous_qualifier
            && let Some(Type::Object(outer)) = &parent
            && let Some(ty) = self.raw_qualified_diamond(inner, outer, target, args)?
        {
            self.truncate_locals(scope);
            return Ok(ty);
        }
        let mut failed_diamond = false;
        let (leaf, constructor) = if diamond {
            let inference_target = match (&parent, target) {
                (Some(outer), Some(Type::Member(expected, _)))
                    if outer.encloses()
                        && !types::assignable(self.classes, outer, expected)? =>
                {
                    None
                }
                (_, Some(Type::Member(_, leaf))) => Some(leaf.as_ref()),
                (_, other) => other,
            };
            let inferred = match infer::diamond(
                self,
                inner,
                parent.as_ref(),
                inference_target,
                args,
                anonymous_diamond,
            ) {
                Ok(inferred) => inferred,
                Err(message) => {
                    self.truncate_locals(scope);
                    let rejected = self.rejected_diamond(inner, target, args, message);
                    self.failed_value_site = Some(*type_site);
                    return rejected;
                }
            };
            failed_diamond = inferred.is_none();
            // A qualifier that javac does not capture can leave a wildcard as a type argument,
            // which javac's `checkClassType` rejects unless an enclosing call infers it.
            if !self.probing_types
                && !self.propagated(Some(args.offset))
                && let Some(wildcard) = inferred
                    .as_ref()
                    .filter(|d| !d.constructor.as_ref().is_some_and(|c| c.unchecked))
                    .and_then(|d| d.ty.direct_wildcard())
            {
                self.report_body_error(args.diamond.unwrap_or(*type_site), BodyError::ExactTypeRequired(wildcard.clone()))?;
                self.diagnose_argument_expressions(&args.values, false);
                self.code.op(0x01, 1);
                self.truncate_locals(scope);
                return Ok(Type::Error(None));
            }
            let target = match target {
                Some(Type::Member(_, leaf)) => Some(leaf.as_ref()),
                other => other,
            };
            let constructor = inferred.as_ref().and_then(|d| d.constructor.clone());
            let leaf = inferred
                .map(|d| d.ty)
                .or_else(|| {
                    target
                        .filter(|t| {
                            !anonymous_diamond && t.class_name().as_deref() == Some(&binary)
                        })
                        .cloned()
                })
                .or_else(|| generics::diamond_from_bounds(inner))
                .unwrap_or(leaf);
            (leaf, constructor)
        } else {
            (leaf, None)
        };
        let invalid_enclosing = parent
            .as_ref()
            .filter(|ty| anonymous.is_some() && !self.probing_types && !ty.denotable() && !ty.type_variable())
            // An unchecked diamond has the erased type, enclosing class included.
            .filter(|_| !constructor.as_ref().is_some_and(|d| d.unchecked))
            .cloned();
        let qualified = match &parent {
            _ if constructor
                .as_ref()
                .is_some_and(|d| d.unchecked_params.is_some()) =>
            {
                leaf
            }
            _ if types.is_none()
                && inner
                    .signature
                    .as_deref()
                    .is_some_and(|s| s.starts_with('<')) =>
            {
                leaf
            }
            Some(outer) if outer.encloses() => {
                Type::Member(Box::new(outer.clone()), Box::new(leaf))
            }
            _ if diamond && !anonymous_diamond && matches!(leaf, Type::Object(_)) => {
                target.cloned().unwrap_or(Type::Wildcard)
            }
            _ => leaf,
        };
        if self.pool.emitting
            && self.classes.rawtypes
            && types.is_none()
            && (matches!(qualified, Type::Object(_)) || matches!(receiver, Type::Variable(..)))
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset: if *type_site == name_site {
                        name_site
                    } else {
                        args.offset
                    },
                    kind: crate::lint::WarningKind::RawType(binary.clone(), Vec::new()),
                });
        }
        if invalid_arguments {
            self.diagnose_argument_expressions(&args.values, false);
            self.code.op(0x01, 1);
            self.truncate_locals(scope);
            return Ok(qualified);
        }
        // javac validates the qualified type at the created type, the qualifier's arguments too.
        let mut application = vec![];
        if let Type::Member(outer, _) = &qualified {
            outer_applications(outer, *type_site, &mut application);
        } else if let Some(outer @ (Type::Parameterized(..) | Type::Member(..))) = &parent
            && missing_arguments.is_some()
        {
            // A raw member keeps the qualifier's arguments, which javac validates.
            let mut outer_sites = vec![];
            outer_applications(outer, *type_site, &mut outer_sites);
            validate_type(
                outer,
                self.classes,
                &mut outer_sites.iter().peekable(),
                &mut self.diagnostics.as_deref_mut(),
            )?;
        }
        if !type_positions.is_empty() {
            application.push(TypeApplication {
                ty: qualified.clone(),
                open: *type_site,
                arguments: type_positions.clone(),
            });
        }
        let sites = &application[..];
        // Inference has checked the bounds of a diamond's own arguments.
        let validated = match &qualified {
            Type::Member(outer, _) if diamond && anonymous.is_none() => Some(&**outer),
            // javac validates no inferred arguments, and none follow a raw qualifier.
            _ if diamond && anonymous.is_none() && erroneous_qualifier => None,
            ty => Some(ty),
        };
        if let Some(validated) = validated {
            validate_type(
                validated,
                self.classes,
                &mut sites.iter().peekable(),
                &mut self.diagnostics.as_deref_mut(),
            )?;
        }
        if let Some(offset) = missing_arguments
            && !self.probing_types
        {
            let error = DeclarationError::MissingMemberArguments;
            if let Some(errors) = &mut self.diagnostics {
                errors.push(BodyDiagnostic {
                    offset,
                    kind: BodyError::Invocation(error.message(true)),
                });
            } else {
                return Err(error.message(false));
            }
        }
        let expected = (!matches!(qualified, Type::Object(_))).then_some(&qualified);
        if let Some(types) = &args.constructor_types {
            self.instruction_annotations(&types.annotations)?;
        }
        if !annotations.is_empty() {
            let mut depth = 0;
            let mut class = inner;
            while let Some(outer) = class.outer_instance() {
                depth += 1;
                class = self.classes.get(outer)?;
            }
            let mut annotations = annotations.to_vec();
            for type_use in annotations.iter_mut().filter_map(|a| a.type_use.as_mut()) {
                type_use
                    .path
                    .splice(0..0, std::iter::repeat_n([1, 0], depth));
            }
            self.code.annotate_instruction(
                &annotations,
                self.pool,
                AnnotationScope::new(self.class, self.method.flags),
                self.classes,
            )?;
        }
        let result = if let Some(name) = anonymous {
            let class = self.classes.get(name)?;
            if !self.resolved_anonymous_parent(class, &binary, &qualified)? {
                self.code.op(0x01, 1);
                self.truncate_locals(scope);
                return Ok(qualified);
            }
            let base_code = std::cell::Cell::new(Some(base_code));
            self.new_anonymous(
                name,
                args,
                target,
                Some(anonymous::Qualifier {
                    code: &base_code,
                    receiver: &receiver,
                    parent: &qualified,
                    constructor: constructor.as_ref(),
                    site: *base_site,
                    invalid_enclosing: invalid_enclosing.as_ref(),
                }),
            )?
        } else {
            let qualifier = Some((base_code, receiver.clone()));
            let unchecked = constructor.as_ref().is_some_and(|c| c.unchecked);
            let before = self.diagnostic_count();
            let ty = match self.construct(&binary, args, false, expected, qualifier, constructor) {
                // javac infers the class from the bounds of its parameters after the raw qualifier.
                Err(e) if diamond
                    && erroneous_qualifier
                    && self.diagnostics.is_some()
                    && e == msg!("compiler.err.cant.apply.diamond", binary) =>
                {
                    self.failed_value_site = Some(*type_site);
                    Type::Object(binary.clone().into())
                }
                ty => ty?,
            };
            if failed_diamond && self.diagnostic_count() > before {
                self.failed_value_site = Some(*type_site);
            }
            if unchecked { ty.erased() } else { ty }
        };
        self.truncate_locals(scope);
        Ok(result)
    }

    /// javac's diamond after a raw qualifier keeps the type variables of the enclosing class,
    /// so an argument for one of them fits no constructor. javac reports that where it reported
    /// the qualifier, which hides it, and the creation is erroneous. Otherwise the raw enclosing
    /// type fits no target of a parameterized one.
    fn raw_qualified_diamond(
        &mut self,
        inner: &Class,
        outer: &str,
        target: Option<&Type>,
        args: &InvocationArgs,
    ) -> Result<Option<Type>> {
        let declared = self.classes.get(outer)?.declaration_type();
        let inferred = infer::diamond(self, inner, Some(&declared), None, args, false);
        // An unchecked conversion erases the type, which fits any target.
        if let Ok(Some(d)) = &inferred && d.constructor.as_ref().is_some_and(|c| c.unchecked) {
            return Ok(None);
        }
        if !matches!(inferred, Ok(Some(_))) {
            // An argument of the one constructor of its arity that fails with the erased enclosing
            // type arguments too fails as before, where javac's plain text moves it to the argument.
            let arity = |m: &&Method| {
                let n = m.params.len().saturating_sub(types::hidden_parameters(inner, m));
                m.name == "<init>"
                    && if m.flags & VARARGS != 0 { n <= args.values.len() + 1 } else { n == args.values.len() }
            };
            if let Type::Parameterized(name, params) = &declared
                && inner.methods.iter().filter(arity).count() == 1
            {
                let erased = Type::Parameterized(name.clone(), params.iter().map(Type::erased).collect());
                if !matches!(infer::diamond(self, inner, Some(&erased), None, args, false), Ok(Some(_))) {
                    return Ok(None);
                }
            }
            if !self.probing_types {
                self.diagnose_argument_expressions(&args.values, false);
            }
            self.failed_value_site = Some(args.offset);
            self.code.op(0x01, 1);
            return Ok(Some(Type::Error(None)));
        }
        let Some(message) =
            target.and_then(|t| self.raw_qualified_diamond_reason(inner, &declared, outer, args, t))
        else {
            return Ok(None);
        };
        self.rejected_diamond(inner, target, args, message).map(Some)
    }

    /// Whether `qualifier` gives its member class `inner` a raw enclosing type.
    fn raw_qualifier(&self, inner: &Class, qualifier: &Type) -> Result<bool> {
        let Some(outer) = inner.outer_instance() else {
            return Ok(false);
        };
        Ok(matches!(types::enclosing_type(self.classes, qualifier, outer)?, Some(Type::Object(_)))
            && self.classes.class_parameters(outer)? != ClassParameters::None)
    }

    /// javac forbids diamond together with explicit constructor type arguments.
    fn reject_explicit_diamond(
        &mut self,
        class: &Class,
        args: &InvocationArgs,
        qualifier: Option<&Type>,
    ) -> Result<bool> {
        let (Some(offset), Some(_)) = (args.diamond, &args.constructor_types) else {
            return Ok(false);
        };
        if self.diagnostics.is_none() || self.probing_types {
            return Err("diamond cannot have explicit constructor type arguments".into());
        }
        // javac names the class as a member of the qualifier's type.
        let declared = class.declaration_type();
        let outer = qualifier
            .zip(class.outer_instance())
            .and_then(|(q, outer)| types::as_super(self.classes, q, outer).ok().flatten());
        let ty = match outer {
            Some(outer @ (Type::Parameterized(..) | Type::Member(..))) => {
                let inner = match declared {
                    Type::Member(_, inner) => inner,
                    other => Box::new(other),
                };
                Type::Member(Box::new(outer), inner)
            }
            _ => declared,
        };
        let printed = crate::diagnostics::TypePrinter::new(self.classes).print(&ty);
        self.case_error(
            offset,
            BodyError::Invocation(format!(
                "compiler.err.cant.apply.diamond.1: {printed}, (compiler.misc.diamond.and.explicit.params: {printed})"
            )),
        )?;
        Ok(true)
    }

    fn reject_nongeneric_diamond(
        &mut self,
        class: &Class,
        args: &InvocationArgs,
        receiver: Option<&Type>,
        anonymous: Option<&Class>,
    ) -> Result<bool> {
        let Some(offset) = args.diamond else {
            return Ok(false);
        };
        if class
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<'))
        {
            return Ok(false);
        }
        let outer = if let Some(name) = class.enclosing_member_type() {
            let lexical;
            let receiver = if let Some(receiver) = receiver {
                Some(receiver)
            } else if let Some((scope, _)) = self.enclosing_instance_from(class, false)? {
                lexical = self.lexical_instance_type(scope)?;
                Some(&lexical)
            } else {
                None
            };
            receiver
                .map(|ty| types::as_super(self.classes, ty, name))
                .transpose()?
                .flatten()
        } else {
            None
        };
        let raw_outer = if let Some(Type::Object(name)) = &outer {
            self.classes.class_parameters(name)? != ClassParameters::None
        } else {
            false
        };
        let leaf = Type::Object(class.name.clone().into());
        let owner = match outer {
            Some(outer @ (Type::Parameterized(..) | Type::Member(..))) => {
                Type::Member(outer.into(), leaf.into())
            }
            _ => leaf,
        };
        let error = if anonymous.is_some() && self.classes.source_level < 9 {
            BodyError::AnonymousDiamondSource(owner)
        } else {
            BodyError::NonGenericDiamond(owner)
        };
        self.attribution_error(offset, error);
        if raw_outer {
            self.raw_enclosing_type(args.offset);
        }
        self.diagnose_argument_expressions(&args.values, false);
        if let Some(anon) = anonymous {
            if class.flags & INTERFACE != 0
                && receiver.is_none()
                && let Some(sites) = &anon.hierarchy_sites
            {
                self.attribution_error(
                    sites.start,
                    BodyError::Invocation("compiler.err.no.intf.expected.here".into()),
                );
            }
            for method in &anon.methods {
                if method.flags & PRIVATE == 0
                    && !method.name.starts_with('<')
                    && let Some(span) = method.source_span.as_deref()
                {
                    let (offset, key) = invalid_override(method, span.name);
                    self.attribution_error(offset, BodyError::MethodDeclaration(key.into()));
                }
            }
        }
        Ok(true)
    }

    fn rejected_diamond(
        &mut self,
        owner: &Class,
        target: Option<&Type>,
        args: &InvocationArgs,
        message: String,
    ) -> Result<Type> {
        // javac's diamondContext reports check-phase failures at the type application.
        let site = if message
            .starts_with("compiler.err.prob.found.req: (compiler.misc.cant.apply.diamond.1:")
        {
            args.diamond.unwrap_or(args.offset)
        } else {
            args.offset
        };
        self.case_error(site, BodyError::Invocation(message))?;
        self.diagnose_argument_expressions(&args.values, false);
        self.failed_value_site = Some(args.offset);
        self.code.op(0x01, 1);
        Ok(target
            .filter(|t| t.reference() && **t != Type::Wildcard)
            .cloned()
            .unwrap_or_else(|| Type::Object(owner.name.clone().into())))
    }

    /// javac's ArgumentAttr attributes method invocations and diamond allocations speculatively
    /// and reports their errors when it checks or recovers the call, after the other arguments.
    /// `starts` holds where each argument's diagnostics begin.
    fn defer_argument_diagnostics(&mut self, args: &[Expr], starts: &[usize]) {
        let Some(errors) = self.diagnostics.as_deref_mut() else {
            return;
        };
        let (Some(&first), true) = (starts.first(), starts.len() == args.len()) else {
            return;
        };
        let end = |i: usize| starts.get(i + 1).copied().unwrap_or(errors.len());
        if (0..args.len()).any(|i| starts[i] > end(i)) {
            return;
        }
        let moves = (0..args.len()).any(|i| {
            late_argument(&args[i])
                && starts[i] < end(i)
                && (i + 1..args.len()).any(|j| standalone_argument(&args[j]) && starts[j] < end(j))
        });
        if !moves {
            return;
        }
        let ends: Vec<_> = (0..args.len()).map(end).collect();
        let mut tail: Vec<_> = errors.drain(first..).map(Some).collect();
        for pass in [false, true] {
            for i in (0..args.len()).filter(|&i| late_argument(&args[i]) == pass) {
                errors.extend(
                    tail[starts[i] - first..ends[i] - first]
                        .iter_mut()
                        .filter_map(Option::take),
                );
            }
        }
    }

    fn diagnose_argument_expressions(&mut self, args: &[Expr], probing_types: bool) -> bool {
        self.diagnose_argument_values(args, probing_types, None)
    }

    fn diagnose_argument_values(&mut self, args: &[Expr], probing_types: bool, condition: Option<usize>) -> bool {
        let raw = self.diagnostics.is_some();
        if !raw && (self.probing_types || !self.pool.emitting) {
            return false;
        }
        let before = self
            .diagnostics
            .as_ref()
            .map_or_else(|| self.classes.plain_attr.borrow().len(), |d| d.len());
        let mut diagnostics = vec![];
        let mut starts = vec![];
        for arg in args {
            starts.push(diagnostics.len());
            let mut pool = Pool::default();
            pool.emitting = !raw;
            let mut probe = self.type_probe(&mut pool);
            probe.probing_types = probing_types;
            if !probing_types { probe.final_locals.clone_from(&self.final_locals); }
            probe.argument_warnings = self.pool.emitting && !self.probing_types;
            probe.diagnostics = raw.then_some(&mut diagnostics);
            let check = |ctx: &mut Context<'_, '_>| match condition {
                Some(at) => ctx.condition_jumps_at(arg, false, Some(at)).map(|_| ()),
                None => ctx.expr(arg).map(|_| ()),
            };
            if raw {
                if let Expr::Lambda(lambda) = arg {
                    probe.recover_lambda_body(lambda, &[]);
                } else {
                    let _ = check(&mut probe);
                }
            } else {
                let saved = self.classes.plain_failure.take();
                let result = check(&mut probe);
                if let Some((offset, error)) = self.classes.plain_failure.replace(saved)
                    && result.is_err()
                {
                    self.classes
                        .plain_attr
                        .borrow_mut()
                        .push((offset, Some(offset), error));
                }
            }
            self.finals = probe.finals;
        }
        if let Some(errors) = &mut self.diagnostics {
            let start = errors.len();
            let mut kept = vec![];
            for (i, error) in diagnostics.into_iter().enumerate() {
                let arg = starts.iter().rposition(|&s| s <= i).unwrap_or_default();
                if !matches!(error.kind, BodyError::UnexpectedFunctional(_)) {
                    kept.push(arg);
                    errors.push(error);
                }
            }
            let starts: Vec<_> = (0..args.len())
                .map(|a| start + kept.partition_point(|&k| k < a))
                .collect();
            self.defer_argument_diagnostics(args, &starts);
            let errors = self.diagnostics.as_deref().unwrap();
            errors.len() != before
        } else {
            self.classes.plain_attr.borrow().len() != before
        }
    }

    fn reject_wildcard_creation(
        &mut self,
        ty: &Type,
        args: &InvocationArgs,
        anonymous: Option<&Class>,
    ) -> Result<bool> {
        let Some((site, wildcard)) = args.type_arguments.zip(ty.direct_wildcard()) else {
            return Ok(false);
        };
        self.report_body_error(site, BodyError::ExactTypeRequired(wildcard.clone()))?;
        self.diagnose_argument_expressions(&args.values, true);
        if let Some(class) = anonymous
            && let Some(sites) = &class.hierarchy_sites
        {
            let error = if class.interfaces.is_empty() {
                BodyError::ExactTypeRequired(wildcard.clone())
            } else {
                BodyError::Invocation("compiler.err.no.intf.expected.here".into())
            };
            self.report_body_error(sites.start, error)?;
        }
        self.code.op(0x01, 1);
        Ok(true)
    }

    fn new_object(
        &mut self,
        owner: &Type,
        args: &InvocationArgs,
        target: Option<&Type>,
        annotations: &[Annotation],
    ) -> Result<Type> {
        let name = owner
            .class_name()
            .ok_or("expected a class to instantiate")?;
        if self.classes.recover_missing && self.classes.find(&name)?.is_none() {
            self.diagnose_argument_expressions(&args.values, false);
            self.failed_value_site = Some(args.offset);
            let ty = target
                .filter(|ty| **ty != Type::Wildcard)
                .unwrap_or(&Type::Null);
            self.code.default_value(ty);
            return Ok(ty.clone());
        }
        if self.reject_wildcard_creation(owner, args, None)? {
            return Ok(Type::Null);
        }
        if args.diamond.is_some()
            && let Some(class) = self.classes.find(&name)?
        {
            let enclosing = match owner {
                Type::Member(outer, _) => Some(outer.as_ref()),
                _ => None,
            };
            if self.reject_nongeneric_diamond(class, args, enclosing, None)? {
                self.code.op(0x01, 1);
                return Ok(Type::Null);
            }
            if self.reject_explicit_diamond(class, args, None)? {
                self.code.op(0x01, 1);
                return Ok(target.filter(|t| t.reference()).unwrap_or(owner).clone());
            }
        }
        let diamond = if args.diamond.is_some() {
            let class = self.classes.get(&name)?;
            let enclosing = match owner {
                Type::Member(outer, _) => Some(outer.as_ref()),
                _ => None,
            };
            let target = target.filter(|t| **t != Type::Wildcard && t.reference());
            let inference_target = match (enclosing, target) {
                (Some(outer), Some(Type::Member(expected, leaf)))
                    if !types::assignable(self.classes, outer, expected)? =>
                {
                    Some(leaf.as_ref())
                }
                _ => target,
            };
            match infer::diamond(self, class, enclosing, inference_target, args, false) {
                Ok(inferred) => inferred,
                Err(message) => return self.rejected_diamond(class, target, args, message),
            }
        } else {
            None
        };
        let constructor = diamond.as_ref().and_then(|d| d.constructor.clone());
        let unchecked = constructor.as_ref().is_some_and(|c| c.unchecked);
        // javac gives a diamond without an applicable constructor an erroneous type.
        let failed_diamond = args.diamond.is_some() && diamond.is_none();
        let inferred;
        let expected = match owner {
            Type::Object(_) => {
                let target = target.map(|t| match t {
                    Type::Member(..) => t,
                    Type::Parameterized(_, args) if args.iter().all(|arg| {
                        matches!(arg, Type::Extends(bound) | Type::Super(bound) if **bound == Type::Wildcard)
                    }) => &Type::Wildcard,
                    Type::Parameterized(..) => t,
                    _ => &Type::Wildcard,
                });
                inferred = diamond.map(|d| d.ty);
                inferred.as_ref().or(target)
            }
            Type::Member(outer, _) if args.diamond.is_some() => {
                inferred = diamond.map(|d| Type::Member(outer.clone(), Box::new(d.ty)));
                inferred
                    .as_ref()
                    .or_else(|| {
                        target.filter(|t| {
                            matches!(t, Type::Member(parent, _) if parent == outer)
                                && t.class_name() == owner.class_name()
                        })
                    })
                    .or(Some(owner))
            }
            Type::Parameterized(..) | Type::Member(..) => {
                match args.type_arguments {
                    Some(at) => self.check_declared_type(owner, Some(TypeUseSite::At(at)))?,
                    // javac checks none of the type arguments of an implied qualifier.
                    None => self.check_declared_type(&unqualified(owner), None)?,
                }
                Some(owner)
            }
            _ => return Err("expected a class to instantiate".into()),
        };
        if let Some(types) = &args.constructor_types {
            self.instruction_annotations(&types.annotations)?;
        }
        self.instruction_annotations(annotations)?;
        let before = self.diagnostic_count();
        let mut constructed = self.construct(&name, args, false, expected, None, constructor)?;
        if unchecked {
            // JLS 15.9.3: an unchecked constructor invocation has the erased class type.
            constructed = constructed.erased();
        }
        if failed_diamond && self.diagnostic_count() > before {
            self.failed_value_site = Some(args.offset);
        }
        if self.pool.emitting
            && let Some(site) = args.diamond
        {
            crate::lint::identity::target(self.classes, &constructed, site);
        }
        if self.observe == Some(args.offset) {
            self.observed = Some(constructed.clone());
        }
        Ok(constructed)
    }
    fn constructor_call(&mut self, owner: &Class, method: &Method) -> Result<(String, i32)> {
        for c in owner.local_captures() {
            self.load_captured(c)?;
        }
        self.constructor_target(owner, method)
    }
    fn constructor_target(&mut self, owner: &Class, method: &Method) -> Result<(String, i32)> {
        let slots = method.parameter_slots()
            + i32::from(owner.outer_instance().is_some())
            + owner
                .local_captures()
                .map(|c| c.field.ty.width())
                .sum::<i32>();
        if self.pool.emitting
            && let Some((bridge, index)) =
                protected::constructor_bridge(self.class, owner, method, self.classes)?
        {
            self.code.constructor_access(&owner.name, index);
            Ok((bridge, slots + 1))
        } else {
            Ok((owner.binary_descriptor(method), slots))
        }
    }

    fn construct(
        &mut self,
        name: &str,
        args: &InvocationArgs,
        enum_constant: bool,
        target: Option<&Type>,
        qualifier: Option<(Code, Type)>,
        constructor: Option<infer::DiamondConstructor>,
    ) -> Result<Type> {
        let owner = self.named_class(name)?;
        if self.crosses_static_member(owner, self.lexical_method.flags & STATIC != 0)? {
            self.case_error(
                args.offset,
                BodyError::LocalInStatic(owner.local.as_ref().unwrap().name.clone()),
            )?;
            self.diagnose_argument_expressions(&args.values, false);
            self.code.op(0x01, 1);
            return Ok(Type::Object(name.into()));
        }
        if owner.flags & 0x0600 != 0 || (owner.flags & ENUM != 0 && !enum_constant) {
            if owner.flags & 0x0600 != 0 && self.diagnostics.is_some() && !self.probing_types {
                let name = self.classes.symbol_name(&owner.name);
                self.case_error(
                    args.offset,
                    BodyError::Invocation(format!(
                        "compiler.err.abstract.cant.be.instantiated: {name}"
                    )),
                )?;
                self.code.op(0x01, 1);
                // Like javac's erroneous type, the failed allocation takes its expected type.
                return Ok(target
                    .filter(|t| matches!(t, Type::Parameterized(..) | Type::Member(..)))
                    .cloned()
                    .unwrap_or_else(|| Type::Object(owner.name.clone().into())));
            }
            if self.diagnostics.is_some() && !self.probing_types {
                self.diagnose_argument_expressions(&args.values, false);
                self.case_error(
                    args.offset,
                    BodyError::Invocation("compiler.err.enum.cant.be.instantiated".into()),
                )?;
                self.code.op(0x01, 1);
                return Ok(Type::Object(owner.name.clone().into()));
            }
            return Err(format!("cannot instantiate {}", owner.name));
        }
        // javac's `resolveImplicitThis` when the enclosing instance is the object still under
        // construction.
        if qualifier.is_none() && self.uninitialized_enclosing_instance(owner)? {
            self.case_error(args.offset, BodyError::BeforeConstructor("this".into()))?;
            self.code.op(0x01, 1);
            return Ok(Type::Object(owner.name.clone().into()));
        }
        let inferred = target
            .map(|t| generics::constructed_type(self.classes, owner, t))
            .transpose()?;
        let receiver = match &inferred {
            Some(t @ (Type::Parameterized(..) | Type::Member(..))) => Some(t),
            Some(_) => Some(&Type::Wildcard),
            None => None,
        };
        let raw = match &qualifier {
            _ if receiver.is_some() => false,
            Some((_, ty)) => self.raw_qualifier(owner, ty)?,
            // The created type has kept a parameterized enclosing type.
            None => true,
        };
        let Some(mut candidates) = self.constructor_candidates(
            owner,
            receiver,
            &args.values,
            args.constructor_types.as_deref(),
            Some(args.offset),
            calls::ConstructorUse::New {
                diamond: args.diamond.is_some(),
                raw,
            },
        )?
        else {
            self.code.op(0x01, 1);
            return Ok(inferred.unwrap_or_else(|| Type::Object(name.into())));
        };
        if let Some(choice) = constructor {
            self.select_diamond_constructor(owner, &mut candidates, &choice, None, args.offset)?;
        }
        let Some((method, actual)) = self.allocation_arguments(
            &owner.name,
            owner,
            receiver,
            &mut candidates,
            args,
            match qualifier {
                Some((code, ty)) => AllocationOuter::Qualified(code, ty),
                None => AllocationOuter::Enclosing,
            },
        )?
        else {
            return Ok(inferred.unwrap_or_else(|| Type::Object(name.into())));
        };
        let (desc, slots) = self.constructor_call(owner, method)?;
        let index = self.pool.method(&owner.name, "<init>", &desc);
        self.code.indexed(0xb7, index, -slots - 1);
        self.note_missing_parameters(method.method, owner, Some(args.offset))?;
        if generics::needs_diamond(owner, receiver) {
            return generics::diamond_from_arguments(
                self.classes,
                owner,
                receiver,
                method,
                &actual,
            )
            .ok_or_else(|| msg!("compiler.err.cant.apply.diamond", owner.name));
        }
        Ok(inferred.unwrap_or_else(|| Type::Object(owner.name.clone().into())))
    }
    fn instruction_annotations(
        &mut self,
        annotations: &[crate::annotation::Annotation],
    ) -> Result<()> {
        self.code.annotate_instruction(
            annotations,
            self.pool,
            AnnotationScope::new(self.class, self.method.flags),
            self.classes,
        )
    }

    fn redundant_cast(&self, source: &Type, target: &Type, site: CastSite) {
        if source == target
            && types::capture_at(self.classes, source.clone(), CaptureSite::Offset(site.cast))
                == *target
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset: site.cast,
                    kind: crate::lint::WarningKind::RedundantCast(target.clone(), site.end, crate::lint::WarningScopes::body(self.class, self.lexical_method)),
                });
        }
    }

    fn cast_operand(
        &mut self,
        expr: &Expr,
        target: &Type,
        site: CastSite,
        annotations: &[Annotation],
    ) -> Result<(Type, Option<Type>)> {
        let operand = CastOperand::default();
        let context = CallContext::Cast(target, &operand);
        let source = if target.reference() {
            self.deferring_read(expr, |s| s.invocation_expr(expr, context))?
        } else {
            self.invocation_expr(expr, context)?
        };
        if self.pool.emitting
            && self.classes.lint_cast
            && annotations.is_empty()
            && !operand.polymorphic.get()
        {
            self.redundant_cast(&source, target, site);
        }
        Ok((
            source,
            operand
                .erased
                .take()
                .or_else(|| self.take_erased_read(expr).map(|r| r.descriptor)),
        ))
    }

    fn array_initializer(
        &mut self,
        ty: &Type,
        values: &[Expr],
        positions: &[usize],
        offset: Option<usize>,
    ) -> Result<()> {
        let Type::Array(element, _) = ty else {
            return Err("expected an array".into());
        };
        self.code.integer(values.len() as i32, self.pool);
        self.code.new_array(&ty.descriptor(), self.pool)?;
        for (index, v) in values.iter().enumerate() {
            if v.branches_on_stack() {
                self.code.op(0x59, 1);
                self.code.integer(index as i32, self.pool);
                let array = Held::Value(ty.clone());
                self.code
                    .hold_below(vec![array.clone(), array, Held::Value(Type::Int)])?;
                let value = self.attribution_at(offset, |ctx| {
                    ctx.checked_assignment_at(v, element, positions.get(index).copied())
                });
                self.code.release(3);
                value?;
            } else {
                self.code.op(0x59, 1);
                self.code.integer(index as i32, self.pool);
                self.attribution_at(offset, |ctx| {
                    ctx.checked_assignment_at(v, element, positions.get(index).copied())
                })?;
            }
            self.code.array_store(element);
        }
        Ok(())
    }

    fn expr(&mut self, expr: &Expr) -> Result<Type> {
        crate::check_stack();
        let operands = self.code.operands();
        let result = match self.typing_key(expr) {
            Some(key) => self.typed_once(key, |s| {
                let ty = s.computed_expr(expr)?;
                s.keep_conditions(expr, key);
                Ok(ty)
            }),
            None => self.computed_expr(expr),
        };
        self.report_passed_bad_class(bad_class_site(expr))?;
        self.recover_missing_class(result, expr, CallContext::Infer, operands)
    }

    /// javac's `attribTree` reports a class that cannot be completed at the innermost tree.
    fn report_passed_bad_class(&mut self, site: Option<usize>) -> Result<()> {
        if !self.probing_types
            && self.pool.emitting
            && let Some(site) = site.or(self.attribution_site)
            && let Some(name) = self.classes.take_passed_bad_class()
        {
            self.case_error(site, BodyError::BadClass(name))?;
        }
        Ok(())
    }

    fn computed_expr(&mut self, expr: &Expr) -> Result<Type> {
        if let Some(scope) = self.start_binding_root(expr) {
            let ty = self.computed_expr(expr);
            self.end_bindings(scope);
            return ty;
        }
        let value = if expr.operation_site().is_some() {
            self.constant_without_lint(expr)?
        } else {
            None
        };
        let Some(value) = value.filter(|v| !matches!(v, crate::constant::Constant::Text(_))) else {
            return self.unfolded_expr(expr);
        };
        self.folded_numeric_expr(expr, value)
    }

    /// Ends the scope of the bindings that javac declares in a `LetExpr`. Its `endScopes` reads
    /// the position if one has an open range.
    fn end_bindings(&mut self, scope: usize) {
        // Gen loads the value of a `LetExpr`, so it folds no conversion of a constant.
        self.code.forget_constant_push();
        if self.placeholder_open(scope) {
            self.code.resolve_pending();
        }
        self.truncate_locals(scope);
    }

    // Keep the temporary Code buffers off the recursive path for nonconstants.
    #[inline(never)]
    fn folded_numeric_expr(&mut self, expr: &Expr, value: crate::constant::Constant) -> Result<Type> {
        // javac's `Gen.genExpr` loads a constant expression's value. Compile the operation only
        // for its diagnostics.
        let outer = std::mem::take(&mut self.code);
        let result = self.unfolded_expr(expr);
        let code = std::mem::replace(&mut self.code, outer);
        self.code.keep_class_references(&code);
        let ty = result?;
        if !(!ty.reference()
            && ty != Type::Void
            && self.code.numeric_constant(value, &ty, self.pool))
        {
            self.code.default_value(&ty);
        }
        self.code.max_locals = self.code.max_locals.max(code.max_locals);
        Ok(ty)
    }

    fn binary_value(
        &mut self,
        lhs: Type,
        op: BinaryOp,
        rhs: &Expr,
        site: OperatorSite,
        compound: bool,
    ) -> Result<Type> {
        if op == BinaryOp::Add {
            return self.add_value(lhs, rhs, site, compound);
        }
        let promotes = !matches!(op, BinaryOp::Shift(_));
        let (left, declared_right) = self.binary_operands(
            lhs.clone(),
            rhs,
            promotes.then_some(site.right),
            |ctx, left, right| {
                let left = ctx.unbox_operand(left)?;
                Ok(if promotes {
                    ctx.promote_left(&left, right)
                } else {
                    left
                })
            },
        )?;
        self.start_value(&declared_right, None, rhs, Some(site.right));
        let right = self.unbox_operand(&declared_right)?;
        if !operators::OperatorKind::of(op).accepts(&left, &right) {
            self.note_failed_operand(rhs, site.right);
            let recovery = self.reject_binary(
                op.symbol(),
                site.operator,
                [
                    operators::Operand {
                        declared: &lhs,
                        stacked: &left,
                        offset: site.left,
                    },
                    operators::Operand {
                        declared: &declared_right,
                        stacked: &right,
                        offset: site.right,
                    },
                ],
                compound,
            )?;
            self.code.default_value(&recovery);
            return Ok(recovery);
        }
        let offset = site.right;
        if self.classes.lint_divzero
            && self.pool.emitting
            && matches!(op, BinaryOp::Div | BinaryOp::Rem)
            && left.numeric()
            && left.numeric_kind() <= 1
            && right.numeric()
            && right.numeric_kind() <= 1
            && let Some(value) = self.constant(rhs)?
            && (value.as_int() == Some(0) || matches!(value, crate::constant::Constant::Long(0)))
        {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset,
                    kind: crate::lint::WarningKind::DivisionByZero,
                });
        }
        let opcode = match op {
            BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => {
                let opcode = match op {
                    BinaryOp::BitAnd => 0x7e,
                    BinaryOp::BitOr => 0x80,
                    _ => 0x82,
                };
                if left == Type::Boolean && right == Type::Boolean {
                    self.code.op(opcode, -1);
                    return Ok(Type::Boolean);
                }
                opcode
            }
            BinaryOp::Sub => 0x64,
            BinaryOp::Mul => 0x68,
            BinaryOp::Div => 0x6c,
            BinaryOp::Rem => 0x70,
            BinaryOp::Shift(shift) => return self.shift_value(left, shift, right),
            BinaryOp::Add => unreachable!(),
        };
        self.arithmetic(&left, &right, opcode)
    }

    fn shift_value(&mut self, left: Type, op: Shift, right: Type) -> Result<Type> {
        self.convert_numeric(&right, &Type::Int);
        let opcode = match op {
            Shift::Left => 0x78,
            Shift::Right => 0x7a,
            Shift::UnsignedRight => 0x7c,
        };
        self.code.op(opcode + left.numeric_kind(), -1);
        Ok(if left == Type::Long {
            Type::Long
        } else {
            Type::Int
        })
    }
    fn convert_numeric(&mut self, from: &Type, to: &Type) {
        if from.numeric_kind() != to.numeric_kind()
            && let Some(value) = self.code.take_constant_push()
        {
            let ty = value.ty();
            if self.code.numeric_constant(value.clone(), to, self.pool) {
                return;
            }
            self.code.numeric_constant(value, &ty, self.pool);
        }
        let opcode = match (from.numeric_kind(), to.numeric_kind()) {
            (0, 1) => 0x85,
            (0, 2) => 0x86,
            (0, 3) => 0x87,
            (1, 0) => 0x88,
            (1, 2) => 0x89,
            (1, 3) => 0x8a,
            (2, 0) => 0x8b,
            (2, 1) => 0x8c,
            (2, 3) => 0x8d,
            (3, 0) => 0x8e,
            (3, 1) => 0x8f,
            (3, 2) => 0x90,
            _ => return,
        };
        self.code.op(opcode, to.width() - from.width());
    }
    fn promote(&mut self, left: &Type, right: &Type) -> Result<Type> {
        if !left.numeric() || !right.numeric() {
            return Err("expected numeric operands".into());
        }
        let kind = left.numeric_kind().max(right.numeric_kind());
        let target = [Type::Int, Type::Long, Type::Float, Type::Double][kind as usize].clone();
        if left.numeric_kind() < kind {
            let slot = self.scratch_slot();
            self.code.store(slot, right)?;
            self.convert_numeric(left, &target);
            self.code.load(slot, right)?;
        }
        self.convert_numeric(right, &target);
        Ok(target)
    }
    /// Converts the stacked left operand to the promoted type before the right one is evaluated,
    /// as javac's `Gen.visitBinary` does.
    fn promote_left(&mut self, left: &Type, right: &Type) -> Type {
        let right = types::unboxed(right).unwrap_or_else(|| right.clone());
        if !left.numeric() || !right.numeric() || left.numeric_kind() >= right.numeric_kind() {
            return left.clone();
        }
        let target = [Type::Int, Type::Long, Type::Float, Type::Double]
            [right.numeric_kind() as usize]
            .clone();
        self.convert_numeric(left, &target);
        target
    }
    fn arithmetic(&mut self, left: &Type, right: &Type, opcode: u8) -> Result<Type> {
        let ty = self.promote(left, right)?;
        self.code.op(opcode + ty.numeric_kind(), -ty.width());
        Ok(ty)
    }
    fn declare_local(&mut self, local: &LocalDecl, ty: &Type, initialized: bool) -> Result<usize> {
        // An inferred type is not validated.
        if local.ty.is_some() {
            self.check_declared_type(ty, Some(TypeUseSite::At(local.name_offset)))?;
        }
        self.declare_checked_local(local, ty, initialized)
    }
    fn declare_checked_local(
        &mut self,
        local: &LocalDecl,
        ty: &Type,
        initialized: bool,
    ) -> Result<usize> {
        self.check_unique_local(&local.name, Some(local.name_offset), false)?;
        Ok(self.push_declared_local(local, ty, initialized))
    }
    fn push_declared_local(&mut self, local: &LocalDecl, ty: &Type, initialized: bool) -> usize {
        let annotated;
        let ty = if local.ty.is_some() && !local.annotations.is_empty() {
            annotated =
                crate::annotation::annotate_type(self.classes, ty, &local.annotations, false);
            &annotated
        } else {
            ty
        };
        let slot = self.push_local(&local.name, ty);
        if local.erroneous_type {
            self.mark_erroneous_local(self.locals.len() - 1);
        }
        if !initialized {
            self.finals.unassigned.insert(local.name.clone());
            self.finals.local_writes.remove(&local.name);
        }
        if local.readonly {
            let error = if initialized {
                AssignmentError::FinalLocal
            } else {
                AssignmentError::AlreadyAssigned
            };
            self.final_locals
                .insert(local.name.clone(), (self.loops.len(), error));
            if initialized {
                self.finals.local_writes.insert(local.name.clone());
            }
        }
        self.share_address(local.name_offset, &local.name);
        slot
    }
    fn check_binding(&mut self, local: &LocalDecl) -> Result<()> {
        if local.name == "_" {
            return Ok(());
        }
        self.check_unique_local(&local.name, Some(local.name_offset), true)
    }
    /// Stores a pattern variable approved by `check_binding`.
    fn store_binding(&mut self, local: &LocalDecl, ty: &Type) -> Result<()> {
        self.pending_alias = self.hoisted_slot(local.name_offset);
        let slot = self.push_declared_local(local, ty, true);
        self.declared_bindings
            .insert(local.name_offset, (ty.clone(), slot));
        self.match_bindings.insert(self.locals.len() - 1);
        // A `var` component of a type that doesn't resolve has javac's type none.
        if local.ty.is_none()
            && self.classes.recover_missing
            && let Some(name) = ty.class_name()
            && self.classes.find(&name)?.is_none()
        {
            self.mark_none_local(self.locals.len() - 1);
        }
        self.store_declared_local(local, ty, true, slot, self.locals.len())
    }
    fn warn_inferred_type(&self, ty: &Type, offset: usize) -> Result<()> {
        if !self.pool.emitting || self.probing_types {
            return Ok(());
        }
        if let Some(name) = ty.declared_name()
            && (self.classes.compiler_level >= 23 || crate::lint::api::maybe_proprietary(name))
            && let Some(class) = self.classes.find(name)?
        {
            crate::lint::api::inferred(self.classes, self.class, class, offset);
        }
        match ty {
            Type::Array(element, _) | Type::Extends(element) | Type::Super(element) => {
                self.warn_inferred_type(element, offset)?
            }
            Type::Parameterized(_, args) => {
                for arg in args {
                    self.warn_inferred_type(arg, offset)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn store_local(&mut self, local: &LocalDecl, ty: &Type, initialized: bool) -> Result<()> {
        if local.ty.is_none() {
            self.warn_inferred_type(ty, local.type_offset)?;
        }
        let slot = self.declare_local(local, ty, initialized)?;
        self.store_declared_local(local, ty, initialized, slot, self.locals.len())
    }

    fn store_declared_local(
        &mut self,
        local: &LocalDecl,
        ty: &Type,
        initialized: bool,
        slot: usize,
        depth: usize,
    ) -> Result<()> {
        let line = self.code.pending_line();
        let max_stack = self.code.max_stack;
        let blank_default = (!initialized && local.ty.is_some()).then(|| {
            // javac's `addLocalVar` resolves pending jumps, but starts no line.
            self.code.set_pending_line(None);
            if self.code.jumps_pending() {
                self.code.resolve_pending();
            }
            let at = self.code.position();
            self.code.default_value(ty);
            at
        });
        self.code.store(slot, ty)?;
        if blank_default.is_some() {
            // `blank_scope` removes the default.
            self.code.max_stack = max_stack;
            self.code.set_pending_line(line);
        }
        if initialized && self.classes.debug.vars {
            self.code.start_local(depth, slot, &local.name, ty);
        }
        if !local.annotations.is_empty() || !initialized {
            self.scoped_locals.push(ScopedLocal {
                depth,
                start: self.code.position(),
                slot,
                declaration: local.clone(),
                blank_default,
                unassigned_at: self.code.position(),
            });
        }
        Ok(())
    }
    fn close_scoped_locals(&mut self, scope: usize) -> Result<()> {
        let keep = self
            .scoped_locals
            .iter()
            .rposition(|local| local.depth <= scope);
        self.finish_scoped_locals(keep.map_or(0, |index| index + 1))
    }
    fn finish_scoped_locals(&mut self, keep: usize) -> Result<()> {
        while self.scoped_locals.len() > keep {
            let local = self.scoped_locals.pop().unwrap();
            if let Some(default) = local.blank_default {
                self.code.blank_scope(
                    default..local.start,
                    local.slot,
                    self.frame_slot(local.depth - 1),
                    self.classes.debug.vars || !local.declaration.annotations.is_empty(),
                );
                if self.classes.debug.vars {
                    let ty = local
                        .declaration
                        .ty
                        .as_ref()
                        .expect("blank local requires a type");
                    self.code
                        .local_range(local.start, local.slot, &local.declaration.name, ty);
                }
            }
            if !local.declaration.annotations.is_empty() {
                self.code.annotate_local(
                    &local.declaration,
                    (local.start, local.slot),
                    classfile::LocalTarget::Variable,
                    self.pool,
                    AnnotationScope::new(self.class, self.method.flags),
                    self.classes,
                )?;
            }
        }
        Ok(())
    }
    /// Whether this is a field initializer or initializer block, outside lambdas.
    fn in_initializer(&self) -> bool {
        self.method.name == "<init>"
            && (self.in_initializer_block || self.initializing_field.is_some())
    }
    /// Initializers compile in a constructor, but its parameters are not in scope there.
    fn final_parameter(&self, name: &str) -> bool {
        self.method.final_params.contains(name) && !self.in_initializer()
    }
    fn check_local_write(&mut self, name: &str, offset: Option<usize>) -> Result<()> {
        let name = &*self.local_key(name);
        if let Some(sites) = self.lambda_inputs.get_mut(name) {
            if let Some(&(_, error)) = self.final_locals.get(name) {
                // A dead arm of the lambda starts with every variable unassigned.
                if !self.finals.dead
                    || !matches!(error, AssignmentError::AlreadyAssigned)
                    || !self.finals.local_writes.insert(name.into())
                {
                    return self.assignment_error(error, name, offset);
                }
            }
            sites.extend(offset.map(|p| (p, CaptureKind::Lambda)));
            self.lambda_input_writes.extend(offset);
            self.reassigned.insert(name.into());
            return Ok(());
        }
        if self.final_parameter(name) {
            self.assignment_error(AssignmentError::FinalParameter, name, offset)
        } else if self.resources.iter().any(|r| {
            r.resource_name.as_deref() == Some(name)
                && r.resource_slot() == self.slot(name).map(|(slot, _)| slot)
        }) {
            self.assignment_error(AssignmentError::Resource, name, offset)
        } else {
            self.record_write(name, offset)?;
            self.share_state(name);
            Ok(())
        }
    }
    fn check_blank_field_write(&mut self, name: &str, offset: Option<usize>) -> Result<()> {
        // A compact constructor's own field assignments were already rejected by attribution.
        if offset.is_none()
            && self
                .method
                .source_span
                .as_deref()
                .is_some_and(|s| s.compact_constructor)
        {
            return Ok(());
        }
        if self.finals.possible.contains(name) {
            self.assignment_error(AssignmentError::AlreadyAssigned, name, offset)?;
        } else {
            self.final_write_sites.push(FinalWriteSite {
                in_ended_loop: false,
                field: true,
                name: name.into(),
                offset,
                first_repeating_loop: self.finals.first_repeating_loop,
            });
        }
        Ok(())
    }
    fn record_write(&mut self, name: &str, offset: Option<usize>) -> Result<()> {
        let blank_final = matches!(
            self.final_locals.get(name),
            Some((_, AssignmentError::AlreadyAssigned))
        );
        // Attr rejects a write to any other final local, whatever its state.
        if let Some(&(_, error)) = self.final_locals.get(name)
            && !blank_final
        {
            return self.assignment_error(error, name, offset);
        }
        // In dead code a write leaves a local effectively final: it was unassigned until then.
        let dead = self.finals.dead && !self.final_locals.contains_key(name);
        let first = (self.finals.unassigned.contains(name) || blank_final || dead)
            && self.finals.local_writes.insert(name.to_owned());
        // javac's `isAssignableAsBlankFinal` is false for all variables of a compact constructor.
        if blank_final && offset.is_some() && self.in_compact_constructor() {
            return self.assignment_error(AssignmentError::FinalLocal, name, offset);
        }
        if first && !blank_final {
            self.first_writes
                .push((name.to_owned(), self.next_loop, self.finals.first_repeating_loop));
        }
        if blank_final && first {
            self.final_write_sites.push(FinalWriteSite {
                in_ended_loop: false,
                field: false,
                name: name.into(),
                offset,
                first_repeating_loop: self.finals.first_repeating_loop,
            });
        }
        if first {
            // A dead arm starts with every variable definitely assigned.
            if !self.finals.unassigned.contains(name) {
                return Ok(());
            }
            for writes in &mut self.protected_writes {
                writes.local_writes.insert(name.to_owned());
            }
            return Ok(());
        }
        if let Some(&(_, error)) = self.final_locals.get(name) {
            return self.assignment_error(error, name, offset);
        }
        self.mark_reassigned(name)
    }

    fn capture_error(&mut self, name: &str, kind: CaptureKind, offset: usize) -> Result<()> {
        let name = local_classes::variable_name(name);
        self.flow_issue(
            Some(offset),
            BodyError::InvalidCapture(kind, name.into()),
            || kind.message(name, false),
        )
    }

    fn mark_reassigned(&mut self, name: &str) -> Result<()> {
        let name = &*self.local_key(name);
        self.reassigned.insert(name.into());
        if let Some(sites) = self.capture_uses.remove(name) {
            for (offset, kind) in sites {
                self.capture_error(name, kind, offset)?;
            }
        }
        Ok(())
    }

    fn remember_capture(
        &mut self,
        name: &str,
        sites: impl Iterator<Item = (usize, CaptureKind)>,
    ) -> Result<()> {
        let name = &*self.local_key(name);
        if let Some(input) = self.lambda_inputs.get_mut(name) {
            input.extend(sites);
        } else if self.reassigned.contains(name) {
            for (offset, kind) in sites {
                self.capture_error(name, kind, offset)?;
            }
        } else {
            self.capture_uses
                .entry(name.into())
                .or_default()
                .extend(sites);
        }
        Ok(())
    }

    /// Pushes an array and an index. Returns the element's type and the array's on the stack.
    fn array_index(
        &mut self,
        base: &Expr,
        index: &Expr,
        site: usize,
    ) -> Result<Option<(Type, Type)>> {
        self.array_address(base, index, site, None)
    }
    /// With `parts`, a boxed element's array and index become `LvalPart`s like javac's
    /// `Lower.abstractLval`.
    fn array_address(
        &mut self,
        base: &Expr,
        index: &Expr,
        site: usize,
        parts: Option<&mut Vec<updates::LvalPart>>,
    ) -> Result<Option<(Type, Type)>> {
        let start = self.code.position();
        let line = self.code.pending_line();
        let array = self.expr(base)?;
        let stack = self.code.stack_type(&array);
        let element = match &array {
            Type::Array(element, _) => element.as_ref(),
            Type::Error(_) => {
                self.discard(&array);
                self.checked_index(index)?;
                self.discard(&Type::Int);
                return Ok(None);
            }
            Type::Null if self.discard_failed_value(base, &array) => {
                self.checked_index(index)?;
                self.discard(&Type::Int);
                return Ok(None);
            }
            _ => {
                if !self.classes.missing_type(&array) {
                    self.report_body_error(site, BodyError::ArrayRequired(array.clone()))?;
                }
                self.discard(&array);
                self.checked_index(index)?;
                self.discard(&Type::Int);
                return Ok(None);
            }
        };
        if let Some(parts) = parts
            && types::unboxed(element).is_some()
            && let Some(array_part) = self.abstract_rval(base, start, &array)?
        {
            let whole = self.tree_start(base);
            if matches!(array_part, updates::LvalPart::Temp(..)) {
                self.code.begin_line_at(start, line, self.line_at(whole));
            }
            let start = self.code.position();
            if !self.kept_rval(index) {
                self.source_line(whole);
            }
            let line = self.code.pending_line();
            let actual = self.checked_index(index)?;
            let converted = (actual != Type::Int && !self.kept_rval(index))
                .then(|| self.tree_start(index))
                .flatten();
            self.code.begin_line_at(start, line, self.line_at(converted));
            if let Some(index_part) = self.abstract_rval(index, start, &Type::Int)? {
                self.parts_start = (self.code.position(), converted);
                array_part.load(self)?;
                index_part.load(self)?;
                parts.extend([array_part, index_part]);
                return Ok(Some((element.clone(), stack)));
            }
            return Err("index expression left no value".into());
        }
        if index.branches_on_stack() {
            self.code.hold_below(vec![Held::Value(stack.clone())])?;
            let value = self.checked_index(index);
            self.code.release(1);
            value?;
        } else {
            self.checked_index(index)?;
        }
        Ok(Some((element.clone(), stack)))
    }
    fn class_literal_target(&mut self, lhs: &Expr, offset: usize) -> Result<Type> {
        let ty = self.expr(lhs)?;
        self.attribution_error(
            offset,
            BodyError::Assignment(AssignmentError::FinalStatic, "class".into()),
        );
        Ok(ty)
    }

    fn early_assignment_site(
        &self,
        receiver: Option<&Expr>,
        name: &str,
        offset: Option<usize>,
    ) -> Option<usize> {
        if !self.before_super || self.classes.compiler_level < 23 || self.lambda_site.is_some() {
            return None;
        }
        match receiver {
            Some(Expr::This(pos) | Expr::Super(None, pos)) => Some(*pos),
            Some(Expr::EnclosingThis(owner, pos) | Expr::Super(Some(owner), pos))
                if *owner == self.class.name =>
            {
                Some(*pos)
            }
            None if self
                .class
                .fields
                .iter()
                .any(|f| f.name == name && f.flags & STATIC == 0) =>
            {
                offset
            }
            _ => None,
        }
    }

    fn assignment(&mut self, lhs: &Expr, rhs: &LocatedExpr, site: Option<usize>) -> Result<Type> {
        if let Expr::ClassLiteral(_, Some(offset)) = lhs {
            let ty = self.class_literal_target(lhs, *offset)?;
            self.code.op(0x57, -1);
            self.located_assignment(rhs, &ty)?;
            if site.is_none() {
                self.code.op(0x57, -1);
            }
            return Ok(ty);
        }
        let keep = site.is_some();
        if let Expr::Index(base, index, site) = lhs {
            let Some((element, array)) = self.array_index(base, index, *site)? else {
                self.check_erroneous_initializer(&rhs.expr)?;
                if keep {
                    self.code.default_value(&Type::Null);
                }
                return Ok(Type::Null);
            };
            if rhs.expr.branches_on_stack() {
                self.code
                    .hold_below(vec![Held::Value(array), Held::Value(Type::Int)])?;
                let value = self.located_assignment(rhs, &element);
                self.code.release(2);
                value?;
            } else {
                self.located_assignment(rhs, &element)?;
            }
            if keep {
                self.code.op(
                    if element.width() == 2 { 0x5e } else { 0x5b },
                    element.width(),
                );
            }
            self.code.array_store(&element);
            return Ok(element);
        }
        if let Expr::Name(name, _) = lhs
            && self.slot(name).is_none()
            && self.inferring_reference(name)?
        {
            let ty = self.expr(&rhs.expr)?;
            if !keep && ty.width() > 0 {
                self.code
                    .op(if ty.width() == 2 { 0x58 } else { 0x57 }, -ty.width());
            }
            return Ok(ty);
        }
        // javac's CaptureAnalyzer scans the value before `letInit` checks a local target.
        let local = matches!(lhs, Expr::Name(name, _) if self.slot(name).is_some());
        if !local {
            self.guard_assignment(lhs, Some(&rhs.expr))?;
        }
        let (receiver, name) = match lhs {
            Expr::Name(name, _) => {
                if let Some((slot, ty)) = self.slot(name) {
                    let name = &*self.local_key(name);
                    // AssignAnalyzer checks a blank final after the right side.
                    let blank_final = !self.lambda_inputs.contains_key(name)
                        && !self.erroneous_local(name)
                        && matches!(
                            self.final_locals.get(name),
                            Some((_, AssignmentError::AlreadyAssigned))
                        );
                    if !blank_final {
                        self.check_local_write(name, lhs.member_offset())?;
                    }
                    let writes = self.first_writes.len();
                    if self.erroneous_local(name) {
                        self.check_erroneous_initializer(&rhs.expr)?;
                        self.guard_assignment(lhs, Some(&rhs.expr))?;
                        if keep {
                            self.code.default_value(&Type::Null);
                        }
                        self.failed_value_site = site;
                        return Ok(Type::Error(None));
                    }
                    self.located_assignment(rhs, &ty)?;
                    self.guard_assignment(lhs, Some(&rhs.expr))?;
                    if blank_final {
                        self.check_local_write(name, lhs.member_offset())?;
                    } else if self.first_writes[writes..].iter().any(|(local, ..)| local == name) {
                        // AssignAnalyzer assigns the target after a right side that wrote it.
                        self.mark_reassigned(name)?;
                    }
                    self.finals.unassigned.remove(name);
                    self.share_state(name);
                    if keep {
                        self.code
                            .op(if ty.width() == 2 { 0x5c } else { 0x59 }, ty.width());
                    }
                    if self
                        .scoped_locals
                        .iter()
                        .any(|local| local.blank_default.is_some() && local.slot == slot)
                    {
                        self.code.blank_store(slot);
                    }
                    self.code.store(slot, &ty)?;
                    return Ok(ty);
                }
                (None, name)
            }
            Expr::Field(receiver, name, _) => (Some(receiver.as_ref()), name),
            _ => return Err("expected local or field on left side of assignment".into()),
        };
        let offset = lhs.member_offset();
        let early = self.early_assignment_site(receiver, name, offset);
        let feature_disabled = self.classes.source_level < 25 && !self.classes.preview;
        if let Some(pos) = early
            && feature_disabled
        {
            self.attribution_error(pos, BodyError::FlexibleConstructorsDisabled);
        }
        let before_super = self.before_super;
        if early.is_some() {
            self.before_super = false;
        }
        let target = self.field_access(receiver, name, offset, FieldUse::Write);
        self.before_super = before_super;
        let target = target?;
        let captured = target.capture();
        if let Some(c) = captured {
            self.capture_access(c, offset, true, false);
        }
        if matches!(target, Member::Missing) {
            if let Some(field) = self.inaccessible_write.take() {
                self.located_assignment(rhs, &field)?;
                if !keep && field.width() > 0 {
                    self.code
                        .op(if field.width() == 2 { 0x58 } else { 0x57 }, -field.width());
                }
                return Ok(field);
            }
            let ty = self.expr(&rhs.expr)?;
            self.failed_value_site = site;
            if !keep && ty.width() > 0 {
                self.code
                    .op(if ty.width() == 2 { 0x58 } else { 0x57 }, -ty.width());
            }
            return Ok(ty);
        }
        if matches!(target, Member::ArrayLength) {
            self.assignment_error(AssignmentError::FinalLocal, name, offset)?;
            self.code.op(0x57, -1);
            self.located_assignment(rhs, &Type::Int)?;
            if !keep {
                self.code.op(0x57, -1);
            }
            return Ok(Type::Int);
        }
        let (index, field, owner, value_type) = target.writable()?;
        let early_instance = early.is_some() && field.flags & STATIC == 0;
        let blank_final = captured.is_none() && self.blank_final_target(field, receiver, offset);
        if captured.is_none() && field.flags & FINAL != 0 && !blank_final {
            let error = if field.flags & STATIC != 0 {
                AssignmentError::FinalStatic
            } else {
                AssignmentError::FinalLocal
            };
            self.assignment_error(error, name, offset)?;
        } else if early_instance && let Some(site) = offset {
            if !self.class.fields.iter().any(|f| std::ptr::eq(f, field)) {
                self.attribution_error(site, BodyError::BeforeConstructor(name.clone()));
            } else if field.initializer.is_some() && (!feature_disabled || early != offset) {
                self.attribution_error(site, BodyError::InitializedBeforeConstructor(name.clone()));
            }
        }
        if matches!(index, FieldRef::Bridged(..)) {
            // Lower numbers the access method as it translates the left side.
            self.reserve_access(|ctx| {
                ctx.field_access_index(index, field, true);
            });
        }
        let stacked = if early_instance && rhs.expr.branches() {
            self.code.op(0x57, -1);
            let stacked = self.field_assignment_value(rhs, &value_type, &field.ty)?;
            self.code.op(0x2a, 1);
            self.code.move_receiver_below(&field.ty);
            stacked
        } else if field.flags & STATIC == 0 && rhs.expr.branches_on_stack() {
            self.code
                .hold_below(vec![Held::Value(Type::Object(owner.name.clone().into()))])?;
            let value = self.field_assignment_value(rhs, &value_type, &field.ty);
            self.code.release(1);
            value?
        } else {
            self.field_assignment_value(rhs, &value_type, &field.ty)?
        };
        if field.flags & FINAL != 0 {
            if blank_final {
                self.check_blank_field_write(name, offset)?;
            }
            // `AssignAnalyzer.uninit` leaves `uninitsTry` alone in a dead arm.
            let dead = self.finals.definite.contains(name);
            self.finals.record(name);
            for writes in self.protected_writes.iter_mut().filter(|_| !dead) {
                writes.possible.insert(name.clone());
            }
        }
        let bridged = matches!(index, FieldRef::Bridged(..));
        if keep && !bridged {
            let op = match (field.flags & STATIC != 0, field.ty.width()) {
                (true, 1) => 0x59,
                (true, _) => 0x5c,
                (false, 1) => 0x5a,
                (false, _) => 0x5d,
            };
            self.code.op(op, field.ty.width());
        }
        self.emit_field(index, field, true, offset);
        if bridged && !keep {
            self.discard(&field.ty);
        }
        let result = value_type.read_type();
        if keep && result.descriptor() != field.ty.descriptor() {
            self.read_cast(&result, &field.ty, site, None)?;
            if !bridged
                && let Some(read) = self.erased_read.as_mut().filter(|r| Some(r.offset) == site)
            {
                read.stacked = stacked;
            }
        }
        Ok(result)
    }
    fn initializer(&mut self, body: &[Statement], offset: usize, end: usize) -> Result<bool> {
        self.in_initializer_block = true;
        self.recovering = false;
        let lower = protected::enter_lower_member(self.classes, self.class, offset);
        let normal = self.handler_block(body, Some(end))?;
        drop(lower);
        self.in_initializer_block = false;
        // Code after an unreachable statement counts as reachable.
        let normal = normal || self.recovering;
        if !normal {
            self.flow_issue(Some(offset), BodyError::InitializerCompletion, || {
                msg!("compiler.err.initializer.must.be.able.to.complete.normally")
            })?;
        }
        Ok(normal)
    }

    fn invalid_exit(&mut self, offset: Option<usize>, key: &str, message: &str) -> Result<bool> {
        if self.probing_types {
            return Ok(false);
        }
        if let Some((errors, offset)) = self.diagnostics.as_deref_mut().zip(offset) {
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::Invocation(format!("compiler.err.{key}")),
            });
            Ok(false)
        } else {
            Err(message.into())
        }
    }
    fn unreachable_statement(&mut self, offset: Option<usize>) -> Result<()> {
        self.flow_issue(offset, BodyError::UnreachableStatement, || {
            msg!("compiler.err.unreachable.stmt")
        })
    }
    fn statements(&mut self, statements: &[Statement]) -> Result<bool> {
        let mut falls_through = true;
        let mut unreachable = false;
        let dead_code = self.dead_code;
        // Set by an earlier branch of the enclosing statement.
        let recovering = self.recovering;
        for (index, statement) in statements.iter().enumerate() {
            // javac adds a compact constructor's field assignments after flow analysis.
            if !falls_through
                && matches!(statement.kind, Stmt::Assign(..))
                && self
                    .method
                    .source_span
                    .as_ref()
                    .is_some_and(|s| s.compact_constructor && statement.offset == Some(s.name))
            {
                break;
            }
            let reachability = if !falls_through {
                self.dead_code = true;
                let first = match &statement.kind {
                    Stmt::Locals(locals) => locals.first().unwrap_or(statement),
                    _ => statement,
                };
                let offset = match &first.kind {
                    Stmt::Local(local, _) => Some(local.name_offset),
                    Stmt::StaticBlock(offset, ..) => Some(*offset),
                    Stmt::InitStatic(index, _) => self.class.fields[*index].offset,
                    _ => statement.offset,
                };
                if !unreachable {
                    // AssignAnalyzer's `markDead` makes every variable assigned in dead code.
                    let blank_fields = self
                        .class
                        .fields
                        .iter()
                        .filter(|f| self.tracks_final(f))
                        .map(|f| f.name.clone())
                        .collect::<Vec<_>>();
                    self.finals.dead = true;
                    self.finals.first_repeating_loop = self.next_loop;
                    self.finals.unassigned.clear();
                    self.finals.possible.clear();
                    self.finals.local_writes.clear();
                    self.finals.definite.extend(blank_fields);
                    self.join_dead_writes();
                }
                unreachable = true;
                if self.recovering {
                    Ok(())
                } else {
                    self.unreachable_statement(offset)
                }
            } else {
                Ok(())
            };
            let skipped = !falls_through && matches!(statement.kind, Stmt::Empty);
            let scope = self.locals.len();
            self.recovering = false;
            // javac's genStat skips statements that start in dead code.
            let result = if self.code.alive() {
                self.statement(statement)
            } else {
                self.ungenerated(|s| s.statement(statement))
            };
            self.recovering &= matches!(
                statement.kind,
                Stmt::Block(..)
                    | Stmt::DoWhile(..)
                    | Stmt::Finally(..)
                    | Stmt::If(..)
                    | Stmt::Labeled(..)
                    | Stmt::Resource(..)
                    | Stmt::Switch(..)
                    | Stmt::Synchronized(..)
                    | Stmt::Try(..)
            );
            self.reuse_addresses(statement, &statements[index + 1..], scope);
            falls_through = result? && !skipped;
            if falls_through {
                self.join_dead_writes();
            }
            reachability?;
        }
        self.close_numbered_block(statements);
        self.dead_code = dead_code;
        self.recovering |= recovering || unreachable && falls_through;
        if unreachable && falls_through {
            self.leave_dead_code();
        }
        Ok(falls_through
            && (!unreachable
                || self.lambda_site.is_some()
                || self
                    .inferred_returns
                    .as_ref()
                    .is_some_and(|r| r.mode == probes::ReturnMode::Shape)))
    }
    /// Like `block`, but a statement without return expressions that fails to attribute is
    /// skipped, as javac attributes the rest of a lambda body after an error.
    fn tolerant_block(&mut self, statements: &[Statement]) -> Result<bool> {
        let scope = self.locals.len();
        let mut falls_through = true;
        for statement in statements {
            let one = std::slice::from_ref(statement);
            let mut returns = vec![];
            specificity::return_expressions(one, &mut returns);
            let depth = self.code.stack_depth();
            match self.recovering_targets(|s| s.statements(one)) {
                Ok(flows) => falls_through = flows,
                Err(_) if returns.is_empty() => {
                    // A failed argument can leave a receiver or earlier
                    // operands on the probe stack. The next statement
                    // starts with the same depth as the skipped one.
                    self.code.set_depth(depth);
                }
                Err(error) => return Err(error),
            }
        }
        self.close_block(scope)?;
        Ok(falls_through)
    }
    fn block(&mut self, statements: &[Statement]) -> Result<bool> {
        let scope = self.locals.len();
        let falls_through = self.statements(statements)?;
        self.close_block(scope)?;
        Ok(falls_through)
    }
    /// Like `block`, for a block in javac's tree with its closing brace at `end`.
    fn block_to(&mut self, statements: &[Statement], end: Option<usize>) -> Result<bool> {
        let scope = self.locals.len();
        let falls_through = self.statements(statements)?;
        self.source_line(end);
        self.close_block(scope)?;
        self.code.set_pending_line(None);
        Ok(falls_through)
    }
    /// A block that TransPatterns gives its own MatchException handler: a `try` body or an
    /// initializer block.
    fn handler_block(&mut self, statements: &[Statement], end: Option<usize>) -> Result<bool> {
        let scope = self.locals.len();
        let enclosing = self.code.record_accessors.replace(Vec::new());
        let falls_through = self.statements(statements)?;
        self.source_line(end);
        self.close_block(scope)?;
        self.code.set_pending_line(None);
        self.finish_record_region(scope, falls_through)?;
        self.code.record_accessors = enclosing;
        Ok(falls_through)
    }
    /// Runs `f` in a new javac scope starting at `start` in `locals`.
    fn scoped<T>(&mut self, start: usize, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let outer = std::mem::replace(&mut self.binding_scope, start);
        let result = f(self);
        self.binding_scope = outer;
        result
    }
    /// Whether javac's `endScopes` reads the position for a local from `scope` on whose live range
    /// a store opened, which keeps a preceding `goto`.
    fn ends_open_range(&self, scope: usize, end: usize) -> bool {
        let opened = self.dead_locals.min(end);
        (scope.min(opened)..opened).any(|i| {
            // Declared around the scope.
            if self.alias_slot(i).is_some_and(|slot| slot < self.slots_before(scope)) {
                return false;
            }
            if self.hoisted(i) {
                return self.code.range_open(self.slot_at(i)) == Some(true);
            }
            let name = &self.locals[i].0;
            if name.starts_with('<') || self.virtual_locals.get(name) == Some(&i) {
                return false;
            }
            match self.scoped_locals.iter().rev().find(|l| l.depth == i + 1) {
                Some(local) if local.blank_default.is_some() => {
                    // Joining a path without the store closes the range.
                    if self.finals.unassigned.contains(name) {
                        self.code.jumps_pending()
                            && self.code.stores_since(local.unassigned_at, local.slot)
                    } else {
                        self.code.stores_since(local.start, local.slot)
                    }
                }
                Some(_) => true,
                None => self.code.range_open(self.slot_at(i)).unwrap_or(true),
            }
        })
    }
    fn close_block(&mut self, scope: usize) -> Result<()> {
        if self.ends_open_range(scope, self.locals.len()) {
            self.code.resolve_pending();
        }
        self.close_scoped_locals(scope)?;
        self.code.close_locals(scope);
        self.forget_aliases_from(scope);
        for (n, _) in self.locals.drain(scope..) {
            self.finals.unassigned.remove(&n);
        }
        self.close_hoisted_scopes();
        self.revive_locals(scope);
        Ok(())
    }
    /// Loop bindings remain visible after the loop, so hide the initializer variables instead.
    fn for_with_init(&mut self, statements: &[Statement]) -> Result<bool> {
        let (lp, init) = statements.split_last().expect("for has a loop");
        let scope = self.locals.len();
        self.statements(init)?;
        let inner = self.locals.len();
        let falls_through = self.statements(std::slice::from_ref(lp))?;
        if self.locals.len() == inner {
            self.close_block(scope)?;
            return Ok(falls_through);
        }
        if self.ends_open_range(scope, inner) {
            self.code.resolve_pending();
        }
        self.close_scoped_locals(scope)?;
        self.code.close_local_range(scope, inner);
        for (name, _) in &mut self.locals[scope..inner] {
            self.finals.unassigned.remove(name);
            *name = format!("{}for>", hoisting::PLACEHOLDER);
        }
        Ok(falls_through)
    }
    fn land(&mut self, branch: usize) -> Result<()> {
        // javac's `Code.resolve` drops a `goto` to the next instruction.
        if self.code.elide_goto(branch) {
            self.join_elided();
            return Ok(());
        }
        self.code.land(branch, self.frame_locals())
    }
    /// Emits a conditional jump.
    fn jump_if(&mut self, opcode: u8, delta: i32) -> usize {
        self.jump_if_within(opcode, delta, &[] as &[(usize, Type)])
    }
    /// Like `jump_if`, with javac's `let` temporaries in scope.
    fn jump_if_within(
        &mut self,
        opcode: u8,
        delta: i32,
        temps: &[(usize, impl std::borrow::Borrow<Type>)],
    ) -> usize {
        let jump = self.code.jump(opcode, delta);
        if self.code.wide() {
            let records = self.wide_records.iter().map(|(slot, ty)| (*slot, ty));
            let temps: Vec<_> = records
                .chain(temps.iter().map(|(slot, ty)| (*slot, ty.borrow())))
                .collect();
            let locals = primitive_tests::with_temps(self.frame_locals(), &temps);
            self.code.fall_through(locals, self.parameter_slots());
        }
        jump
    }
    fn join_elided(&mut self) {
        let locals = self.frame_locals();
        self.code.join(&locals);
    }
    /// javac's `Code.entryPoint` reads the position at the loop start.
    fn loop_head(&mut self) -> usize {
        self.code.resolve_pending();
        self.code.enter();
        self.code.mark(self.frame_locals())
    }
    /// javac resolves the back edge to the loop start, which fixes the position after it.
    fn back_edge(&mut self, head: usize) -> Result<()> {
        let alive = self.code.alive();
        let back = self.code.jump(0xa7, 0);
        self.code.patch_jump(back, head)?;
        if alive {
            self.code.fix_position();
        }
        Ok(())
    }
    fn jump_target(&self) -> JumpTarget {
        JumpTarget {
            exits: vec![],
            reachable_break: false,
            switch: false,
            finals: None,
            resources: self.resources.len(),
            tries: self.tries,
            yields: self.yields.len(),
        }
    }
    fn finish_break_target(&mut self, falls: bool) -> Result<bool> {
        let target = self.breaks.pop().unwrap();
        self.finish_jumps(target, falls)
    }
    fn finish_jumps(&mut self, target: JumpTarget, falls: bool) -> Result<bool> {
        self.land_all(target.exits)?;
        if let Some(state) = target.finals {
            if falls {
                self.finals.merge(state);
            } else {
                self.finals = state;
            }
            Ok(true)
        } else {
            Ok(falls)
        }
    }
    fn impossible_loop_exit(&mut self) {
        if self.lambda_site.is_some() && self.initializer_static.is_some() {
            self.finals = self.enter_condition_arm(Some(true), false);
        }
    }
    fn begin_loop_writes(&mut self) -> LoopWrites {
        let id = self.next_loop;
        self.next_loop += 1;
        LoopWrites {
            id,
            first_site: self.final_write_sites.len(),
            flow_errors: self.flow_errors,
            label_exits: self.labels.iter().map(|l| l.exit.exits.len()).collect(),
            continue_exits: self.loops.iter().map(|l| l.exits.len()).collect(),
            branch_exits: self.resources.iter().map(|r| r.pending_branches()).collect(),
            yield_exits: self.yields.iter().map(|y| y.exit_count()).collect(),
        }
    }
    fn end_loop_writes(&mut self, first: usize) {
        for site in &mut self.final_write_sites[first..] {
            site.in_ended_loop = true;
        }
    }
    fn repeated_write_error(&mut self, site: usize) -> Result<()> {
        let site = &self.final_write_sites[site];
        let error = if site.in_ended_loop {
            AssignmentError::AlreadyAssigned
        } else {
            AssignmentError::AssignedInLoop
        };
        let (name, offset) = (site.name.clone(), site.offset);
        self.assignment_error(error, &name, offset)
    }
    fn check_loop_backedge(&mut self, before: &HashSet<String>, writes: &LoopWrites) -> Result<()> {
        let written: Vec<String> = self
            .finals
            .local_writes
            .difference(before)
            .filter(|name| self.slot(name).is_some())
            .cloned()
            .collect();
        for name in &written {
            // The second pass only repeats a write outside code that is dead within the loop.
            let live = self.first_writes.iter().any(|(local, loops, dead_before)| {
                local == name && *loops > writes.id && *dead_before <= writes.id
            });
            if live
                && !self.final_locals.contains_key(name)
                && !self.cleared_in_loop(name, writes.id)
            {
                self.mark_reassigned(name)?;
            }
        }
        // AssignAnalyzer repeats a loop body only if the first pass reported nothing.
        let sites = if self.flow_errors == writes.flow_errors {
            self.repeat_loop_exits(&written, writes);
            writes.first_site..self.final_write_sites.len()
        } else {
            0..0
        };
        for i in sites {
            let site = &self.final_write_sites[i];
            let name = &site.name;
            if writes.id < site.first_repeating_loop {
                continue;
            }
            let repeats = if site.field {
                self.finals.possible.contains(name)
            } else {
                !before.contains(name)
                    && self.finals.local_writes.contains(name)
                    && self.slot(name).is_some()
                    && self
                        .final_locals
                        .get(name)
                        .is_some_and(|(depth, _)| *depth <= self.loops.len())
            };
            if repeats {
                self.repeated_write_error(i)?;
            }
        }
        Ok(())
    }
    /// The second pass leaves the loop through the same jumps, now with the writes of the first.
    fn repeat_loop_exits(&mut self, written: &[String], writes: &LoopWrites) {
        if written.is_empty() {
            return;
        }
        let labels = self
            .labels
            .iter_mut()
            .zip(writes.label_exits.iter())
            .filter(|(label, before)| label.exit.exits.len() > **before)
            .map(|(label, _)| &mut label.exit);
        let continues = self
            .loops
            .iter_mut()
            .zip(writes.continue_exits.iter())
            .filter(|(target, before)| target.exits.len() > **before)
            .map(|(target, _)| target);
        for target in self.breaks.last_mut().into_iter().chain(labels).chain(continues) {
            if let Some(exit) = &mut target.finals {
                exit.local_writes.extend(written.iter().cloned());
            }
        }
        for (cleanup, before) in self.resources.iter_mut().zip(writes.branch_exits.iter()) {
            cleanup.repeat_branches(*before, &written);
        }
        for (target, before) in self.yields.iter_mut().zip(writes.yield_exits.iter()) {
            if target.exit_count() > *before {
                target.repeat_exits(&written);
            }
        }
    }
    /// The second pass leaves the loop with the fields assigned after its abrupt body.
    fn repeat_field_exits(&mut self, fields: &[String], writes: &LoopWrites) {
        if fields.is_empty() || self.flow_errors != writes.flow_errors {
            return;
        }
        let labels = self
            .labels
            .iter_mut()
            .zip(writes.label_exits.iter())
            .filter(|(label, before)| label.exit.exits.len() > **before)
            .map(|(label, _)| &mut label.exit);
        for target in self.breaks.last_mut().into_iter().chain(labels) {
            if let Some(exit) = &mut target.finals {
                exit.possible.extend(fields.iter().cloned());
            }
        }
    }
    /// Whether a labeled or unlabeled `break` targets the loop now ending.
    fn loop_breaks(&self) -> bool {
        let loop_index = self.loops.len();
        self.breaks.last().unwrap().reachable_break
            || self
                .labels
                .last()
                .filter(|l| l.loop_index == Some(loop_index))
                .is_some_and(|l| l.exit.reachable_break)
    }
    /// Exposes condition bindings after the statement when the relevant path cannot complete
    /// normally.
    fn restore_bindings(&mut self, scope: usize, bindings: Vec<HiddenBinding>) {
        for (i, binding) in bindings.into_iter().enumerate() {
            self.pending_alias = binding.alias;
            let slot = self.push_local(&binding.name, &binding.ty);
            if self.classes.debug.vars {
                self.code
                    .start_local(scope + i + 1, slot, &binding.name, &binding.ty);
            }
            if let Some(readonly) = binding.readonly {
                self.final_locals.insert(binding.name.clone(), readonly);
                self.finals.local_writes.insert(binding.name.clone());
            }
            if let Some(captures) = binding.captures {
                self.capture_uses.insert(binding.name.clone(), captures);
            }
            if binding.reassigned {
                self.reassigned.insert(binding.name);
            }
        }
    }
    /// Makes the next local an alias of the slot the condition stored the binding in. Reserves
    /// the hoisted slots again if a scope inside javac's `LetExpr` dropped them.
    fn alias_declared_binding(&mut self, local: &LocalDecl) -> Option<Type> {
        let (ty, slot) = self.declared_bindings.get(&local.name_offset).cloned()?;
        self.hoisted_slot(local.name_offset);
        self.pending_alias = (slot != self.local_slots()).then_some(slot);
        Some(ty)
    }
    /// Declares pattern variables again where the condition introduces them, on javac's hoisted slots.
    fn push_outcome_bindings(&mut self, bindings: &[&LocalDecl], matched: bool) {
        for local in bindings {
            let Some(ty) = self.alias_declared_binding(local) else {
                continue;
            };
            let slot = self.push_declared_local(local, &ty, true);
            if matched {
                self.match_bindings.insert(self.locals.len() - 1);
            }
            if self.classes.debug.vars {
                self.code
                    .start_local(self.locals.len(), slot, &local.name, &ty);
            }
        }
    }
    /// Lands `jumps` with the frame of the arm where the condition's `bindings` hold.
    fn land_with_bindings(&mut self, jumps: Vec<usize>, bindings: &[&LocalDecl]) -> Result<()> {
        let scope = self.locals.len();
        for local in bindings {
            if let Some(ty) = self.alias_declared_binding(local) {
                self.push_local(&local.name, &ty);
            }
        }
        self.land_all(jumps)?;
        self.locals.truncate(scope);
        self.forget_aliases_from(scope);
        Ok(())
    }
    /// Removes condition bindings from scope while compiling branches where they are invisible.
    fn hide_bindings(&mut self, scope: usize) -> Vec<HiddenBinding> {
        self.match_bindings.retain(|&i| i < scope);
        let aliases: Vec<_> = (scope..self.locals.len())
            .map(|i| self.slot_aliases.get(&i).copied())
            .collect();
        self.forget_aliases_from(scope);
        self.locals
            .split_off(scope)
            .into_iter()
            .enumerate()
            .map(|(i, (name, ty))| HiddenBinding {
                alias: aliases[i],
                readonly: self.final_locals.remove(&name),
                captures: self.capture_uses.remove(&name),
                reassigned: self.reassigned.remove(&name),
                name,
                ty,
            })
            .collect()
    }
    /// javac attributes `for` loop updates before the body and analyzes their flow afterward.
    fn loop_body_and_updates(
        &mut self,
        body: &[Statement],
        updates: &[Statement],
        site: LoopSite,
    ) -> Result<bool> {
        let start = self.diagnostics.as_ref().map_or(0, |d| d.len());
        self.breaks.push(self.jump_target());
        self.loops.push(self.jump_target());
        // A block starts before its first statement.
        let falls = match body {
            [only] if only.offset == Some(site.body) => self.block(body)?,
            _ => self.branch_body(body)?,
        };
        let target = self.loops.pop().unwrap();
        let falls = self.finish_jumps(target, falls)?;
        let middle = self.diagnostics.as_ref().map_or(0, |d| d.len());
        if falls {
            self.block(updates)?;
        } else if !updates.is_empty() {
            self.unreached(|s| s.block(updates))?;
            self.unreached_class_bodies(dead_writes::update_operands(updates))?;
            self.leave_dead_code();
        }
        if let Some(diagnostics) = self.diagnostics.as_deref_mut() {
            let (flow, attribution): (Vec<_>, Vec<_>) = diagnostics
                .drain(middle..)
                .partition(|d| d.requires_flow_analysis());
            diagnostics.splice(start..start, attribution);
            diagnostics.extend(flow);
        }
        Ok(falls)
    }
    /// With `variable`, the body shares javac's block with the enhanced `for` variable, whose end
    /// resolves pending jumps. That block can have an end position.
    fn loop_body_in(
        &mut self,
        body: &[Statement],
        variable: Option<Option<usize>>,
    ) -> Result<bool> {
        self.breaks.push(self.jump_target());
        self.loops.push(self.jump_target());
        let scope = self.locals.len();
        let falls = self.branch_body(body)?;
        if let Some(end) = variable {
            self.source_line(end);
            self.code.resolve_pending();
            self.code.set_pending_line(None);
            self.close_scoped_locals(scope - 1)?;
            self.code.close_locals(scope - 1);
        }
        let target = self.loops.pop().unwrap();
        self.finish_jumps(target, falls)
    }
    /// javac's `visitForeachLoop` attributes a `var` element type as a synthetic type tree, so an
    /// inaccessible class in it is reported (without a position before JDK 22).
    fn check_foreach_var_access(&mut self, local: &LocalDecl, ty: &Type) -> Result<()> {
        if local.ty.is_none()
            && self.pool.emitting
            && !self.probing_types
            && let Some(error) = self.type_access_error(ty, TypeAccess::Inferred)?
        {
            let error = if self.classes.compiler_level <= 21 {
                BodyError::ImplicitParameterType(Box::new(error))
            } else {
                error
            };
            self.attribution_error(local.type_offset, error);
        }
        if local.ty.is_none() && ty.enclosed_by_variable(true) {
            self.raw_enclosing_type(local.type_offset);
        }
        // javac validates the type it gives an implicitly typed variable of the loop.
        if local.ty.is_none() && self.pool.emitting && !self.probing_types && self.variables_in_scope(ty) {
            let mut applications = vec![];
            outer_applications(ty, local.type_offset, &mut applications);
            let mut errors = vec![];
            let raw = self.diagnostics.is_some();
            validate_type(ty, self.classes, &mut applications.iter().peekable(), &mut raw.then_some(&mut errors))?;
            for error in errors {
                let kind = if self.classes.compiler_level <= 21 {
                    BodyError::ImplicitParameterType(Box::new(error.kind))
                } else {
                    error.kind
                };
                self.attribution_error(error.offset, kind);
            }
        }
        Ok(())
    }

    /// Whether the type variables of `ty` are declared in the classes around this one.
    fn variables_in_scope(&self, ty: &Type) -> bool {
        let mut visible = true;
        crate::syntax::map_variable_bounds(ty, &mut |_, bound| {
            visible &= bound.lexical_owner().is_some_and(|owner| {
                owner == &*self.class.name || self.lexically_encloses(owner).unwrap_or(false)
            });
            None
        });
        visible
    }

    fn raw_enclosing_type(&mut self, offset: usize) {
        let message = DeclarationError::RawEnclosingType.message(self.diagnostics.is_some());
        self.attribution_error(offset, BodyError::Invocation(message));
    }

    fn foreach_variable_type(&self, local: &LocalDecl, element: &Type) -> Type {
        match &local.ty {
            Some(ty) => ty.clone(),
            None => types::upward(self.classes, element.clone()),
        }
    }

    fn for_each(
        &mut self,
        local: &LocalDecl,
        iterable: &LocatedExpr,
        offset: Option<usize>,
        body: &[Statement],
        site: ForEachSite,
    ) -> Result<()> {
        let covered = self.coverage_start();
        self.source_line(Some(site.iterable));
        let scope = self.locals.len();
        let failed = self.failed_value_site;
        // javac declares `arr$` or `i$` before the expression that initializes it.
        self.reserve_slots(1);
        let array = self.materialized_expr(&iterable.expr);
        self.locals.truncate(scope);
        let array = array?;
        let mut array = self.captured_value(array, &iterable.expr);
        if let Type::Capture(c) = &array
            && matches!(c.upper, Type::Array(..))
        {
            array = c.unfolded().upper.clone();
        }
        let mut erroneous = self.failed_since(&array, failed)
            || self.classes.recover_missing
                && !matches!(array, Type::Array(..))
                && self.classes.erroneous_type(&array.erased())?;
        // javac's `visitForeachLoop`: `checkNonVoid` at the loop, then the type at the expression.
        if !erroneous
            && let Some(site) = iterable.offset
            && !matches!(array, Type::Array(..))
            && (array == Type::Void
                || !array.reference()
                || types::as_super(self.classes, &array, "java/lang/Iterable")?.is_none())
        {
            if array == Type::Void
                && let Some(offset) = offset
            {
                self.report_body_error(offset, BodyError::VoidNotAllowed)?;
            }
            self.report_body_error(site, BodyError::ForeachNotApplicable(array.capture_upper_bound()))?;
            match array.width() {
                0 => {}
                2 => self.code.op(0x58, -2),
                _ => self.code.op(0x57, -1),
            }
            self.code.op(0x01, 1);
            erroneous = true;
        }
        // An expression that already produced an error has javac's error type and is accepted as a
        // collection.
        if erroneous {
            let element = match &local.ty {
                Some(ty) => match types::wrapper(ty) {
                    Some((class, _)) => Type::Object(class.into()),
                    None => ty.clone(),
                },
                None => Type::Object("java/lang/Object".into()),
            };
            array = Type::Parameterized("java/lang/Iterable".into(), vec![element]);
        }
        let Type::Array(element, _) = &array else {
            return self.for_each_iterable(covered, iterable, &array, local, body, erroneous, site);
        };
        let ty = &self.foreach_variable_type(local, element);
        if !erroneous {
            self.check_foreach_var_access(local, ty)?;
        }
        // Like javac's Lower: `arr$ = expr, len$ = arr$.length, i$ = 0; i$ < len$; ++i$`.
        let stack = self.code.stack_type(&array);
        let array_slot = self.declare_validated(&format!("<array:{scope}>"), &stack)?;
        self.code.store(array_slot, &stack)?;
        self.cover_iterable(covered, iterable);
        self.source_line(Some(site.iterable));
        let length_slot = self.declare(&format!("<length:{scope}>"), &Type::Int)?;
        self.code.local(0x19, array_slot, 1)?;
        self.code.op(0xbe, 0);
        self.code.local(0x36, length_slot, -1)?;
        let index_slot = self.declare(&format!("<index:{scope}>"), &Type::Int)?;
        self.code.integer(0, self.pool);
        self.code.local(0x36, index_slot, -1)?;
        let head = self.loop_head();
        self.source_line(Some(site.iterable));
        self.code.local(0x15, index_slot, 1)?;
        self.code.local(0x15, length_slot, 1)?;
        let end = self.jump_if(0xa2, -2);
        self.code.local(0x19, array_slot, 1)?;
        self.code.local(0x15, index_slot, 1)?;
        self.code.array_load(element);
        if let Some(site) = iterable.offset {
            self.warn_assignment(element, ty, site, Some(&iterable.expr))?;
        }
        self.value_start = Some(site.iterable);
        self.convert_at(element, ty, iterable.offset, None)?;
        self.store_local(local, ty, true)?;
        let mut initial = self.finals.clone();
        let writes = self.begin_loop_writes();
        if self.loop_body_in(body, Some(None))? {
            self.check_loop_backedge(&initial.local_writes, &writes)?;
            // A field written before the back edge stays possibly assigned after the loop.
            initial.possible.extend(self.finals.possible.drain());
            self.source_line(Some(site.iterable));
            self.code.iinc(index_slot, 1)?;
            self.back_edge(head)?;
            // AssignAnalyzer leaves the loop with the body's assignments, unlike a `while`.
            self.before_for_each(local.name_offset, &mut initial);
            initial.local_writes.extend(self.finals.local_writes.drain());
        } else {
            self.check_dead_backedge(&initial.local_writes, &writes)?;
            self.before_for_each(local.name_offset, &mut initial);
            initial.keep_dead_writes(&self.take_dead_writes());
        }
        self.close_scoped_locals(scope)?;
        self.truncate_locals(scope);
        self.land(end)?;
        self.finals = initial;
        self.finish_for_each()
    }
    fn finish_for_each(&mut self) -> Result<()> {
        self.finish_break_target(true)?;
        // javac's `endScopes` for the loop's synthetic locals reads the position.
        self.code.resolve_pending();
        Ok(())
    }
    fn for_each_iterable(
        &mut self,
        covered: Option<coverage::CoverageStart>,
        iterable: &LocatedExpr,
        collection: &Type,
        local: &LocalDecl,
        body: &[Statement],
        erroneous: bool,
        lines: ForEachSite,
    ) -> Result<()> {
        if self.classes.compiler_level >= 23
            && self.pool.emitting
            && !self.probing_types
            && let Some(calls) = &self.classes.this_escape
        {
            calls
                .borrow_mut()
                .record_iterable(self.class, local.name_offset);
        }
        let element = match types::as_super(self.classes, collection, "java/lang/Iterable")? {
            Some(Type::Parameterized(_, args)) if args.len() == 1 => {
                args.into_iter().next().unwrap().read_type()
            }
            Some(Type::Object(_)) => Type::Object("java/lang/Object".into()),
            _ => return Err("for-each requires an array or Iterable".into()),
        };
        if let Some(site) = self.attribution_site
            && let Some(name) = self.classes.missing_class_of(&element)?
        {
            self.case_error(site, BodyError::BadClass(name))?;
        }
        let ty = &self.foreach_variable_type(local, &element);
        if !erroneous {
            self.check_foreach_var_access(local, ty)?;
        }
        let scope = self.locals.len();
        let iterator = Type::Object("java/util/Iterator".into());
        let slot = self.declare(&format!("<iterator:{scope}>"), &iterator)?;
        self.source_line(Some(lines.iterable));
        self.iterator_call(collection, erroneous)?;
        self.code.store(slot, &iterator)?;
        self.cover_iterable(covered, iterable);
        let head = self.loop_head();
        self.source_line(Some(lines.iterable));
        self.code.load(slot, &iterator)?;
        let has_next = self
            .pool
            .interface_method("java/util/Iterator", "hasNext", "()Z");
        self.code.invoke_interface(has_next, 0, 0)?;
        let end = self.jump_if(0x99, -1);
        self.code.load(slot, &iterator)?;
        let next = self
            .pool
            .interface_method("java/util/Iterator", "next", "()Ljava/lang/Object;");
        self.code.invoke_interface(next, 0, 0)?;
        let site = iterable.offset;
        if let Some(site) = site {
            self.warn_assignment(&element, ty, site, Some(&iterable.expr))?;
        }
        self.value_start = (!ty.reference()).then_some(lines.iterable);
        if !self.convertible(&element, ty, true)? {
            self.convert_at(&element, ty, site, None)?;
        } else if ty.reference() {
            // Iterator.next returns Object even when the source conversion
            // from a raw element to a parameterized loop variable is unchecked.
            if ty.erased() != Type::Object("java/lang/Object".into()) {
                self.checkcast(ty)?;
            }
        } else {
            self.checkcast(&element)?;
            self.convert(&element, ty)?;
        }
        self.store_local(local, ty, true)?;
        if erroneous && local.ty.is_none() {
            self.mark_erroneous_local(self.locals.len() - 1);
        }
        let mut initial = self.finals.clone();
        let writes = self.begin_loop_writes();
        if self.loop_body_in(body, Some(Some(lines.body_end)))? {
            self.check_loop_backedge(&initial.local_writes, &writes)?;
            // A field written before the back edge stays possibly assigned after the loop.
            initial.possible.extend(self.finals.possible.drain());
            self.back_edge(head)?;
            self.before_for_each(local.name_offset, &mut initial);
            initial.local_writes.extend(self.finals.local_writes.drain());
        } else {
            self.check_dead_backedge(&initial.local_writes, &writes)?;
            self.before_for_each(local.name_offset, &mut initial);
            initial.keep_dead_writes(&self.take_dead_writes());
        }
        self.close_scoped_locals(scope)?;
        self.truncate_locals(scope);
        self.land(end)?;
        self.finals = initial;
        self.finish_for_each()
    }
    /// Like javac's Lower, call `iterator()` as resolved in the erased collection type, which is
    /// also the call's binary qualifier.
    fn iterator_call(&mut self, collection: &Type, erroneous: bool) -> Result<()> {
        const ITERABLE: &str = "java/lang/Iterable";
        let mut site = match collection.erased() {
            Type::Object(name) if !erroneous => name,
            _ => ITERABLE.into(),
        };
        if !self.classes.is_subtype(&site, ITERABLE)? {
            self.checkcast(&Type::Object(ITERABLE.into()))?;
            site = ITERABLE.into();
        }
        let class = self.classes.get(&site)?;
        let candidates = self.lookup_candidates(class, Some(collection), "iterator", Some(0))?;
        let descriptor = candidates
            .iter()
            .find(|c| c.flags & STATIC == 0)
            .map_or_else(|| "()Ljava/util/Iterator;".into(), |c| c.descriptor());
        if class.flags & INTERFACE != 0 {
            let index = self.pool.interface_method(&site, "iterator", &descriptor);
            self.code.invoke_interface(index, 0, 0)
        } else {
            let index = self.pool.method(&site, "iterator", &descriptor);
            self.code.indexed(0xb6, index, 0);
            Ok(())
        }
    }
    fn check_declared_type(&mut self, ty: &Type, site: Option<TypeUseSite>) -> Result<()> {
        check_declared_type(
            ty,
            self.classes,
            self.class,
            site,
            self.diagnostics.as_deref_mut(),
        )
    }
    fn check_type_arguments(&mut self, types: &InvocationTypes) -> Result<()> {
        if self.probing_types {
            return Ok(());
        }
        let sites = types
            .sites
            .first()
            .zip(self.class.source.as_ref())
            .and_then(|(&at, source)| source.type_application(&TypeUseSite::Arguments(at)));
        let mut sites = sites.map_or(&[][..], |s| &s[..]).iter().peekable();
        for arg in &types.args {
            if sites.len() == 0 {
                check_type(arg, self.classes)?;
            } else {
                let mut diagnostics = self.diagnostics.as_deref_mut();
                validate_type(arg, self.classes, &mut sites, &mut diagnostics)?;
            }
        }
        Ok(())
    }
    fn primitive_pattern_error(&mut self, site: usize, error: BodyError) -> Result<()> {
        let error = if self.classes.compiler_level < 23
            || matches!(error, BodyError::TypeTestOperand(Type::Void))
        {
            error
        } else if self.primitive_tests_enabled() {
            self.primitive_pattern_site(site, site);
            return Ok(());
        } else {
            BodyError::PrimitivePatternsDisabled
        };
        self.attribution_error(site, error);
        Ok(())
    }

    fn type_test_value(&mut self, value: &Expr, site: usize) -> Result<Option<Type>> {
        let read = erasure::read_site(value);
        let saved = std::mem::replace(&mut self.type_test_read, read);
        self.type_test_declared = None;
        let source = self.expr(value);
        self.type_test_read = saved;
        let source = source?;
        // A test nested in the operand may have left its own read.
        self.type_test_source = (self.type_test_declared.take())
            .filter(|(site, _)| Some(*site) == read)
            .map(|(_, declared)| declared);
        self.type_test_erased = match &self.type_test_source {
            Some(declared) => !self.needless_checkcast(declared, &source)?,
            None => false,
        };
        if source.reference() {
            return Ok(Some(source));
        }
        self.primitive_pattern_error(site, BodyError::TypeTestOperand(source.clone()))?;
        if self.primitive_tests_enabled() && source != Type::Void {
            return Ok(Some(source));
        }
        self.discard(&source);
        self.code.default_value(&Type::Null);
        Ok(None)
    }

    fn legacy_pattern_feature(
        &mut self,
        bit: u8,
        feature: &'static str,
        since: u8,
        site: usize,
    ) -> Result<bool> {
        let reported = &self.classes.reported_pattern_features;
        if reported.get() & bit != 0 {
            return Ok(false);
        }
        if self.pool.emitting {
            reported.set(reported.get() | bit);
            let message =
                DeclarationError::Feature(feature, self.classes.source_level, since).message(true);
            self.case_error(site, BodyError::MethodDeclaration(message))?;
        }
        Ok(true)
    }

    fn type_test_operand(
        &mut self,
        value: &Expr,
        ty: &Type,
        binding: Option<&LocalDecl>,
        site: TypeTestSite,
    ) -> Result<Option<Type>> {
        let source = self
            .type_test_value(value, site.value)?
            .map(|source| match value {
                // `isCastable` finds the box below a captured operand's bound as declared, and a
                // conditional or switch is not captured.
                _ if !ty.reference() && matches!(source, Type::Capture(_)) => source,
                Expr::Conditional(..) | Expr::Switch(_) if !ty.reference() => source,
                _ => types::capture_conversion(self.classes, source, value),
            });
        if self.type_test_source.is_none() {
            self.type_test_source.clone_from(&source);
        }
        if self.classes.erroneous_type(ty)?
            || source.as_ref().is_some_and(|source| self.classes.missing_type(source))
        {
            return Ok(None);
        }
        let check = binding.map_or(site.operator, |local| local.name_offset);
        self.check_declared_type(ty, Some(TypeUseSite::At(check)))?;
        if let Some(local) = binding {
            self.check_binding(local)?;
        }
        if self.primitive_tests_enabled()
            && let Some(from) = &source
            && (!from.reference() || !ty.reference())
        {
            if !ty.reference() {
                self.primitive_pattern_site(site.target, site.value);
            }
            if let Some(error) = self.pattern_cast_error(from, ty, true)? {
                if !self.failed_value(value) && !erroneous_value(value, from) {
                    self.pattern_error(site.value, error)?;
                }
                self.discard(from);
                self.code.default_value(ty);
                return Ok(Some(ty.clone()));
            }
            if std::mem::take(&mut self.type_test_erased) && from.reference() && !ty.reference() {
                self.erased_primitive_operand(from, site.operator)?;
            }
            return Ok(source);
        }
        if !ty.reference() {
            self.primitive_pattern_error(
                site.target,
                BodyError::PrimitivePatternTarget(ty.clone()),
            )?;
            return Ok(None);
        }
        let legacy = if self.classes.source_level < 16
            && !types::local_cast_type(self.classes, ty)?
                .as_ref()
                .unwrap_or(ty)
                .reifiable()
        {
            Some((1, "reifiable.types.instanceof", 16))
        } else if binding.is_some()
            && self.classes.source_level < 21
            && let Some(source) = &source
            && types::assignable(self.classes, source, ty)?
        {
            Some((2, "unconditional.patterns.in.instanceof", 21))
        } else {
            None
        };
        if let Some((bit, feature, since)) = legacy
            && self.legacy_pattern_feature(bit, feature, since, site.operator)?
        {
            return Ok(None);
        }
        let Some(source) = source else {
            return Ok(None);
        };
        if self.failed_value(value) || erroneous_value(value, &source) {
            return Ok(None);
        }
        if !types::reference_cast(self.classes, &source, ty)? {
            self.case_error(site.value, BodyError::TypeMismatch(source, ty.clone()))?;
            return Ok(None);
        }
        if conversions::unchecked_cast(self, &source, ty)? {
            let mut printer = crate::diagnostics::TypePrinter::new(self.classes);
            let message = format!(
                "compiler.err.instanceof.reifiable.not.safe: {}, {}",
                printer.print(&source),
                printer.print(ty)
            );
            self.case_error(site.value, BodyError::MethodDeclaration(message))?;
        }
        Ok(None)
    }

    /// Starts the line of the temporary that TransPatterns gives the operand of `instanceof`,
    /// unless it is a local variable.
    fn start_pattern_operand(&mut self, value: &Expr, site: TypeTestSite) {
        let local = matches!(value, Expr::Name(name, _) if self.slot(name).is_some()
            || self.class.local_captures().any(|c| c.local == *name));
        if !local {
            self.source_line(Some(site.operator));
        }
    }

    fn pattern_jump(
        &mut self,
        value: &Expr,
        local: &LocalDecl,
        site: PatternSite,
    ) -> Result<Vec<usize>> {
        let ty = local.ty.as_ref().ok_or("expected a type pattern")?;
        if self.erroneous_type_pattern(value, site, local)? {
            if local.name != "_" {
                let value_type = local.binding_type().ok_or("expected a type pattern")?;
                self.code.default_value(&value_type);
                self.store_binding(local, &value_type)?;
                self.mark_erroneous_local(self.locals.len() - 1);
            }
            self.code.op(0x03, 1);
            return Ok(vec![self.jump_if(0x99, -1)]);
        }
        if let PatternSite::Instanceof(site) = site {
            self.start_pattern_operand(value, site);
        }
        let variable = matches!(value, Expr::Name(name, _) if self.slot(name).is_some());
        let covered = if variable { None } else { self.coverage_start() };
        // TransPatterns declares the binding and a temporary before the tested expression.
        let reserved = (local.name != "_" && !matches!(value, Expr::Name(..)) && value.branches())
            .then(|| {
                let hoisted = self.hoisted_slot(local.name_offset).is_some();
                self.reserve_slots(1 + if hoisted { 0 } else { ty.width() as usize })
            });
        let operand = self.type_test_operand(value, ty, Some(local), site.positions());
        if let Some(scope) = reserved {
            self.locals.truncate(scope);
        }
        if let Some(source) = operand? {
            // javac's TransPatterns tests a local without a temporary; Lower then copies it.
            let erased = self.erased_test.take();
            let operand = match value {
                _ if erased.is_some() => erased.as_ref().map(|(slot, _)| (*slot, source.clone())),
                Expr::Name(name, _) => self.slot(name).filter(|(_, t)| *t == source),
                _ => None,
            };
            let hoisted = self.hoisted_slot(local.name_offset).is_some();
            let mut next = self.scratch_slot() + if hoisted { 0 } else { ty.width() as usize };
            let current = match operand {
                Some((slot, _)) => slot,
                None => {
                    let slot = next;
                    next += source.width() as usize;
                    self.code.store(slot, &source)?;
                    self.code.load(slot, &source)?;
                    slot
                }
            };
            self.code.store(next, &source)?;
            let temps = [(current, source.clone()), (next, source.clone())];
            self.exactness_value(next, &source, ty, &temps)?;
            let mut misses = erased.map(|(_, misses)| misses).unwrap_or_default();
            misses.push(self.jump_if_within(0x99, -1, &[(current, &source)]));
            if local.name != "_" {
                self.source_line(Some(local.type_offset));
                self.primitive_binding_value(current, &source, ty)?;
                self.store_binding(local, ty)?;
            }
            return Ok(misses);
        }
        let class = ty.class_name().ok_or("pattern requires a reference type")?;
        if local.name == "_" {
            self.code.indexed(0xc1, self.pool.class(&class), 0);
            return Ok(vec![self.jump_if(0x99, -1)]);
        }
        let source = match value {
            Expr::Name(name, _) => self.slot(name).filter(|(_, ty)| ty.reference()),
            _ => None,
        };
        // TransPatterns tests any local variable without a temporary, so Lower reads a captured
        // one twice.
        let captured = source.is_none()
            && matches!(value, Expr::Name(name, _)
                if self.class.local_captures().any(|c| c.local == *name));
        let hoisted = self.hoisted_slot(local.name_offset).is_some();
        let temp = self.local_slots() + usize::from(!hoisted);
        // Gen loads the temporary of a constant expression as the constant.
        let text = match self.constant(value)? {
            Some(crate::constant::Constant::Text(text)) if source.is_none() && !captured => {
                Some(self.pool.string(&text))
            }
            _ => None,
        };
        let reload = |this: &mut Self| -> Result<()> {
            match text {
                Some(index) => this.code.ldc(index),
                None => this.code.local(0x19, temp, 1)?,
            }
            Ok(())
        };
        if source.is_none() && !captured {
            let object = || Type::Object("java/lang/Object".into());
            let stored = self.type_test_source.clone().unwrap_or_else(object);
            self.code.store(temp, &stored)?;
            if let Some(start) = covered {
                self.code.resolve_pending();
                let range = self.expression_range(value, Some(site.positions().value), true, true);
                self.cover_since(start, self.code.position(), range, coverage::STATEMENT);
            }
            reload(self)?;
        }
        self.code.indexed(0xc1, self.pool.class(&class), 0);
        // javac 21 compares a local variable's type before erasure, with all its bounds.
        let unerased = self.classes.compiler_level < 22 && (source.is_some() || captured);
        let stored = self.type_test_source.clone();
        let stored = stored.filter(|_| source.is_none() && !captured);
        let temps: Vec<_> = stored.iter().map(|ty| (temp, ty)).collect();
        let no = self.jump_if_within(0x99, -1, &temps);
        self.source_line(Some(local.type_offset));
        let tested = match source {
            Some((slot, source)) => {
                self.code.load(slot, &source)?;
                Some(source)
            }
            None if captured => Some(self.expr(value)?),
            None => {
                reload(self)?;
                self.type_test_source.take()
            }
        };
        // TransPatterns tests null as an Object and casts only where the type is not a subtype.
        let from = match tested {
            Some(Type::Null) | None => Type::Object("java/lang/Object".into()),
            Some(from) if unerased => from,
            Some(from) => from.erased(),
        };
        if !types::assignable(self.classes, &from, &ty.erased()).unwrap_or(false) {
            self.checkcast(ty)?;
        }
        self.store_binding(local, ty)?;
        Ok(vec![no])
    }
    fn boolean_value(&mut self, expr: &Expr) -> Result<Type> {
        if !self.code.empty_stack() {
            return Err("conditional expression requires an empty operand stack".into());
        }
        let scope = self.locals.len();
        let scoped_start = self.scoped_locals.len();
        let taken = false;
        if let Some(scope) = self.start_binding_root(expr) {
            let ty = self.boolean_value(expr);
            self.end_bindings(scope);
            return ty;
        }
        let branch = self.condition_jumps(expr, taken)?;
        if let Some(outcome) = self.false_outcome(expr) {
            *outcome = Some(branch.taken);
        } else {
            self.finals.merge(branch.taken);
        }
        // javac's `CondItem.load` pushes only the outcome of a decided condition.
        let decided = branch.jumps.is_empty();
        let end = if self.code.alive() {
            self.code.op(if taken { 0x03 } else { 0x04 }, 1);
            if decided { NO_JUMP } else { self.code.jump(0xa7, -1) }
        } else {
            NO_JUMP
        };
        self.finish_scoped_locals(scoped_start)?;
        self.truncate_locals(scope);
        if decided {
            if !self.code.alive() {
                self.code.skip_push(1);
            }
            return Ok(Type::Boolean);
        }
        self.code
            .finish_condition(branch.jumps, taken, end, self.frame_locals())?;
        Ok(Type::Boolean)
    }
    /// javac's `Lower.isTrue`/`isFalse`, which also folds `==` and `!=` of `null` and a literal.
    /// `start` is where `condition` starts with its parentheses.
    fn lowered_condition(
        &self,
        condition: &Expr,
        start: Option<usize>,
    ) -> Result<Option<bool>> {
        self.folded_boolean(condition, start, true)
    }

    /// Lower.visitAssert checks the translated expression's constant type. Unlike
    /// an if, it does not apply Lower.expValue to null comparisons.
    fn folded_boolean(
        &self,
        condition: &Expr,
        start: Option<usize>,
        fold_null: bool,
    ) -> Result<Option<bool>> {
        // A `LetExpr` has no constant type.
        if self.binding_root(condition.without_negations()) {
            return Ok(None);
        }
        Self::fold_boolean_with(
            condition,
            start,
            fold_null,
            &|e| self.constant(e),
            &|e| self.lowered_literal(e),
            &|e| self.droppable_arm(e),
        )
    }

    /// What Lower leaves of a conditional, `&&` or `||` with a constant condition.
    fn kept_arm<'e>(&self, expr: &'e Expr) -> Option<&'e Expr> {
        if let Expr::And(a, b, site) | Expr::Or(a, b, site) = expr {
            let value = self.lowered_condition(a, Some(site.left)).ok()??;
            return Some(if value == matches!(expr, Expr::And(..)) { b } else { a });
        }
        let Expr::Conditional(condition, yes, no, site) = expr else {
            return None;
        };
        let value = self.lowered_condition(condition, Some(site.start)).ok()??;
        let (arm, other) = if value { (yes, no) } else { (no, yes) };
        self.droppable_arm(other).then_some(arm)
    }

    /// The constant value of what Lower leaves of `expr`.
    fn kept_constant(&self, expr: &Expr) -> Result<Option<crate::constant::Constant>> {
        match self.constant(expr)? {
            None if let Some(arm) = self.kept_arm(expr) => {
                let Some(value) = self.kept_constant(arm)? else { return Ok(None) };
                Ok(self.probe_value_type(expr).and_then(|ty| value.cast(&ty)))
            }
            constant => Ok(constant),
        }
    }

    /// The position of what Lower leaves of `expr` if it replaces it.
    fn lowered_site(&self, expr: &Expr) -> Option<usize> {
        let arm = self.kept_arm(expr)?;
        self.lowered_site(arm).or_else(|| self.tree_site(arm)).or_else(|| {
            let Expr::Conditional(_, yes, _, sites) = expr else { return None };
            Some(sites.arms[usize::from(!std::ptr::eq(arm, &**yes))].position())
        })
    }

    /// Drops the classes of an arm that `Lower` drops.
    fn omit_dropped_arm(&mut self, arm: &Expr) {
        if self.classes.compiler_level <= 21 && !self.probing_types && self.pool.emitting {
            self.omit_dead_classes(&[Statement { offset: None, kind: Stmt::Eval(arm.clone()) }]);
        }
    }

    /// javac 22+'s `Lower.noClassDefIn` keeps an arm that declares a class.
    fn droppable_arm(&self, arm: &Expr) -> bool {
        let arm = || [Statement { offset: None, kind: Stmt::Eval(arm.clone()) }];
        match self.classes.compiler_level {
            ..=21 => true,
            22 | 23 => analyzers::declares_no_class(&arm()),
            _ => analyzers::declares_no_class_with_lambdas(&arm()),
        }
    }

    fn fold_boolean_with(
        condition: &Expr,
        start: Option<usize>,
        fold_null: bool,
        constant: &impl Fn(&Expr) -> Result<Option<crate::constant::Constant>>,
        literal: &impl Fn(&Expr) -> Result<bool>,
        droppable: &impl Fn(&Expr) -> bool,
    ) -> Result<Option<bool>> {
        let folded = Self::fold_boolean_or_null(condition, start, constant, literal, droppable)?;
        Ok(folded.and_then(|(value, null)| (fold_null || !null).then_some(value)))
    }

    /// Also returns whether the value is that of a null comparison.
    fn fold_boolean_or_null(
        condition: &Expr,
        start: Option<usize>,
        constant: &impl Fn(&Expr) -> Result<Option<crate::constant::Constant>>,
        literal: &impl Fn(&Expr) -> Result<bool>,
        droppable: &impl Fn(&Expr) -> bool,
    ) -> Result<Option<(bool, bool)>> {
        if let Some(crate::constant::Constant::Bool(value)) = constant(condition)? {
            return Ok(Some((value, false)));
        }
        if let Expr::And(a, b, site) | Expr::Or(a, b, site) = condition {
            let (left, right) = (Some(site.left), Some(site.right));
            let and = matches!(condition, Expr::And(..));
            return match Self::fold_boolean_or_null(a, left, constant, literal, droppable)? {
                Some((value, _)) if value == and => {
                    Self::fold_boolean_or_null(b, right, constant, literal, droppable)
                }
                kept => Ok(kept),
            };
        }
        if let Expr::Unary(UnaryOp::Not, value, site) = condition {
            // The type Lower gives `!` stays inside its parentheses.
            if start.is_some_and(|start| start != site.operator) {
                return Ok(None);
            }
            let start = Some(site.right);
            let value = Self::fold_boolean_with(value, start, false, constant, literal, droppable)?;
            return Ok(value.map(|value| (!value, false)));
        }
        if let Expr::Conditional(condition, yes, no, site) = condition
            && !matches!(**yes, Expr::Null)
            && !matches!(**no, Expr::Null)
        {
            let start = Some(site.start);
            return match Self::fold_boolean_or_null(condition, start, constant, literal, droppable)? {
                Some((value, _)) => {
                    let (arm, other) = if value { (yes, no) } else { (no, yes) };
                    if !droppable(other) {
                        return Ok(None);
                    }
                    let start = Some(site.arms[usize::from(!value)].start);
                    Self::fold_boolean_or_null(arm, start, constant, literal, droppable)
                }
                None => Ok(None),
            };
        }
        let Expr::Compare(a, op @ (Compare::Eq | Compare::Ne), b, _) = condition else {
            return Ok(None);
        };
        let eq = matches!(op, Compare::Eq);
        // Lower's `expValue` looks for an operand of the null type, such as `c ? null : null`.
        fn null_typed(expr: &Expr) -> bool {
            match expr {
                Expr::Null => true,
                Expr::Conditional(_, yes, no, _) => null_typed(yes) && null_typed(no),
                _ => false,
            }
        }
        let value = match (null_typed(a), null_typed(b)) {
            (true, true) => Some(eq),
            (true, false) if literal(b)? => Some(!eq),
            (false, true) if literal(a)? => Some(!eq),
            _ => None,
        };
        Ok(value.map(|value| (value, true)))
    }
    /// Whether `expr` is a literal after javac's `Lower.access`, which replaces a constant variable
    /// with its value when a nested class reads it by simple name from an enclosing scope.
    fn lowered_literal(&self, expr: &Expr) -> Result<bool> {
        Ok(match expr {
            Expr::String(_) => true,
            Expr::Name(name, _) if self.slot(name).is_none() => match self.lexical_field(name)? {
                Some(found)
                    if found.capture.is_none() && std::ptr::eq(found.receiver, self.class) =>
                {
                    false
                }
                _ => self.constant(expr)?.is_some(),
            },
            _ => false,
        })
    }
    /// Compiles a branch that javac's Lower drops when `pruned`, then removes its code.
    fn pruned_branch<T>(
        &mut self,
        pruned: bool,
        f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        if !pruned {
            return f(self);
        }
        let lambdas = self.pool.lambda_mark();
        let result = self.ungenerated(|s| {
            s.code.pruned += 1;
            f(s)
        });
        self.drop_pruned_lambdas(lambdas);
        result
    }
    /// Checks code that javac generates nothing for, in a buffer that is thrown away. Exits from
    /// it still carry their state.
    fn ungenerated<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.begin_ungenerated();
        let result = f(self);
        self.end_ungenerated();
        result
    }
    fn begin_ungenerated(&mut self) {
        let mut code = self.code.nested();
        code.set_alive(false);
        code.skipped += 1;
        self.ungenerated.push(Ungenerated {
            outer: std::mem::replace(&mut self.code, code),
            cleanups: self.resources.iter().map(|r| (r.gaps.len(), r.branches.len())).collect(),
            exits: self.exit_counts(),
            yields: self.yields.iter().map(|y| y.exit_counts()).collect(),
            scoped_locals: self.scoped_locals.len(),
            locals: self.locals.len(),
        });
    }
    fn end_ungenerated(&mut self) {
        let Ungenerated { outer, cleanups, exits, yields, scoped_locals, locals } =
            self.ungenerated.pop().unwrap();
        self.code = outer;
        self.scoped_locals.truncate(scoped_locals);
        if locals < self.locals.len() {
            self.dead_locals = self.dead_locals.min(locals);
        }
        let labels = self.labels.iter_mut().map(|l| &mut l.exit);
        let targets = self.loops.iter_mut().chain(&mut self.breaks).chain(labels);
        // After an error, loops and labels that were left early still are on the stacks.
        for (target, count) in targets.zip(exits) {
            target.exits.iter_mut().skip(count).for_each(|exit| *exit = NO_JUMP);
        }
        for (target, counts) in self.yields.iter_mut().zip(yields) {
            target.forget_jumps(counts);
        }
        for (cleanup, (gaps, branches)) in self.resources.iter_mut().zip(cleanups) {
            cleanup.gaps.truncate(gaps);
            for (_, edge, _) in cleanup.branches.iter_mut().skip(branches) {
                *edge = NO_JUMP;
            }
        }
    }
    fn exit_counts(&self) -> Vec<usize> {
        let labels = self.labels.iter().map(|l| &l.exit);
        self.loops.iter().chain(&self.breaks).chain(labels).map(|t| t.exits.len()).collect()
    }
    /// javac 24+ runs `LambdaToMethod` after `Lower`, so code `Lower` prunes has no lambdas.
    fn drop_pruned_lambdas(&mut self, mark: crate::classfile::LambdaMark) {
        if self.classes.compiler_level >= 24 {
            self.pool.drop_lambdas_since(mark);
        }
    }
    fn condition_jumps(&mut self, expr: &Expr, when_true: bool) -> Result<ConditionBranch> {
        self.condition_jumps_at(expr, when_true, None)
    }
    fn condition_jumps_at(
        &mut self,
        expr: &Expr,
        when_true: bool,
        offset: Option<usize>,
    ) -> Result<ConditionBranch> {
        let operand = std::mem::take(&mut self.operand_condition);
        let role = std::mem::take(&mut self.coverage_role);
        if self.binding_root(expr) {
            if role.flags != 0 {
                self.code.resolve_pending();
            }
            let start = self.coverage_here();
            if let Some(branch) = self.declared_condition(expr, when_true)? {
                self.cover_condition(start, expr, offset, when_true, &branch.jumps, role);
                return Ok(branch);
            }
        }
        let statement = std::mem::take(&mut self.lower_condition);
        if (statement || std::mem::take(&mut self.lower_conditional))
            && let Some(value) = self.lowered_condition(expr, None)?
        {
            // javac's Lower drops the condition. In an `if`, it also drops the untaken branch.
            let (branch, _) =
                self.nested_code(|s| s.condition_jumps_lowered(expr, when_true, offset, operand));
            let mut branch = branch?;
            self.coverage_moved = false;
            self.record_constant_classes(expr, true, strings::ConstantUse::Pruned)?;
            branch.jumps.clear();
            self.condition_goto = Some(value);
            if !statement && value == when_true {
                let start = self.coverage_here();
                branch.jumps.push(self.code.constant_goto());
                self.cover_lowered(start, expr, offset, when_true, &branch.jumps, role);
            }
            return Ok(branch);
        }
        if !self.classes.debug.coverage {
            return self.condition_jumps_lowered(expr, when_true, offset, operand);
        }
        if role.flags != 0 {
            self.code.resolve_pending();
        }
        let start = self.coverage_here();
        self.coverage_own = role;
        let branch = self.condition_jumps_lowered(expr, when_true, offset, operand)?;
        if !std::mem::take(&mut self.coverage_moved) {
            self.cover_condition(start, expr, offset, when_true, &branch.jumps, role);
        }
        Ok(branch)
    }
    /// Whether a conditional or switch without a target has type `Boolean`, so that Lower unboxes
    /// its result instead of each arm.
    fn boxed_condition(&self, expr: &Expr) -> bool {
        let mut null = false;
        let mut boolean = false;
        specificity::all_results(expr, &mut |e| {
            null |= matches!(e, Expr::Null);
            boolean |= matches!(e, Expr::Compare(..) | Expr::And(..) | Expr::Or(..)
                | Expr::Matches(..) | Expr::InstanceOf(..) | Expr::Unary(..));
            true
        });
        (null || !boolean)
            && self.probe_value_type(expr).map_or(null, |ty| {
                ty.reference() && types::unboxed(&ty) == Some(Type::Boolean)
            })
    }
    fn condition_jumps_lowered(
        &mut self,
        expr: &Expr,
        when_true: bool,
        offset: Option<usize>,
        operand: bool,
    ) -> Result<ConditionBranch> {
        let grouped = self.condition_start.take();
        self.start_binding_root(expr);
        let start = self.code.position();
        let lines = self.code.line_state();
        let max_stack = self.code.max_stack;
        let mut value_jump = false;
        let (mut jumps, primitive_boolean) = match expr {
            Expr::Matches(value, Pattern::Record(record), site) => (
                self.record_jumps(value, record, *site, when_true)?,
                true,
            ),
            Expr::Matches(value, Pattern::Bind(local, _), site) if !when_true => (
                self.pattern_jump(value, local, PatternSite::Instanceof(*site))?,
                true,
            ),
            Expr::Matches(value, Pattern::Bind(local, _), site) if local.name != "_" => {
                // javac jumps on a match past the store, which binds the variable only there.
                let scope = self.locals.len();
                let misses = self.pattern_jump(value, local, PatternSite::Instanceof(*site))?;
                let hit = self.code.jump(0xa7, 0);
                self.code.close_locals(scope);
                self.hide_bindings(scope);
                self.land_all(misses)?;
                (vec![hit], true)
            }
            // `expr instanceof T $temp && <exactness of $temp>`, whose operands jump on false.
            Expr::InstanceOf(value, ty, _, site)
                if !when_true && !ty.reference() && self.erased_operand(value).is_some() =>
            {
                let Some(source) = self.type_test_operand(value, ty, None, *site)? else {
                    return Err("expected an erased primitive test".into());
                };
                let erased = self.erased_test.take();
                self.primitive_test_value(&source, ty)?;
                let mut jumps = erased.map(|(_, misses)| misses).unwrap_or_default();
                jumps.push(self.jump_if(0x99, -1));
                (jumps, true)
            }
            Expr::Switch(switch) if !(operand && self.boxed_condition(expr)) => {
                return self.switch_condition(switch, when_true, operand);
            }
            Expr::Unary(UnaryOp::Not, value, site)
                if !self
                    .condition_operand(value)
                    .is_some_and(|t| !operators::boolean(&t)) =>
            {
                self.operand_condition = true;
                let mut branch = self.condition_jumps(value, !when_true)?;
                if self.failed_value(value) {
                    self.failed_value_site = Some(site.operator);
                }
                branch.primitive_boolean = true;
                self.condition_goto = self.condition_goto.map(|goto| !goto);
                return Ok(branch);
            }
            Expr::Unary(UnaryOp::Not, value, site) => {
                let ty = self.unary_value(UnaryOp::Not, value, *site)?;
                self.discard(&ty);
                (vec![self.rejected_condition_jump(when_true)], true)
            }
            Expr::And(a, b, site) | Expr::Or(a, b, site) => {
                let op = if matches!(expr, Expr::And(..)) {
                    "&&"
                } else {
                    "||"
                };
                let left = self.condition_operand(a);
                if left.as_ref().is_some_and(|t| !operators::boolean(t)) {
                    let left = self.expr(a)?;
                    self.discard(&left);
                    let right = self.expr(b)?;
                    self.reject_logical(op, *site, (&left, &Type::Void), &right)?;
                    (vec![self.rejected_condition_jump(when_true)], true)
                } else {
                    let scope = self.locals.len();
                    let scoped_start = self.scoped_locals.len();
                    let short_value = matches!(expr, Expr::Or(..));
                    // Lower keeps only `b` after a constant, and only `a` if it decides.
                    let lowered = self.lowered_condition(a, Some(site.left))?;
                    self.lower_conditional = lowered == Some(!short_value);
                    self.operand_condition = true;
                    let own = std::mem::take(&mut self.coverage_own);
                    if lowered.is_none() {
                        self.coverage_role = CoverageRole::LEFT;
                    }
                    let mut first = self.condition_jumps_at(a, short_value, Some(site.left))?;
                    let failed_left = self.failed_value(a);
                    let decided = !self.code.alive();
                    let decides = lowered == Some(short_value);
                    // Lower leaves `null != null` as it is, and Gen compiles it. Its frames would
                    // lack the bindings, so they keep their operands.
                    let compared = decides && !decided && first.jumps.len() == 1;
                    let replaced = compared && !a.declares_bindings() && !b.declares_bindings();
                    let pruned = decides && (replaced || !compared);
                    if pruned && !self.probing_types && self.pool.emitting {
                        self.omit_dead_operand(b);
                    }
                    let lambdas = pruned.then(|| self.pool.lambda_mark());
                    let certain =
                        decides || decided && self.condition_goto == Some(short_value);
                    let visits = decided && !certain && Self::dead_condition_switch(b);
                    let mut second = if let Some(left) = &left
                        && self
                            .condition_operand(b)
                            .is_some_and(|t| !operators::boolean(&t))
                    {
                        let right = self.expr(b)?;
                        self.reject_logical(op, *site, (left, &Type::Void), &right)?;
                        ConditionBranch {
                            jumps: vec![self.rejected_condition_jump(when_true)],
                            taken: self.enter_condition_arm(None, when_true),
                            primitive_boolean: true,
                        }
                    } else {
                        let role = match lowered {
                            Some(_) => self.kept_role(own, expr, b, Some(site.right)),
                            None => CoverageRole::RIGHT,
                        };
                        self.condition_arm(decided || replaced, |s| {
                            s.code.pruned += u32::from(pruned);
                            s.operand_condition = true;
                            s.coverage_role = role;
                            let branch = s.scoped(scope, |s| {
                                s.condition_jumps_at(b, when_true, Some(site.right))
                            });
                            s.code.pruned -= u32::from(pruned);
                            branch
                        })?
                    };
                    if let Some(lambdas) = lambdas {
                        self.drop_pruned_lambdas(lambdas);
                    }
                    if visits {
                        // The cases are alive to Gen, which drops only the last of two `goto`s.
                        self.code.fix_position();
                    } else if certain {
                        self.condition_goto = Some(short_value);
                    } else if decided {
                        self.condition_goto = None;
                    }
                    if failed_left || self.failed_value(b) {
                        self.failed_value_site = Some(site.operator);
                    }
                    let clashed = self.logical_binding_clashes(a, b, *site)?;
                    second.primitive_boolean = true;
                    if replaced && short_value != when_true {
                        self.code.negate_jump(first.jumps[0]);
                        second.jumps.append(&mut first.jumps);
                    }
                    if short_value == when_true {
                        second.jumps.extend(first.jumps);
                        second.taken.merge(first.taken);
                    } else {
                        self.finish_scoped_locals(scoped_start)?;
                        self.truncate_locals(scope);
                        let end = self.code.position();
                        self.land_all(first.jumps)?;
                        if decided {
                            self.code.forget_constant_goto(end);
                        }
                        self.finals.merge(first.taken);
                    }
                    if clashed {
                        self.recover_bindings(expr, !when_true, scope, true);
                    }
                    self.coverage_moved = lowered == Some(!short_value);
                    return Ok(second);
                }
            }
            Expr::Conditional(condition, yes, no, offsets)
                if !matches!(**yes, Expr::Null)
                    && !matches!(**no, Expr::Null)
                    && !(self.mistyped_condition(expr)
                        && infer::standalone_conditional(self, yes, no))
                    && !((operand || infer::standalone_conditional(self, yes, no))
                        && self.boxed_condition(expr)) =>
            {
                let nested = |e: &Expr| matches!(e, Expr::Conditional(..) | Expr::Switch(_));
                let standalone = (nested(yes) || nested(no))
                    && (operand || infer::standalone_conditional(self, yes, no));
                let first = self.diagnostic_count();
                let scope = self.locals.len();
                let reverse = false;
                let false_bindings = condition.recovered_bindings(false);
                // Gen folds a constant condition even if Lower keeps the conditional.
                let kept = self
                    .lowered_condition(condition, Some(offsets.start))?
                    .filter(|&value| self.droppable_arm(if value { no } else { yes }));
                let lowered = kept.is_some()
                    || self.folded_boolean(condition, None, false)?.is_some();
                self.lower_conditional = lowered;
                let line = self.code.pending_line();
                let own = std::mem::take(&mut self.coverage_own);
                let marks = own.marks;
                if kept.is_none() {
                    self.coverage_role = CoverageRole::LEFT;
                }
                if let Some(value) = kept {
                    self.omit_dropped_arm(if value { no } else { yes });
                }
                let otherwise =
                    self.checking_operand(|s| s.condition_jumps(condition, reverse))?;
                if kept.is_some() {
                    self.code.set_pending_line(line);
                }
                // javac's genCond leaves the first arm on false and jumps on to the outcome,
                // unless the condition always holds or always fails.
                let crossed = when_true && !lowered && self.code.alive() && !otherwise.jumps.is_empty()
                    && !matches!(self.constant(yes)?, Some(crate::constant::Constant::Bool(false)));
                // javac's genCond generates only the arm that a decided condition takes.
                let (never, always) = (!self.code.alive(), otherwise.jumps.is_empty());
                let lambdas = self.pool.lambda_mark();
                let mut yes_branch = self.condition_arm(never, |s| {
                    let pruned = u32::from(kept == Some(false));
                    s.code.pruned += pruned;
                    let branch = s.scoped(scope, |s| {
                        let offset = offsets.arms[usize::from(reverse)].value;
                        s.operand_condition = standalone;
                        s.coverage_role = match kept {
                            Some(_) => s.kept_role(own, expr, yes, Some(offset)),
                            None => CoverageRole { marks, ..CoverageRole::RIGHT },
                        };
                        s.condition_jumps_at(yes, when_true && !crossed, Some(offset))
                    });
                    s.code.pruned -= pruned;
                    branch
                })?;
                if kept == Some(false) {
                    self.drop_pruned_lambdas(lambdas);
                }
                self.truncate_locals(scope);
                let mut yes_falls = std::mem::replace(&mut self.finals, otherwise.taken);
                if crossed {
                    std::mem::swap(&mut yes_falls, &mut yes_branch.taken);
                }
                let mut end = if always { vec![] } else { vec![self.code.jump(0xa7, 0)] };
                if crossed {
                    std::mem::swap(&mut end, &mut yes_branch.jumps);
                }
                self.push_outcome_bindings(&false_bindings, true);
                let skipped = otherwise.jumps.iter().max().copied().filter(|_| never);
                let test_end = self.code.position();
                self.land_all(otherwise.jumps)?;
                if let Some(jump) = skipped {
                    self.code.elide_goto(jump);
                    self.code.forget_constant_goto(test_end);
                }
                let lambdas = self.pool.lambda_mark();
                let first_goto = self.condition_goto;
                let mut result = self.condition_arm(always, |s| {
                    let pruned = u32::from(kept == Some(true));
                    s.code.pruned += pruned;
                    let branch = s.scoped(scope, |s| {
                        let offset = offsets.arms[usize::from(!reverse)].value;
                        s.operand_condition = standalone;
                        s.coverage_role = match kept {
                            Some(_) => s.kept_role(own, expr, no, Some(offset)),
                            None => CoverageRole::RIGHT,
                        };
                        s.condition_jumps_at(no, when_true, Some(offset))
                    });
                    s.code.pruned -= pruned;
                    branch
                })?;
                if always {
                    self.condition_goto = first_goto;
                }
                if marks && kept.is_none() {
                    let arm = offsets.arms[usize::from(!reverse)].value;
                    self.coverage_arm = self.expression_range(no, Some(arm), true, false);
                }
                if kept == Some(true) {
                    self.drop_pruned_lambdas(lambdas);
                }
                self.truncate_locals(scope);
                let (yes, no) = if reverse { (no, yes) } else { (yes, no) };
                for (expr, arm) in [yes, no].into_iter().zip(offsets.arms) {
                    let (at, parent) = (Some(arm.value), offsets.question);
                    self.wrap_arm_mismatches(first, expr, at, parent, "conditional");
                }
                let clashed =
                    self.conditional_binding_clashes(condition, yes, no, offsets.question)?;
                self.land_all(end)?;
                if clashed {
                    self.recover_bindings(expr, !when_true, scope, true);
                }
                self.finals.merge(yes_falls);
                result.jumps.extend(yes_branch.jumps);
                result.taken.merge(yes_branch.taken);
                if !yes_branch.primitive_boolean || !result.primitive_boolean {
                    self.finals.merge(result.taken);
                    result.taken = self.finals.clone();
                    result.primitive_boolean |= yes_branch.primitive_boolean;
                }
                self.coverage_moved = kept.is_some();
                return Ok(result);
            }
            Expr::Compare(a, op, b, site) => {
                let test = if when_true {
                    match op {
                        Compare::Eq => Compare::Ne,
                        Compare::Ne => Compare::Eq,
                        Compare::Lt => Compare::Ge,
                        Compare::Le => Compare::Gt,
                        Compare::Gt => Compare::Le,
                        Compare::Ge => Compare::Lt,
                    }
                } else {
                    *op
                };
                (
                    vec![self.comparison_jump(
                        a,
                        &test,
                        b,
                        matches!(op, Compare::Lt | Compare::Le),
                        (*op, *site),
                    )?],
                    true,
                )
            }
            Expr::Erroneous(offset, operands, _) => {
                self.diagnose_argument_expressions(operands, false);
                self.failed_value_site = Some(*offset);
                (vec![self.rejected_condition_jump(when_true)], true)
            }
            value => {
                let ty = if matches!(value, Expr::Conditional(..) | Expr::Switch(_))
                    && (operand || matches!(value, Expr::Conditional(_, yes, no, _)
                        if infer::standalone_conditional(self, yes, no)))
                {
                    self.expr(value)?
                } else {
                    self.target_expr(value, &Type::Boolean)?
                };
                if ty == Type::Void
                    && let Expr::Call(.., Some(site)) = value
                {
                    if !self.report_mismatch(&Type::Void, &Type::Boolean, Some(site.arguments)) {
                        return Err(BodyError::TypeMismatch(Type::Void, Type::Boolean)
                            .plain_message(self.classes));
                    }
                    self.failed_value_site = Some(site.arguments);
                } else {
                    let site = erasure::read_site(value).or(value_site(value)).or(offset);
                    self.start_value(&ty, None, value, offset.or(site));
                    if let Some(at) = grouped
                        && value.start(None).is_some_and(|start| at < start)
                    {
                        self.value_start = Some(at);
                    }
                    self.convert_at(&ty, &Type::Boolean, site, None)?;
                }
                value_jump = true;
                (
                    vec![self.jump_if(if when_true { 0x9a } else { 0x99 }, -1)],
                    ty == Type::Boolean,
                )
            }
        };
        use crate::constant::Constant;
        let constant = match self.constant(expr)? {
            Some(Constant::Bool(b)) => Some(b),
            _ => None,
        };
        self.condition_goto = constant;
        if self.pool.emitting
            && let [jump] = jumps.as_slice()
        {
            let jump = *jump;
            let mut known = constant;
            let mut from = start;
            // javac evaluates a qualifier of a constant field, then branches on the constant.
            if known.is_none()
                && value_jump
                && let Some((at, value)) = self.code.constant_before(jump)
                && at > start
            {
                known = value.as_int().map(|v| v != 0);
                from = at;
            }
            if let Some(value) = known {
                self.condition_goto = known;
                let taken = value == when_true;
                let lines = (from == start).then_some(lines);
                match self.code.drop_condition(from, taken, lines) {
                    Some(rest) => {
                        jumps = rest;
                        if constant.is_some() {
                            self.code.max_stack = max_stack;
                        }
                    }
                    None => self.code.fold_condition(from, jump, taken),
                }
            }
        }
        Ok(ConditionBranch {
            jumps,
            taken: self.enter_condition_arm(constant, when_true),
            primitive_boolean,
        })
    }
    /// Whether Gen's `genCond` reaches a switch in `expr` in dead code. `genExpr` stops there.
    fn dead_condition_switch(expr: &Expr) -> bool {
        match expr {
            Expr::Switch(_) => true,
            Expr::Conditional(test, yes, no, _) => {
                [test, yes, no].into_iter().any(|e| Self::dead_condition_switch(e))
            }
            _ => false,
        }
    }
    /// Compiles a part of a condition, which generates no code if `dropped`.
    fn condition_arm(
        &mut self,
        dropped: bool,
        f: impl FnOnce(&mut Self) -> Result<ConditionBranch>,
    ) -> Result<ConditionBranch> {
        if !dropped {
            return f(self);
        }
        let branch = self.ungenerated(f);
        // Its bindings keep the slots TransPatterns declared.
        self.code.max_locals = self.code.max_locals.max(self.local_slots());
        Ok(ConditionBranch { jumps: vec![], ..branch? })
    }
    /// Compiles into a nested buffer that the caller appends.
    fn nested_code<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> (T, Code) {
        self.nested_code_ahead(0, f)
    }
    fn nested_code_ahead<T>(&mut self, ahead: usize, f: impl FnOnce(&mut Self) -> T) -> (T, Code) {
        let nested = self.code.nested_ahead(ahead);
        let outer = std::mem::replace(&mut self.code, nested);
        let result = f(self);
        (result, std::mem::replace(&mut self.code, outer))
    }
    /// The buffer of a conditional's arm. A switch expression with `try` in it stashes the
    /// operands held below the conditional, as javac generates the arm in place.
    fn arm_code<T>(
        &mut self,
        attach: bool,
        dropped: bool,
        ahead: usize,
        f: impl FnOnce(&mut Self) -> T,
    ) -> (T, Code) {
        if dropped {
            // javac generates no code for the arm, so nothing in it reads the position or
            // takes a slot.
            return self.nested_code_ahead(ahead, |s| {
                let limits = (s.code.max_stack, s.code.max_locals);
                s.code.skipped += 1;
                let result = f(s);
                s.code.skipped -= 1;
                (s.code.max_stack, s.code.max_locals) = limits;
                result
            });
        }
        if !attach {
            return self.nested_code_ahead(ahead, f);
        }
        let nested = self.code.nested_attached(ahead);
        let outer = std::mem::replace(&mut self.code, nested);
        let result = f(self);
        let arm = std::mem::replace(&mut self.code, outer);
        // A catch-all handler in the next arm stores its exception above the slots of this one.
        self.code.max_locals = self.code.max_locals.max(arm.max_locals);
        (result, arm)
    }
    fn within_code<T>(&mut self, code: &mut Code, f: impl FnOnce(&mut Self) -> T) -> T {
        std::mem::swap(&mut self.code, code);
        let result = f(self);
        std::mem::swap(&mut self.code, code);
        result
    }
    fn land_all(&mut self, mut jumps: Vec<usize>) -> Result<()> {
        let end = self.code.position();
        if let Some(last) = jumps.iter().position(|&jump| jump + 3 == end) {
            let jump = jumps.remove(last);
            self.land(jump)?;
        }
        for jump in jumps {
            self.land(jump)?;
        }
        Ok(())
    }
    fn finally_block(&mut self, cleanup: &[Statement], end: usize) -> Result<bool> {
        let covered = self.coverage_start();
        let falls = self.block_to(cleanup, Some(end))?;
        self.cover_block(covered, Some(end), coverage::BLOCK);
        if !falls && self.pool.emitting {
            self.classes
                .warnings
                .borrow_mut()
                .push(crate::lint::Warning {
                    offset: end,
                    kind: crate::lint::WarningKind::AbruptFinally,
                });
        }
        Ok(falls)
    }

    // Keep the temporary Context off the recursive binary operand path.
    fn probe_operand_type(&self, value: &Expr) -> Result<Type> {
        self.type_probe(&mut Pool::default()).expr(value)
    }

    fn probe_value_type(&self, value: &Expr) -> Option<Type> {
        let mut pool = Pool::default();
        let mut probe = self.type_probe(&mut pool);
        let ty = probe.expr(value).ok()?;
        (ty != Type::Null || probe.failed_value_site.is_none()).then_some(ty)
    }

    fn type_probe<'b>(&'b self, pool: &'b mut Pool) -> Context<'a, 'b> {
        let mut probe = Context::new(self.class, self.classes, self.method, pool);
        probe.joint = self.joint.clone();
        probe.lexical_method = self.lexical_method;
        probe.method_owners = self.method_owners.clone();
        probe.probing_types = true;
        probe.fixed_generic_argument = self.fixed_generic_argument;
        probe.array_target = self.array_target;
        probe.generic_overload = self.generic_overload;
        probe.recover_ambiguous_calls = self.recover_ambiguous_calls;
        // Initialized first, so that the probe shares the caches instead of its own.
        self.probes.get_or_init(Default::default);
        probe.probes = self.probes.clone();
        probe.before_super = self.before_super;
        probe.captured_variables.clone_from(&self.captured_variables);
        probe.captured_names.clone_from(&self.captured_names);
        probe.locals.clone_from(&self.locals);
        probe.match_bindings.clone_from(&self.match_bindings);
        probe.binding_scope = self.binding_scope;
        probe.local_constants.clone_from(&self.local_constants);
        probe.catches.clone_from(&self.catches);
        probe.finals.clone_from(&self.finals);
        probe
    }

    /// The primitive type of a switch without `try` whose values javac's Gen generates for `pt`,
    /// if that changes them. Parentheses reset `pt`, but Lower drops those around an enum switch.
    fn coerced_switch_type(&self, switch: &Switch, pt: &Type, grouped: bool) -> Result<Option<Type>> {
        if self.probing_types || switch.has_try() {
            return Ok(None);
        }
        // TransPatterns and Lower's string switch wrap the switch in a LetExpr, which generates
        // it for its own type.
        let lowered = switch
            .groups
            .iter()
            .flat_map(|g| &g.labels)
            .any(|l| match l {
                CaseLabel::Pattern(..) => true,
                CaseLabel::Value { expr, .. } => matches!(expr, Expr::Null),
                CaseLabel::Default(_) => false,
            });
        let selector = self
            .type_probe(&mut Pool::default())
            .expr(&switch.selector)
            .ok();
        let plain = selector.is_some_and(|ty| {
            !grouped && (!ty.reference() || types::wrapper_primitive(&ty).is_some())
                || ty.class_name().is_some_and(|name| {
                    self.classes
                        .get(&name)
                        .is_ok_and(|class| class.flags & ENUM != 0)
                })
        });
        if lowered || !plain {
            return Ok(None);
        }
        let own = self
            .type_probe(&mut Pool::default())
            .switch_value(switch, YieldContext::Standalone)
            .ok();
        Ok(own.filter(|own| own.numeric() && own != pt))
    }

    fn binary_operands(
        &mut self,
        left: Type,
        rhs: &Expr,
        coerce_at: Option<usize>,
        prepare_left: impl FnOnce(&mut Self, &Type, &Type) -> Result<Type>,
    ) -> Result<(Type, Type)> {
        let start = self.value_start.take();
        let prepare_left = |s: &mut Self, left: &Type, right: &Type| {
            s.value_start = start;
            let prepared = prepare_left(s, left, right);
            s.value_start = None;
            prepared
        };
        // javac's `completeBinop` generates the operand for the operator's parameter type.
        if let (Some(at), Expr::Switch(switch)) = (coerce_at, rhs)
            && let Some(own) = self.coerced_switch_type(switch, &Type::Void, at != switch.offset)?
        {
            let left = prepare_left(self, &left, &own)?;
            let context = YieldContext::Coerce(left.clone(), own.clone());
            let right = if left.numeric() && left != own {
                self.with_saved_operand(&left, |ctx| ctx.switch_value(switch, context))?
            } else {
                self.with_saved_operand(&left, |ctx| ctx.expr(rhs))?
            };
            return Ok((left, right));
        }
        if let (Some(at), Expr::Conditional(condition, yes, no, offsets)) = (coerce_at, rhs)
            && at >= offsets.start
            && !self.probing_types
            && !rhs.contains_switch()
            && infer::standalone_conditional(self, yes, no)
        {
            let right = self.probe_operand_type(rhs)?;
            let left = prepare_left(self, &left, &right)?;
            let outer = self.code.take();
            let context = ConditionalContext::Coerce(&left);
            let right = self.conditional_value(condition, yes, no, Some(offsets), context);
            let code = std::mem::replace(&mut self.code, outer);
            let right = right?;
            self.code.append_above(&left, code)?;
            return Ok((left, right));
        }
        if self.speculative() || !rhs.contains_switch() {
            let outer = self.code.take();
            // Record accessors in the operand join the enclosing handler.
            self.code.record_accessors = outer.record_accessors.as_ref().map(|_| Vec::new());
            let right = self.expr(rhs);
            let code = std::mem::replace(&mut self.code, outer);
            let right = right?;
            let left = prepare_left(self, &left, &right)?;
            self.code.append_above(&left, code)?;
            return Ok((left, right));
        }
        let right = match rhs {
            Expr::Compare(..)
            | Expr::And(..)
            | Expr::Or(..)
            | Expr::Matches(..)
            | Expr::Unary(UnaryOp::Not, ..) => Type::Boolean,
            _ => match self.probe_operand_type(rhs) {
                Ok(right) => right,
                Err(error) => {
                    let reported = self.diagnostic_count();
                    let right = self.with_saved_operand(&left, |ctx| ctx.expr(rhs))?;
                    if self.diagnostic_count() == reported {
                        return Err(error);
                    }
                    return Ok((left, right));
                }
            },
        };
        let left = prepare_left(self, &left, &right)?;
        let right = self.with_saved_operand(&left, |ctx| ctx.expr(rhs))?;
        Ok((left, right))
    }
    /// Like javac, keeps `left` on the stack below `evaluate`, which may stash it.
    fn with_saved_operand(
        &mut self,
        left: &Type,
        evaluate: impl FnOnce(&mut Self) -> Result<Type>,
    ) -> Result<Type> {
        self.code.hold_value(left);
        let right = evaluate(self);
        self.code.release(1);
        right
    }

    fn unbox_operand(&mut self, operand: &Type) -> Result<Type> {
        if let Some(primitive) = types::unboxed(operand) {
            self.convert(operand, &primitive)?;
            Ok(primitive)
        } else {
            Ok(operand.clone())
        }
    }

    fn comparison_jump(
        &mut self,
        lhs: &Expr,
        op: &Compare,
        rhs: &Expr,
        nan_high: bool,
        (written, site): (Compare, OperatorSite),
    ) -> Result<usize> {
        let offset = site.operator;
        let equality = matches!(op, Compare::Eq | Compare::Ne);
        let declared_left = if equality {
            self.deferring_read(lhs, |s| s.expr(lhs))?
        } else {
            self.expr(lhs)?
        };
        let missing = self.missing_class_path_argument(lhs, &declared_left, false)?;
        let left_read = self.take_erased_read(lhs);
        let failed_left = self.failed_value(lhs) || erroneous_value(lhs, &declared_left);
        let stacked_left = if declared_left == Type::Void {
            self.report_body_error(site.left, BodyError::VoidNotAllowed)?;
            self.code.default_value(&Type::Int);
            Type::Int
        } else {
            declared_left.clone()
        };
        let reference_left = equality && declared_left.reference();
        let operands = |s: &mut Self| {
            s.binary_operands(stacked_left, rhs, Some(site.right), |ctx, left, right| {
                if let Some(read) = left_read {
                    if !right.reference() {
                        ctx.coerce_read(&read, left)?;
                    } else if !failed_left {
                        return Ok(read.stacked);
                    }
                }
                if failed_left {
                    return Ok(left.clone());
                }
                let left = if equality && right.reference() {
                    left.clone()
                } else {
                    ctx.unbox_operand(left)?
                };
                Ok(ctx.promote_left(&left, right))
            })
        };
        self.start_value(&declared_left, None, lhs, Some(site.left));
        // The operator for references takes `Object`, so TransTypes casts neither operand.
        let (mut left, declared_right) = if reference_left {
            self.deferring_read(rhs, operands)?
        } else {
            operands(self)?
        };
        if let Some(missing) = missing.or(self.missing_class_path_argument(rhs, &declared_right, false)?) {
            self.case_error(offset, BodyError::BadClass(missing))?;
        }
        if let Some(read) = self.take_erased_read(rhs)
            && !declared_right.reference()
        {
            self.coerce_read(&read, &declared_right)?;
        }
        if declared_right == Type::Void {
            self.report_body_error(site.right, BodyError::VoidNotAllowed)?;
        }
        if failed_left
            || self.failed_value(rhs)
            || erroneous_value(rhs, &declared_right)
            || declared_left == Type::Void
            || declared_right == Type::Void
        {
            self.failed_value_site = Some(offset);
            self.discard(&declared_right);
            self.discard(&left);
            self.code.integer(0, self.pool);
            return Ok(self.jump_if(0x99, -1));
        }
        let mut right = declared_right.clone();
        if !equality || !left.reference() {
            self.start_value(&right, None, rhs, Some(site.right));
            right = self.unbox_operand(&right)?;
        }
        let comparable = if equality {
            operators::equality_comparable(&declared_left, &declared_right)
        } else {
            Some(true)
        };
        if comparable == Some(false) {
            self.case_error(
                offset,
                BodyError::Incomparable(declared_left.clone(), declared_right.clone()),
            )?;
            self.failed_value_site = Some(offset);
            self.discard(&right);
            self.discard(&left);
            self.code.integer(0, self.pool);
            return Ok(self.jump_if(0x99, -1));
        }
        if !equality && !operators::OperatorKind::Relational.accepts(&left, &right)
            || comparable.is_none()
        {
            self.reject_binary(
                written.symbol(),
                offset,
                [
                    operators::Operand {
                        declared: &declared_left,
                        stacked: &left,
                        offset: site.left,
                    },
                    operators::Operand {
                        declared: &declared_right,
                        stacked: &right,
                        offset: site.right,
                    },
                ],
                false,
            )?;
            self.failed_value_site = Some(offset);
            self.code.default_value(&Type::Int);
            self.code.default_value(&Type::Int);
            (left, right) = (Type::Int, Type::Int);
        }
        if left.numeric_kind() != 0 || right.numeric_kind() != 0 {
            let t = self.promote(&left, &right)?;
            let opcode = match t {
                Type::Float => 0x95 + u8::from(nan_high),
                Type::Double => 0x97 + u8::from(nan_high),
                _ => 0x94,
            };
            self.code.op(opcode, 1 - 2 * t.width());
            let inverse = match op {
                Compare::Eq => 0x9a,
                Compare::Ne => 0x99,
                Compare::Lt => 0x9c,
                Compare::Le => 0x9d,
                Compare::Gt => 0x9e,
                Compare::Ge => 0x9b,
            };
            return Ok(self.jump_if(inverse, -1));
        }
        let inverse = if left.reference() && right.reference() {
            if equality {
                let left = types::capture_conversion(self.classes, declared_left, lhs);
                let right = types::capture_conversion(self.classes, declared_right, rhs);
                if !types::reference_cast(self.classes, &left, &right)?
                    && !types::reference_cast(self.classes, &right, &left)?
                {
                    self.case_error(offset, BodyError::Incomparable(left, right))?;
                }
            }
            // javac's `Gen.completeBinop` tests a null literal operand with ifnull/ifnonnull.
            if matches!(rhs, Expr::Null) && self.code.retract_push(0x01) {
                return Ok(self.jump_if(
                    match op {
                        Compare::Eq => 0xc7,
                        _ => 0xc6,
                    },
                    -1,
                ));
            }
            match op {
                Compare::Eq => 0xa6,
                Compare::Ne => 0xa5,
                _ => return Err("expected == or != between references".into()),
            }
        } else {
            if !(left == Type::Boolean
                && right == Type::Boolean
                && matches!(op, Compare::Eq | Compare::Ne))
            {
                expect(self.classes, &left, &Type::Int)?;
                expect(self.classes, &right, &Type::Int)?;
            }
            use crate::constant::Constant;
            let zero = match self.constant(rhs)? {
                Some(Constant::Int(v)) => v == 0,
                Some(Constant::Short(v)) => v == 0,
                Some(Constant::Byte(v)) => v == 0,
                Some(Constant::Char(v)) => v == 0,
                Some(Constant::Bool(v)) => !v,
                _ => false,
            };
            if zero && self.code.retract_push(0x03) {
                drop(self.code.take_class_references(self.code.position()));
                return Ok(self.jump_if(
                    match op {
                        Compare::Eq => 0x9a,
                        Compare::Ne => 0x99,
                        Compare::Lt => 0x9c,
                        Compare::Le => 0x9d,
                        Compare::Gt => 0x9e,
                        Compare::Ge => 0x9b,
                    },
                    -1,
                ));
            }
            match op {
                Compare::Eq => 0xa0,
                Compare::Ne => 0x9f,
                Compare::Lt => 0xa2,
                Compare::Le => 0xa3,
                Compare::Gt => 0xa4,
                Compare::Ge => 0xa1,
            }
        };
        Ok(self.jump_if(inverse, -2))
    }
    fn source_line(&mut self, offset: Option<usize>) {
        let line = self.line_at(offset);
        self.code.mark_line(line);
    }
    fn line_at(&self, offset: Option<usize>) -> Option<u16> {
        self.class.source.as_ref()?.line(offset?)
    }
    fn attribution_at<T>(
        &mut self,
        site: Option<usize>,
        f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let saved = std::mem::replace(&mut self.attribution_site, site);
        let result = f(self);
        self.attribution_site = saved;
        result
    }

    /// javac fails only the first time to complete a class, and goes on with an empty one.
    fn note_missing_classes(&self, reported: usize) {
        if self.probing_types || self.lambda_site.is_some() {
            return;
        }
        for error in self.diagnostics.iter().flat_map(|errors| errors.iter().skip(reported)) {
            if let BodyError::BadClass(name) = &error.kind
                && matches!(self.classes.find(name), Ok(None))
            {
                self.classes.recover_supertype(name, false);
            }
        }
    }

    fn statement(&mut self, stmt: &Statement) -> Result<bool> {
        let site = match &stmt.kind {
            Stmt::Local(local, _) => Some(local.name_offset),
            Stmt::InitStatic(index, _) => self.class.fields[*index].offset,
            Stmt::Return { .. } => self.attribution_site,
            _ => stmt.offset,
        };
        if self.classes.debug.coverage && matches!(&stmt.kind, Stmt::Try(body, ..) if body.is_empty())
        {
            // Lower leaves the empty block.
            self.code.set_pending_line(None);
        }
        let covered = self.coverage_start();
        let start = self.code.position();
        for local in &mut self.scoped_locals {
            if self.ungenerated.is_empty()
                && local.blank_default.is_some()
                && self.finals.unassigned.contains(&local.declaration.name)
            {
                local.unassigned_at = start;
            }
        }
        let operands = self.code.operands();
        let reported = self.diagnostics.as_deref().map_or(0, |errors| errors.len());
        let records = self.wide_records.len();
        let mut result = self.attribution_at(site, |ctx| {
            if !ctx.analyzing() {
                return ctx.compile_statement(stmt);
            }
            let before = ctx.snapshot();
            let falls_through = ctx.compile_statement(stmt)?;
            ctx.analyze(stmt, &before);
            Ok(falls_through)
        });
        self.wide_records.truncate(records);
        let value = match &stmt.kind {
            Stmt::Eval(expr) => bad_class_site(expr),
            _ => None,
        };
        let failure = self.classes.plain_failure.borrow();
        let bad_class = failure.as_ref().is_some_and(|(_, m)| m.bad_class.is_some());
        drop(failure);
        if value.is_none() && result.is_err() && bad_class {
            self.classes.take_passed_bad_class();
        } else if let Err(error) = self.report_passed_bad_class(value.or(site)) {
            result = Err(error);
        }
        if let Err(error) = &result
            && self.report_missing_class(error, value.or(site))
        {
            self.code.reset_operands(operands);
            result = Ok(true);
        }
        self.note_missing_classes(reported);
        if let Some(start) = covered {
            self.cover_statement(start, stmt);
        }
        result
    }

    fn compile_statement(&mut self, stmt: &Statement) -> Result<bool> {
        let hoisted = self.hoist_statement(stmt);
        let result = self.compile_statement_inner(stmt);
        if let Some(start) = hoisted {
            self.pool.pattern_site = stmt.offset.unwrap_or_default();
            self.end_hoisted_statement(start);
        }
        result
    }

    /// The `$assertionsDisabled` field: in the class, or for an interface in javac's synthetic
    /// class, which the first `assert` at `site` sets up.
    fn assertion_flag(&mut self, site: Option<usize>) -> Result<u16> {
        if self.class.flags & INTERFACE == 0 {
            return Ok(self.pool.field(&self.class.name, ASSERTIONS_DISABLED, "Z"));
        }
        let host = self.classes.nest_host(self.class)?;
        let mut helpers = self.classes.synthetic_helpers.borrow_mut();
        let helper = helpers
            .entry(host.name.clone())
            .or_insert_with(|| crate::classfile::synthetic::Helper::new(host, self.classes));
        if self.pool.emitting
            && let Some(site) = site
        {
            helper.hold_assertion_status(site);
        }
        let name = helper.name.clone();
        drop(helpers);
        Ok(self.pool.field(&name, ASSERTIONS_DISABLED, "Z"))
    }
}

/// javac's `Lower.checkConflicts` for a user field matching the name and type of a synthetic field
/// in a source superclass, such as `this$0`. Returns position and message.
pub fn synthetic_conflict(
    class: &Class,
    classes: &Classes<'_>,
    raw: bool,
) -> Result<Option<(usize, String)>> {
    if class.fields.iter().all(|f| f.offset.is_none()) {
        return Ok(None);
    }
    // javac excludes synthetic class file members from the member table.
    let mut synthetic = vec![];
    let mut parent = class.parent.as_deref();
    while let Some(name) = parent {
        let Some(owner) = classes.find(name)? else {
            break;
        };
        if owner.source.is_none() {
            break;
        }
        if let Some(outer) = owner.outer_instance()
            && classes.emits_outer_this(owner)?
        {
            synthetic.push((
                classes.outer_field(owner)?,
                Type::Object(outer.to_owned().into()),
            ));
        }
        synthetic.extend(
            owner
                .fields
                .iter()
                .filter(|f| f.flags & SYNTHETIC != 0)
                .map(|f| (f.name.clone(), f.ty.erased())),
        );
        parent = owner.parent.as_deref();
    }
    for field in class.fields.iter().filter(|f| f.flags & SYNTHETIC == 0) {
        let Some(offset) = field.offset else {
            continue;
        };
        let erased = field.ty.erased();
        if synthetic
            .iter()
            .any(|(name, ty)| *name == field.name && *ty == erased)
        {
            let location = clashes::class_label(classes, class, raw);
            let name = &field.name;
            return Ok(Some((offset, {
                let conflict = frag!(raw, "compiler.misc.synthetic.name.conflict", name, location);
                diag!(
                    raw,
                    "compiler.err.cannot.generate.class",
                    location,
                    conflict
                )
            })));
        }
    }
    Ok(None)
}

struct BranchError {
    order: usize,
    site: Option<usize>,
    message: crate::diagnostics::keys::Message,
    compact: bool,
}

struct BranchParameters {
    params: Vec<Type>,
    /// The instantiated formals of the arguments with a narrower target in `params`.
    casts: Vec<(usize, Type)>,
    captured: Vec<infer::CapturedCall>,
    /// Arguments whose own captures the enclosing inference did not see.
    uncaptured: Vec<usize>,
    /// Target before capturing the result of a single forwarded argument.
    forwarded_target: Option<Box<Type>>,
    selected: Option<usize>,
    /// Arguments whose fresh array factories share the result component.
    shared_component: Option<(Vec<usize>, ArrayTarget)>,
    /// The selected method packs trailing arguments into a varargs array.
    expand: bool,
}

/// Where `save_call_arguments` puts each argument.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ArgumentStorage {
    /// Buffers that `emit_arguments` places above the receiver.
    Buffers,
    /// Held on the operand stack, as javac leaves them below a switch expression with `try`.
    Held,
}

/// Names an argument already compiled into `SavedCallArguments::code`. Reading it emits nothing.
const STACKED_ARGUMENT: &str = "<stacked-arg:";

#[derive(Default)]
struct SavedCallArguments {
    unchecked: bool,
    code: Vec<Code>,
    names: Vec<Expr>,
    types: Vec<Type>,
    errors: calls::ArgumentErrors,
    packed: bool,
}

/// Enclosing instance passed to a constructor at `new`.
pub(crate) enum AllocationOuter {
    /// Enclosing instance required by the class, if any.
    Enclosing,
    /// The compiled qualifier of `e.new C()` and its type.
    Qualified(Code, Type),
    Anonymous {
        body_end: usize,
        enclosing: bool,
        qualifier: Option<(Code, Type)>,
    },
}

fn none_dereference() -> BodyError {
    BodyError::MethodDeclaration("compiler.err.cant.deref: compiler.misc.type.none".into())
}

#[cfg(test)]
fn with_test_context(test: impl FnOnce(&mut Context<'_, '_>)) {
    use crate::classpath::{ClassPath, Libraries};
    let home = std::env::var_os("JAVA_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            let java = std::process::Command::new("java")
                .args(["-XshowSettings:properties", "-version"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&java.stderr)
                .lines()
                .find_map(|line| line.trim().strip_prefix("java.home = "))
                .expect("java.home")
                .into()
        });
    let versions = crate::versions::VersionOptions::new(crate::classpath::platform_version(&home))
        .resolve(
            false,
            false,
            &Default::default(),
            false,
            &mut Default::default(),
            &mut vec![],
        )
        .unwrap();
    let libraries = Libraries::new(
        |_| (ClassPath::new(vec![], versions.target), &[]),
        (Some(&home), versions),
        Default::default(),
        crate::classpath::SourcePreference::default(),
        false,
        (false, Default::default(), ConcatMode::IndyWithConstants),
    )
    .unwrap();
    let classes = Classes::new(&libraries);
    let class = classes.get("java/lang/Object").unwrap();
    test(&mut Context::new(
        class,
        &classes,
        &class.methods[0],
        &mut Pool::default(),
    ));
}
