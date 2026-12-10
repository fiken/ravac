use super::{
    CallContext, Context,
    calls::{Candidate, ReceiverType},
    generics, infer,
};
use crate::classpath::Classes;
use crate::diagnostics::where_clauses::{Declaration, WhereClauses};
use crate::diagnostics::{TypePrinter, display_method_symbol, variable_owner};
use crate::lint::Located;
use crate::syntax::{Class, Expr, Method, Type};
use std::cell::RefCell;
use std::collections::BTreeMap;

pub(crate) const KEY: &str = "compiler.note.verbose.resolve.multi";

#[derive(Clone, Copy, Default)]
pub(crate) struct Options {
    success: bool,
    applicable: bool,
    object_init: bool,
}

impl Options {
    pub fn parse(modes: &str) -> Self {
        let enabled = |name: &str| {
            modes.split(',').any(|s| s == name)
                || (modes.contains("all")
                    && !modes.split(',').any(|s| s.strip_prefix('-') == Some(name)))
        };
        Self {
            success: enabled("success"),
            applicable: enabled("applicable"),
            object_init: enabled("object-init"),
        }
    }

    pub fn notes(self, raw: bool) -> Option<Box<Notes>> {
        self.success.then(|| {
            Box::new(Notes {
                options: self,
                raw,
                events: Default::default(),
                ambiguous: Default::default(),
                poly_results: Default::default(),
                arguments: Default::default(),
            })
        })
    }
}

#[derive(Clone)]
struct PolyResult {
    declared: Type,
    standalone: Type,
    owner: String,
    method: usize,
}

pub(crate) struct Notes {
    options: Options,
    raw: bool,
    ambiguous: RefCell<crate::hash::HashSet<usize>>,
    poly_results: RefCell<crate::hash::HashMap<usize, PolyResult>>,
    // Sort eager arguments before resolution and deferred arguments after it at each nesting level.
    arguments: RefCell<Vec<(usize, u8, usize)>>,
    events: RefCell<BTreeMap<Vec<(usize, u8, usize)>, (usize, String)>>,
}

pub(super) struct Argument<'a>(&'a Notes);

impl Drop for Argument<'_> {
    fn drop(&mut self) {
        self.0.arguments.borrow_mut().pop();
    }
}

pub(super) struct Invocation<'a> {
    pub owner: &'a Class,
    pub offset: usize,
    pub receiver: ReceiverType<'a>,
    pub args: &'a [Expr],
    pub actual: &'a [Type],
    pub explicit: Option<&'a [Type]>,
    pub phase: &'static str,
}

impl Invocation<'_> {
    fn instantiated(
        &self,
        classes: &Classes<'_>,
        candidate: &Candidate<'_>,
        standalone: &[Type],
        diamond: bool,
    ) -> Option<(Vec<Type>, Type)> {
        if !candidate.generic() && !diamond {
            return None;
        }
        let inferred = if self.explicit.is_none() {
            infer::from_arguments(
                classes,
                candidate.owner,
                self.receiver.ty(),
                candidate,
                standalone,
                CallContext::Standalone(None),
            )
        } else {
            None
        };
        let (params, result) = inferred.map_or_else(
            || (candidate.params.clone(), candidate.result.clone()),
            |call| (call.params, call.result),
        );
        let constructed = if diamond {
            generics::diamond_from_arguments(
                classes,
                self.owner,
                self.receiver.ty(),
                candidate,
                standalone,
            )
            .or_else(|| generics::diamond_from_bounds(self.owner))
        } else {
            None
        };
        Some((params, constructed.unwrap_or(result)))
    }
}

fn candidate_note(raw: bool, index: usize, symbol: &str, signature: Option<String>) -> String {
    match (raw, signature) {
        (true, Some(sig)) => format!(
            "(compiler.misc.applicable.method.found.1: {index}, {symbol}, (compiler.misc.partial.inst.sig: {sig}))"
        ),
        (true, None) => format!("(compiler.misc.applicable.method.found: {index}, {symbol}, null)"),
        (false, Some(sig)) => {
            let sig = crate::messages::msg!("compiler.misc.partial.inst.sig", sig);
            crate::messages::msg!(
                "compiler.misc.applicable.method.found.1",
                index,
                symbol,
                sig
            )
        }
        (false, None) => {
            crate::messages::msg!("compiler.misc.applicable.method.found", index, symbol)
        }
    }
}

impl Notes {
    pub fn take(&self) -> Vec<(usize, usize, usize, String)> {
        self.poly_results.borrow_mut().clear();
        let ambiguous = self.ambiguous.take();
        self.events
            .take()
            .into_iter()
            .filter_map(|(path, (pos, message))| {
                let (root, phase, _) = path[0];
                let anchor = if phase == 2 { root.max(pos) } else { root };
                (!ambiguous.contains(&pos)).then_some((root, anchor, pos, message))
            })
            .collect()
    }

