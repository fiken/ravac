use super::*;

impl Parser<'_> {
    pub(super) fn switch(&mut self, expression: bool) -> Result<Switch> {
        self.need("(")?;
        let selector = Box::new(self.expr(0)?);
        self.need(")")?;
        self.need("{")?;
        let mut groups = vec![];
        let mut arrow_style = None;
        while !self.take("}") {
            let mut labels = vec![];
            if self.take("default") {
                labels.push(CaseLabel::Default);
            } else {
                self.need("case")?;
                loop {
                    let label = if self.take("default") {
                        if !matches!(labels.as_slice(), [CaseLabel::Value(Expr::Null)]) {
                            return Err("default can only follow case null".into());
                        }
                        CaseLabel::Default
                    } else if identifier(self.peek())
                        && identifier(self.words[self.end_of_name()].1)
                    {
                        CaseLabel::Pattern(self.ty()?, self.name()?)
                    } else {
                        CaseLabel::Value(self.expr(1)?)
                    };
                    labels.push(label);
                    if !self.take(",") {
                        break;
                    }
                }
            }
            let arrow = self.take("->");
            if arrow_style
                .replace(arrow)
                .is_some_and(|prior| prior != arrow)
            {
                return Err("mixed switch label styles".into());
            }
            let mut body = vec![];
            let mut breaks = false;
            if arrow {
                if self.peek() == "{" {
                    body = self.block()?;
                } else if self.peek() == "throw" {
                    body.push(self.statement()?);
                } else {
                    let value = self.expr(0)?;
                    self.need(";")?;
                    body.push(if expression {
                        Stmt::Yield(value)
                    } else {
                        Self::statement_expression(value)
                    });
                }
            } else {
                self.need(":")?;
                while !matches!(self.peek(), "case" | "default" | "break" | "}") {
                    body.push(self.statement()?);
                }
                breaks = self.take("break");
                if breaks {
                    if expression {
                        return Err("break cannot exit a switch expression".into());
                    }
                    self.need(";")?;
                }
            }
            groups.push(SwitchGroup {
                labels,
                body,
                arrow,
                breaks,
            });
        }
        Ok(Switch { selector, groups })
    }
}
