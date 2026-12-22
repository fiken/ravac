use super::*;
use crate::constant::Constant;

/// Write only on change because forked children inherit the class.
pub(super) fn set_has_outer(cell: &std::cell::Cell<bool>, value: bool) {
    if cell.get() != value {
        cell.set(value);
    }
}

impl<'a> Context<'a, '_> {
    pub(super) fn local_class_has_outer(&self, class: &Class) -> bool {
        if self.before_super && self.classes.compiler_level >= 24 && class.flags & STATIC == 0 {
            return class
                .outer_this
                .early_enclosing
                .get_or_init(|| self.class.outer_instance().map(str::to_owned))
                .is_some();
        }
        // javac 25 decides on `this` capture after Lower, so a static lambda can declare it.
        !self.before_super
            && (self.slot("this").is_some()
                || self.classes.compiler_level >= 24
                    && self.lambda_site.is_some()
                    && self.lexical_method.flags & STATIC == 0)
    }

    pub(super) fn prepare_local_class(&mut self, name: &str) -> Result<()> {
        let class = self.classes.get(name)?;
        let local = class.local.as_ref().ok_or("expected local class")?;
        if local.bindings.get().is_none() {
            set_has_outer(&local.has_outer, self.local_class_has_outer(class));
        }
        if self.probing_types {
            return Ok(());
        }
        local.in_guard.set(self.ignore_thrown);
        if local.bindings.get().is_none() {
            let (_, used) = free_variables(self.classes, class, &self.visible_variables()?, vec![])?;
            let mut bindings = Vec::new();
            for (variable, ty) in used {
                let name = variable_name(&variable);
                let ty = match (ty, self.capture_slot(name)) {
                    (Some(ty), _) | (None, Some((_, ty))) => ty,
                    (None, None) => self
                        .enclosing_capture(&variable)?
                        .map(|(_, c)| c.field.ty.clone())
                        .ok_or("missing enclosing variable")?,
                };
                bindings.push(self.variable_binding(variable, &ty)?);
            }
            name_capture_fields(&mut bindings);
            local
                .bindings
                .set(bindings)
                .map_err(|_| "duplicate local class declaration")?;
            self.copy_captures(class)?;
            let visible = self.visible_locals();
            let constants = self
                .locals
                .iter()
                .enumerate()
                .filter(|(_, (n, _))| self.local_constants.contains_key(n))
                .map(|(i, (n, ty))| (i, variable_name(n), ty))
                .filter(|(i, name, _)| visible.get(name) == Some(i))
                .map(|(i, name, ty)| {
                    let field = name.to_owned();
                    let binding = self.capture_binding(Some(i), name, ty, field, String::new());
                    let mut field = binding.field;
                    field.flags = FINAL | STATIC;
                    field
                })
                .filter(|f| f.constant.get().is_some())
                .collect();
            let _ = local.constants.set(constants);
            self.check_capture_field_names(class);
            if let Some(scope) = self.serial_access {
                self.classes
                    .serial_scopes
                    .borrow_mut()
                    .insert(class.name.clone(), scope);
            }
            self.compile_group(class)?;
        }
        for c in local.bindings.get().unwrap() {
            self.check_capture(c)?;
        }
        self.leave_class_bodies(class);
        Ok(())
    }

    /// Compiles a local or anonymous class and its member classes. Returns the output of an
    /// anonymous class.
    pub(super) fn compile_group(&mut self, host: &Class) -> Result<Option<ClassOutput>> {
        let _lower = protected::enter_local_group(self.classes);
        let _addresses = self.enter_class_bodies(host);
        let mut anonymous = None;
        if let Some(anon) = &host.anonymous {
            anon.compiled.set(true);
        }
        let mut group = self.classes.local_groups[host.name.as_str()].clone();
        // A static local class can use classes that the method declaring it declared earlier.
        group.sort_by_cached_key(|member| {
            let mut statics = 0;
            let mut class = *member;
            while class.name != host.name {
                statics += usize::from(class.local.is_some());
                match class.enclosing.as_deref().map(|e| self.classes.get(e)) {
                    Some(Ok(outer)) => class = outer,
                    _ => break,
                }
            }
            statics
        });
        let mut ends = Vec::with_capacity(group.len());
        let base = self.diagnostics.as_ref().map_or(0, |d| d.len());
        for member in &group {
            let output = compile(member, self.classes, self.diagnostics.as_deref_mut())?;
            if member.anonymous.is_some() {
                anonymous = output;
            } else if let Some(output) = output
                && !self.classes.omitted(member)
            {
                self.classes
                    .local_outputs
                    .borrow_mut()
                    .insert(member.name.clone(), output);
            }
            ends.push(self.diagnostics.as_ref().map_or(0, |d| d.len()));
        }
        if let Some(diagnostics) = self.diagnostics.as_deref_mut() {
            inline_member_diagnostics(&group, base, &ends, diagnostics);
        }
        if self.probing_types {
            return Ok(anonymous);
        }
        // The creating method checks the variables that the host and its members use.
        for copy in group.iter().filter_map(|c| c.copied_captures.get()).flatten() {
            let mut bindings = host.bindings().into_iter().flatten();
            if let Some(binding) = bindings.find(|b| b.variable == copy.variable) {
                binding.add_uses(copy);
            }
        }
        for binding in host.bindings().into_iter().flatten() {
            let mut reads = binding.uninitialized.borrow_mut();
            if reads.len() > 1 {
                let mut ordered = vec![];
                let repeats = self.classes.compiler_level >= 24;
                order_uninitialized(host, &group, &reads, repeats, &mut ordered);
                *reads = ordered;
            }
        }
        // Members of enclosing local classes read their fields directly in javac 21.
        let mut scope = Some(self.class);
        while let Some(class) = scope {
            for binding in class.bindings().into_iter().flatten() {
                for read in binding.uninitialized.borrow_mut().iter_mut() {
                    if group.iter().any(|c| c.name == read.class) {
                        read.class.clone_from(&self.class.name);
                        read.initializer &= self.in_initializer();
                    }
                }
            }
            scope = match class.enclosing.as_deref() {
                Some(outer) => Some(self.classes.get(outer)?),
                None => None,
            };
        }
        Ok(anonymous)
    }

    /// javac 21's `Lower.ownerToCopyFreeVarsFrom`: an inner member class within `local` that
    /// extends it gets the same captured variables. javac 25's `Lower.freevars` collects each
    /// inner member class's own.
    pub(super) fn copy_captures(&self, local: &Class) -> Result<()> {
        let Some(bindings) = local.bindings().filter(|b| !b.is_empty()) else {
            return Ok(());
        };
        let mut pending = vec![];
        for member in self
            .classes
            .local_groups
            .get(local.name.as_str())
            .into_iter()
            .flatten()
        {
            if member.local.is_none()
                && member.anonymous.is_none()
                && member.flags & (STATIC | INTERFACE) == 0
                && self.local_owner_is(member, &local.name)?
                && (self.classes.compiler_level < 24 || !self.crosses_static(member, local)?)
            {
                pending.push(member);
            }
        }
        if self.classes.compiler_level < 24 {
            for member in pending {
                if self.extends_class(member, &local.name)? {
                    let _ = member
                        .copied_captures
                        .set(bindings.iter().map(Capture::inner).collect());
                }
            }
            return Ok(());
        }
        // `Lower` caches a class's free variables on first use, without those of a superclass it
        // has not yet reached.
        let order = first_uses(self.classes, local)?;
        pending.sort_by_key(|m| order.get_index_of(&m.name));
        let visible = bindings
            .iter()
            .filter(|b| b.field.constant.get().is_none())
            .map(|b| (b.local.as_str(), declaring_class(&b.variable)))
            .collect();
        for member in pending {
            let around = self.classes_around(member, local)?;
            let (_, used) = free_variables(self.classes, member, &visible, around.clone())?;
            let mut copies = vec![];
            for b in used.keys().filter_map(|v| bindings.iter().find(|b| b.variable == *v)) {
                let mut copy = b.inner();
                copy.field.name = format!("val${}", variable_name(&b.variable));
                for scope in &around {
                    if self.classes.find_field(scope, &b.local)?.is_some() {
                        copy.local.clone_from(&b.variable);
                    }
                }
                copies.push(copy);
            }
            name_capture_fields(&mut copies);
            let _ = member.copied_captures.set(copies);
        }
        let _ = local.free_variable_order.set(order);
        Ok(())
    }

    /// The classes from the one enclosing `member` out to `local`.
    fn classes_around(&self, member: &Class, local: &Class) -> Result<Vec<&'a Class>> {
        let mut around: Vec<&'a Class> = vec![];
        let mut scope = member;
        while scope.name != local.name
            && let Some(outer) = scope.enclosing.as_deref()
        {
            scope = self.classes.get(outer)?;
            around.push(self.classes.get(outer)?);
        }
        Ok(around)
    }

    /// Whether a static class encloses `member` within `local`.
    fn crosses_static(&self, member: &Class, local: &Class) -> Result<bool> {
        let mut scope = member;
        while scope.name != local.name {
            if scope.flags & (STATIC | INTERFACE) != 0 {
                return Ok(true);
            }
            let Some(outer) = scope.enclosing.as_deref() else {
                break;
            };
            scope = self.classes.get(outer)?;
        }
        Ok(false)
    }

    /// Whether the innermost local or anonymous class enclosing `class` is `local`.
    fn local_owner_is(&self, class: &Class, local: &str) -> Result<bool> {
        let mut current = class;
        while let Some(outer) = current.enclosing.as_deref() {
            let next = self.classes.get(outer)?;
            if next.local.is_some() || next.anonymous.is_some() {
                return Ok(outer == local);
            }
            current = next;
        }
        Ok(false)
    }

    fn extends_class(&self, class: &Class, name: &str) -> Result<bool> {
        let mut parent = class.parent.as_deref();
        while let Some(current) = parent {
            if current == name {
                return Ok(true);
            }
            parent = self.classes.get(current)?.parent.as_deref();
        }
        Ok(false)
    }

    pub(super) fn check_capture_field_names(&self, class: &Class) {
        let conflicts: Vec<_> = class
            .fields
            .iter()
            .filter(|f| {
                f.name.starts_with("val$")
                    && class
                        .local_captures()
                        .any(|c| c.field.name == f.name && c.field.ty.erased() == f.ty.erased())
            })
            .collect();
        if let Some(last) = conflicts.last() {
            let name = class.local.as_ref().map_or_else(
                || crate::diagnostics::anonymous_class_name(&class.name, true),
                |local| local.name.clone(),
            );
            let declaration = class.hierarchy_sites.as_ref().unwrap().declaration;
            for (offset, field) in std::iter::once((declaration, *last)).chain(
                conflicts
                    .iter()
                    .filter_map(|f| f.offset.map(|pos| (pos, *f))),
            ) {
                let message = format!(
                    "compiler.err.cannot.generate.class: {name}, (compiler.misc.synthetic.name.conflict: {}, {name})",
                    field.name
                );
                self.classes.lower_errors.borrow_mut().push(BodyDiagnostic {
                    offset,
                    kind: BodyError::MethodDeclaration(message),
                });
            }
        }
    }

    /// The variable a name means in this method, if a local variable.
    pub(super) fn variable(&self, name: &str) -> Result<Option<String>> {
        if let Some(index) = self.local_index(name) {
            let captured = self.captured_variables.get(&index).cloned();
            return Ok(Some(
                captured.unwrap_or_else(|| format!("{name}@{}", self.class.name)),
            ));
        }
        let field = self.lexical_field(name)?;
        Ok(field.and_then(|f| f.capture).map(|c| c.variable.clone()))
    }

    /// `capture.local` for a capture of the variable in this method.
    pub(super) fn capture_key<'c>(&self, capture: &'c Capture) -> Result<&'c str> {
        let name = variable_name(&capture.variable);
        let same = self.variable(name)?.as_ref() == Some(&capture.variable);
        Ok(if same { name } else { &capture.variable })
    }

    /// The innermost local of each name, by index in `locals`.
    pub(super) fn visible_locals(&self) -> HashMap<&str, usize> {
        let mut visible: HashMap<_, _> = self
            .locals
            .iter()
            .enumerate()
            .map(|(i, (name, _))| (name.as_str(), i))
            .filter(|(name, _)| *name != "this" && !name.starts_with('<') && !name.contains('@'))
            .collect();
        for (name, &index) in &self.captured_names {
            visible.entry(name).or_insert(index);
        }
        visible
    }

    /// The variables that a class declared here captures from this class. javac 21's
    /// `Lower.freevars` has only those of the declaring method.
    pub(super) fn capturable(&self) -> impl Iterator<Item = &'a Capture> {
        let is_static =
            self.lexical_method.flags & STATIC != 0 || self.initializer_static == Some(true);
        let modern = self.classes.compiler_level >= 24 && !is_static;
        let captured = self.class.local_captures();
        captured.filter(move |_| modern)
    }

    /// Names that mean local variables in a class declared here, with the classes whose methods
    /// declare them.
    pub(super) fn visible_variables(&self) -> Result<HashMap<&str, &str>> {
        let mut visible = HashMap::default();
        for (name, index) in self.visible_locals() {
            let captured = self.captured_variables.get(&index);
            visible.insert(name, captured.map_or(self.class.name.as_str(), |v| declaring_class(v)));
        }
        for name in self.capturable().map(|c| c.local.as_str()) {
            if !visible.contains_key(name)
                && let Some(capture) = self.lexical_field(name)?.and_then(|f| f.capture)
            {
                visible.insert(name, declaring_class(&capture.variable));
            }
        }
        Ok(visible)
    }

    pub(super) fn variable_binding(&self, variable: String, ty: &Type) -> Result<Capture> {
        let name = variable_name(&variable);
        let field = format!("val${name}");
        let same = self.variable(name)?.as_ref() == Some(&variable);
        let local = if same { name } else { &variable }.to_owned();
        if self.slot(&local).is_none()
            && let Some((_, outer)) = self.enclosing_capture(&variable)?
        {
            let mut binding = outer.inner();
            binding.local = local;
            binding.field.name = field;
            return Ok(binding);
        }
        Ok(self.capture_binding(self.local_index(&local), &local, ty, field, variable))
    }

    /// The innermost enclosing class that captures `variable`.
    pub(super) fn enclosing_capture(
        &self,
        variable: &str,
    ) -> Result<Option<(&'a Class, &'a Capture)>> {
        let mut scope = Some(self.class);
        let mut unused = None;
        while let Some(class) = scope {
            let copied = class.copied_captures.get();
            let mut captures = class.bindings().into_iter().chain(copied).flatten();
            if let Some(capture) = captures.find(|c| c.variable == variable) {
                // javac 25 reads a variable that an anonymous class does not capture itself from
                // a class around it.
                if self.classes.compiler_level < 24
                    || class.anonymous.is_none()
                    || capture.used.get()
                {
                    return Ok(Some((class, capture)));
                }
                unused = unused.or(Some((class, capture)));
            }
            scope = match class.enclosing.as_deref() {
                Some(outer) => Some(self.classes.get(outer)?),
                None => None,
            };
        }
        Ok(unused)
    }

    /// Whether a static class separates this method from the variable and the classes with a field
    /// for it.
    pub(super) fn captured_in_static_class(&self, capture: &Capture) -> Result<bool> {
        let owner = match self.enclosing_capture(&capture.variable)? {
            Some((holder, _)) => &holder.name,
            None => capture.variable.split_once('@').map_or("", |(_, c)| c),
        };
        let mut scope = self.class;
        while scope.name != owner {
            if scope.flags & (STATIC | INTERFACE) != 0 {
                return Ok(true);
            }
            let Some(outer) = scope.enclosing.as_deref() else {
                break;
            };
            scope = self.classes.get(outer)?;
        }
        Ok(false)
    }

    pub(super) fn load_captured(&mut self, capture: &Capture) -> Result<()> {
        for key in [self.capture_key(capture)?, &capture.variable] {
            if let Some((slot, ty)) = self.slot(key) {
                return self.code.load(slot, &ty);
            }
        }
        if self.captured_in_static_class(capture)? {
            // javac 25 passes a default value, and `Lower` crashes in javac 21.
            if self.classes.compiler_level < 24 {
                let declaration = self.class.hierarchy_sites.as_ref().map(|s| s.declaration);
                let site = self.attribution_site.or(declaration).unwrap_or_default();
                let name = variable_name(&capture.variable).to_owned();
                self.lower_error(site, BodyError::NonStaticVariable(name));
            }
            self.code.default_value(&capture.field.ty);
            return Ok(());
        }
        // Creating a class in a static context it cannot reach is an error reported earlier.
        let reported = self.diagnostic_count() + self.classes.plain_attr.borrow().len() > 0;
        let Some((scope, capture)) = self.enclosing_capture(&capture.variable)? else {
            if reported {
                self.code.default_value(&capture.field.ty);
                return Ok(());
            }
            return Err("missing enclosing variable".into());
        };
        if !self.probing_types {
            capture.used.set(true);
        }
        // javac 25's Lower reads the constructor's own proxy parameter.
        if scope.name == self.class.name
            && (self.before_super || self.classes.compiler_level >= 24)
            && let Some((slot, ty)) = self.slot(&format!("<capture:{}>", capture.local))
        {
            return self.code.load(slot, &ty);
        }
        if !self.try_load_lexical_this(scope, None)? {
            if reported {
                self.code.default_value(&capture.field.ty);
                return Ok(());
            }
            return Err(format!("{} needs an enclosing instance", scope.name));
        }
        let field = &capture.field;
        let index = self
            .pool
            .field(&scope.name, &field.name, &field.ty.descriptor());
        self.code.indexed(0xb4, index, field.ty.width() - 1);
        Ok(())
    }
}

