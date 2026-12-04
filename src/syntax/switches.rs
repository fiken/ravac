use super::*;

impl Parser<'_> {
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
                    let label = if self.peek() == "default" {
                        self.require_feature("pattern.switch", self.pos, 21);
                        if !matches!(
                            labels.last(),
                            Some(CaseLabel::Value {
                                expr: Expr::Null,
                                ..
                            })
                        ) {
                            self.declaration_errors.push((
                                self.words[self.pos].0,
                                DeclarationError::DefaultLabelNotAllowed,
                            ));
                        }
                        self.pos += 1;
                        CaseLabel::Default(self.words[self.pos - 1].0)
                    } else if self.pattern_start() {
                        self.require_feature("pattern.switch", self.pos, 21);
                        let start = self.words[self.pos].0;
                        CaseLabel::Pattern(self.pattern()?, start)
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
            let block = arrow && self.peek() == "{";
            if arrow {
                if block {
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
                let scope = self.imports.local_types.len();
                let mut last_error = None;
                while !matches!(self.peek(), "case" | "default" | "}" | "")
                    && self.recovering_block_statement(&mut body, &mut last_error)?
                {
                }
                self.imports.local_types.truncate(scope);
            }
            groups.push(SwitchGroup {
                offset: group_offset,
                end: self.words[self.pos - 1].0,
                labels,
                guard,
                body,
                arrow,
                block,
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