    pub(super) fn argument(&self, site: usize, index: usize, arg: &Expr) -> Argument<'_> {
        let deferred = matches!(
            arg,
            Expr::Call(_, _, _, None, _)
                | Expr::Lambda(_)
                | Expr::MethodReference(..)
                | Expr::ArrayConstructor(..)
                | Expr::Conditional(..)
                | Expr::Switch(_)
        ) || arg.uses_diamond();
        self.arguments
            .borrow_mut()
            .push((site, if deferred { 2 } else { 0 }, index));
        Argument(self)
    }

    pub(super) fn anonymous_body(&self, creation: usize) -> Argument<'_> {
        self.arguments.borrow_mut().push((creation, 1, 1));
        Argument(self)
    }

    pub(super) fn ambiguous(&self, offset: usize) {
        self.ambiguous.borrow_mut().insert(offset);
    }

    pub(super) fn selected(
        &self,
        ctx: &Context<'_, '_>,
        call: Invocation<'_>,
        applicable: &[(&Candidate<'_>, std::borrow::Cow<'_, [Type]>)],
        selected: usize,
    ) {
        let Invocation {
            owner,
            offset,
            receiver,
            args,
            actual,
            explicit,
            phase,
        } = call;
        let best = applicable[selected].0;
        if best.name == "<init>"
            && best.owner.name == "java/lang/Object"
            && !self.options.object_init
        {
            return;
        }
        let classes = ctx.classes;
        let raw = self.raw;
        let printer = || {
            if raw {
                TypePrinter::new(classes)
            } else {
                TypePrinter::new(classes).plain()
            }
        };
        let no_args = crate::messages::diag!(raw, "compiler.misc.no.args");
        let types = |types: &[Type]| {
            if types.is_empty() {
                no_args.to_owned()
            } else {
                printer().print_types(types)
            }
        };
        let nested = args
            .iter()
            .map(|arg| {
                let Expr::Call(_, _, _, None, Some(site)) = arg else {
                    return None;
                };
                self.poly_results.borrow().get(&site.selector).cloned()
            })
            .collect::<Vec<_>>();
        let standalone = actual
            .iter()
            .zip(&nested)
            .map(|(actual, result)| result.as_ref().map_or(actual, |p| &p.standalone).clone())
            .collect::<Vec<_>>();
        let scope = |p: &PolyResult| {
            let owner = classes.get(&p.owner).ok()?;
            Some(Declaration(owner, owner.methods.get(p.method)))
        };
        let diamond = matches!(receiver, ReceiverType::Diamond(_)) && owner.signature.is_some();
        let mut clauses = WhereClauses::default();
        for nested in nested.iter().flatten() {
            if let Some(scope) = scope(nested) {
                clauses.visit(classes, &nested.declared, scope);
            }
        }
        if self.options.applicable {
            if diamond {
                clauses.formals(classes, Declaration(owner, None));
            }
            for (candidate, _) in applicable.iter().rev() {
                clauses.formals(
                    classes,
                    Declaration(candidate.owner, Some(candidate.method)),
                );
            }
        }
        let args = if actual.is_empty() {
            no_args.to_owned()
        } else {
            args.iter()
                .zip(actual)
                .zip(&nested)
                .map(|((arg, ty), nested)| {
                    let ty = nested.as_ref().map_or(ty, |p| &p.declared);
                    if !raw && let Some(scope) = nested.as_ref().and_then(scope) {
                        return printer().print(&clauses.plain_type(ty, scope));
                    }
                    if ctx.deferred_result(arg) {
                        (crate::messages::diag!(raw, "compiler.misc.type.none")).to_owned()
                    } else {
                        if *ty == Type::Null && !raw {
                            "<null>".into()
                        } else {
                            printer().print(ty)
                        }
                    }
                })
                .collect::<Vec<_>>()
                .join(",")
        };
        let site = variable_owner(classes, if best.imported { ctx.class } else { owner }, raw).1;
        let mut selected_index = -1;
        let mut candidates = Vec::new();
        for group in applicable.chunk_by(|a, b| std::ptr::eq(a.0.owner, b.0.owner)) {
            for (candidate, _) in group.iter().rev() {
                let is_best = std::ptr::eq(*candidate, best);
                if !is_best && !self.options.applicable {
                    continue;
                }
                let inst = call.instantiated(classes, candidate, &standalone, diamond);
                if is_best
                    && explicit.is_none()
                    && let Some((_, result)) = &inst
                    && candidate
                        .binary_signature
                        .as_deref()
                        .is_some_and(crate::signature::result_depends_on_formals)
                    && let Some(method) = candidate
                        .owner
                        .methods
                        .iter()
                        .position(|m| std::ptr::eq(m, candidate.method))
                    && let Ok(Some((_, declared))) = generics::member_signature(
                        classes,
                        candidate.owner,
                        receiver.ty().unwrap_or(&candidate.owner.declaration_type()),
                        candidate,
                    )
                {
                    self.poly_results.borrow_mut().insert(
                        offset,
                        PolyResult {
                            declared,
                            standalone: result.clone(),
                            owner: candidate.owner.name.clone(),
                            method,
                        },
                    );
                }
                if !self.options.applicable {
                    continue;
                }
                let i = candidates.len();
                if is_best {
                    selected_index = i as isize;
                }
                let name = if candidate.name == "<init>" {
                    variable_owner(classes, candidate.owner, raw).1
                } else {
                    candidate.name.clone()
                };
                let mut symbol = if raw {
                    display_method_symbol(classes, candidate, &name, true)
                } else {
                    clauses.plain_symbol(
                        classes,
                        Declaration(candidate.owner, Some(candidate.method)),
                        &name,
                    )
                };
                if diamond
                    && let Some((vars, _)) =
                        crate::signature::formals(owner.signature.as_deref().unwrap())
                {
                    let vars = vars.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(",");
                    if symbol.starts_with('<') {
                        symbol.insert_str(1, &format!("{vars},"));
                    } else {
                        symbol = format!("<{vars}>{symbol}");
                    }
                }
                let signature = inst.map(|(params, result)| {
                    format!(
                        "({}){}",
                        printer().print_types(&params),
                        printer().print(&result)
                    )
                });
                candidates.push(candidate_note(raw, i, &symbol, signature));
            }
        }
        let name = &best.name;
        let explicit = types(explicit.unwrap_or_default());
        self.record(
            (offset, offset),
            name,
            &site,
            selected_index,
            phase,
            &args,
            &explicit,
            candidates,
            if raw {
                String::new()
            } else {
                clauses.render_plain(classes)
            },
        );
    }

    pub(super) fn anonymous_constructor(
        &self,
        classes: &Classes<'_>,
        class: &Class,
        init: &Method,
        offset: usize,
        end: usize,
        actual: &[Type],
        phase: &'static str,
    ) {
        let raw = self.raw;
        let owner = variable_owner(classes, class, raw).1;
        let symbol = display_method_symbol(classes, init, &owner, raw);
        let candidates = if self.options.applicable {
            vec![candidate_note(raw, 0, &symbol, None)]
        } else {
            Vec::new()
        };
        let empty = crate::messages::diag!(raw, "compiler.misc.no.args");
        let args = if actual.is_empty() {
            empty.clone()
        } else {
            TypePrinter::new(classes).qualified(raw).print_types(actual)
        };
        self.record(
            (end, offset),
            "<init>",
            &owner,
            if candidates.is_empty() { -1 } else { 0 },
            phase,
            &args,
            &empty,
            candidates,
            String::new(),
        );
    }

    fn record(
        &self,
        position: (usize, usize),
        name: &str,
        site: &str,
        selected_index: isize,
        phase: &str,
        args: &str,
        explicit: &str,
        candidates: Vec<String>,
        clauses: String,
    ) {
        let raw = self.raw;
        let message = if raw {
            let tail = if candidates.is_empty() {
                String::new()
            } else {
                format!(",{{{}}}", candidates.join(","))
            };
            format!("{KEY}: {name}, {site}, {selected_index}, {phase}, {args}, {explicit}{tail}")
        } else {
            let args: [&dyn std::fmt::Display; 6] =
                [&name, &site, &selected_index, &phase, &args, &explicit];
            let mut text = crate::messages::multiline(KEY, &args, &candidates);
            if candidates.is_empty() {
                // Without candidates, the template's closing `candidates:` line is dropped.
                text.truncate(text.rfind('\n').unwrap_or(text.len()));
            }
            format!("Note: {text}")
        };
        let mut path = self.arguments.borrow().clone();
        path.push((position.0, 1, 0));
        self.events
            .borrow_mut()
            .insert(path, (position.1, message + &clauses));
    }
}

pub(crate) fn merge_notes(diagnostics: &mut Vec<Located>, mut notes: Vec<(usize, Located)>) {
    if notes.is_empty() {
        return;
    }
    notes.sort_by_key(|(root, entry)| (entry.0, *root));
    let mut notes = notes.into_iter().peekable();
    let entries = std::mem::take(diagnostics);
    for entry in entries {
        while let Some((_, note)) = notes.next_if(|(_, n)| (n.0, n.1) <= (entry.0, entry.1)) {
            diagnostics.push(note);
        }
        diagnostics.push(entry);
    }
    diagnostics.extend(notes.map(|(_, note)| note));
}