/// The name in a `Capture::variable`.
pub(super) fn variable_name(variable: &str) -> &str {
    variable.split_once('@').map_or(variable, |(name, _)| name)
}

/// The class whose method declares the variable in a `Capture::variable`.
pub(super) fn declaring_class(variable: &str) -> &str {
    variable.split_once('@').map_or("", |(_, class)| class)
}

/// javac's `Lower.freevarDefs` numbers fields for different variables of the same name, from the
/// last captured.
pub(super) fn name_capture_fields(captures: &mut [Capture]) {
    let mut taken = HashSet::default();
    for capture in captures.iter_mut().rev() {
        if capture.field.constant.get().is_some() {
            continue;
        }
        let name = capture.field.name.clone();
        let mut index = 0;
        while !taken.insert(capture.field.name.clone()) {
            index += 1;
            capture.field.name = format!("{name}${index}");
        }
    }
}

/// Captured locals in javac's `FreeVarCollector` order. Inherited captures in reverse, then first
/// occurrence in the body. Also returns the number inherited. Fields of the classes `around` hide
/// variables.
pub(super) fn free_variables<'a>(
    classes: &'a Classes<'a>,
    class: &'a Class,
    visible: &HashMap<&str, &str>,
    around: Vec<&'a Class>,
) -> Result<(usize, FreeVariables)> {
    let mut free = FreeNames::new(classes, class, visible);
    free.scopes = around;
    if let Some(parent) = &class.parent {
        free.constructor(parent)?;
    }
    let inherited = free.used.len();
    free.class(class)?;
    Ok((inherited, free.used))
}

