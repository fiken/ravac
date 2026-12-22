use super::*;

const BUILDER: &str = "java/lang/StringBuilder";
const STRING: &str = "java/lang/String";
const MAX_CONCAT_SLOTS: i32 = 200;
// Modified UTF-8 can take twice as many bytes as UTF-8 for the same string.
const RECIPE_LIMIT: usize = u16::MAX as usize / 2;

use crate::constant::{self, Constant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ConcatMode {
    Inline,
    Indy,
    IndyWithConstants,
}

#[derive(Default)]
struct ConcatCall {
    descriptor: String,
    types: Vec<Type>,
    slots: i32,
    recipe: String,
    constants: Vec<String>,
    result: Option<Type>,
}

impl ConcatCall {
    fn argument(&mut self, ty: &Type) {
        self.descriptor.push_str(&ty.descriptor());
        self.types.push(ty.clone());
        self.slots += ty.width();
        self.recipe.push('\u{1}');
    }

    fn literal(&mut self, text: &str) {
        // Escape reserved markers and keep the recipe within the classfile UTF-8 limit.
        if text.contains(['\u{1}', '\u{2}']) || self.recipe.len() + text.len() > RECIPE_LIMIT {
            self.constants.push(text.to_owned());
            self.recipe.push('\u{2}');
        } else {
            self.recipe.push_str(text);
        }
    }

    fn emit(self, ctx: &mut Context<'_, '_>) -> Result<()> {
        let result = self
            .result
            .map_or_else(|| format!("L{STRING};"), |ty| ty.descriptor());
        let descriptor = format!("({}){result}", self.descriptor);
        let recipe = (ctx.classes.concat_mode == ConcatMode::IndyWithConstants)
            .then_some((self.recipe.as_str(), self.constants));
        let call = ctx.pool.string_concat(&descriptor, recipe)?;
        ctx.code.invoke_dynamic(call, 1 - self.slots);
        Ok(())
    }
}

/// Where javac finds the classes of a constant expression.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum ConstantUse {
    Field,
    Pruned,
    Code,
}

pub fn resolve_constants<'a>(units: &'a [Class], classes: &Classes<'_>) -> Result<()> {
    let mut pending = vec![];
    for class in units {
        let mut consider = |init, field: &'a Field, expr| {
            if field.flags & FINAL != 0
                && (field.ty.numeric()
                    || field.ty == Type::Boolean
                    || matches!(&field.ty, Type::Object(s) if s == STRING))
            {
                pending.push((class, init, field, expr));
            }
        };
        if let Some(init) = class.methods.iter().find(|m| m.name == "<init>") {
            for field in &class.fields {
                if let Some(expr) = &field.initializer {
                    consider(init, field, &expr.expr);
                }
            }
        }
        if let Some(init) = class.methods.iter().find(|m| m.name == "<clinit>") {
            for stmt in &init.body {
                if let Stmt::InitStatic(index, expr) = &stmt.kind {
                    consider(init, &class.fields[*index], &expr.expr);
                }
            }
        }
    }
    let mut waiting: HashMap<*const Field, Vec<_>> = HashMap::default();
    pending.reverse();
    while let Some(item @ (class, init, field, expr)) = pending.pop() {
        let mut pool = Pool::default();
        let mut context = Context::new(class, classes, init, &mut pool);
        context.initializing_field = Some(field);
        // Wait for one missing operand. Cycles remain unresolved.
        let missing = std::cell::Cell::new(None);
        let Some(value) = context
            .constant_with(expr, false, Some(&missing))
            .ok()
            .flatten()
        else {
            if let Some(dependency) = missing.get() {
                waiting.entry(dependency).or_default().push(item);
            }
            continue;
        };
        if let Some(value) = value.into_field(&field.ty) {
            let _ = field.constant.set(value);
            if let Some(ready) = waiting.remove(&std::ptr::from_ref(field)) {
                pending.extend(ready);
            }
        }
    }
    Ok(())
}

/// javac rejects string constants of 65,535 UTF-16 code units or more only before the first limit
/// error in the compilation.
pub(super) fn check_string_constant(
    classes: &Classes<'_>,
    pool: &mut Pool,
    diagnostics: Option<&mut Vec<BodyDiagnostic>>,
    text: &str,
    offset: Option<usize>,
) -> Result<()> {
    if text.len() < crate::classfile::MAX_STRING_LENGTH
        || crate::syntax::unicode::utf16_len(text) < crate::classfile::MAX_STRING_LENGTH
        || !pool.emitting
        || classes.generate_failed.get()
    {
        return Ok(());
    }
    classes.generate_failed.set(true);
    pool.long_string_reported = true;
    match (diagnostics, offset) {
        (Some(errors), Some(offset)) => {
            errors.push(BodyDiagnostic {
                offset,
                kind: BodyError::MethodDeclaration("compiler.err.limit.string".into()),
            });
            Ok(())
        }
        _ => Err(crate::messages::msg!("compiler.err.limit.string")),
    }
}

