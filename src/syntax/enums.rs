use super::*;

pub(super) struct Constant {
    deprecated: bool,
    name: String,
    annotations: Vec<Annotation>,
    args: InvocationArgs,
    subclass: Option<String>,
}

impl Parser<'_> {
    pub(super) fn enum_constants(
        &mut self,
        owner: &str,
        names: &mut HashSet<String>,
    ) -> Result<Vec<Constant>> {
        let mut constants = vec![];
        self.skip_empty_list_comma(&[";", "}"]);
        while !matches!(self.peek(), ";" | "}") {
            let start = self.words[self.pos].0;
            let annotations = self.annotations()?;
            let offset = self.words[self.pos].0;
            let name = self.name()?;
            if !names.insert(name.clone()) {
                return Err(format!("duplicate enum constant {name}"));
            }
            let args = if self.peek() == "(" {
                self.args(offset)?
            } else {
                InvocationArgs {
                    diamond: None,
                    type_arguments: None,
                    constructor_types: None,
                    qualified_at: None,
                    offset,
                    last: offset,
                    positions: [].into(),
                    values: vec![],
                }
            };
            let subclass = if self.peek() == "{" {
                Some(self.anonymous_class(
                    Type::Object(owner.into()),
                    false,
                    true,
                    offset,
                    vec![],
                )?)
            } else {
                None
            };
            self.warnings
                .scope(&annotations, start..self.words[self.pos].0);
            constants.push(Constant {
                deprecated: self.deprecated(start, &annotations, offset, offset),
                name,
                annotations,
                args,
                subclass,
            });
            if !self.take(",") {
                if !matches!(self.peek(), ";" | "}") {
                    return Err(self.expected(&[",", "}", ";"]));
                }
                break;
            }
        }
        if self.peek() != "}" {
            self.need(";")?;
        }
        Ok(constants)
    }
}

fn method(name: &str, params: Vec<(String, Type)>, ret: Type, body: Stmt) -> Method {
    Method {
        deprecated: false,
        binary_metadata: None,
        source_span: None,
        parameter_annotations: vec![],
        name: name.into(),
        flags: PUBLIC | STATIC,
        final_params: Default::default(),
        params,
        ret,
        body: vec![body.into()],
        annotations: vec![],
        binary_signature: None,
        override_site: None,
        exceptions: vec![],
    }
}