/// Captured variables, with the type of one that another class captured first.
type FreeVariables = indexmap::IndexMap<String, Option<Type>>;

#[derive(Default)]
pub(super) struct LambdaReads {
    pub names: HashSet<String>,
    pub has_condition: bool,
    pub has_class: bool,
}

/// The enclosing variables among `names` that a lambda in `class` reads, not ones of its own.
pub(super) fn lambda_reads<'a>(
    classes: &'a Classes<'a>,
    class: &'a Class,
    lambda: &Lambda,
    names: impl Iterator<Item = &'a str>,
) -> Result<LambdaReads> {
    let names = names.map(|n| (n, "")).collect();
    let mut free = FreeNames::new(classes, class, &names);
    free.in_lambda = true;
    free.lambda(lambda)?;
    Ok(LambdaReads {
        names: free.used.into_keys().collect(),
        has_condition: free.has_condition,
        has_class: free.has_class,
    })
}

/// Names read after Lower removes constant branches. LambdaToMethod captures only
/// these, while attribution still needs the names read in discarded branches.
pub(super) fn lambda_lowered_reads<'a>(
    context: &Context<'a, '_>,
    lambda: &Lambda,
    names: Vec<&str>,
) -> Result<indexmap::IndexSet<String>> {
    let names = names.into_iter().map(|n| (n, "")).collect();
    let mut free = FreeNames::new(context.classes, context.class, &names);
    free.in_lambda = true;
    let constant = |e: &Expr| {
        if matches!(e, Expr::Field(..)) && lambda.names.contains_key("<local class>") {
            // A class declared within the lambda can hide a type in the enclosing scope.
            return None;
        }
        context.constant_without_lint(e).ok().flatten()
    };
    free.field_constant = Some(&constant);
    free.lambda(lambda)?;
    Ok(free.used.into_keys().collect())
}

