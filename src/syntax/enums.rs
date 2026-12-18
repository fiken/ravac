use super::*;

pub(super) struct Constant {
    deprecated: bool,
    name: String,
    offset: usize,
    annotations: Vec<Annotation>,
    args: InvocationArgs,
    subclass: Option<String>,
}

#[derive(Default)]
pub(super) struct Body {
    pub(super) constants: Vec<Constant>,
    pub(super) bad_separator: bool,
    after_semicolon: bool,
    reported_order: bool,
}

impl Parser<'_> {
    pub(super) fn enum_item(
        &mut self,
        body: &mut Body,
        class: &mut Class,
        simple: &str,
        names: &mut HashSet<String>,
    ) -> Result<bool> {
        if self.take(";") {
            body.after_semicolon = true;
            return Ok(true);
        }
        let token = self.peek();
        let next = self.words[self.pos + 1].1;
        let constant =
            if identifier(token) && token != simple && matches!(next, "(" | "{" | "," | ";") {
                true
            } else if token == "record" && identifier(next) {
                false
            } else {
                !body.after_semicolon && (identifier(token) || matches!(token, "@" | "<" | "_"))
            };
        let bad_separator = std::mem::take(&mut body.bad_separator);
        if constant == body.after_semicolon && !body.reported_order && (constant || !bad_separator)
        {
            self.report_syntax_error(
                self.words[self.pos].0,
                if constant {
                    DeclarationError::EnumConstantNotExpected
                } else {
                    DeclarationError::EnumConstantExpected
                },
            );
            body.reported_order = true;
        }
        if !constant {
            // javac's `modifiersOpt` takes an error token with the member.
            if bad_separator && token != ILLEGAL_TOKEN {
                let start = self.pos;
                self.skip_to_statement();
                if start != self.pos {
                    self.report_syntax_error(
                        self.words[start].0,
                        DeclarationError::IllegalStartOfType,
                    );
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        let start = self.words[self.pos].0;
        let annotations = self.annotations()?;
        let offset = self.words[self.pos].0;
        let name = self.name()?;
        // After an unannotated constant name, javac looks ahead one token, skipping comments.
        let looked_ahead = start == offset && name != simple;
        let until = if looked_ahead {
            offset
        } else {
            self.words[self.pos].0
        };
        let docs = self.save_doc_comments(Some(start), until);
        if looked_ahead {
            self.discard_doc_comments();
        }
        if !names.insert(name.clone()) && self.syntax_error_end.is_none() {
            self.duplicate_field(offset, &name, class);
        }
        let owner = class.name.as_str();
        let mut before_deferred = None;
        let args = if self.peek() == "(" {
            let site = if self.words[self.pos + 1].1 == ")" {
                offset
            } else {
                self.words[self.pos].0
            };
            let outer = std::mem::replace(&mut self.static_boundary, self.generic_owners.len());
            let initializer = self.initializer_lambda.replace(InitializerContext {
                is_static: true,
                written_static: false,
                outer_lambdas: self.lambda_names.len(),
                field: Some(offset),
            });
            let args = self.arguments_with_site(site, None);
            self.initializer_lambda = initializer;
            self.static_boundary = outer;
            let (args, _, eager) = args?;
            before_deferred = Some(eager);
            args
        } else {
            InvocationArgs {
                diamond: None,
                type_arguments: None,
                constructor_types: None,
                explicit_selector: None,
                offset,
                end: offset,
                last: offset,
                positions: [].into(),
                values: vec![],
            }
        };
        let subclass = if self.peek() == "{" {
            Some(self.anonymous_class(
                Some(Type::Object(owner.into())),
                false,
                true,
                before_deferred,
                offset,
                None,
                vec![],
            )?)
        } else {
            None
        };
        self.attach_doc_comments(docs, offset);
        self.warnings
            .scope(&annotations, start..self.words[self.pos].0);
        body.constants.push(Constant {
            offset,
            deprecated: self.deprecated(start, &annotations, offset, offset),
            name,
            annotations,
            args,
            subclass,
        });
        if self
            .error_end
            .is_some_and(|end| self.words[self.pos].0 <= end)
        {
            self.skip_to(RecoveryTarget::Member);
            return Ok(true);
        }
        if !self.take(",") && !matches!(self.peek(), ";" | "}" | "") {
            self.expected(&[",", "}", ";"]);
            self.recover_syntax_error();
            body.bad_separator = true;
        }
        Ok(true)
    }
}

fn method(name: &str, params: Vec<(String, Type)>, ret: Type, body: Stmt) -> Method {
    Method {
        deprecated: false,
        binary_metadata: None,
        source_span: None,
        parameter_annotations: Default::default(),
        name: name.into(),
        flags: PUBLIC | STATIC,
        final_params: Default::default(),
        params,
        ret,
        body: vec![body.into()].into(),
        annotations: Default::default(),
        binary_signature: None,
        override_site: None,
        exceptions: Default::default(),
    }
}

pub(super) fn lower(
    class: &mut Class,
    constants: Vec<Constant>,
    initializers: &mut Vec<Statement>,
) -> Result<()> {
    let own = Type::Object(class.name.clone().into());
    let array = own.clone().array_of(1);
    let string = Type::Object("java/lang/String".into());
    let subclasses: Vec<_> = constants
        .iter()
        .filter_map(|c| c.subclass.clone())
        .collect();
    // Like javac, an enum with abstract methods is abstract only if a constant has a body.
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
            explicit_selector: None,
            offset: c.args.offset,
            end: c.args.end,
            last: c.args.last,
            positions: [c.offset; 2]
                .into_iter()
                .chain(c.args.positions.iter().copied())
                .collect(),
            values: args,
        };
        fields.push(Field {
            offset: Some(c.offset),
            binary_signature: None,
            name: c.name.clone(),
            flags: PUBLIC | STATIC | FINAL | ENUM,
            ty: own.clone(),
            initializer: None,
            deprecated: c.deprecated,
            constant: Default::default(),
            annotations: c.annotations.into(),
        });
        let value = match c.subclass {
            Some(subclass) => Expr::Anonymous(subclass, args.into()),
            None => Expr::EnumNew(args.into()),
        };
        init.push(Statement {
            offset: Some(c.offset),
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
        annotations: Default::default(),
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
    // javac assigns synthetic methods and the `$VALUES` assignment the enum declaration's line.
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
    for m in class.methods.iter_mut().filter(|m| !m.body.is_deferred()) {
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
