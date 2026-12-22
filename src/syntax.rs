use crate::diagnostics::{DeclarationError, LexicalError, RestrictedUse};
mod annotations;
mod declared_types;
use declared_types::{DimensionMode, prepend};
mod doc_comments;
mod enums;
mod identifiers;
mod lexer;
pub(crate) use lexer::*;
pub(crate) mod imports;
pub(crate) mod missing;
mod modifiers;
pub mod module;
mod numbers;
mod parser;
use parser::*;
mod patterns;
pub(crate) mod records;
mod resolve;
pub use resolve::*;
mod sealed;
mod source;
pub use source::*;
mod unnamed;
mod words;
pub use imports::ImportPrelude;
pub use sealed::Sealing;
pub use words::release_pending as release_token_pages;
#[cfg(unix)]
pub use words::{hand_over as release_mappings, releaser_joined, stop_releaser};
mod pretty;
pub(crate) use pretty::{quoted, simple_argument, simple_text, token_length};
mod strings;
mod switches;
mod tree;
pub use tree::*;
mod types;
pub use types::*;
pub(crate) mod unicode;
use crate::annotation::{
    Annotation, Definition, Element, ElementDefault, TypeTarget, TypeUse, Value,
};
use crate::hash::{HashMap, HashSet};
use crate::lint::Deferral;
use std::ops::Range;
use std::rc::Rc;

pub type Result<T> = std::result::Result<T, String>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_print_without_addresses() {
        let capture = |site, pass| {
            Type::Capture(std::rc::Rc::new(CapturedType {
                pass,
                owner: "java/util/List".into(),
                site,
                index: 0,
                wildcard: Type::Wildcard,
                upper: Type::Object("java/lang/Object".into()),
                link: Default::default(),
            }))
        };
        let first = format!(
            "{:?}",
            capture(
                CaptureSite::Node(0x1234_5678),
                CapturePass::Applicability(0x1111)
            )
        );
        let second = format!(
            "{:?}",
            capture(
                CaptureSite::Node(0x8765_4321),
                CapturePass::Applicability(0x2222)
            )
        );
        assert_eq!(first, second);
    }
}