fn literal_arithmetic(expr: &Expr) -> bool {
    match expr {
        Expr::Int(_) | Expr::Long(_) | Expr::Float(_) | Expr::Double(_) | Expr::Char(_) => true,
        Expr::Unary(_, v, _) => literal_arithmetic(v),
        Expr::Binary(l, _, r, _) => literal_arithmetic(l) && literal_arithmetic(r),
        _ => false,
    }
}

/// Whether javac's `Operators.stringPromotion` gives `String` for a reference operand.
fn string_bound(ty: &Type) -> bool {
    match ty {
        Type::Variable(_, upper) => string_bound(upper),
        Type::Capture(c) => string_bound(&c.upper),
        _ => matches!(ty, Type::Object(s) if s == STRING),
    }
}

impl Context<'_, '_> {
    pub(super) fn is_implicit_str(&self, processor: &Expr) -> Result<bool> {
        let Expr::Name(name, _) = processor else {
            return Ok(false);
        };
        if name != "STR" || self.slot(name).is_some() {
            return Ok(false);
        }
        let search = match self.lexical_field(name)? {
            Some(found) if found.capture.is_none() && found.ambiguous_with.is_none() => {
                FieldSearch::Found(found.owner, found.field)
            }
            Some(_) => return Ok(false),
            None => self.classes.search_imported_field(self.class, name)?,
        };
        Ok(
            matches!(search, FieldSearch::Found(owner, _) if owner.name == "java/lang/StringTemplate"),
        )
    }

    #[inline(never)]
    pub(super) fn str_template(
        &mut self,
        fragments: &[String],
        values: &[Expr],
        offset: usize,
    ) -> Result<Type> {
        let first = &fragments[0];
        self.emit_string(first);
        let string = Type::Object(STRING.into());
        if values.is_empty() {
            return Ok(string);
        }
        let literals: Vec<_> = fragments[1..].iter().cloned().map(Expr::String).collect();
        let site = OperatorSite {
            operator: offset,
            left: offset,
            right: offset,
        };
        let terms = values
            .iter()
            .zip(&literals)
            .flat_map(|(v, f)| [(v, site), (f, site)]);
        self.concat_from_value(string, offset, terms, &None)
    }

    pub(super) fn template_literal(
        &mut self,
        fragments: &[String],
        values: &[Expr],
    ) -> Result<Type> {
        // Only templates with more than 100 expressions can exceed the 200 JVM slot limit.
        let large = if values.len() > MAX_CONCAT_SLOTS as usize {
            true
        } else if values.len() > MAX_CONCAT_SLOTS as usize / 2 {
            let mut pool = Pool::default();
            let mut probe = self.type_probe(&mut pool);
            let mut slots = 0;
            for value in values {
                let ty = probe.materialized_expr(value)?;
                slots += ty.width();
                probe.discard(&ty);
            }
            slots > MAX_CONCAT_SLOTS
        } else {
            false
        };
        if large {
            let strings = Type::Object(STRING.into());
            self.array_initializer(
                &Type::Object("java/lang/Object".into()).array_of(1),
                values,
                &[],
                None,
            )?;
            self.code.integer(fragments.len() as i32, self.pool);
            self.code.new_array("[Ljava/lang/String;", self.pool)?;
            for (index, fragment) in fragments.iter().enumerate() {
                self.code.op(0x59, 1);
                self.code.integer(index as i32, self.pool);
                self.emit_string(fragment);
                self.code.array_store(&strings);
            }
            self.code.op(0x5f, 0);
            let call = self.pool.string_template(
                "([Ljava/lang/String;[Ljava/lang/Object;)Ljava/lang/StringTemplate;",
                None,
            )?;
            self.code.invoke_dynamic(call, -1);
            return Ok(Type::Object("java/lang/StringTemplate".into()));
        }
        let scope = self.locals.len();
        let spill = values.iter().skip(1).any(Expr::branches);
        let stacked = spill && !values.iter().any(Expr::contains_switch);
        let spill = spill && !stacked;
        let mut descriptor = String::from("(");
        let mut slots = 0;
        let mut below = vec![];
        for value in values {
            let held = !below.is_empty();
            if held {
                self.code.hold_below(below.clone())?;
            }
            let ty = self.materialized_expr(value);
            if held {
                self.code.release(below.len());
            }
            let ty = ty?;
            if ty == Type::Void {
                return Err("void is not allowed in a string template".into());
            }
            let ty = if ty == Type::Null {
                Type::Object("java/lang/Object".into())
            } else {
                ty.erased()
            };
            descriptor.push_str(&ty.descriptor());
            slots += ty.width();
            if stacked {
                below.push(Held::Value(ty.clone()));
            }
            if spill {
                self.code.store(self.local_slots(), &ty)?;
                self.locals.push(("<template>".into(), ty));
            }
        }
        if spill {
            let mut slot = self.local_slots() - slots as usize;
            for (_, ty) in &self.locals[scope..] {
                self.code.load(slot, ty)?;
                slot += ty.width() as usize;
            }
            self.truncate_locals(scope);
        }
        descriptor.push_str(")Ljava/lang/StringTemplate;");
        let call = self.pool.string_template(&descriptor, Some(fragments))?;
        self.code.invoke_dynamic(call, 1 - slots);
        Ok(Type::Object("java/lang/StringTemplate".into()))
    }

