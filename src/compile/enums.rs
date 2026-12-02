use super::*;

impl Context<'_, '_> {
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

impl Context<'_, '_> {
    pub(super) fn enum_switch(&mut self, selector: &Expr, groups: &[SwitchGroup]) -> Result<bool> {
        let ty = self.expr(selector)?;
        let owner = self.object(ty.clone())?;
        if owner.flags & ENUM == 0 {
            return Err("switch currently requires an enum".into());
        }
        let scope = self.locals.len();
        let slot = self.declare(&format!("<switch:{scope}>"), &ty)?;
        self.code.op(0x59, 1);
        let ordinal = self.pool.method("java/lang/Enum", "ordinal", "()I");
        self.code.indexed(0xb6, ordinal, 0);
        self.code.op(0x57, -1);
        self.code.store(slot, &ty)?;
        let mut targets = vec![];
        for group in groups {
            if let Some(label) = &group.label {
                if !owner
                    .fields
                    .iter()
                    .any(|f| f.name == *label && f.flags & ENUM != 0)
                {
                    return Err(format!("unknown enum constant {}.{label}", owner.name));
                }
                self.code.load(slot, &ty)?;
                self.code.indexed(
                    0xb2,
                    self.pool.field(&owner.name, label, &ty.descriptor()),
                    1,
                );
                targets.push(Some(self.code.jump(0xa5, -2)));
            } else {
                targets.push(None);
            }
        }
        let default = self.code.jump(0xa7, 0);
        let has_default = targets.iter().any(Option::is_none);
        let mut exits = vec![];
        if !has_default {
            exits.push(default);
        }
        let before = std::mem::replace(&mut self.conditional, true);
        let unassigned = self.finals.unassigned.clone();
        let mut falls_through = false;
        for (group, target) in groups.iter().zip(targets) {
            self.finals.unassigned.clone_from(&unassigned);
            self.land(target.unwrap_or(default))?;
            falls_through = self.block(&group.body)?;
            if group.breaks {
                if !falls_through {
                    return Err("unreachable break".into());
                }
                exits.push(self.code.jump(0xa7, 0));
                falls_through = false;
            }
        }
        self.conditional = before;
        self.finals.unassigned = unassigned;
        self.locals.truncate(scope);
        let continues = falls_through || !exits.is_empty();
        self.land_all(exits)?;
        Ok(continues)
    }
}