#[derive(Clone, Copy)]
enum LoweredCondition {
    Constant(bool),
    NullTest(bool),
}

impl LoweredCondition {
    fn value(self) -> bool {
        match self {
            Self::Constant(value) | Self::NullTest(value) => value,
        }
    }

    fn constant(self) -> Option<bool> {
        match self {
            Self::Constant(value) => Some(value),
            Self::NullTest(_) => None,
        }
    }
}

/// Only drop an implicit receiver at a call site we see before Lower and
/// no longer see after it folds the branch. Keep other receiver uses intact.
pub(super) fn discarded_calls<'a>(
    context: &Context<'a, '_>,
    lambda: &Lambda,
) -> Result<HashSet<usize>> {
    let names = Default::default();
    let mut all = FreeNames::new(context.classes, context.class, &names);
    all.in_lambda = true;
    all.calls = Some(HashSet::default());
    all.lambda(lambda)?;
    if !all.has_condition || all.has_class {
        return Ok(HashSet::default());
    }
    let mut kept = FreeNames::new(context.classes, context.class, &names);
    kept.in_lambda = true;
    kept.calls = Some(HashSet::default());
    let constant = |e: &Expr| context.constant_without_lint(e).ok().flatten();
    kept.field_constant = Some(&constant);
    kept.lambda(lambda)?;
    let mut discarded = all.calls.unwrap();
    for site in kept.calls.unwrap() {
        discarded.remove(&site);
    }
    Ok(discarded)
}

/// The names that a lambda in `class` declares, also in the classes in its body.
pub(super) fn lambda_declares<'a>(
    classes: &'a Classes<'a>,
    class: &'a Class,
    lambda: &Lambda,
) -> Result<HashSet<String>> {
    let visible = Default::default();
    let mut free = FreeNames::new(classes, class, &visible);
    free.in_lambda = true;
    free.declared = Some(Default::default());
    free.lambda(lambda)?;
    Ok(free.declared.unwrap_or_default())
}

/// The classes in `class` in the order `Lower` first needs their free variables.
fn first_uses<'a>(
    classes: &'a Classes<'a>,
    class: &'a Class,
) -> Result<indexmap::IndexSet<String>> {
    let visible = Default::default();
    let mut free = FreeNames::new(classes, class, &visible);
    free.class(class)?;
    Ok(free.reached)
}

/// Whether javac 25's `Lower` needs the free variables of `class` before those of the member class
/// `other`, which are then unknown.
pub(super) fn needed_first(classes: &Classes, class: &Class, other: &Class) -> bool {
    let host = classes.local_hosts.get(other.name.as_str());
    let host = host.and_then(|host| classes.source_class(host));
    host.and_then(|host| host.free_variable_order.get())
        .is_some_and(|order| {
            let position = order.get_index_of(&other.name);
            let first = order.get_index_of(&class.name);
            first.is_some() && position.is_some() && first < position
        })
}

/// javac 24+'s `Lower.noClassDefIn` keeps an arm that declares a class.
fn droppable(arm: &Expr) -> bool {
    analyzers::declares_no_class_with_lambdas(&[Statement {
        offset: None,
        kind: Stmt::Eval(arm.clone()),
    }])
}

struct FreeNames<'a, 'v> {
    classes: &'a Classes<'a>,
    root: &'a Class,
    /// Names of local variables in scope, with the classes whose methods declare them.
    visible: &'v HashMap<&'v str, &'v str>,
    hidden: Vec<(String, Option<Constant>)>,
    /// The classes around the current position, whose fields hide variables.
    scopes: Vec<&'a Class>,
    declared: Option<HashSet<String>>,
    used: FreeVariables,
    reached: indexmap::IndexSet<String>,
    in_lambda: bool,
    has_class: bool,
    has_condition: bool,
    calls: Option<HashSet<usize>>,
    field_constant: Option<&'v dyn Fn(&Expr) -> Option<crate::constant::Constant>>,
}

impl<'a, 'v> FreeNames<'a, 'v> {
    fn new(
        classes: &'a Classes<'a>,
        root: &'a Class,
        visible: &'v HashMap<&'v str, &'v str>,
    ) -> Self {
        Self {
            classes,
            root,
            visible,
            hidden: vec![],
            scopes: vec![],
            declared: None,
            used: Default::default(),
            reached: Default::default(),
            in_lambda: false,
            has_class: false,
            has_condition: false,
            calls: None,
            field_constant: None,
        }
    }
    // The enclosing method's constants are visible only until shadowed by a
    // declaration in the lambda. Lower removes untaken branches before capture.
    fn constant(&self, expr: &Expr) -> Result<Option<Constant>> {
        let Some(field) = self.field_constant else {
            return Ok(None);
        };
        crate::constant::evaluate(expr, &|e| {
            if let Expr::Name(n, _) = e
                && let Some((_, value)) = self.hidden.iter().rev().find(|(name, _)| name == n)
            {
                return Ok(value.clone());
            }
            if matches!(e, Expr::Field(..)) {
                // A local can shadow the first component of a type-qualified field.
                let Some((Some(qualifier), _)) = crate::constant::member(e) else {
                    return Ok(None);
                };
                let root = qualifier.split('/').next().unwrap_or_default();
                if self.hidden.iter().any(|(name, _)| name == root) {
                    return Ok(None);
                }
            }
            Ok(if self.scopes.is_empty() {
                field(e)
            } else {
                None
            })
        })
    }

    // A null comparison can select a branch in Lower without giving the
    // expression a constant type. Propagate both facts in a single traversal:
    // revisiting the left operand below each ! can take exponential time.
    fn condition(&mut self, expr: &Expr, start: Option<usize>) -> Option<LoweredCondition> {
        self.has_condition = true;
        self.field_constant?;
        match expr {
            // Parentheses around ! retain the original type of the expression.
            Expr::Unary(UnaryOp::Not, value, site) if start == Some(site.operator) => {
                let operand = self.condition(value, Some(site.right))?;
                return operand.constant().map(|v| LoweredCondition::Constant(!v));
            }
            Expr::Conditional(test, yes, no, site) => {
                let taken = self.condition(test, Some(site.start))?.value();
                let (operand, other) = if taken { (yes, no) } else { (no, yes) };
                if !droppable(other) {
                    return None;
                }
                return self.condition(operand, Some(site.arms[usize::from(!taken)].start));
            }
            Expr::And(a, b, site) | Expr::Or(a, b, site) => {
                let left = self.condition(a, Some(site.left))?;
                if left.value() == matches!(expr, Expr::Or(..)) {
                    return Some(left);
                }
                return self.condition(b, Some(site.right));
            }
            _ => (),
        }
        if let Some(Constant::Bool(value)) = self.constant(expr).ok()? {
            return Some(LoweredCondition::Constant(value));
        }
        Context::fold_boolean_with(
            expr,
            start,
            true,
            &|_| Ok(None),
            &|e| Ok(matches!(e, Expr::String(_))),
            &|_| true,
        )
        .ok()
        .flatten()
        .map(LoweredCondition::NullTest)
    }