    /// javac retains classes from the folded expression and from conditions removed by `Lower`.
    pub(super) fn record_constant_classes(
        &mut self,
        expr: &Expr,
        retained: bool,
        at: ConstantUse,
    ) -> Result<()> {
        let mut pruned = !retained || at == ConstantUse::Pruned;
        let class = match expr {
            Expr::Field(receiver, ..) if retained => self.class_qualifier(receiver)?,
            Expr::Name(name, _) if self.slot(name).is_none() => {
                if let Some(found) = self.lexical_field(name)? {
                    pruned |= !std::ptr::eq(found.receiver, self.class);
                    (found.capture.is_none()
                        && (retained || !std::ptr::eq(found.receiver, self.class)))
                    .then_some(found.owner)
                } else if let FieldSearch::Found(site, _) =
                    self.classes.search_imported_field(self.class, name)?
                {
                    pruned = true;
                    Some(site)
                } else {
                    None
                }
            }
            Expr::Unary(_, value, _) | Expr::ReferenceCast(_, value, ..) => {
                return self.record_constant_classes(value, retained, at);
            }
            Expr::Binary(left, _, right, _) | Expr::Compare(left, _, right, _) => {
                self.record_constant_classes(left, retained, at)?;
                return self.record_constant_classes(right, retained, at);
            }
            Expr::Conditional(condition, yes, no, _) => {
                if let Some(Constant::Bool(value)) = self.constant(condition)? {
                    self.record_constant_classes(if value { yes } else { no }, retained, at)?;
                    return self.record_constant_classes(condition, true, at);
                }
                None
            }
            Expr::And(left, right, _) | Expr::Or(left, right, _) => {
                if let Some(Constant::Bool(value)) = self.constant(left)? {
                    let use_right = value == matches!(expr, Expr::And(..));
                    if use_right {
                        self.record_constant_classes(right, retained, at)?;
                    }
                    return self.record_constant_classes(left, retained && !use_right, at);
                }
                None
            }
            _ => None,
        };
        if let Some(class) = class {
            let class = self.pool.class(&class.name);
            if pruned {
                self.pool.pruned_classes.push(class);
            } else if at == ConstantUse::Field {
                self.pool.initial_classes.push(class);
            } else {
                self.code.refer_to_class(class);
            }
        }
        Ok(())
    }

    /// Warns about deprecated fields in a constant expression that is folded without being
    /// compiled.
    pub(super) fn warn_constant_fields(&self, expr: &Expr) -> Result<()> {
        if !self.pool.emitting {
            return Ok(());
        }
        let found = match expr {
            Expr::Name(name, _) if self.slot(name).is_none() => match self.lexical_field(name)? {
                Some(found) => FieldSearch::Found(found.owner, found.field),
                None => self.classes.search_imported_field(self.class, name)?,
            },
            Expr::Field(receiver, name, _) => match self.class_qualifier(receiver)? {
                Some(owner) => self.qualified_field(owner, name, receiver.qualifier_variable())?,
                None => return Ok(()),
            },
            Expr::Unary(_, value, _) | Expr::ReferenceCast(_, value, ..) => {
                return self.warn_constant_fields(value);
            }
            Expr::Binary(left, _, right, _)
            | Expr::Compare(left, _, right, _)
            | Expr::And(left, right, _)
            | Expr::Or(left, right, _) => {
                self.warn_constant_fields(left)?;
                return self.warn_constant_fields(right);
            }
            Expr::Conditional(condition, yes, no, _) => {
                self.warn_constant_fields(condition)?;
                self.warn_constant_fields(yes)?;
                return self.warn_constant_fields(no);
            }
            _ => return Ok(()),
        };
        if let FieldSearch::Found(owner, field) = found {
            crate::lint::api::field(self.classes, self.class, owner, field, expr.member_offset());
        }
        Ok(())
    }

    pub(super) fn constant(&self, expr: &Expr) -> Result<Option<Constant>> {
        self.constant_with(expr, self.pool.emitting && self.classes.lint_cast, None)
    }

    /// A loop condition's constant. javac keeps the value of an instance constant named in a
    /// static context, which it reports.
    pub(super) fn loop_constant(&mut self, test: &Expr) -> Result<Option<Constant>> {
        if let Some(constant) = self.constant(test)? {
            return Ok(Some(constant));
        }
        if let Expr::Name(name, offset) = test
            && self.method.flags & STATIC != 0
            && !self.before_super
            && let Some(found) = self.lexical_field(name)?
            && found.capture.is_none()
            && found.ambiguous_with.is_none()
            && found.field.flags & (FINAL | STATIC) == FINAL
            && let Some(value) = found.field.constant.get()
        {
            let constant = Constant::from_field(value, &found.field.ty);
            self.non_static_variable(name, *offset)?;
            return Ok(Some(constant));
        }
        Ok(None)
    }

    pub(super) fn constant_without_lint(&self, expr: &Expr) -> Result<Option<Constant>> {
        self.constant_with(expr, false, None)
    }

