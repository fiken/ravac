use super::names::NameScope;
use super::notes;
use super::{TypePrinter, method_symbol, print_types};
use crate::classpath::Classes;
use crate::messages;
use crate::signature::{formals, scoped_parameters};
use crate::syntax::{CapturedType, Class, Method, Type};
use std::fmt::Write;

#[derive(Clone)]
pub struct InferredArgument {
    pub variables: Vec<String>,
    pub methods: Vec<(std::ops::Range<usize>, String, usize)>,
    pub mismatch: String,
    pub varargs: bool,
    pub deferred: bool,
}

impl InferredArgument {
    pub(crate) fn collect<'a>(&self, classes: &'a Classes<'_>, clauses: &mut WhereClauses<'a>) {
        for (_, owner, method) in &self.methods {
            if let Ok(owner) = classes.get(owner) {
                clauses.formals(classes, Declaration(owner, owner.methods.get(*method)));
            }
        }
    }

    pub(crate) fn reason(&self, classes: &Classes<'_>, clauses: &WhereClauses<'_>) -> String {
        let names = self
            .variables
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let label = classes
                    .disambiguate_tvars
                    .get()
                    .then(|| {
                        let (_, owner, method) =
                            self.methods.iter().find(|(vars, _, _)| vars.contains(&i))?;
                        let owner = classes.get(owner).ok()?;
                        clauses.variable_label(name, Declaration(owner, owner.methods.get(*method)))
                    })
                    .flatten();
                label.unwrap_or_else(|| name.clone())
            })
            .collect::<Vec<_>>()
            .join(",");
        let key = if self.varargs {
            "varargs.argument.mismatch"
        } else {
            "no.conforming.assignment.exists"
        };
        format!("(compiler.misc.infer.{key}: {names}, {})", self.mismatch)
    }

    pub(crate) fn diagnostic(&self, classes: &Classes<'_>) -> (String, String) {
        let mut clauses = WhereClauses::default();
        self.collect(classes, &mut clauses);
        let reason = self.reason(classes, &clauses);
        let suffix = if classes.where_clauses.get() {
            clauses.render(classes)
        } else {
            String::new()
        };
        (reason, suffix)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Declaration<'a>(pub &'a Class, pub Option<&'a Method>);

impl<'a> Declaration<'a> {
    fn signature(self) -> Option<&'a str> {
        match self.1 {
            Some(method) => method.binary_signature.as_deref(),
            None => self.0.signature.as_deref(),
        }
    }

    fn enclosing(self, classes: &'a Classes<'_>) -> Option<Self> {
        if self.1.is_some() {
            return Some(Self(self.0, None));
        }
        let owner = classes.find(self.0.enclosing.as_deref()?).ok()??;
        Some(Self(owner, self.0.declaring_method_in(owner)))
    }

    fn declares(self, name: &str) -> bool {
        self.signature()
            .and_then(formals)
            .is_some_and(|(vars, _)| vars.iter().any(|(v, _)| *v == name))
    }

    fn parameter(self, classes: &'a Classes<'_>, name: &str) -> Option<(Self, Type)> {
        let outer = || self.enclosing(classes);
        if let Some(signature) = self.signature()
            && self.declares(name)
        {
            let params =
                scoped_parameters(signature, &|n| Some(outer()?.parameter(classes, n)?.1))?;
            return params
                .into_iter()
                .find(|(n, _)| *n == name)
                .map(|(_, ty)| (self, ty));
        }
        outer()?.parameter(classes, name)
    }

    pub(crate) fn class_parameter(
        self,
        classes: &'a Classes<'_>,
        name: &str,
        owner: &Class,
    ) -> bool {
        self.parameter(classes, name)
            .is_some_and(|(scope, _)| scope.1.is_none() && std::ptr::eq(scope.0, owner))
    }

    pub(crate) fn shadowing_parameters(
        self,
        classes: &'a Classes<'_>,
        owner: &Class,
    ) -> crate::hash::HashSet<&'a str> {
        let mut names = crate::hash::HashSet::default();
        for scope in std::iter::successors(Some(self), |s| s.enclosing(classes)) {
            if scope.1.is_none() && std::ptr::eq(scope.0, owner) {
                break;
            }
            if let Some((parameters, _)) = scope.signature().and_then(formals) {
                names.extend(parameters.into_iter().map(|(name, _)| name));
            }
        }
        names
    }

    fn same(self, other: Self) -> bool {
        std::ptr::eq(self.0, other.0)
            && match (self.1, other.1) {
                (Some(a), Some(b)) => std::ptr::eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

/// Where a type variable of a where clause comes from.
#[derive(Clone)]
enum Origin<'a> {
    Declared(Declaration<'a>),
    /// A type variable javac's inference made up, under a name unique to the message.
    Fresh(String),
}

impl Origin<'_> {
    fn declared(&self, scope: Declaration<'_>) -> bool {
        matches!(self, Self::Declared(declaration) if declaration.same(scope))
    }
}

#[derive(Default)]
pub(crate) struct WhereClauses<'a> {
    variables: Vec<(String, Type, Origin<'a>)>,
    captures: Vec<CapturedType>,
    intersections: Vec<Type>,
    /// Methods whose signature `variable` has visited.
    signatures: Vec<Declaration<'a>>,
    /// Print class names in the plain format as javac's rich formatter does.
    pub(crate) simple_names: bool,
    pub(crate) names: Option<Box<super::names::SimpleNames>>,
}

impl<'a> WhereClauses<'a> {
    pub fn visit(&mut self, classes: &'a Classes<'_>, ty: &Type, scope: Declaration<'a>) {
        self.visit_in(classes, ty, &|_| scope);
    }

    pub fn visit_in(
        &mut self,
        classes: &'a Classes<'_>,
        ty: &Type,
        scope: &impl Fn(&str) -> Declaration<'a>,
    ) {
        let rich = classes.plain_from_raw();
        match ty {
            Type::Variable(name, bound) if rich && name.starts_with(crate::syntax::FRESH_VARIABLE) => {
                if self.fresh_index(name).is_none() {
                    let shown = name.rsplit('.').next().unwrap().to_owned();
                    self.variables.push((shown, (**bound).clone(), Origin::Fresh(name.to_string())));
                    self.visit_bounds(classes, bound, scope);
                }
            }
            Type::Variable(name, _) => self.variable(classes, name, scope(name)),
            Type::Intersection(_) if rich => {
                if !self.intersections.contains(ty) {
                    self.intersections.push(ty.clone());
                    self.visit_bounds(classes, ty, scope);
                }
            }
            Type::Object(name) if name.contains('$') => {
                if let Some(parent) = classes
                    .find(name)
                    .ok()
                    .flatten()
                    .and_then(|c| c.anonymous.as_ref()?.generic_parent.get())
                {
                    self.visit_in(classes, parent, scope);
                }
            }
            Type::Parameterized(_, args) | Type::Intersection(args) => {
                for arg in args {
                    self.visit_in(classes, arg, scope);
                }
            }
            Type::Member(outer, inner) if rich => {
                self.visit_in(classes, inner, scope);
                self.visit_in(classes, outer, scope);
            }
            Type::Member(outer, inner) => {
                self.visit_in(classes, outer, scope);
                self.visit_in(classes, inner, scope);
            }
            Type::Array(t, _) | Type::Extends(t) | Type::Super(t) => {
                self.visit_in(classes, t, scope)
            }
            Type::Capture(c) if !self.captures.contains(c) => {
                let c = c.unfolded();
                self.captures.push(c.as_ref().clone());
                self.visit_in(classes, &c.wildcard, scope);
                self.visit_in(classes, &c.upper, scope);
            }
            _ => {}
        }
    }

    fn fresh_index(&self, name: &str) -> Option<usize> {
        self.variables
            .iter()
            .position(|(_, _, origin)| matches!(origin, Origin::Fresh(id) if id == name))
    }

    fn visit_bounds(
        &mut self,
        classes: &'a Classes<'_>,
        bound: &Type,
        scope: &impl Fn(&str) -> Declaration<'a>,
    ) {
        match bound {
            Type::Intersection(bounds) => {
                for bound in bounds {
                    self.visit_in(classes, bound, scope);
                }
            }
            _ => self.visit_in(classes, bound, scope),
        }
    }

    /// The name of a type variable, capture or intersection in a raw diagnostic with these
    /// clauses.
    pub(super) fn type_label(
        &self,
        classes: &Classes<'_>,
        ty: &Type,
        scope: Option<Declaration<'_>>,
    ) -> Option<String> {
        match ty {
            Type::Variable(name, _) => match self.fresh_index(name) {
                Some(i) => Some(self.label(i).unwrap_or_else(|| self.variables[i].0.clone())),
                None => self.variable_label(name, scope?.parameter(classes, name)?.0),
            },
            Type::Capture(c) => {
                let i = self.captures.iter().position(|other| other == c.as_ref())?;
                Some(format!("compiler.misc.captured.type: {}", i + 1))
            }
            Type::Intersection(_) => {
                let i = self.intersections.iter().position(|other| other == ty)?;
                Some(format!("compiler.misc.intersection.type: {}", i + 1))
            }
            _ => None,
        }
    }

    pub fn formals(&mut self, classes: &'a Classes<'_>, scope: Declaration<'a>) {
        if let Some((formals, _)) = scope.signature().and_then(crate::signature::formals) {
            for (name, _) in formals {
                if !self.declared(name, scope) {
                    self.variable(classes, name, scope);
                }
            }
        }
    }

    fn declared(&self, name: &str, scope: Declaration<'_>) -> bool {
        self.variables.iter().any(|(n, _, s)| n == name && s.declared(scope))
    }

    pub(crate) fn variable(
        &mut self,
        classes: &'a Classes<'_>,
        name: &str,
        scope: Declaration<'a>,
    ) {
        let declaring = std::iter::successors(Some(scope), |s| s.enclosing(classes)).find(|s| s.declares(name));
        if declaring.is_none_or(|scope| self.declared(name, scope)) {
            return;
        }
        let Some((scope, Type::Variable(_, bound))) = scope.parameter(classes, name) else {
            return;
        };
        self.variables
            .push((name.into(), (*bound).clone(), Origin::Declared(scope)));
        if let Some(method) = scope.1 {
            self.formals(classes, scope);
            if !self.signatures.iter().any(|s| s.same(scope)) {
                self.signatures.push(scope);
                self.signature(classes, method, scope);
            }
        }
        self.visit_bounds(classes, &bound, &|_| scope);
    }

    pub(crate) fn signature(&mut self, classes: &'a Classes<'_>, method: &Method, scope: Declaration<'a>) {
        // A loaded method declares its generic parameters in its signature.
        let generic = method.binary_signature.as_deref().and_then(crate::signature::warning_types);
        let mut result = None;
        match generic {
            Some((_, params, generic)) => {
                params.iter().for_each(|param| self.visit(classes, param, scope));
                result = generic;
            }
            None => method.params.iter().for_each(|(_, param)| self.visit(classes, param, scope)),
        }
        self.visit(classes, result.as_ref().unwrap_or(&method.ret), scope);
    }

    pub(crate) fn truncate_captures(&mut self, len: usize) {
        self.captures.truncate(len);
    }

    pub fn captures(&self) -> &[CapturedType] {
        &self.captures
    }

    fn ordinal(&self, index: usize) -> Option<usize> {
        let name = &self.variables[index].0;
        let count = |entries: &[(String, Type, Origin)]| {
            entries.iter().filter(|(n, _, _)| n == name).count()
        };
        (count(&self.variables) > 1).then(|| count(&self.variables[..=index]))
    }

    fn label(&self, index: usize) -> Option<String> {
        self.ordinal(index).map(|ordinal| {
            format!(
                "compiler.misc.type.var: {}, {ordinal}",
                self.variables[index].0
            )
        })
    }

    pub fn variable_label(&self, name: &str, scope: Declaration<'_>) -> Option<String> {
        let i = self
            .variables
            .iter()
            .position(|(n, _, owner)| n == name && owner.declared(scope))?;
        self.label(i)
    }

    pub fn labels(&self) -> Vec<(String, Type, String)> {
        self.variables
            .iter()
            .enumerate()
            .filter_map(|(i, (name, bound, _))| Some((name.clone(), bound.clone(), self.label(i)?)))
            .collect()
    }

    pub fn scope<'s>(
        &self,
        classes: &'s Classes<'_>,
        scope: Declaration<'s>,
    ) -> Option<NameScope<'s>> {
        self.scope_for(classes, &|_| scope)
    }

    pub fn scope_for<'s>(
        &self,
        classes: &'s Classes<'_>,
        scope: &impl Fn(&str) -> Declaration<'s>,
    ) -> Option<NameScope<'s>> {
        self.call_scope_for(classes, scope, None)
    }

    /// `scope_for` a method's candidate, which also labels the variables that `caller` sees for
    /// the bounds its arguments give.
    pub fn call_scope_for<'s>(
        &self,
        classes: &'s Classes<'_>,
        scope: &impl Fn(&str) -> Declaration<'s>,
        caller: Option<Declaration<'s>>,
    ) -> Option<NameScope<'s>> {
        if !classes.disambiguate_tvars.get() || self.variables.is_empty() {
            return None;
        }
        NameScope::enter(classes, |names| {
            names.scoped_variables.clear();
            names.class_variables.clear();
            names.caller_variables.clear();
            for (i, (name, _, owner)) in self.variables.iter().enumerate() {
                if let Some(caller) = caller
                    && let Some(label) = self.label(i)
                    && caller
                        .parameter(classes, name)
                        .is_some_and(|(found, _)| owner.declared(found))
                {
                    names.caller_variables.push((name.clone(), label));
                }
            }
            for (i, (name, _, owner)) in self.variables.iter().enumerate() {
                if let Some(label) = self.label(i)
                    && let Origin::Declared(Declaration(class, None)) = owner
                {
                    names.class_variables.push((class.name.clone(), name.clone(), label));
                }
                if let Some(label) = self.label(i)
                    && scope(name)
                        .parameter(classes, name)
                        .is_some_and(|(found, _)| owner.declared(found))
                {
                    names.scoped_variables.push((name.clone(), label));
                }
            }
        })
    }

    pub(crate) fn plain_descriptor(
        classes: &'a Classes<'_>,
        owner: &'a Class,
        method: &'a Method,
        formals: &[(&str, Type)],
    ) -> String {
        let scope = Declaration(owner, Some(method));
        let mut clauses = Self::default();
        for (name, ty) in formals {
            if let Type::Variable(_, bound) = ty {
                clauses.variables.push((
                    (*name).into(),
                    (**bound).clone(),
                    Origin::Declared(scope),
                ));
            }
        }
        if let Some((_, params)) = method
            .binary_signature
            .as_deref()
            .and_then(crate::signature::warning_parameters)
        {
            for param in params {
                clauses.visit(classes, &param, scope);
            }
        }
        clauses.render_plain(classes)
    }

    pub(crate) fn plain_name(&self, name: &str, scope: Declaration<'_>) -> Option<String> {
        let index = self
            .variables
            .iter()
            .position(|(n, _, d)| name == n && d.declared(scope))?;
        self.plain_label(index)
    }

    fn plain_label(&self, index: usize) -> Option<String> {
        self.ordinal(index)
            .map(|ordinal| format!("{}#{ordinal}", self.variables[index].0))
    }

    /// In an argument mismatch the wrapper's fresh result extends the fresh
    /// callback result. Their declared counterparts have separate ordinals.
    pub(crate) fn plain_fresh_chain(
        &mut self, classes: &'a Classes<'_>, scope: Declaration<'a>, name: &str,
        result: &str, bounds: impl Into<Vec<Type>>,
    ) -> String {
        let i = self.variables.len();
        self.variables.push((name.to_owned(), Type::Void, Origin::Fresh(i.to_string())));
        self.variables.push((result.to_owned(), Type::Void, Origin::Fresh((i + 1).to_string())));
        self.formals(classes, scope);
        let parent = self.plain_label(i + 1).unwrap_or_else(|| result.to_owned());
        let upper = self.plain_type(&Type::Intersection(bounds.into()), scope);
        self.variables[i].1 = Type::Variable(parent.into(), upper.clone().into());
        self.variables[i + 1].1 = upper;
        self.plain_label(i).unwrap_or_else(|| name.to_owned())
    }

    /// A failed conversion between fresh variables can mention the
    /// declaration of the second variable in the bounds of the first.
    /// Register both before assigning the ordinals in those bounds.
    pub(crate) fn plain_fresh_pair(
        &mut self,
        scope: Declaration<'_>,
        bounds: [(String, Type); 2],
    ) -> [String; 2] {
        let [(a, x), (b, y)] = bounds;
        self.plain_fresh_pair_with(scope, [a, b], |_| [x, y])
    }

    // A recursive bound can refer to its own freshly allocated ordinal.
    pub(crate) fn plain_fresh_pair_with(
        &mut self,
        scope: Declaration<'_>,
        names: [String; 2],
        bounds: impl FnOnce(&[String; 2]) -> [Type; 2],
    ) -> [String; 2] {
        let start = self.variables.len();
        for name in names {
            let id = self.variables.len().to_string();
            self.variables.push((name, Type::Void, Origin::Fresh(id)));
        }
        let labels = [start, start + 1].map(|i| {
            self.plain_label(i).unwrap_or_else(|| self.variables[i].0.clone())
        });
        for (i, bound) in bounds(&labels).iter().enumerate() {
            self.variables[start + i].1 = self.plain_type(bound, scope);
        }
        labels
    }

    /// Registers the fresh type variables of `ty`, which `candidate` tells apart from those
    /// of other candidates, and names them as the where clause does.
    pub(crate) fn plain_fresh(
        &mut self,
        classes: &'a Classes<'_>,
        ty: &Type,
        candidate: usize,
        scope: Declaration<'a>,
    ) -> Type {
        let fresh = std::cell::RefCell::new(vec![]);
        crate::syntax::map_variables(ty, &|name, bound| {
            name.starts_with(crate::syntax::FRESH_VARIABLE)
                .then(|| fresh.borrow_mut().push((name.to_owned(), bound.clone())));
            None
        });
        for (name, bound) in fresh.into_inner() {
            let id = format!("{candidate}:{name}");
            if !self
                .variables
                .iter()
                .any(|(_, _, origin)| matches!(origin, Origin::Fresh(other) if *other == id))
            {
                let shown = name.rsplit('.').next().unwrap().to_owned();
                self.variables
                    .push((shown, bound.clone(), Origin::Fresh(id)));
                self.visit(classes, &bound, scope);
            }
        }
        self.plain_fresh_type(ty, candidate)
    }

    fn plain_fresh_type(&self, ty: &Type, candidate: usize) -> Type {
        crate::syntax::map_variables(ty, &|name, bound| {
            let id = format!("{candidate}:{name}");
            let index = self.variables.iter().position(
                |(_, _, origin)| matches!(origin, Origin::Fresh(other) if *other == id),
            )?;
            let label = self
                .plain_label(index)
                .unwrap_or_else(|| self.variables[index].0.clone());
            Some(Type::Variable(label.into(), bound.clone().into()))
        })
    }

    /// A recursive bound can refer to the declared variable or its fresh
    /// copy. Assign labels only after both have been registered.
    pub(crate) fn label_fresh_bounds(&mut self, scope: Declaration<'_>) {
        for i in 0..self.variables.len() {
            let (_, bound, origin) = &self.variables[i];
            if matches!(origin, Origin::Fresh(_)) {
                self.variables[i].1 = self.plain_type(&self.plain_fresh_type(bound, 0), scope);
            }
        }
    }

    /// A failed inference may mention both the declared variable and its
    /// fresh copy. Use the same labels in the bounds and the where clause.
    pub(crate) fn plain_inference_bounds(
        &mut self,
        classes: &'a Classes<'_>,
        bounds: Vec<Type>,
        scope: Declaration<'a>,
    ) -> Vec<Type> {
        let Type::Intersection(bounds) = self.plain_fresh(classes, &Type::Intersection(bounds), 0, scope)
        else {
            unreachable!()
        };
        for i in 0..self.variables.len() {
            let (_, bound, origin) = &self.variables[i];
            self.variables[i].1 = match origin {
                Origin::Declared(scope) => self.plain_type(bound, *scope),
                Origin::Fresh(_) => self.plain_fresh_type(bound, 0),
            };
        }
        bounds
    }

    /// `ty` as javac's rich formatter prints it: with the names of the where clauses.
    pub(crate) fn plain_print(
        &self,
        classes: &Classes<'_>,
        ty: &Type,
        scope: Declaration<'_>,
    ) -> String {
        self.plain_printed(classes, &self.caller_type(classes, ty, scope))
    }

    pub(crate) fn caller_type(
        &self,
        classes: &Classes<'_>,
        ty: &Type,
        scope: Declaration<'_>,
    ) -> Type {
        crate::syntax::map_variables(ty, &|name, bound| {
            let (declaring, _) = scope.parameter(classes, name)?;
            self.plain_name(name, declaring)
                .map(|label| Type::Variable(label.into(), bound.clone().into()))
        })
    }

    /// `caller_type` with a scope for each variable.
    pub(crate) fn plain_type_in(
        &self,
        classes: &Classes<'_>,
        ty: &Type,
        scope: &impl Fn(&str) -> Declaration<'a>,
    ) -> Type {
        crate::syntax::map_variables(ty, &|name, bound| {
            let (declaring, _) = scope(name).parameter(classes, name)?;
            self.plain_name(name, declaring)
                .map(|label| Type::Variable(label.into(), bound.clone().into()))
        })
    }

    fn plain_printer<'c>(&'c self, classes: &'c Classes<'c>) -> TypePrinter<'c> {
        let printer = TypePrinter::new(classes);
        if let Some(names) = &self.names {
            printer.plain().names(names)
        } else if self.simple_names {
            printer.simple()
        } else {
            printer.plain()
        }
    }

    fn plain_printed(&self, classes: &Classes<'_>, ty: &Type) -> String {
        let captures: Vec<Type> = self
            .captures
            .iter()
            .map(|c| Type::Capture(c.clone().into()))
            .collect();
        let mut printer = self.plain_printer(classes);
        for capture in &captures {
            printer.print(capture);
        }
        printer.print(ty)
    }

    pub(crate) fn plain_type(&self, ty: &Type, scope: Declaration<'_>) -> Type {
        crate::syntax::map_variables(ty, &|name, bound| {
            self.plain_name(name, scope)
                .map(|label| Type::Variable(label.into(), bound.clone().into()))
        })
    }

    pub(crate) fn plain_symbol(
        &self,
        classes: &Classes<'_>,
        scope: Declaration<'_>,
        name: &str,
    ) -> String {
        let method = scope.1.unwrap();
        let Some((prefix, params)) = method
            .binary_signature
            .as_deref()
            .and_then(crate::signature::warning_parameters)
        else {
            return super::display_method_symbol(classes, method, name, false);
        };
        let prefix = if prefix.is_empty() {
            prefix
        } else {
            let vars = prefix
                .trim_start_matches('<')
                .trim_end_matches('>')
                .split(',')
                .map(|n| self.plain_name(n, scope).unwrap_or_else(|| n.to_owned()))
                .collect::<Vec<_>>()
                .join(",");
            format!("<{vars}>")
        };
        let params = params
            .iter()
            .map(|p| self.caller_type(classes, p, scope))
            .collect::<Vec<_>>();
        super::format_method_symbol(
            classes,
            method,
            name,
            &prefix,
            &params,
            self.plain_printer(classes),
        )
    }

    pub(crate) fn render_plain(&self, classes: &Classes<'_>) -> String {
        self.render_plain_in(classes, None)
    }

    pub(crate) fn render_plain_in(&self, classes: &Classes<'_>, caller: Option<Declaration<'_>>) -> String {
        let mut text = String::new();
        if !self.variables.is_empty() {
            let name = |index: usize| {
                self.plain_label(index)
                    .unwrap_or_else(|| self.variables[index].0.clone())
            };
            let names = (0..self.variables.len())
                .map(name)
                .collect::<Vec<_>>()
                .join(",");
            let plural = if self.variables.len() == 1 { "" } else { ".1" };
            let key = format!("compiler.misc.where.description.typevar{plural}");
            write!(text, "\n  {}", messages::text(&key, &[&names])).unwrap();
            for (index, (_, bound, origin)) in self.variables.iter().enumerate() {
                let name = name(index);
                match origin {
                    Origin::Declared(scope) => {
                        let bound = self.plain_type(bound, *scope);
                        let mut printer = self.plain_printer(classes);
                        let bounds = match &bound {
                            Type::Intersection(types) => printer.print_types(types),
                            ty => printer.print(ty),
                        };
                        let (kind, location) = match scope.1 {
                            Some(method) if method.name == "<init>" => {
                                let class = scope.0;
                                let outer = class.enclosing.as_deref().map(|outer| format!("{outer}$"));
                                let name = outer
                                    .and_then(|outer| class.name.strip_prefix(&outer))
                                    .unwrap_or(class.name.rsplit('/').next().unwrap());
                                ("constructor", self.plain_symbol(classes, *scope, name))
                            }
                            Some(method) => {
                                ("method", self.plain_symbol(classes, *scope, &method.name))
                            }
                            None => (scope.0.diagnostic_kind(), printer.class_name(&scope.0.name)),
                        };
                        let kind = messages::kind(false, kind);
                        let args: [&dyn std::fmt::Display; 4] = [&name, &bounds, &kind, &location];
                        let clause = messages::text("compiler.misc.where.typevar", &args);
                        write!(text, "\n    {clause}").unwrap();
                    }
                    Origin::Fresh(_) => {
                        let bounds = match bound {
                            Type::Intersection(types) => types
                                .iter()
                                .map(|ty| self.plain_printed(classes, ty))
                                .collect::<Vec<_>>()
                                .join(","),
                            ty => self.plain_printed(classes, ty),
                        };
                        let clause =
                            messages::text("compiler.misc.where.fresh.typevar", &[&name, &bounds]);
                        write!(text, "\n    {clause}").unwrap();
                    }
                }
            }
        }
        if !self.captures.is_empty() {
            let names = (1..=self.captures.len())
                .map(|i| format!("CAP#{i}"))
                .collect::<Vec<_>>()
                .join(",");
            let plural = if self.captures.len() == 1 { "" } else { ".1" };
            let key = format!("compiler.misc.where.description.captured{plural}");
            write!(text, "\n  {}", messages::text(&key, &[&names])).unwrap();
            for (i, capture) in self.captures.iter().enumerate() {
                let print = |ty: &Type| match caller {
                    Some(scope) => self.plain_print(classes, ty, scope),
                    None => self.plain_printed(classes, ty),
                };
                let upper = print(&capture.upper);
                let (key, lower) = match &capture.wildcard {
                    Type::Super(lower) => (
                        "compiler.misc.where.captured",
                        print(lower),
                    ),
                    _ => ("compiler.misc.where.captured.1", String::new()),
                };
                let wildcard = print(&capture.wildcard);
                let name = format!("CAP#{}", i + 1);
                let args: [&dyn std::fmt::Display; 4] = [&name, &upper, &lower, &wildcard];
                write!(text, "\n    {}", messages::text(key, &args)).unwrap();
            }
        }
        text
    }

    pub fn render(&self, classes: &Classes<'_>) -> String {
        let mut text = String::new();
        let mut printer = TypePrinter::new(classes);
        let mut variables = Vec::with_capacity(self.variables.len());
        for (i, (name, bound, origin)) in self.variables.iter().enumerate() {
            let scope = match origin {
                Origin::Declared(scope) => scope,
                Origin::Fresh(_) if classes.plain_from_raw() => {
                    let label = self.label(i).unwrap_or_else(|| name.clone());
                    let bounds = match bound {
                        Type::Intersection(bounds) => print_types(classes, bounds),
                        _ => printer.print(bound),
                    };
                    let description = format!("(compiler.misc.where.fresh.typevar: {label}, {bounds})");
                    variables.push((label, description));
                    continue;
                }
                Origin::Fresh(_) => continue,
            };
            let _scope = self.scope(classes, *scope);
            let label = classes.disambiguate_tvars.get().then(|| self.label(i)).flatten();
            let label = label.as_deref().unwrap_or(name);
            let class = scope.0;
            let (kind, location) = notes::within(*scope, || match scope.1 {
                Some(m) if m.name == "<init>" => {
                    let name = printer.class_name(&class.name);
                    ("constructor", method_symbol(classes, m, &name))
                }
                Some(m) => ("method", method_symbol(classes, m, &m.name)),
                None => (class.diagnostic_kind(), printer.class_name(&class.name)),
            });
            let bounds = notes::within(*scope, || match bound {
                Type::Intersection(bounds) => print_types(classes, bounds),
                _ => printer.print(bound),
            });
            let description = format!(
                "(compiler.misc.where.typevar: {label}, {bounds}, kindname.{kind}, {location})"
            );
            variables.push((label.to_owned(), description));
        }
        append_group(&mut text, "typevar", variables);
        let mut captures = Vec::with_capacity(self.captures.len());
        for (i, capture) in self.captures.iter().enumerate() {
            let name = format!("compiler.misc.captured.type: {}", i + 1);
            let (suffix, lower) = match &capture.wildcard {
                Type::Super(lower) => ("", printer.print(lower)),
                _ => (".1", "compiler.misc.type.null".into()),
            };
            let upper = printer.print(&capture.upper);
            let wildcard = printer.print(&capture.wildcard);
            let description = format!(
                "(compiler.misc.where.captured{suffix}: {name}, {upper}, {lower}, {wildcard})"
            );
            captures.push((name, description));
        }
        append_group(&mut text, "captured", captures);
        let mut intersections = Vec::with_capacity(self.intersections.len());
        for (i, ty) in self.intersections.iter().enumerate() {
            let Type::Intersection(bounds) = ty else { continue };
            let name = notes::of_type(ty, &format!("compiler.misc.intersection.type: {}", i + 1));
            let interface = bounds
                .first()
                .and_then(Type::class_name)
                .and_then(|name| classes.find(&name).ok().flatten())
                .is_some_and(|class| class.flags & crate::syntax::INTERFACE != 0);
            let object = interface.then(|| printer.class_name("java/lang/Object"));
            let bounds: Vec<_> = object.into_iter().chain(bounds.iter().map(|b| printer.print(b))).collect();
            let description = format!("(compiler.misc.where.intersection: {name}, {})", bounds.join(","));
            intersections.push((name, description));
        }
        append_group(&mut text, "intersection", intersections);
        text
    }
}

fn append_group(text: &mut String, key: &str, entries: Vec<(String, String)>) {
    if entries.is_empty() {
        return;
    }
    let plural = if entries.len() > 1 { ".1" } else { "" };
    let (names, descriptions): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
    write!(
        text,
        "\n- compiler.misc.where.description.{key}{plural}: {},{{{}}}",
        names.join(","),
        descriptions.join(",")
    )
    .unwrap();
}