    fn name(&mut self, n: &str) -> Result<()> {
        let Some(&class) = self.visible.get(n) else {
            return Ok(());
        };
        let variable = match class {
            "" => n.to_owned(),
            _ => format!("{n}@{class}"),
        };
        if self.used.contains_key(&variable) || self.hidden.iter().any(|(h, _)| h == n) {
            return Ok(());
        }
        for scope in &self.scopes {
            if self.classes.find_field(scope, n)?.is_some() {
                return Ok(());
            }
        }
        self.used.insert(variable, None);
        Ok(())
    }
    fn hide(&mut self, name: &str) {
        if let Some(declared) = &mut self.declared {
            declared.insert(name.to_owned());
        }
        self.hidden.push((name.to_owned(), None));
    }
    fn constructor(&mut self, name: &str) -> Result<()> {
        // `Lambda::names` has the classes a lambda creates.
        if self.in_lambda {
            return Ok(());
        }
        let modern = self.classes.compiler_level >= 24;
        let class = match self.classes.local_groups.get(name).and_then(|g| g.last()) {
            Some(c) => Some(*c),
            // javac 25's `Lower.freevars` also adds a member superclass's free variables.
            None if modern => self.classes.find(name)?,
            None => None,
        };
        if let Some(c) = class {
            if needed_first(self.classes, self.root, c) {
                return Ok(());
            }
            for capture in c.local_captures().rev() {
                let variable = &capture.variable;
                if !self.declares(variable) && !self.used.contains_key(variable) {
                    let ty = capture.field.ty.clone();
                    self.used.insert(variable.clone(), Some(ty));
                }
            }
        }
        Ok(())
    }
    /// The member class `name` of the classes in scope, also one declared later.
    fn member_class(&self, name: &str) -> Result<Option<String>> {
        let mut scope = self.scopes.last().copied();
        while let Some(class) = scope {
            if let Ok(Some(member)) = self.classes.member_type(&class.name, name) {
                return Ok(Some(member));
            }
            scope = match class.enclosing.as_deref() {
                Some(outer) => self.classes.find(outer)?,
                None => None,
            };
        }
        Ok(None)
    }
    /// Whether a method in `root` declares the variable.
    fn declares(&self, variable: &str) -> bool {
        let inner = declaring_class(variable).strip_prefix(self.root.name.as_str());
        inner.is_some_and(|rest| rest.is_empty() || rest.starts_with('$'))
    }
    fn class(&mut self, c: &'a Class) -> Result<()> {
        self.has_class = true;
        // Class constructors can read variables indirectly, even if a member only
        // mentions them in a discarded branch. Preserve their constructor arguments.
        let folded = self.field_constant.take();
        let scope = self.hidden.len();
        self.reached.insert(c.name.clone());
        if let Some(parent) = &c.parent {
            self.constructor(parent)?;
            if !c.methods.iter().any(|m| m.name == "<init>" && m.source_span.is_some()) {
                self.reached.insert(parent.clone());
            }
        }
        self.scopes.push(c);
        // Members in source order, as in javac's tree before `Gen` moves initializers.
        enum Member<'c> {
            Field(&'c Expr),
            Block(&'c [Statement]),
            Method(&'c Method),
            Class(&'c Class),
        }
        let mut members: Vec<(usize, Member)> = vec![];
        for f in &c.fields {
            if let Some(i) = &f.initializer {
                members.push((f.offset.unwrap_or(0), Member::Field(&i.expr)));
            }
        }
        for b in &c.initializer_blocks {
            members.push((b.offset, Member::Block(&b.body)));
        }
        for m in &c.methods {
            let offset = m.source_span.as_deref().map_or(usize::MAX, |s| s.start);
            members.push((offset, Member::Method(m)));
        }
        if let Some(host) = self.classes.local_hosts.get(c.name.as_str()) {
            for member in &self.classes.local_groups[host] {
                if member.member_name.is_some() && member.enclosing.as_deref() == Some(&c.name) {
                    let offset = member
                        .hierarchy_sites
                        .as_ref()
                        .map_or(usize::MAX, |s| s.declaration);
                    members.push((offset, Member::Class(member)));
                }
            }
        }
        members.sort_by_key(|(offset, _)| *offset);
        for (_, member) in members {
            match member {
                Member::Field(value) => self.expr(value)?,
                Member::Block(body) => self.block(body)?,
                Member::Method(m) => {
                    let delegates = m.body.iter().any(|s| matches!(s.kind, Stmt::This(_)));
                    if let Some(parent) = &c.parent
                        && m.name == "<init>"
                        && !delegates
                    {
                        self.reached.insert(parent.clone());
                    }
                    let start = self.hidden.len();
                    for (name, _) in &m.params {
                        self.hide(name);
                    }
                    self.block(&m.body)?;
                    self.hidden.truncate(start);
                }
                Member::Class(member) => self.class(member)?,
            }
        }
        self.scopes.pop();
        self.hidden.truncate(scope);
        self.field_constant = folded;
        Ok(())
    }
    fn block(&mut self, body: &[Statement]) -> Result<()> {
        let scope = self.hidden.len();
        self.statements(body)?;
        self.hidden.truncate(scope);
        Ok(())
    }
    fn statements(&mut self, body: &[Statement]) -> Result<()> {
        for s in body {
            match &s.kind {
                Stmt::LocalClass(n) => self.class(self.classes.get(n)?)?,
                Stmt::Local(l, v) => {
                    let slot = self.hidden.len();
                    self.hide(&l.name);
                    if let Some(v) = v {
                        if self.field_constant.is_some()
                            && l.readonly
                            && let Ok(Some(value)) = self.constant(&v.expr)
                        {
                            let ty = l.ty.clone().unwrap_or_else(|| value.ty());
                            if let Some(literal) = value.into_field(&ty) {
                                self.hidden[slot].1 = Some(Constant::from_field(&literal, &ty));
                            }
                        }
                        self.expr(&v.expr)?;
                    }
                }
                Stmt::Assert(e, v) => {
                    match self.condition(e, None).and_then(LoweredCondition::constant) {
                        Some(true) => continue,
                        Some(false) => (),
                        None => self.expr(e)?,
                    }
                    if let Some(v) = v {
                        self.expr(v)?;
                    }
                }
                Stmt::Synchronized(e, b, _) => {
                    self.expr(e)?;
                    self.block(b)?;
                }
                Stmt::Switch(s) => self.switch(s)?,
                Stmt::InitStatic(_, v) => self.expr(&v.expr)?,
                Stmt::Throw(e) | Stmt::Eval(e) => self.expr(e)?,
                Stmt::Yield { value: v, .. } | Stmt::Return { value: Some(v), .. } => {
                    self.expr(&v.expr)?
                }
                Stmt::Assign(e, v) => {
                    self.expr(e)?;
                    self.expr(&v.expr)?;
                }
                Stmt::Block(b, _) | Stmt::StaticBlock(_, _, b) => self.block(b)?,
                Stmt::Labeled(label, _, b) => {
                    let scope = self.hidden.len();
                    self.statements(b)?;
                    // javac's `addBindings2Scope`: not past a break to the label.
                    if self.hidden.len() > scope && Liveness::breaks_to(b, Some(label)) {
                        self.hidden.truncate(scope);
                    }
                }
                Stmt::Locals(b) => self.statements(b)?,
                Stmt::For(b) => {
                    let scope = self.hidden.len();
                    let mut exit = None;
                    for s in b {
                        match &s.kind {
                            Stmt::Loop(e, b, u, _) => exit = self.looping(e.as_ref(), b, u)?,
                            _ => self.statements(std::slice::from_ref(s))?,
                        }
                    }
                    self.hidden.truncate(scope);
                    if let Some(test) = exit {
                        self.hide_patterns(test, false);
                    }
                }
                Stmt::Loop(e, b, u, _) => {
                    if let Some(test) = self.looping(e.as_ref(), b, u)? {
                        self.hide_patterns(test, false);
                    }
                }
                Stmt::DoWhile(b, e, _) => {
                    self.block(b)?;
                    self.expr(e)?;
                    if self.binds(e, false) && !Liveness::breaks_to(b, None) {
                        self.hide_patterns(e, false);
                    }
                }
                Stmt::If(e, a, b, _) => {
                    if let Some(taken) = self.condition(e, None).map(LoweredCondition::value) {
                        let (kept, other) = if taken { (a, b) } else { (b, a) };
                        if analyzers::declares_no_class_with_lambdas(other) {
                            self.block(kept)?;
                            continue;
                        }
                    }
                    self.expr(e)?;
                    let scope = self.hidden.len();
                    self.hide_patterns(e, true);
                    self.block(a)?;
                    self.hidden.truncate(scope);
                    self.hide_patterns(e, false);
                    self.block(b)?;
                    self.hidden.truncate(scope);
                    // javac's `visitIf`: the bindings of the only outcome that continues.
                    if self.binds(e, true) || self.binds(e, false) {
                        let then = Liveness::completes(a);
                        if then != Liveness::completes(b) {
                            self.hide_patterns(e, then);
                        }
                    }
                }
                Stmt::Try(b, cs, _) => {
                    self.block(b)?;
                    for c in cs {
                        self.hide(&c.name);
                        self.block(&c.body)?;
                        self.hidden.pop();
                    }
                }
                Stmt::Finally(b, f, _) => {
                    self.block(b)?;
                    self.block(f)?;
                }
                Stmt::Resource(l, e, b, _) => {
                    self.expr(e)?;
                    let n = self.hidden.len();
                    if let Some(l) = l {
                        self.hide(&l.name);
                    }
                    self.block(b)?;
                    self.hidden.truncate(n);
                }
                Stmt::ForEach(l, e, b, _) => {
                    self.expr(&e.expr)?;
                    self.hide(&l.name);
                    self.block(b)?;
                    self.hidden.pop();
                }
                Stmt::Super(e, args) => {
                    if let Some(e) = e {
                        self.expr(e)?;
                    }
                    self.exprs(&args.values)?;
                }
                Stmt::This(args) => self.exprs(&args.values)?,
                _ => (),
            }
        }
        Ok(())
    }
    fn hide_patterns(&mut self, expr: &Expr, outcome: bool) {
        let mut bindings = vec![];
        expr.collect_bindings(outcome, true, &mut bindings);
        for local in bindings {
            if self.field_constant.is_some() || self.visible.contains_key(local.name.as_str()) {
                self.hidden.push((local.name.clone(), None));
            }
        }
    }
    fn binds(&self, expr: &Expr, outcome: bool) -> bool {
        expr.any_binding(outcome, &|bound| self.field_constant.is_some() || self.visible.contains_key(bound))
    }
    /// Scans a loop. Returns the condition whose bindings when false follow the loop, as in
    /// javac's `handleLoopConditionBindings`.
    fn looping<'e>(
        &mut self,
        test: Option<&'e Expr>,
        body: &[Statement],
        updates: &[Statement],
    ) -> Result<Option<&'e Expr>> {
        let scope = self.hidden.len();
        if let Some(test) = test {
            self.expr(test)?;
            self.hide_patterns(test, true);
        }
        self.block(updates)?;
        self.block(body)?;
        self.hidden.truncate(scope);
        Ok(test.filter(|t| self.binds(t, false) && !Liveness::breaks_to(body, None)))
    }
    fn pattern(&mut self, p: &Pattern) {
        match p {
            Pattern::Bind(l, _) => self.hide(&l.name),
            Pattern::Record(record) => {
                for p in &record.components {
                    self.pattern(p);
                }
            }
        }
    }
    fn switch(&mut self, s: &Switch) -> Result<()> {
        self.expr(&s.selector)?;
        let scope = self.hidden.len();
        for g in &s.groups {
            let case = self.hidden.len();
            for l in &g.labels {
                match l {
                    CaseLabel::Value { expr, .. } => self.expr(expr)?,
                    CaseLabel::Pattern(p, _) => self.pattern(p),
                    _ => (),
                }
            }
            if let Some((guard, _)) = &g.guard {
                self.expr(guard)?;
                self.hide_patterns(guard, true);
            }
            self.statements(&g.body)?;
            self.hidden.truncate(case);
            // javac's `addVars`: a statement group's locals stay in scope for later groups.
            if !g.arrow {
                for s in &g.body {
                    let locals = match &s.kind {
                        Stmt::Locals(locals) => locals.as_slice(),
                        _ => std::slice::from_ref(s),
                    };
                    for local in locals {
                        if let Stmt::Local(l, _) = &local.kind {
                            self.hidden.push((l.name.clone(), None));
                        }
                    }
                }
            }
        }
        self.hidden.truncate(scope);
        Ok(())
    }
    fn exprs(&mut self, es: &[Expr]) -> Result<()> {
        for e in es {
            self.expr(e)?;
        }
        Ok(())
    }
    fn lambda(&mut self, l: &Lambda) -> Result<()> {
        let n = self.hidden.len();
        for name in &l.params {
            self.hide(name);
        }
        match &l.body {
            LambdaBody::Value(v) => self.expr(&v.expr)?,
            LambdaBody::Block(b) => self.block(b)?,
        };
        self.hidden.truncate(n);
        Ok(())
    }
    fn expr(&mut self, e: &Expr) -> Result<()> {
        match e {
            Expr::Name(n, _)
            | Expr::ScopedName(n, ..)
            | Expr::StaticTypeVariable(n, _) => self.name(n)?,
            Expr::TypeQualifier(Type::Variable(n, _), _) => self.name(n)?,
            Expr::Anonymous(n, args) => {
                self.exprs(&args.values)?;
                self.class(self.classes.get(n)?)?;
            }
            Expr::New(t, args, ..) => {
                if let Some(n) = t.declared_name() {
                    self.constructor(n)?;
                }
                self.exprs(&args.values)?;
                self.reached.extend(t.declared_name().map(str::to_owned));
            }
            Expr::Lambda(l) => self.lambda(l)?,
            Expr::Call(r, _, args, _, site) => {
                if let Some(r) = r {
                    self.expr(r)?;
                } else if let (Some(calls), Some(site)) = (&mut self.calls, site) {
                    calls.insert(site.selector);
                }
                self.exprs(args)?;
            }
            Expr::EnumNew(args) => self.exprs(&args.values)?,
            Expr::MemberNew(r, new) => {
                self.expr(r)?;
                self.exprs(&new.args.values)?;
                if let Some(name) = &new.anonymous {
                    self.class(self.classes.get(name)?)?;
                }
            }
            Expr::ConstructorInvocation(target, args) => {
                if let ConstructorReceiver::Super(Some(r)) = target {
                    self.expr(r)?;
                }
                self.exprs(&args.values)?;
            }
            Expr::ArrayInit(_, es, ..) => self.exprs(es)?,
            Expr::TemplateLiteral(_, es) => self.exprs(es)?,
            Expr::TemplateProcessor { receiver: e, .. } => self.expr(e)?,
            Expr::NewArray(_, es, _) => {
                for v in es {
                    self.expr(&v.expr)?;
                }
            }
            Expr::And(a, b, site) | Expr::Or(a, b, site) => {
                // Lower keeps just the operand that determines the result.
                let decides = matches!(e, Expr::Or(..));
                // Operands with bindings are still generated after a null comparison.
                if let Some(left) = self
                    .condition(a, Some(site.left))
                    .filter(|left| {
                        left.constant().is_some()
                            || left.value() != decides
                            || !(a.declares_bindings() || b.declares_bindings())
                    })
                    .map(LoweredCondition::value)
                {
                    return self.expr(if left == decides {
                        a
                    } else {
                        b
                    });
                }
                self.expr(a)?;
                let scope = self.hidden.len();
                self.hide_patterns(a, matches!(e, Expr::And(..)));
                self.expr(b)?;
                self.hidden.truncate(scope);
            }
            Expr::Index(a, b, _)
            | Expr::Compare(a, _, b, _)
            | Expr::Binary(a, _, b, ..)
            | Expr::Compound(a, _, b, _) => {
                self.expr(a)?;
                self.expr(b)?;
            }
            Expr::InvalidWrite(target, rhs, _) => {
                self.expr(target)?;
                if let Some(rhs) = rhs {
                    self.expr(rhs)?;
                }
            }
            Expr::Assign(a, b, _) => {
                self.expr(a)?;
                self.expr(&b.expr)?;
            }
            Expr::Conditional(a, b, c, site) => {
                if let Some(taken) = self
                    .condition(a, Some(site.start))
                    .map(LoweredCondition::value)
                    .filter(|&taken| droppable(if taken { c } else { b }))
                {
                    return self.expr(if taken { b } else { c });
                }
                self.expr(a)?;
                let scope = self.hidden.len();
                self.hide_patterns(a, true);
                self.expr(b)?;
                self.hidden.truncate(scope);
                self.hide_patterns(a, false);
                self.expr(c)?;
                self.hidden.truncate(scope);
            }
            Expr::MethodReference(receiver, member, _, _) => {
                let class = match receiver.as_ref() {
                    _ if member != "<init>" => None,
                    Expr::ScopedName(_, Type::Object(binary), _) => Some(binary.to_string()),
                    Expr::Name(name, _) => self.member_class(name)?,
                    _ => None,
                };
                if let Some(binary) = class {
                    self.constructor(&binary)?;
                    self.reached.insert(binary);
                }
                self.expr(receiver)?;
            }
            Expr::Matches(e, pattern, _) => {
                self.expr(e)?;
                let scope = self.hidden.len();
                self.pattern(pattern);
                self.hidden.truncate(scope);
            }
            Expr::Unary(_, e, _)
            | Expr::Increment(e, ..)
            | Expr::Field(e, ..)
            | Expr::InstanceOf(e, ..)
            | Expr::ReferenceCast(_, e, ..) => self.expr(e)?,
            Expr::Switch(s) => self.switch(s)?,
            _ => (),
        }
        Ok(())
    }
}

/// javac's `Flow.AliveAnalyzer` over syntax, for the bindings a statement introduces after
/// itself (JLS 6.3.2). A loop condition naming a constant variable does not count as constant.
#[derive(Default)]
struct Liveness<'s> {
    /// Pending jumps: whether it is a `break`, and its label.
    jumps: Vec<(bool, Option<&'s str>)>,
    /// Labels directly on the next loop.
    labels: Vec<&'s str>,
    /// `SnippetBreakToAnalyzer` also counts the breaks a `finally` discards.
    discarded: bool,
}

impl<'s> Liveness<'s> {
    fn completes(body: &[Statement]) -> bool {
        Liveness::default().sequence(body)
    }