    fn constant_with(
        &self,
        expr: &Expr,
        lint: bool,
        missing: Option<&std::cell::Cell<Option<*const Field>>>,
    ) -> Result<Option<Constant>> {
        let effects = std::cell::Cell::new(0);
        let field = |expr: &Expr| {
            let search = match expr {
                Expr::Name(n, _) if self.initializing.as_ref() == Some(n) => return Ok(None),
                Expr::Name(n, _) if let Some((_, ty)) = self.slot(n) => {
                    let n = &*self.local_key(n);
                    if self.finals.unassigned.contains(n) {
                        return Ok(None);
                    }
                    return Ok(self
                        .local_constants
                        .get(n)
                        .map(|v| Constant::from_field(v, &ty)));
                }
                Expr::Name(n, _) => match self.lexical_field(n)? {
                    Some(found) if found.capture.is_some() => {
                        return Ok(self
                            .capture_constant(&found)?
                            .map(|v| Constant::from_field(v, &found.field.ty)));
                    }
                    Some(found) if found.ambiguous_with.is_some() => return Ok(None),
                    Some(found) => FieldSearch::Found(found.owner, found.field),
                    None => self.classes.search_imported_field(self.class, n)?,
                },
                Expr::Field(receiver, n, _) => {
                    let Some(owner) = self.class_qualifier(receiver)? else {
                        return Ok(None);
                    };
                    self.qualified_field(owner, n, receiver.qualifier_variable())?
                }
                _ => return Ok(None),
            };
            if let FieldSearch::Found(owner, field) = search
                && field.flags & FINAL != 0
                && (field.flags & STATIC != 0
                    || matches!(expr, Expr::Name(_, _))
                        && self.method.flags & STATIC == 0
                        && !self.before_super)
            {
                let Some(value) = field.constant.get() else {
                    if let Some(missing) = missing {
                        missing.set(Some(std::ptr::from_ref(field)));
                    }
                    return Ok(None);
                };
                if let Some(kind) = self.initializer_reference(field, expr.member_offset()) {
                    if matches!(expr, Expr::Name(_, _)) {
                        return Ok(None);
                    }
                    if self.classes.warn_forward_reference {
                        effects.set(effects.get() + 1);
                    }
                    self.warn_initializer_read(kind, field, expr.member_offset());
                }
                if field.flags & PRIVATE != 0 {
                    self.access(owner, field.flags, &field.name)?;
                }
                Ok(Some(Constant::from_field(value, &field.ty)))
            } else {
                Ok(None)
            }
        };
        let cast = |target: &Type, value: &Expr, site| {
            if self.classes.lint_cast {
                effects.set(effects.get() + 1);
            }
            if lint && let Ok(source) = self.type_probe(&mut Pool::default()).expr(value) {
                self.redundant_cast(&source, target, site);
            }
        };
        if missing.is_some() || expr.nested_operation_site().is_none() {
            return constant::evaluate_with_casts(expr, &field, &cast);
        }
        self.folded(expr, self.constant_scope(), &effects, &field, &cast)
    }

    pub(super) fn emit_string(&mut self, text: &str) {
        if self.discarded_catch {
            self.code.op(0x01, 1);
        } else {
            self.code.ldc(self.pool.string(text));
        }
    }

    pub(super) fn emit_literal(&mut self, value: &Literal) {
        if let Literal::String(text) = value {
            self.emit_string(text);
        } else {
            self.code.literal(value, self.pool);
        }
    }

    pub(super) fn check_string_constant(
        &mut self,
        text: &str,
        offset: Option<usize>,
    ) -> Result<()> {
        if self.discarded_catch {
            return Ok(());
        }
        check_string_constant(
            self.classes,
            self.pool,
            self.diagnostics.as_deref_mut(),
            text,
            offset,
        )
    }

