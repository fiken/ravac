//! How a compilation round ends. A restart runs the round again with changed inputs.

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

#[must_use]
pub enum Outcome {
    Done(ExitCode),
    Restart(Reason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// With deferred bodies, a diagnostic, a mismatch or a step that needs all classes together.
    /// The next round parses bodies eagerly.
    Deferred,
    /// A build with JNI headers or module outputs encountered an error. Replay the round
    /// with a phase schedule to write earlier class files and headers.
    OrderedOutput,
    /// Qualified parents of anonymous classes were resolved for the next round.
    QualifiedParents,
    /// Methods with a jump beyond 16 bits were found, calls to compile with the types inferred
    /// for all calls nested in them, or classes to compile collecting their diagnostics for
    /// plain text. The next round compiles them that way.
    Regenerate,
    /// Class lookup found source files to compile with the others.
    Sources,
    /// The replay of a failed round needed a body that it had left out.
    /// The next round compiles every file.
    Settled,
    /// No further implicit sources were found in the partial body pass.
    /// Run all bodies before reporting diagnostics or publishing output.
    CompleteBodies,
}

/// Deferred bodies are unfilled. The panic hook reads this to hide `UnfilledBody`.
static DEFERRING: AtomicBool = AtomicBool::new(false);

/// Starts the deferred window. Until `settle`, output is held and any return or `UnfilledBody`
/// panic restarts the round with `Reason::Deferred`.
pub fn defer() {
    DEFERRING.store(true, Ordering::Relaxed);
    crate::console::hold();
}

/// All bodies are filled. Prints the held output.
pub fn settle() {
    DEFERRING.store(false, Ordering::Relaxed);
    crate::console::release(true);
}

pub fn deferring() -> bool {
    DEFERRING.load(Ordering::Relaxed)
}

/// Ends a round. A round that returned before `settle` restarts, and its held output is discarded.
pub fn finish(result: crate::syntax::Result<Outcome>) -> crate::syntax::Result<Outcome> {
    if DEFERRING.swap(false, Ordering::Relaxed) {
        crate::console::release(false);
        if let Ok(Outcome::Restart(
            Reason::Regenerate | Reason::OrderedOutput | Reason::QualifiedParents,
        )) = result
        {
            return result;
        }
        if matches!(result, Ok(Outcome::Done(code)) if code == ExitCode::FAILURE) {
            return Ok(Outcome::Restart(Reason::OrderedOutput));
        }
        return Ok(Outcome::Restart(Reason::Deferred));
    }
    debug_assert!(!matches!(result, Ok(Outcome::Restart(Reason::Deferred))));
    result
}