    /// Whether `body` breaks to `label`, or without one to the loop it is the body of.
    fn breaks_to(body: &[Statement], label: Option<&str>) -> bool {
        let mut flow = Liveness {
            discarded: true,
            ..Liveness::default()
        };
        flow.sequence(body);
        flow.jumps.contains(&(true, label))
    }

    fn always(test: &Expr) -> bool {
        let value = crate::constant::evaluate(test, &|_| Ok(None));
        matches!(value, Ok(Some(crate::constant::Constant::Bool(true))))
    }

    fn sequence(&mut self, body: &'s [Statement]) -> bool {
        let mut alive = true;
        for s in body {
            alive = self.statement(s);
        }
        alive
    }

    /// Takes the jumps since `start` to a loop with `labels`, or the breaks to a switch.
    /// Returns whether one continues and whether one breaks.
    fn resolve(&mut self, start: usize, labels: Option<&[&str]>) -> [bool; 2] {
        let mut found = [false; 2];
        let pending = self.jumps.split_off(start);
        for (exits, label) in pending {
            let own = match (label, labels) {
                (None, labels) => exits || labels.is_some(),
                (Some(label), Some(labels)) => !exits && labels.contains(&label),
                (Some(_), None) => false,
            };
            if own {
                found[exits as usize] = true;
            } else {
                self.jumps.push((exits, label));
            }
        }
        found
    }

