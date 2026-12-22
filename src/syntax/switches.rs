use super::*;

impl Parser<'_> {
    pub(super) fn switch(&mut self, expression: bool) -> Result<Switch> {
        let offset = self.words[self.pos - 1].0;
        if expression {
            self.allow_yield_statement = true;
            self.require_feature("switch.expressions", self.pos - 1, 14);
        }
        let selector_offset = self.words[self.pos].0;
        self.need("(")?;
        let mut at = 0;
        let selector = Box::new(self.expr_at(0, &mut at)?);
        self.cover_control(&selector, selector_offset, selector_offset);
        if let Some(sites) = &mut self.checks.coverage_sites
            && let Some(&range) = sites.expressions.get(&at)
        {
            sites.expressions.insert(selector_offset, range);
        }
        self.need(")")?;
        self.need("{")?;
        Ok(Switch {
            selector_offset,
            selector,
            groups: self.switch_groups(expression)?,
            offset,
            end: self.words[self.pos - 1].0,
        })
    }

    /// The groups and the closing `}`.
    pub(super) fn switch_groups(&mut self, expression: bool) -> Result<Vec<SwitchGroup>> {
        let mut groups = vec![];
        while !self.take("}") {
            if !matches!(self.peek(), "case" | "default" | "") {
                // javac skips each other token with an error.
                let offset = self.words[self.pos].0;
                self.pos += 1;
                self.set_error_end(offset);
                let tokens = ["case", "default", "}"].map(String::from).to_vec();
                self.report_syntax_error(offset, DeclarationError::Expected(tokens));
                continue;
            }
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
            let guard_offset = self.words[self.pos].0;
            let guard = if self.take("when") {
                let start = self.words[self.pos].0;
                let mut offset = start;
                let expr = self.expression(0, &mut offset, ExpressionMode::SwitchLabel)?;
                // Attr rejects another literal inside the parentheses, but `false` at them.
                if expr.invalid_guard().is_none() && self.last_group == Some((start, self.pos)) {
                    offset = start;
                }
                let guard = (expr, offset);
                if !matches!(labels.last(), Some(CaseLabel::Pattern(..))) {
                    self.report_syntax_error(guard_offset, DeclarationError::GuardNotAllowed);
                }
                Some(guard)
            } else {
                None
            };
            let arrow = self.take("->");
            if arrow {
                self.require_feature("switch.rules", self.pos - 1, 14);
            }
            let mut body = vec![];
            let block = arrow && self.peek() == "{";
            if arrow {
                if block {
                    body = self.block()?;
                } else if self.peek() == "throw" {
                    body.push(self.statement()?);
                } else if expression {
                    let offset = self.words[self.pos].0;
                    let value = self.located_expr()?;
                    let stmt = Stmt::Yield {
                        value,
                        parenthesized: (self.last_group == Some((offset, self.pos)))
                            .then_some(offset),
                    };
                    self.end_statement();
                    self.cover_statement(offset, &stmt, 1);
                    body.push(stmt.at(offset));
                } else {
                    // javac's `parseStatementAsBlock` permits only expression statements here.
                    body = self.arm()?;
                    if let Some(stmt) = body.first()
                        && !matches!(
                            stmt.kind,
                            Stmt::Eval(_)
                                | Stmt::Assign(..)
                                | Stmt::This(_)
                                | Stmt::Super(..)
                                | Stmt::Local(..)
                                | Stmt::Locals(_)
                        )
                    {
                        self.declaration_errors.push((
                            stmt.offset.unwrap_or(group_offset),
                            DeclarationError::SwitchCaseUnexpectedStatement,
                        ));
                    }
                }
            } else {
                // Like javac's `accept`, report the error and continue parsing statements in the
                // group.
                let mut erroneous = None;
                if !self.take(":") {
                    let end = self.previous_end();
                    if !matches!(self.peek(), "case" | "default" | "}" | "") {
                        erroneous = Some(end);
                    }
                    self.report_syntax_error(end, DeclarationError::CaseLabelEnd);
                }
                self.with_local_type_scope(|parser| {
                    let mut last_error = None;
                    while !matches!(parser.peek(), "case" | "default" | "}" | "")
                        && parser.recovering_block_statement(&mut body, &mut last_error)?
                    {
                    }
                    Ok(())
                })?;
                // javac retains discarded tokens as an erroneous statement in the group.
                if let Some(offset) = erroneous.filter(|_| body.is_empty()) {
                    body.push(Stmt::Eval(Expr::erroneous(offset)).at(offset));
                }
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
        Ok(groups)
    }
}
