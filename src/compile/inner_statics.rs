use super::*;

pub(crate) fn check_inner_statics(
    files: Vec<(usize, Vec<InnerStaticSite>)>,
    classes: &Classes<'_>,
    raw: bool,
    mut report: impl FnMut(usize, usize, String, Option<String>),
) -> Result<()> {
    let mut constants = HashMap::new();
    for (file, sites) in files {
        for (owner, offset, kind) in sites {
            let class = classes.get(&owner)?;
            if let InnerStatic::Field(index) = kind
                && constant_variable(class, &class.fields[index], classes, &mut constants)?
            {
                continue;
            }
            let mut ancestor = class;
            let mut in_body = false;
            let mut name = Vec::new();
            loop {
                if let Some(local) = &ancestor.local {
                    in_body = true;
                    name.push(local.name.clone());
                    break;
                }
                if ancestor.anonymous.is_some() {
                    in_body = true;
                    let binary = ancestor.name.replace('/', ".");
                    name.push(if raw {
                        format!("compiler.misc.anonymous.class: {binary}")
                    } else {
                        format!("<anonymous {binary}>")
                    });
                    break;
                }
                if let (Some(member), Some(parent)) = (&ancestor.member_name, &ancestor.enclosing) {
                    name.push(member.clone());
                    ancestor = classes.get(parent)?;
                } else {
                    name.push(ancestor.name.replace('/', "."));
                    break;
                }
            }
            let kind = match kind {
                InnerStatic::Annotation { .. } if in_body => kind,
                InnerStatic::Annotation {
                    explicit_static: true,
                } if class.flags & STATIC == 0 => InnerStatic::ExplicitType,
                InnerStatic::Annotation { .. }
                    if classes.source_level < 16 && class.flags & STATIC == 0 =>
                {
                    InnerStatic::Member
                }
                InnerStatic::Annotation { .. } => continue,
                other => other,
            };
            name.reverse();
            let name = name.join(".");
            let message = match (&kind, raw) {
                (InnerStatic::Enum, true) => {
                    "compiler.err.static.declaration.not.allowed.in.inner.classes".into()
                }
                (InnerStatic::Enum, false) => {
                    "static declarations not allowed in inner classes".into()
                }
                (InnerStatic::Annotation { .. }, _) => {
                    crate::diagnostics::DeclarationError::LocalAnnotation.message(raw)
                }
                (InnerStatic::ExplicitType, _) => {
                    crate::diagnostics::DeclarationError::IllegalModifier("static".into())
                        .message(raw)
                }
                (_, true) => format!("compiler.err.icls.cant.have.static.decl: {name}"),
                (_, false) => format!("Illegal static declaration in inner class {name}"),
            };
            let late = in_body || matches!(kind, InnerStatic::Field(_) | InnerStatic::Member);
            let host = if late {
                Some(classes.nest_host(class)?.name.clone())
            } else {
                None
            };
            report(file, offset, message, host);
        }
    }
    Ok(())
}

fn constant_type(ty: &Type) -> bool {
    !ty.reference() && *ty != Type::Void
        || matches!(ty, Type::Object(name) if name == "java/lang/String")
}

fn constant_variable<'a>(
    owner: &'a Class,
    field: &'a Field,
    classes: &'a Classes<'_>,
    constants: &mut HashMap<(&'a str, &'a str), bool>,
) -> Result<bool> {
    if field.flags & FINAL == 0 || !constant_type(&field.ty) {
        return Ok(false);
    }
    if field.constant.get().is_some() {
        return Ok(true);
    }
    let init = if field.flags & STATIC != 0 {
        "<clinit>"
    } else {
        "<init>"
    };
    let Some(method) = owner.methods.iter().find(|m| m.name == init) else {
        return Ok(false);
    };
    let expr = field.initializer.as_ref().or_else(|| {
        method.body.iter().find_map(|s| match &s.kind {
            Stmt::InitStatic(index, value) if std::ptr::eq(&owner.fields[*index], field) => {
                Some(value)
            }
            _ => None,
        })
    });
    let Some(expr) = expr else { return Ok(false) };
    let key = (owner.name.as_str(), field.name.as_str());
    if let Some(value) = constants.get(&key) {
        return Ok(*value);
    }
    constants.insert(key, false);
    let mut pool = Pool::default();
    let ctx = Context::new(owner, classes, method, &mut pool);
    let result = ctx.is_constant_expression(&expr.expr, constants)?;
    constants.insert(key, result);
    Ok(result)
}

impl<'a> Context<'a, '_> {
    fn is_constant_expression(
        &self,
        expr: &Expr,
        constants: &mut HashMap<(&'a str, &'a str), bool>,
    ) -> Result<bool> {
        Ok(match expr {
            Expr::Int(_)
            | Expr::Long(_)
            | Expr::Char(_)
            | Expr::Float(_)
            | Expr::Double(_)
            | Expr::Boolean(_)
            | Expr::String(_) => true,
            Expr::Neg(x) | Expr::Plus(x) | Expr::Not(x) => {
                self.is_constant_expression(x, constants)?
            }
            Expr::ReferenceCast(ty, x, ..) => {
                constant_type(ty) && self.is_constant_expression(x, constants)?
            }
            Expr::Binary(a, op, b) => {
                if matches!(op, BinaryOp::Div | BinaryOp::Rem)
                    && matches!(
                        self.constant(b)?
                            .map(crate::constant::Constant::unary_promotion),
                        Some(
                            crate::constant::Constant::Int(0) | crate::constant::Constant::Long(0)
                        )
                    )
                    && !matches!(
                        self.type_probe(&mut Pool::default()).expr(a),
                        Ok(Type::Float | Type::Double)
                    )
                {
                    return Ok(false);
                }
                self.is_constant_expression(a, constants)?
                    && self.is_constant_expression(b, constants)?
            }
            Expr::Compare(a, _, b) | Expr::And(a, b) | Expr::Or(a, b) => {
                self.is_constant_expression(a, constants)?
                    && self.is_constant_expression(b, constants)?
            }
            Expr::Conditional(c, a, b, _) => {
                self.is_constant_expression(c, constants)?
                    && self.is_constant_expression(a, constants)?
                    && self.is_constant_expression(b, constants)?
            }
            Expr::Name(name, _) => {
                let field = if let Some(scoped) = self.lexical_field(name)? {
                    Some((scoped.owner, scoped.field))
                } else {
                    self.classes.imported_field(self.class, name)?
                };
                match field {
                    Some((owner, field)) => {
                        constant_variable(owner, field, self.classes, constants)?
                    }
                    None => false,
                }
            }
            Expr::Field(base, name, _) => {
                let Some(owner) = self.class_qualifier(base)? else {
                    return Ok(false);
                };
                let Some((owner, field)) = self.find_field(owner, name)? else {
                    return Ok(false);
                };
                field.flags & STATIC != 0
                    && constant_variable(owner, field, self.classes, constants)?
            }
            _ => false,
        })
    }
}