    fn statement(&mut self, s: &'s Statement) -> bool {
        match &s.kind {
            Stmt::Return { .. } | Stmt::Throw(_) | Stmt::Yield { .. } => false,
            Stmt::Break(label) | Stmt::Continue(label) => {
                let exits = matches!(s.kind, Stmt::Break(_));
                self.jumps.push((exits, label.as_deref()));
                false
            }
            Stmt::Block(b, _)
            | Stmt::For(b)
            | Stmt::Synchronized(_, b, _)
            | Stmt::Resource(_, _, b, _) => self.sequence(b),
            Stmt::Labeled(label, _, b) => {
                let start = self.jumps.len();
                self.labels.push(label);
                let alive = self.sequence(b);
                self.labels.clear();
                let pending = self.jumps.len();
                let inner = self.jumps.split_off(start);
                self.jumps
                    .extend(inner.into_iter().filter(|jump| *jump != (true, Some(label.as_str()))));
                alive || self.jumps.len() < pending
            }
            Stmt::If(_, yes, no, _) => {
                let yes = self.sequence(yes);
                self.sequence(no) || yes
            }
            Stmt::Loop(test, b, _, _) => {
                let labels = std::mem::take(&mut self.labels);
                let start = self.jumps.len();
                self.sequence(b);
                let [_, breaks] = self.resolve(start, Some(labels.as_slice()));
                breaks || test.as_ref().is_some_and(|t| !Self::always(t))
            }
            Stmt::DoWhile(b, test, _) => {
                let labels = std::mem::take(&mut self.labels);
                let start = self.jumps.len();
                let alive = self.sequence(b);
                let [continues, breaks] = self.resolve(start, Some(labels.as_slice()));
                breaks || (alive || continues) && !Self::always(test)
            }
            Stmt::ForEach(_, _, b, _) => {
                let labels = std::mem::take(&mut self.labels);
                let start = self.jumps.len();
                self.sequence(b);
                self.resolve(start, Some(labels.as_slice()));
                true
            }
            Stmt::Switch(switch) => {
                let start = self.jumps.len();
                let mut alive = true;
                // javac's `hasUnconditionalPattern` or `expectedExhaustive`, as far as syntax shows.
                let mut exhaustive = false;
                let mut falls = false;
                for g in &switch.groups {
                    exhaustive |= g.labels.iter().any(|l| {
                        !matches!(l, CaseLabel::Value { expr, .. } if !matches!(expr, Expr::Null))
                    });
                    alive = self.sequence(&g.body);
                    if g.arrow {
                        falls |= alive;
                        alive = false;
                    }
                }
                let [_, breaks] = self.resolve(start, None);
                alive || falls || breaks || !exhaustive
            }
            Stmt::Try(b, catches, _) => {
                let mut alive = self.sequence(b);
                for c in catches {
                    alive |= self.sequence(&c.body);
                }
                alive
            }
            Stmt::Finally(b, cleanup, _) => {
                let start = self.jumps.len();
                let alive = self.sequence(b);
                let exits = self.jumps.split_off(start);
                let completes = self.sequence(cleanup);
                if completes || self.discarded {
                    self.jumps.extend(exits);
                }
                alive && completes
            }
            _ => true,
        }
    }
}

/// Orders the reads as `AssignAnalyzer` finds them. javac 21 analyzes member classes among the
/// initializers, and an error there hides those after it. Returns whether an initializer has one.
fn order_uninitialized(
    class: &Class,
    group: &[&Class],
    reads: &[UninitializedUse],
    repeats: bool,
    out: &mut Vec<UninitializedUse>,
) -> bool {
    let mut own: Vec<_> = reads.iter().filter(|r| r.class == class.name).collect();
    own.sort_by_key(|r| (!r.initializer, r.offset));
    let (initializers, methods) = own.split_at(own.partition_point(|r| r.initializer));
    let start = |c: &Class| c.hierarchy_sites.as_ref().map_or(0, |s| s.start);
    let mut members: Vec<&Class> = group
        .iter()
        .copied()
        .filter(|c| c.enclosing.as_ref() == Some(&class.name))
        .collect();
    members.sort_by_key(|c| start(c));
    if repeats {
        out.extend(own.into_iter().cloned());
        for member in members {
            order_uninitialized(member, group, reads, repeats, out);
        }
        return false;
    }
    let mut members = members.into_iter().peekable();
    let mut reads_before = |offset: usize, out: &mut Vec<_>| {
        while let Some(member) = members.next_if(|c| start(c) < offset) {
            if order_uninitialized(member, group, reads, repeats, out) {
                return true;
            }
        }
        false
    };
    if let Some(&first) = initializers.first() {
        if !reads_before(first.offset, out) {
            out.push(first.clone());
        }
        return true;
    }
    if reads_before(usize::MAX, out) {
        return true;
    }
    out.extend(methods.iter().copied().cloned());
    false
}

/// javac attributes the member classes of a local class as it reaches them in the class body.
fn inline_member_diagnostics(
    group: &[&Class],
    base: usize,
    ends: &[usize],
    diagnostics: &mut Vec<BodyDiagnostic>,
) {
    if group.len() < 2 || diagnostics.len() == base {
        return;
    }
    let mut blocks: Vec<Vec<BodyDiagnostic>> = Vec::with_capacity(group.len());
    let mut tail = diagnostics.split_off(base);
    for i in (0..group.len()).rev() {
        let start = if i == 0 { base } else { ends[i - 1] };
        blocks.push(tail.split_off(start - base));
    }
    blocks.reverse();
    let start = |c: &Class| c.hierarchy_sites.as_ref().map_or(0, |s| s.start);
    let index = |n: &str| group.iter().position(|c| c.name == n);
    fn emit(
        i: usize,
        group: &[&Class],
        blocks: &mut [Vec<BodyDiagnostic>],
        out: &mut Vec<BodyDiagnostic>,
        start: &dyn Fn(&Class) -> usize,
        index: &dyn Fn(&str) -> Option<usize>,
    ) {
        let mut children: Vec<usize> = (0..group.len())
            .filter(|&c| group[c].enclosing.as_deref().and_then(index) == Some(i))
            .collect();
        children.sort_by_key(|&c| start(group[c]));
        let mut children = children.into_iter().peekable();
        for diagnostic in std::mem::take(&mut blocks[i]) {
            while let Some(&c) = children.peek()
                && start(group[c]) < diagnostic.offset
            {
                children.next();
                emit(c, group, blocks, out, start, index);
            }
            out.push(diagnostic);
        }
        for c in children {
            emit(c, group, blocks, out, start, index);
        }
    }
    for i in 0..group.len() {
        if group[i].enclosing.as_deref().and_then(index).is_none() {
            emit(i, group, &mut blocks, diagnostics, &start, &index);
        }
    }
}
