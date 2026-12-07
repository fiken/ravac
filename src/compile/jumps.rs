use super::*;

/// Error key and plain message for a jump without a valid target.
pub(super) type JumpError = (String, String);

impl Context<'_, '_> {
    /// Target of `break` or `continue` as found by javac's `Attr.findJumpTarget`.
    pub(super) fn jump_destination(
        &self,
        continuing: bool,
        label: Option<&str>,
    ) -> std::result::Result<BranchTarget, JumpError> {
        let depth = self.yields.len();
        let kind = if continuing { "continue" } else { "break" };
        let crossing = || {
            (
                format!("{kind}.outside.switch.expression"),
                format!("{kind} cannot exit a switch expression"),
            )
        };
        if let Some(name) = label {
            let Some(index) = self.labels.iter().rposition(|l| l.name == name) else {
                return Err((
                    format!("undef.label: {name}"),
                    format!("unknown label {name}"),
                ));
            };
            let target = &self.labels[index];
            let destination = if continuing {
                match target.loop_index {
                    Some(index) if index < self.loops.len() => BranchTarget::Continue(index),
                    // Loop header. Only a switch expression can jump from here.
                    Some(_) if target.exit.yields < depth => return Err(crossing()),
                    _ => {
                        return Err((
                            format!("not.loop.label: {name}"),
                            format!("{name} does not label a loop"),
                        ));
                    }
                }
            } else {
                BranchTarget::Label(index)
            };
            return if target.exit.yields < depth {
                Err(crossing())
            } else {
                Ok(destination)
            };
        }
        let innermost = if continuing {
            self.loops.len().checked_sub(1)
        } else {
            self.breaks.len().checked_sub(1)
        };
        let Some(index) = innermost else {
            return Err(if depth > 0 {
                crossing()
            } else if continuing {
                ("cont.outside.loop".into(), "continue outside loop".into())
            } else {
                (
                    "break.outside.switch.loop".into(),
                    "break outside loop or switch".into(),
                )
            });
        };
        if continuing {
            return if self.loops[index].yields < depth {
                Err(crossing())
            } else {
                Ok(BranchTarget::Continue(index))
            };
        }
        // javac allows a `break` out of a switch expression when it targets a switch statement.
        let target = &self.breaks[index];
        if target.yields < depth && !target.switch {
            return Err(crossing());
        }
        Ok(BranchTarget::Break(index))
    }
}
