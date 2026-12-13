use super::*;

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
        if self.probing_types || !self.pool.emitting {
            return Ok(());
        }
        if local.bindings.get().is_none() {
            let (_, used) = free_variables(self.classes, class, self.visible_variables()?)?;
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
            let constants = self
                .locals
                .iter()
                .filter(|(n, _)| self.local_constants.contains_key(n))
                .map(|(n, ty)| {
                    let mut field = self.capture_binding(n, ty, n.clone(), String::new()).field;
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
        Ok(())
    }

    /// Compiles a local or anonymous class and its member classes. Returns the output of an
    /// anonymous class.
    pub(super) fn compile_group(&mut self, host: &Class) -> Result<Option<ClassOutput>> {
        let mut anonymous = None;
        let group = &self.classes.local_groups[host.name.as_str()];
        let mut ends = Vec::with_capacity(group.len());
        let base = self.diagnostics.as_ref().map_or(0, |d| d.len());
        for member in group {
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
            inline_member_diagnostics(group, base, &ends, diagnostics);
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
        for member in pending {
            let mut visible = HashMap::default();
            for b in bindings.iter().filter(|b| b.field.constant.get().is_none()) {
                if !self.hidden_by_field(member, local, &b.local)? {
                    visible.insert(b.local.clone(), b.variable.clone());
                }
            }
            let (_, used) = free_variables(self.classes, member, visible)?;
            let mut copies: Vec<_> = used
                .keys()
                .filter_map(|v| bindings.iter().find(|b| b.variable == *v))
                .map(|b| {
                    let mut copy = b.inner();
                    copy.field.name = format!("val${}", variable_name(&b.variable));
                    copy
                })
                .collect();
            name_capture_fields(&mut copies);
            let _ = member.copied_captures.set(copies);
        }
        Ok(())
    }

    /// Whether a class from the one enclosing `member` out to `local` has a field `name`.
    fn hidden_by_field(&self, member: &Class, local: &Class, name: &str) -> Result<bool> {
        let mut scope = member;
        while scope.name != local.name
            && let Some(outer) = scope.enclosing.as_deref()
        {
            scope = self.classes.get(outer)?;
            if self.classes.find_field(scope, name)?.is_some() {
                return Ok(true);
            }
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
        if let Some(index) = self.locals.iter().rposition(|(n, _)| n == name) {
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

    /// Names that mean local variables in a class declared here, with the variables. javac 21's
    /// `Lower.freevars` has only those of the declaring method.
    pub(super) fn visible_variables(&self) -> Result<HashMap<String, String>> {
        let modern = self.classes.compiler_level >= 24;
        let captured = self.class.local_captures().filter(|_| modern);
        let names = self.locals.iter().map(|(n, _)| n.as_str());
        let mut visible = HashMap::default();
        for name in names.chain(captured.map(|c| c.local.as_str())) {
            if name != "this"
                && !name.starts_with('<')
                && !name.contains('@')
                && let Some(variable) = self.variable(name)?
            {
                visible.insert(name.to_owned(), variable);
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
        Ok(self.capture_binding(&local, ty, field, variable))
    }

    /// The innermost enclosing class that captures `variable`.
    pub(super) fn enclosing_capture(
        &self,
        variable: &str,
    ) -> Result<Option<(&'a Class, &'a Capture)>> {
        let mut scope = Some(self.class);
        while let Some(class) = scope {
            let copied = class.copied_captures.get();
            let mut captures = class.bindings().into_iter().chain(copied).flatten();
            if let Some(capture) = captures.find(|c| c.variable == variable) {
                return Ok(Some((class, capture)));
            }
            scope = match class.enclosing.as_deref() {
                Some(outer) => Some(self.classes.get(outer)?),
                None => None,
            };
        }
        Ok(None)
    }

    pub(super) fn load_captured(&mut self, capture: &Capture) -> Result<()> {
        for key in [self.capture_key(capture)?, &capture.variable] {
            if let Some((slot, ty)) = self.slot(key) {
                return self.code.load(slot, &ty);
            }
        }
        let (scope, capture) = self
            .enclosing_capture(&capture.variable)?
            .ok_or("missing enclosing variable")?;
        capture.used.set(true);
        // javac 25's Lower reads the constructor's own proxy parameter.
        if scope.name == self.class.name
            && (self.before_super || self.classes.compiler_level >= 24)
            && let Some((slot, ty)) = self.slot(&format!("<capture:{}>", capture.local))
        {
            return self.code.load(slot, &ty);
        }
        self.load_lexical_this(scope)?;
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
/// occurrence in the body. Also returns the number inherited.
pub(super) fn free_variables<'a>(
    classes: &'a Classes<'a>,
    class: &'a Class,
    visible: HashMap<String, String>,
) -> Result<(usize, FreeVariables)> {
    let mut free = FreeNames::new(classes, class, visible);
    if let Some(parent) = &class.parent {
        free.constructor(parent)?;
    }
    let inherited = free.used.len();
    free.class(class)?;
    Ok((inherited, free.used))
}

/// Captured variables, with the type of one that another class captured first.
type FreeVariables = indexmap::IndexMap<String, Option<Type>>;

/// The enclosing variables among `names` that a lambda in `class` reads, not ones of its own.
pub(super) fn lambda_reads<'a>(
    classes: &'a Classes<'a>,
    class: &'a Class,
    lambda: &Lambda,
    names: HashSet<&str>,
) -> Result<FreeVariables> {
    let visible = names.into_iter().map(|n| (n.into(), n.into())).collect();
    let mut free = FreeNames::new(classes, class, visible);
    free.in_lambda = true;
    free.lambda(lambda)?;
    Ok(free.used)
}

/// The classes in `class` in the order `Lower` first needs their free variables.
fn first_uses<'a>(
    classes: &'a Classes<'a>,
    class: &'a Class,
) -> Result<indexmap::IndexSet<String>> {
    let mut free = FreeNames::new(classes, class, Default::default());
    free.class(class)?;
    Ok(free.reached)
}

struct FreeNames<'a> {
    classes: &'a Classes<'a>,
    root: &'a Class,
    /// Names of local variables in scope, with the variables they mean.
    visible: HashMap<String, String>,
    hidden: Vec<String>,
    used: FreeVariables,
    reached: indexmap::IndexSet<String>,
    in_lambda: bool,
}

impl<'a> FreeNames<'a> {
    fn new(classes: &'a Classes<'a>, root: &'a Class, visible: HashMap<String, String>) -> Self {
        Self {
            classes,
            root,
            visible,
            hidden: vec![],
            used: Default::default(),
            reached: Default::default(),
            in_lambda: false,
        }
    }
    fn name(&mut self, n: &str) {
        if let Some(variable) = self.visible.get(n)
            && !self.used.contains_key(variable)
            && !self.hidden.iter().any(|h| h == n)
        {
            self.used.insert(variable.clone(), None);
        }
    }
    fn constructor(&mut self, name: &str) -> Result<()> {
        let modern = self.classes.compiler_level >= 24;
        let class = match self.classes.local_groups.get(name).and_then(|g| g.last()) {
            Some(c) => Some(*c),
            // javac 25's `Lower.freevars` also adds a member superclass's free variables.
            None if modern => self.classes.find(name)?,
            None => None,
        };
        if let Some(c) = class {
            let sibling = c.enclosing == self.root.enclosing
                && c.declaring_method() == self.root.declaring_method();
            for capture in c.local_captures().rev() {
                let variable = &capture.variable;
                if self.in_lambda {
                    let mut keys = [variable, &capture.local].into_iter();
                    if (sibling || modern)
                        && let Some(key) = keys.find(|k| self.visible.contains_key(*k))
                    {
                        self.used.insert(key.clone(), None);
                    }
                } else if !self.declares(variable) && !self.used.contains_key(variable) {
                    let ty = capture.field.ty.clone();
                    self.used.insert(variable.clone(), Some(ty));
                }
            }
        }
        Ok(())
    }
    /// Whether a method in `root` declares the variable.
    fn declares(&self, variable: &str) -> bool {
        let owner = variable.split_once('@').map_or("", |(_, owner)| owner);
        let inner = owner.strip_prefix(self.root.name.as_str());
        inner.is_some_and(|rest| rest.is_empty() || rest.starts_with('$'))
    }
    fn class(&mut self, c: &Class) -> Result<()> {
        let scope = self.hidden.len();
        self.reached.insert(c.name.clone());
        if let Some(parent) = &c.parent {
            self.constructor(parent)?;
            if !c.methods.iter().any(|m| m.name == "<init>" && m.source_span.is_some()) {
                self.reached.insert(parent.clone());
            }
        }
        for name in self.visible.keys() {
            if self.classes.find_field(c, name)?.is_some() {
                self.hidden.push(name.clone());
            }
        }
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
                    self.hidden.extend(m.params.iter().map(|(n, _)| n.clone()));
                    self.block(&m.body)?;
                    self.hidden.truncate(start);
                }
                Member::Class(member) => self.class(member)?,
            }
        }
        self.hidden.truncate(scope);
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
                    self.hidden.push(l.name.clone());
                    if let Some(v) = v {
                        self.expr(&v.expr)?;
                    }
                }
                Stmt::Assert(e, v) => {
                    self.expr(e)?;
                    if let Some(v) = v {
                        self.expr(v)?;
                    }
                }
                Stmt::Synchronized(e, b) => {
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
                Stmt::Block(b) | Stmt::StaticBlock(_, _, b) => self.block(b)?,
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
                Stmt::DoWhile(b, e) => {
                    self.block(b)?;
                    self.expr(e)?;
                    if self.binds(e, false) && !Liveness::breaks_to(b, None) {
                        self.hide_patterns(e, false);
                    }
                }
                Stmt::If(e, a, b, _) => {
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
                Stmt::Try(b, cs) => {
                    self.block(b)?;
                    for c in cs {
                        self.hidden.push(c.name.clone());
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
                    self.hidden.extend(l.iter().map(|l| l.name.clone()));
                    self.block(b)?;
                    self.hidden.truncate(n);
                }
                Stmt::ForEach(l, e, b) => {
                    self.expr(&e.expr)?;
                    self.hidden.push(l.name.clone());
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
            if self.visible.contains_key(&local.name) {
                self.hidden.push(local.name.clone());
            }
        }
    }
    fn binds(&self, expr: &Expr, outcome: bool) -> bool {
        expr.any_binding(outcome, &|bound| self.visible.contains_key(bound))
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
            Pattern::Bind(l, _) => self.hidden.push(l.name.clone()),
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
                            self.hidden.push(l.name.clone());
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
        self.hidden.extend(l.params.iter().cloned());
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
            | Expr::StaticTypeVariable(n, _) => self.name(n),
            Expr::TypeQualifier(Type::Variable(n, _), _) => self.name(n),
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
            Expr::Call(r, _, args, ..) => {
                if let Some(r) = r {
                    self.expr(r)?;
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
            Expr::And(a, b, _) | Expr::Or(a, b, _) => {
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
            Expr::Conditional(a, b, c, _) => {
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
                if member == "<init>"
                    && let Expr::ScopedName(_, Type::Object(binary), _) = receiver.as_ref()
                {
                    self.constructor(binary)?;
                    self.reached.insert(binary.to_string());
                }
                self.expr(receiver)?;
            }
            Expr::Unary(_, e, _)
            | Expr::Increment(e, ..)
            | Expr::Field(e, ..)
            | Expr::Matches(e, ..)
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
            Stmt::Block(b)
            | Stmt::For(b)
            | Stmt::Synchronized(_, b)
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
            Stmt::DoWhile(b, test) => {
                let labels = std::mem::take(&mut self.labels);
                let start = self.jumps.len();
                let alive = self.sequence(b);
                let [continues, breaks] = self.resolve(start, Some(labels.as_slice()));
                breaks || (alive || continues) && !Self::always(test)
            }
            Stmt::ForEach(_, _, b) => {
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
            Stmt::Try(b, catches) => {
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
