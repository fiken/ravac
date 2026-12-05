use super::*;

/// JVM-typen på stakken før den faktiske brukskonteksten avgjør om et kast trengs.
pub(super) struct ErasedRead {
    offset: usize,
    pub(super) descriptor: Type,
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
        if !(site.is_some() && site == self.type_test_read)
            && !self.defer_inaccessible_read(ty, declared, site)?
        {
            self.checkcast(ty)?;
        }
        Ok(())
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
            }));
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn take_erased_read(&mut self, expr: &Expr) -> Option<Box<ErasedRead>> {
        let read = self.erased_read.as_ref()?;
        let site = match expr {
            Expr::Call(_, _, _, _, site) => site.map(|s| s.arguments),
            Expr::Assign(_, _, site) => Some(*site),
            _ => expr.member_offset(),
        };
        (Some(read.offset) == site).then(|| self.erased_read.take().unwrap())
    }

    pub(super) fn coerce_erased_read(&mut self, expr: &Expr, target: &Type) -> Result<()> {
        if let Some(read) = self.take_erased_read(expr) {
            self.coerce_read(&read, target)?;
        }
        Ok(())
    }

    pub(super) fn coerce_read(&mut self, read: &ErasedRead, target: &Type) -> Result<()> {
        let target = target.erased();
        if !target.reference() || self.needless_checkcast(&read.descriptor, &target)? {
            return Ok(());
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
        self.checkcast(&target)
    }
}
