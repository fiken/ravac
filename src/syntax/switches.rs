use super::*;

impl Parser<'_> {
    fn case_pattern_start(&self) -> bool {
        if !identifier(self.peek()) {
            return false;
        }
        let end = self.end_of_name();
        let next = self.words[end].1;
        identifier(next)
            || matches!(next, "_" | "(")
            || self.after_type_arguments(end).is_some_and(|token| {
                identifier(token) || matches!(token, "_" | "(" | "." | "[" | "@")
            })
    }

    pub(super) fn switch(&mut self, expression: bool) -> Result<Switch> {
        let offset = self.words[self.pos - 1].0;
        if expression {
            self.require_feature("switch.expressions", self.pos - 1, 14);
        }
        self.need("(")?;
        let selector = Box::new(self.expr(0)?);
        self.need(")")?;
        self.need("{")?;
        let mut groups = vec![];
        let mut arrow_style = None;
        while !self.take("}") {
            let group_offset = self.words[self.pos].0;
            let mut labels = vec![];
            if self.take("default") {
                labels.push(CaseLabel::Default(group_offset));
            } else {
                self.need("case")?;
                loop {
                    if self.peek() == "null" {
                        self.require_feature("case.null", self.pos, 21);
                    }
                    let label = if self.take("default") {
                        if !matches!(
                            labels.as_slice(),
                            [CaseLabel::Value {
                                expr: Expr::Null,
                                ..
                            }]
                        ) {
                            return Err("default can only follow case null".into());
                        }
                        CaseLabel::Default(self.words[self.pos - 1].0)
                    } else if self.case_pattern_start() {
                        self.require_feature("pattern.switch", self.pos, 21);
                        let type_start = self.pos;
                        let ty = self.locate_type_arguments(
                            Some(TypeUseSite::At(self.words[type_start].0)),
                            Self::ty,
                        )?;
                        let pattern = if self.take("(") {
                            self.require_feature("deconstruction.patterns", self.pos - 1, 21);
                            ComponentPattern::Record(ty, self.component_patterns()?)
                        } else {
                            self.raw_type_use(type_start, &ty);
                            ComponentPattern::Bind(LocalDecl {
                                name_in_initializer: false,
                                name_offset: self.words[self.pos].0,
                                name: if self.take_unnamed() {
                                    "_".into()
                                } else {
                                    self.name()?
                                },
                                ty: Some(ty),
                                readonly: false,
                                annotations: vec![],
                            })
                        };
                        CaseLabel::Pattern(pattern, self.words[type_start].0)
                    } else {
                        let start = self.words[self.pos].0;
                        let mut offset = start;
                        let expr = self.expression(0, &mut offset, ExpressionMode::SwitchLabel)?;
                        CaseLabel::Value {
                            expr,
                            start,
                            offset,
                        }
                    };
                    labels.push(label);
                    if self.peek() == "," {
                        let pos = if expression { self.pos } else { self.pos + 1 };
                        self.require_feature("multiple.case.labels", pos, 14);
                    }
                    if !self.take(",") {
                        break;
                    }
                }
            }
            let patterns = labels.iter().any(|l| matches!(l, CaseLabel::Pattern(..)));
            if patterns
                && labels.len() > 1
                && !labels.iter().all(
                    |label| matches!(label, CaseLabel::Pattern(p, _) if !p.any_binding(&|_| true)),
                )
            {
                return Err("a case with several patterns requires unnamed patterns".into());
            }
            let guard = if patterns && self.take("when") {
                Some(self.operand(0, ExpressionMode::SwitchLabel)?)
            } else {
                None
            };
            let arrow = self.take("->");
            if arrow {
                self.require_feature("switch.rules", self.pos - 1, 14);
            }
            if arrow_style
                .replace(arrow)
                .is_some_and(|prior| prior != arrow)
            {
                return Err("mixed switch label styles".into());
            }
            let mut body = vec![];
            if arrow {
                if self.peek() == "{" {
                    body = self.block()?;
                } else if self.peek() == "throw" {
                    body.push(self.statement()?);
                } else {
                    let offset = self.words[self.pos].0;
                    let stmt = if expression {
                        Stmt::Yield(self.expr(0)?)
                    } else {
                        self.parse_statement_expression()?
                    };
                    self.end_statement();
                    body.push(stmt.at(offset));
                }
            } else {
                self.need(":")?;
                while !matches!(self.peek(), "case" | "default" | "}") {
                    body.push(self.statement()?);
                }
            }
            groups.push(SwitchGroup {
                offset: group_offset,
                end: self.words[self.pos - 1].0,
                labels,
                guard,
                body,
                arrow,
            });
        }
        Ok(Switch {
            selector,
            groups,
            offset,
            end: self.words[self.pos - 1].0,
        })
    }
}
