use super::*;

impl Context<'_, '_> {
    pub(super) fn check_enum_reference(
        &mut self,
        owner: &Class,
        field: &Field,
        offset: Option<usize>,
    ) -> Result<()> {
        if field.flags & STATIC == 0 || !owner.is_enum_declaration() {
            return Ok(());
        }
        let kind = if self.method.name == "<init>"
            && (self.class.name == owner.name
                || self.class.flags & ENUM != 0
                    && self.class.parent.as_deref() == Some(&owner.name))
            && (field.flags & FINAL == 0
                || field.flags & ENUM != 0
                || field.ty.reference()
                    && !matches!(&field.ty, Type::Object(n) if n == "java/lang/String"))
        {
            BodyError::EnumStaticReference
        } else if field.flags & ENUM != 0
            && self.method.name == "<clinit>"
            && self
                .initializing_field
                .is_some_and(|f| std::ptr::eq(f, field))
        {
            BodyError::SelfReference
        } else {
            return Ok(());
        };
        if let (Some(errors), Some(offset)) = (&mut self.diagnostics, offset) {
            errors.push(BodyDiagnostic { offset, kind });
            Ok(())
        } else {
            Err(format!(
                "illegal reference to enum field {}.{} during initialization",
                owner.name, field.name
            ))
        }
    }

    pub(super) fn init_enum_array(&mut self, backing: &str, names: &[String]) {
        let owner = &self.class.name;
        let descriptor = format!("L{owner};");
        self.code.integer(names.len() as i32, self.pool);
        self.code.indexed(0xbd, self.pool.class(owner), 0);
        for (i, name) in names.iter().enumerate() {
            self.code.op(0x59, 1);
            self.code.integer(i as i32, self.pool);
            self.code
                .indexed(0xb2, self.pool.field(owner, name, &descriptor), 1);
            self.code.op(0x53, -3);
        }
        self.code.indexed(
            0xb3,
            self.pool.field(owner, backing, &format!("[{descriptor}")),
            -1,
        );
    }
    pub(super) fn return_enum_values(&mut self, backing: &str) {
        let array = format!("[L{};", self.class.name);
        self.code
            .indexed(0xb2, self.pool.field(&self.class.name, backing, &array), 1);
        self.code.indexed(
            0xb6,
            self.pool.method(&array, "clone", "()Ljava/lang/Object;"),
            0,
        );
        self.code.indexed(0xc0, self.pool.class(&array), 0);
        self.code.op(0xb0, -1);
    }
    pub(super) fn return_enum_value_of(&mut self) {
        self.code
            .indexed(0x13, self.pool.class(&self.class.name), 1);
        self.code.op(0x2a, 1);
        self.code.indexed(
            0xb8,
            self.pool.method(
                "java/lang/Enum",
                "valueOf",
                "(Ljava/lang/Class;Ljava/lang/String;)Ljava/lang/Enum;",
            ),
            -1,
        );
        self.code
            .indexed(0xc0, self.pool.class(&self.class.name), 0);
        self.code.op(0xb0, -1);
    }
}