    pub(super) fn add(&mut self, left: &Expr, right: &Expr, site: OperatorSite) -> Result<Type> {
        let string = Type::Object(STRING.into());
        let mut first = left;
        let mut terms = Vec::new();
        while let Expr::Binary(lhs, BinaryOp::Add, rhs, inner) = first {
            terms.push((first, rhs.as_ref(), *inner));
            first = lhs;
        }
        // Keep the maximal constant prefix as one operand, as StringConcat.collect does.
        let mut prefix = self.constant(first)?;
        while let (Some(l), Some(&(node, rhs, _))) = (&prefix, terms.last()) {
            let Some(r) = self.constant(rhs)? else { break };
            let Some(sum) = l
                .concat(&r)
                .map(Constant::Text)
                .or_else(|| l.clone().numeric_sum(r))
            else {
                break;
            };
            first = node;
            prefix = Some(sum);
            terms.pop();
        }
        if terms.is_empty()
            && let (Some(l), Some(r)) = (prefix, self.constant(right)?)
        {
            if let Some(text) = l.concat(&r) {
                self.warn_constant_fields(left)?;
                self.warn_constant_fields(right)?;
                self.check_string_constant(&text, Some(site.operator))?;
                self.record_constant_classes(left, true, ConstantUse::Code)?;
                self.record_constant_classes(right, true, ConstantUse::Code)?;
                self.emit_string(&text);
                return Ok(string);
            }
            if literal_arithmetic(left)
                && literal_arithmetic(right)
                && let Some(sum) = l.numeric_sum(r)
            {
                let ty = sum.ty();
                self.code.literal(&sum.into_field(&ty).unwrap(), self.pool);
                return Ok(ty);
            }
        }
        if self.classes.concat_mode == ConcatMode::Inline
            && (self.concatenates(left)? || self.concatenates(right)?)
        {
            let mut operands = vec![];
            self.collect_inline(left, (site.operator, site.left), &mut operands)?;
            self.collect_inline(right, (site.operator, site.right), &mut operands)?;
            self.start_builder();
            return self.append_terms(operands.into_iter(), site.operator, &None);
        }
        let mut flat = Vec::new();
        let mut concat_start = None;
        for (term, site) in terms
            .into_iter()
            .rev()
            .map(|(_, rhs, site)| (rhs, site))
            .chain(std::iter::once((right, site)))
        {
            let start = flat.len();
            self.flatten_concat(term, site, &mut flat)?;
            // The whole right operand was a String, even if its first term is numeric.
            if flat.len() > start + 1 {
                concat_start.get_or_insert(start);
            }
        }
        let mut terms = flat.into_iter().peekable();
        if self.classes.concat_mode != ConcatMode::Inline
            && let Some(text) = match first {
                Expr::String(s) => Some(s.clone()),
                // javac's `IndyConstants` writes `null` into the recipe.
                Expr::Null
                    if self.classes.concat_mode == ConcatMode::IndyWithConstants
                        && terms.peek().is_some_and(|(next, _)| {
                            self.probe_value_type(next)
                                == Some(Type::Object(STRING.into()))
                        }) =>
                {
                    Some("null".into())
                }
                _ => match self.kept_constant(first)? {
                    Some(Constant::Text(text)) => Some(text),
                    // javac's `IndyConstants` puts any constant operand of a concatenation in
                    // the recipe.
                    Some(value)
                        if self.classes.concat_mode == ConcatMode::IndyWithConstants
                            && terms.peek().is_some_and(|(next, _)| {
                                matches!(next, Expr::String(_))
                                    || self.probe_value_type(next)
                                        == Some(Type::Object(STRING.into()))
                            }) =>
                    {
                        value.java_text()
                    }
                    _ => None,
                },
            }
        {
            if !matches!(first, Expr::String(_)) {
                // Compile the operand only for its diagnostics.
                let checkpoint = self.pool.checkpoint();
                let outer = std::mem::take(&mut self.code);
                let result = self.expr(first);
                let code = std::mem::replace(&mut self.code, outer);
                result?;
                if self.classes.concat_mode == ConcatMode::IndyWithConstants {
                    self.pool.discard_unused(checkpoint);
                }
                self.code.max_locals = self.code.max_locals.max(code.max_locals);
            }
            let mut call = ConcatCall::default();
            self.concat_literal(&mut call, &text);
            return self.concat_tail(call, terms, &None);
        }
        let &(next, first_site) = terms.peek().unwrap();
        let mut ty = self.deferring_read(first, |s| s.first_add_operand(first, next))?;
        if let Some(missing) = self.missing_class_path_argument(first, &ty, false)? {
            self.case_error(first_site.operator, BodyError::BadClass(missing))?;
        }
        if self
            .erased_read
            .as_ref()
            .is_some_and(|r| Some(r.offset) == erasure::read_site(first))
        {
            let concat = ty == string
                || matches!(next, Expr::String(_))
                || ty.reference()
                    && self.probe_value_type(next)
                        == Some(string.clone());
            if concat {
                ty = self.concat_read(first, ty)?;
            } else {
                self.coerce_erased_read(first, &ty)?;
            }
        }
        let concat_remaining = concat_start.map(|i| terms.len() - i - 1);
        while let Some((rhs, site)) = terms.next() {
            if ty == string
                || matches!(rhs, Expr::String(_))
                || matches!(self.constant(rhs)?, Some(Constant::Text(_)))
                || concat_remaining == Some(terms.len())
            {
                let terms = std::iter::once((rhs, site)).chain(terms);
                return self.concat_from_value(ty, site.left, terms, &None);
            }
            self.start_value(&ty, None, first, Some(site.left));
            ty = self.add_terms(ty, rhs, site, &mut terms, false)?;
        }
        Ok(ty)
    }

    /// Appends the operands of `x += rhs` to the `StringBuilder` of javac's `Inline`
    /// concatenation.
    pub(super) fn append_compound_operand(
        &mut self,
        left: &Type,
        rhs: &Expr,
        site: OperatorSite,
    ) -> Result<()> {
        let mut operands = vec![];
        self.collect_inline(rhs, (site.operator, site.right), &mut operands)?;
        let compound = Some((left.clone(), site.operator));
        for (expr, at) in operands {
            let ty = self.string_operand(expr, at, &compound)?;
            self.append_string(&ty)?;
        }
        Ok(())
    }