pub(super) fn lower(
    class: &mut Class,
    constants: Vec<Constant>,
    initializers: &mut Vec<Statement>,
) -> Result<()> {
    let own = Type::Object(class.name.clone());
    let array = own.clone().array_of(1);
    let string = Type::Object("java/lang/String".into());
    let subclasses: Vec<_> = constants
        .iter()
        .filter_map(|c| c.subclass.clone())
        .collect();
    // Som hos javac er en enum med abstrakte metoder bare abstrakt når en konstant har kropp.
    if !subclasses.is_empty() && class.methods.iter().any(|m| m.flags & ABSTRACT != 0) {
        if subclasses.len() != constants.len() {
            return Err(
                "every constant of an abstract enum must implement its abstract methods".into(),
            );
        }
        class.flags |= ABSTRACT;
    }
    if !subclasses.is_empty() {
        class.flags &= !FINAL;
        class.sealing = Sealing::Sealed(subclasses);
    }
    for m in &mut class.methods {
        if (m.name == "values" && m.params.is_empty())
            || (m.name == "valueOf" && m.params.len() == 1 && m.params[0].1 == string)
        {
            return Err(format!("enum already declares {}", m.name));
        }
        if m.name == "<init>" {
            if m.flags & (PUBLIC | PROTECTED) != 0 {
                return Err("enum constructors must be private".into());
            }
            m.flags = PRIVATE | (m.flags & VARARGS);
            if let Some(Stmt::This(args)) = m
                .body
                .iter_mut()
                .map(|s| &mut s.kind)
                .find(|s| matches!(s, Stmt::This(_)))
            {
                args.values.splice(
                    0..0,
                    [
                        Expr::Name("<name>".into(), None),
                        Expr::Name("<ordinal>".into(), None),
                    ],
                );
            }
            m.params.splice(
                0..0,
                [
                    ("<name>".into(), string.clone()),
                    ("<ordinal>".into(), Type::Int),
                ],
            );
        }
    }
    let mut backing = "$VALUES".to_string();
    while class.fields.iter().any(|f| f.name == backing)
        || constants.iter().any(|c| c.name == backing)
    {
        backing.push('$');
    }
    let mut fields = vec![];
    let mut init = vec![];
    let mut names = vec![];
    for (i, c) in constants.into_iter().enumerate() {
        let mut args = vec![Expr::String(c.name.clone()), Expr::Int(i as i32)];
        args.extend(c.args.values);
        let args = InvocationArgs {
            diamond: None,
            type_arguments: None,
            constructor_types: None,
            qualified_at: None,
            offset: c.args.offset,
            last: c.args.last,
            positions: [c.args.offset; 2]
                .into_iter()
                .chain(c.args.positions.iter().copied())
                .collect(),
            values: args,
        };
        fields.push(Field {
            offset: Some(c.args.offset),
            binary_signature: None,
            name: c.name.clone(),
            flags: PUBLIC | STATIC | FINAL | ENUM,
            ty: own.clone(),
            initializer: None,
            deprecated: c.deprecated,
            constant: Default::default(),
            annotations: c.annotations,
        });
        let value = match c.subclass {
            Some(subclass) => Expr::Anonymous(subclass, args),
            None => Expr::EnumNew(args),
        };
        init.push(Statement {
            offset: Some(c.args.offset),
            kind: Stmt::InitStatic(i, LocatedExpr::synthetic(value)),
        });
        names.push(c.name);
    }
    for block in &mut class.initializer_blocks {
        block.before_field += fields.len();
    }
    for statement in initializers.iter_mut() {
        if let Stmt::InitStatic(index, _) = &mut statement.kind {
            *index += fields.len();
        }
    }
    fields.append(&mut class.fields);
    fields.push(Field {
        offset: None,
        binary_signature: None,
        name: backing.clone(),
        flags: PRIVATE | STATIC | FINAL | 0x1000,
        ty: array.clone(),
        initializer: None,
        deprecated: false,
        constant: Default::default(),
        annotations: vec![],
    });
    class.fields = fields;
    let mut helper = "$values".to_string();
    while class.fields.iter().any(|f| f.name == helper)
        || class.methods.iter().any(|m| m.name == helper)
    {
        helper.push('$');
    }
    let mut factory = method(&helper, vec![], array.clone(), Stmt::EnumArray(names));
    factory.flags = PRIVATE | STATIC | 0x1000;
    class.methods.push(factory);
    let create = Expr::Call(None, helper, vec![], None, None);
    // javac gir de syntetiske metodene og `$VALUES`-tilordningen linjen til enumdeklarasjonen.
    let declaration = class.hierarchy_sites.as_ref().map(|s| s.declaration);
    init.push(Statement {
        offset: declaration,
        kind: Stmt::InitStatic(class.fields.len() - 1, LocatedExpr::synthetic(create)),
    });
    init.append(initializers);
    *initializers = init;
    class.methods.splice(
        0..0,
        [
            method("values", vec![], array, Stmt::EnumValues(backing)),
            method(
                "valueOf",
                vec![("name".into(), string)],
                own,
                Stmt::EnumValueOf,
            ),
        ],
    );
    for m in &mut class.methods {
        if let [
            stmt @ Statement {
                kind: Stmt::EnumArray(_) | Stmt::EnumValues(_) | Stmt::EnumValueOf,
                offset: None,
            },
        ] = m.body.as_mut_slice()
        {
            stmt.offset = declaration;
        }
    }
    Ok(())
}
