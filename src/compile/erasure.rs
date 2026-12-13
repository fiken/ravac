use super::*;

/// JVM type on the stack before the use context determines whether to cast.
pub(super) struct ErasedRead {
    pub(super) offset: usize,
    pub(super) descriptor: Type,
    /// Type javac has on the stack: an assigned value keeps its own.
    pub(super) stacked: Type,
    actual: Type,
}

impl Context<'_, '_> {
    pub(super) fn materialized_expr(&mut self, expr: &Expr) -> Result<Type> {
        let ty = self.expr(expr)?;
        self.coerce_erased_read(expr, &ty)?;
        Ok(ty)
    }

    pub(super) fn read_cast(
        &mut self,
        ty: &Type,
        declared: &Type,
        site: Option<usize>,
    ) -> Result<()> {
        if let Some(site) = site.filter(|_| site == self.type_test_read) {
            self.type_test_declared = Some((site, declared.erased()));
            return Ok(());
        }
        // Like javac's TransTypes, a read whose consumer knows its target is cast to that target.
        if self.pool.emitting && site.is_some() && site == self.deferred_read {
            self.erased_read = Some(Box::new(ErasedRead {
                offset: site.unwrap(),
                descriptor: declared.erased(),
                stacked: declared.erased(),
                actual: ty.clone(),
            }));
            return Ok(());
        }
        if self.defer_inaccessible_read(ty, declared, site)? {
            return Ok(());
        }
        let declared = declared.erased();
        if self.needless_read_cast(&declared, ty)? {
            self.code.set_read_type(declared);
            return Ok(());
        }
        self.checkcast(ty)
    }

    /// javac's `TransTypes.coerce` goes by assignability, which also covers arrays.
    fn needless_read_cast(&self, from: &Type, to: &Type) -> Result<bool> {
        Ok(self.needless_checkcast(from, to)?
            || matches!((from, to), (Type::Array(..), Type::Array(..)))
                && types::assignable(self.classes, from, &to.erased())?)
    }

    /// Compiles `expr` with the cast of its own erased read left to the caller's coercion.
    pub(super) fn deferring_read<T>(
        &mut self,
        expr: &Expr,
        f: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let site = read_site(expr);
        let saved = std::mem::replace(&mut self.deferred_read, site);
        let result = f(self);
        self.deferred_read = saved;
        result
    }

    pub(super) fn defer_inaccessible_read(
        &mut self,
        ty: &Type,
        declared: &Type,
        site: Option<usize>,
    ) -> Result<bool> {
        if self.pool.emitting
            && let Some(offset) = site
            && let Type::Object(name) = ty.erased()
            && let Some(class) = self.classes.find(&name)?
            && !self.type_accessible(class)?
        {
            self.erased_read = Some(Box::new(ErasedRead {
                offset,
                descriptor: declared.erased(),
                stacked: declared.erased(),
                actual: ty.clone(),
            }));
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn take_erased_read(&mut self, expr: &Expr) -> Option<Box<ErasedRead>> {
        let read = self.erased_read.as_ref()?;
        (Some(read.offset) == read_site(expr)).then(|| self.erased_read.take().unwrap())
    }

    pub(super) fn coerce_erased_read(&mut self, expr: &Expr, target: &Type) -> Result<()> {
        if let Some(read) = self.take_erased_read(expr) {
            self.coerce_read(&read, target)?;
        }
        Ok(())
    }

    /// Casts a pending erased read of `expr` to its own type.
    pub(super) fn coerce_own_read(&mut self, expr: &Expr) -> Result<()> {
        if let Some(read) = self.take_erased_read(expr) {
            let own = read.actual.clone();
            self.coerce_read(&read, &own)?;
        }
        Ok(())
    }

    /// Returns the type left on the stack.
    pub(super) fn coerce_read(&mut self, read: &ErasedRead, target: &Type) -> Result<Type> {
        let target = if target.reference() {
            target.erased()
        } else {
            read.actual.erased()
        };
        if !target.reference() || self.needless_read_cast(&read.descriptor, &target)? {
            self.code.set_read_type(read.stacked.clone());
            return Ok(read.stacked.clone());
        }
        if let Type::Object(name) = &target
            && let Some(class) = self.classes.find(name)?
            && !self.type_accessible(class)?
        {
            let message = crate::syntax::imports::access_message(
                self.classes,
                name,
                self.diagnostics.is_some(),
            )?;
            self.classes
                .erasure_errors
                .borrow_mut()
                .push((read.offset, message));
        }
        self.checkcast(&target)?;
        self.code.set_read_type(target.clone());
        Ok(target)
    }
}

pub(super) fn read_site(expr: &Expr) -> Option<usize> {
    match expr {
        Expr::Call(_, _, _, _, site) => site.map(|s| s.arguments),
        Expr::Assign(_, _, site) => Some(*site),
        _ => expr.member_offset(),
    }
}