    /// Whether `expr` has type `String`, probing only the right operands of a chain of `+`.
    fn concatenates(&self, expr: &Expr) -> Result<bool> {
        let string = Type::Object(STRING.into());
        Ok(match expr {
            Expr::String(_) => true,
            Expr::Binary(left, BinaryOp::Add, right, _) if self.constant(expr)?.is_none() => {
                self.concatenates(left)?
                    || self.probe_value_type(right) == Some(string)
            }
            _ => self.probe_value_type(expr) == Some(string),
        })
    }

    /// The operands of javac's `Inline` concatenation, which appends each to a `StringBuilder`
    /// made first.
    fn collect_inline<'e>(
        &self,
        expr: &'e Expr,
        (operator, offset): (usize, usize),
        out: &mut Vec<(&'e Expr, OperatorSite)>,
    ) -> Result<()> {
        if let Expr::Binary(left, BinaryOp::Add, right, inner) = expr
            && self.constant(expr)?.is_none()
            && self.concatenates(expr)?
        {
            self.collect_inline(left, (inner.operator, inner.left), out)?;
            return self.collect_inline(right, (inner.operator, inner.right), out);
        }
        out.push((
            expr,
            OperatorSite {
                operator,
                left: offset,
                right: offset,
            },
        ));
        Ok(())
    }

    /// javac's `StringConcat.collect` also flattens a non-constant concatenation operand.
    fn flatten_concat<'e>(
        &self,
        expr: &'e Expr,
        site: OperatorSite,
        out: &mut Vec<(&'e Expr, OperatorSite)>,
    ) -> Result<()> {
        // A probe needs only the operand's type, which it types as a whole.
        if !self.speculative()
            && let Expr::Binary(left, BinaryOp::Add, right, inner) = expr
            && self.constant(expr)?.is_none()
            && self.probe_value_type(expr)
                == Some(Type::Object(STRING.into()))
        {
            self.flatten_concat(left, site, out)?;
            return self.flatten_concat(right, *inner, out);
        }
        out.push((expr, site));
        Ok(())
    }

    fn first_add_operand(&mut self, left: &Expr, right: &Expr) -> Result<Type> {
        if let Expr::Conditional(c, yes, no, offsets) = left
            && (matches!(right, Expr::String(_))
                || self.probe_value_type(right)
                    == Some(Type::Object(STRING.into())))
        {
            self.conditional_value(c, yes, no, Some(offsets), ConditionalContext::StringOperand)
        } else {
            self.expr(left)
        }
    }

    /// `String.valueOf` for the last of `types` and an indy concatenation of them, as in an access
    /// method's `ref += arg`.
    pub(super) fn concat_strings(&mut self, types: &[Type]) -> Result<()> {
        let object = Type::Object("java/lang/Object".into());
        self.concat_type(&object);
        let mut call = ConcatCall::default();
        for ty in types {
            call.argument(ty);
        }
        call.emit(self)
    }

    fn concat_type(&mut self, ty: &Type) -> Type {
        if ty.reference()
            && ty.erased() != Type::Object(STRING.into())
            && types::unboxed(ty).is_none()
        {
            let value_of =
                self.pool
                    .method(STRING, "valueOf", "(Ljava/lang/Object;)Ljava/lang/String;");
            self.code.indexed(0xb8, value_of, 0);
            Type::Object(STRING.into())
        } else {
            ty.clone()
        }
    }

    /// Reports a `void` operand in string concatenation and substitutes `null`. For compound
    /// assignment, report the operator error with the given left operand and operator position.
    fn concat_operand(
        &mut self,
        ty: Type,
        offset: usize,
        compound: &Option<(Type, usize)>,
    ) -> Result<Type> {
        if ty != Type::Void {
            return Ok(ty);
        }
        match compound {
            Some((left, operator)) => self.report_body_error(
                *operator,
                BodyError::Operator("+", vec![left.clone(), Type::Void]),
            )?,
            None => self.report_body_error(offset, BodyError::VoidNotAllowed)?,
        }
        let string = Type::Object(STRING.into());
        self.code.default_value(&string);
        Ok(string)
    }

    fn concat_literal(&mut self, call: &mut ConcatCall, text: &str) {
        if self.discarded_catch {
            return;
        }
        if self.classes.concat_mode == ConcatMode::IndyWithConstants {
            call.literal(text);
        } else if !text.is_empty() {
            self.code.ldc(self.pool.string(text));
            call.argument(&Type::Object(STRING.into()));
        }
    }

    fn string_operand(
        &mut self,
        expr: &Expr,
        site: OperatorSite,
        compound: &Option<(Type, usize)>,
    ) -> Result<Type> {
        let ty = match expr {
            Expr::Conditional(c, yes, no, offsets) => self.conditional_value(
                c,
                yes,
                no,
                Some(offsets),
                ConditionalContext::StringOperand,
            )?,
            _ => {
                let ty = self.deferring_read(expr, |s| s.expr(expr))?;
                if let Some(missing) = self.missing_class_path_argument(expr, &ty, false)? {
                    self.case_error(site.operator, BodyError::BadClass(missing))?;
                }
                self.check_unboxing(&ty, site.operator)?;
                self.concat_read(expr, ty)?
            }
        };
        self.concat_operand(ty, site.right, compound)
    }

    /// Like javac's `TransTypes`, an erased generic read is cast only for the `String`
    /// concatenation operator. Other references use the `Object` operator and keep their erasure.
    fn concat_read(&mut self, expr: &Expr, ty: Type) -> Result<Type> {
        let Some(read) = self.take_erased_read(expr) else {
            return Ok(ty);
        };
        if string_bound(&ty) || !ty.reference() {
            self.coerce_read(&read, &ty)?;
            return Ok(ty);
        }
        Ok(if self.needless_checkcast(&read.descriptor, &ty)? {
            ty
        } else {
            read.descriptor.clone()
        })
    }

    fn concat_from_value<'e>(
        &mut self,
        first: Type,
        first_offset: usize,
        terms: impl Iterator<Item = (&'e Expr, OperatorSite)>,
        compound: &Option<(Type, usize)>,
    ) -> Result<Type> {
        let first = self.concat_operand(first, first_offset, &None)?;
        if self.classes.concat_mode == ConcatMode::Inline {
            self.start_string(&first)?;
            return self.append_terms(terms, first_offset, compound);
        }
        let mut call = ConcatCall {
            result: compound.as_ref().and(self.concat_result.take()),
            ..ConcatCall::default()
        };
        call.argument(&self.concat_type(&first));
        self.concat_tail(call, terms, compound)
    }

    fn concat_tail<'e>(
        &mut self,
        mut call: ConcatCall,
        terms: impl Iterator<Item = (&'e Expr, OperatorSite)>,
        compound: &Option<(Type, usize)>,
    ) -> Result<Type> {
        let string = Type::Object(STRING.into());
        for (expr, site) in terms {
            let stacked = expr.branches();
            if call.slots > MAX_CONCAT_SLOTS - 2 || call.recipe.len() >= RECIPE_LIMIT {
                let result = call.result.take();
                std::mem::take(&mut call).emit(self)?;
                call.result = result;
                call.argument(&string);
            }
            if let Expr::String(s) = expr {
                self.concat_literal(&mut call, s);
                continue;
            }
            // javac's `IndyConstants` writes `null` into the recipe.
            if self.classes.concat_mode == ConcatMode::IndyWithConstants
                && matches!(expr, Expr::Null)
            {
                call.literal("null");
                continue;
            }
            if self.classes.concat_mode == ConcatMode::IndyWithConstants
                && matches!(
                    expr,
                    Expr::Int(_)
                        | Expr::Long(_)
                        | Expr::Char(_)
                        | Expr::Float(_)
                        | Expr::Double(_)
                        | Expr::Boolean(_)
                )
                && let Some(text) = self.constant(expr)?.and_then(|c| c.java_text())
            {
                call.literal(&text);
                continue;
            }
            // javac's `IndyConstants` puts any argument with a constant value in the recipe.
            if self.classes.concat_mode == ConcatMode::IndyWithConstants
                && (!stacked || matches!(expr, Expr::Conditional(..)))
                && let Some(text) = self.kept_constant(expr)?.and_then(|c| c.java_text())
            {
                let checkpoint = self.pool.checkpoint();
                let outer = std::mem::take(&mut self.code);
                let result = self.string_operand(expr, site, compound);
                let code = std::mem::replace(&mut self.code, outer);
                result?;
                self.pool.discard_unused(checkpoint);
                self.code.max_locals = self.code.max_locals.max(code.max_locals);
                self.concat_literal(&mut call, &text);
                continue;
            }
            let ty = if stacked && call.slots != 0 {
                let below = call.types.iter().cloned().map(Held::Value).collect();
                self.code.hold_below(below)?;
                let ty = self.string_operand(expr, site, compound);
                self.code.release(call.types.len());
                ty?
            } else {
                self.string_operand(expr, site, compound)?
            };
            call.argument(&self.concat_type(&ty));
        }
        call.emit(self)?;
        Ok(string)
    }

    fn append_terms<'e>(
        &mut self,
        terms: impl Iterator<Item = (&'e Expr, OperatorSite)>,
        mut operator: usize,
        compound: &Option<(Type, usize)>,
    ) -> Result<Type> {
        let builder = Type::Object(BUILDER.into());
        let mut terms = terms.peekable();
        while let Some((expr, site)) = terms.next() {
            operator = site.operator;
            // javac's parser folds adjacent string literals (`JavacParser.foldStrings`).
            if let Expr::String(first) = expr
                && let Some((Expr::String(_), _)) = terms.peek()
            {
                let mut text = first.clone();
                while let Some((Expr::String(next), _)) = terms.peek() {
                    text.push_str(next);
                    terms.next();
                }
                self.emit_string(&text);
                self.append_string(&Type::Object(STRING.into()))?;
                continue;
            }
            let ty = if expr.branches() {
                self.code.hold_below(vec![Held::Value(builder.clone())])?;
                let ty = self.string_operand(expr, site, compound);
                self.code.release(1);
                ty?
            } else {
                self.string_operand(expr, site, compound)?
            };
            self.append_string(&ty)?;
        }
        if let Some(selected) = &self.classes.fail_complete
            && selected == "java.lang.StringBuilder"
            && self.classes.find(BUILDER)?.is_none()
        {
            self.case_error(operator, BodyError::CompletionFailure(selected.clone()))?;
        }
        self.builder_string();
        Ok(Type::Object(STRING.into()))
    }

    pub(super) fn add_value(
        &mut self,
        left: Type,
        right: &Expr,
        site: OperatorSite,
        compound: bool,
    ) -> Result<Type> {
        self.add_terms(left, right, site, &mut std::iter::empty(), compound)
    }

    /// Concatenates `right` to a `String` variable read on the stack as `first`, its erased type.
    pub(super) fn compound_concat(
        &mut self,
        first: Type,
        right: &Expr,
        site: OperatorSite,
    ) -> Result<Type> {
        let mut flat = Vec::new();
        self.flatten_concat(right, site, &mut flat)?;
        let compound = Some((Type::Object(STRING.into()), site.operator));
        self.concat_from_value(first, site.left, flat.into_iter(), &compound)
    }

    /// Adds `right` to the value on the stack. If this starts string concatenation, include the
    /// rest of the chain as javac does. For compound assignment, `left` is the variable.
    fn add_terms<'e>(
        &mut self,
        left: Type,
        right: &'e Expr,
        site: OperatorSite,
        rest: &mut dyn Iterator<Item = (&'e Expr, OperatorSite)>,
        compound: bool,
    ) -> Result<Type> {
        let string = Type::Object(STRING.into());
        // javac's `StringConcat.collect` flattens the value of a compound concatenation.
        if compound
            && left.reference()
            && self.probe_value_type(right) == Some(string.clone())
        {
            let mut flat = Vec::new();
            self.flatten_concat(right, site, &mut flat)?;
            let compound = Some((left.clone(), site.operator));
            return self.concat_from_value(left, site.left, flat.into_iter(), &compound);
        }
        if left == string || matches!(right, Expr::String(_)) {
            let compound = compound.then(|| (left.clone(), site.operator));
            let terms = std::iter::once((right, site)).chain(rest);
            return self.concat_from_value(left, site.left, terms, &compound);
        }
        let mut concat = false;
        let (lhs, rhs) =
            self.binary_operands(left.clone(), right, Some(site.right), |ctx, lhs, rhs| {
                if *lhs == Type::Void || *rhs == Type::Void {
                    return Ok(lhs.clone());
                }
                if *lhs == string || *rhs == string {
                    concat = true;
                    if ctx.classes.concat_mode != ConcatMode::Inline {
                        return Ok(ctx.concat_type(lhs));
                    }
                    ctx.start_string(lhs)?;
                    Ok(Type::Object(BUILDER.into()))
                } else {
                    let lhs = ctx.unbox_operand(lhs)?;
                    Ok(ctx.promote_left(&lhs, rhs))
                }
            })?;
        if concat && self.classes.concat_mode != ConcatMode::Inline {
            let mut call = ConcatCall::default();
            call.argument(&lhs);
            call.argument(&self.concat_type(&rhs));
            return self.concat_tail(call, rest, &None);
        }
        if concat {
            self.append_string(&rhs)?;
            return self.append_terms(rest, site.operator, &None);
        }
        self.start_value(&rhs, None, right, Some(site.right));
        let unboxed = self.unbox_operand(&rhs)?;
        if !(lhs.numeric() && unboxed.numeric()) {
            self.note_failed_operand(right, site.right);
            let recovery = self.reject_binary(
                "+",
                site.operator,
                [
                    operators::Operand {
                        declared: &left,
                        stacked: &lhs,
                        offset: site.left,
                    },
                    operators::Operand {
                        declared: &rhs,
                        stacked: &unboxed,
                        offset: site.right,
                    },
                ],
                compound,
            )?;
            self.code.default_value(&recovery);
            return Ok(recovery);
        }
        self.arithmetic(&lhs, &unboxed, 0x60)
    }

    pub(super) fn start_builder(&mut self) {
        self.code.indexed(0xbb, self.pool.class(BUILDER), 1);
        self.code.op(0x59, 1);
        self.code
            .indexed(0xb7, self.pool.method(BUILDER, "<init>", "()V"), -1);
    }

    pub(super) fn builder_string(&mut self) {
        let method = self
            .pool
            .method(BUILDER, "toString", "()Ljava/lang/String;");
        self.code.indexed(0xb6, method, 0);
    }

    fn start_string(&mut self, first: &Type) -> Result<()> {
        self.start_builder();
        self.code.move_receiver_below(first);
        self.append_string(first)
    }

    pub(super) fn append_string(&mut self, value: &Type) -> Result<()> {
        let ty = match value {
            Type::Float => "F",
            Type::Double => "D",
            Type::Long => "J",
            Type::Char => "C",
            Type::Byte | Type::Short | Type::Int => "I",
            Type::Boolean => "Z",
            Type::Object(s) if s == STRING => "Ljava/lang/String;",
            t if t.reference() => "Ljava/lang/Object;",
            _ => return Err("expected a value for string concatenation".into()),
        };
        let method = self
            .pool
            .method(BUILDER, "append", &format!("({ty})L{BUILDER};"));
        self.code.indexed(0xb6, method, -value.width());
        Ok(())
    }
}
