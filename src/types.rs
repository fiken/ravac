//! Type relations, as javac's `Types`: subtyping, sameness, supertypes, capture, glb, lub and casts.
mod boxing;
mod capture;
mod cast;
mod closure;
mod equality;
mod glb;
mod lub;
mod members;
mod relations;
mod project;
mod subtype;
mod supers;

pub(crate) use boxing::*;
pub(crate) use capture::*;
pub(crate) use cast::*;
pub(crate) use closure::*;
pub(crate) use equality::*;
pub(crate) use glb::*;
pub(crate) use lub::*;
pub(crate) use members::*;
pub(crate) use relations::*;
pub(crate) use project::*;
pub(crate) use subtype::*;
pub(crate) use supers::*;

use crate::classpath::Classes;
use crate::hash::{HashMap, HashSet};
use crate::signature::{Bindings, formals, ty};
use crate::syntax::*;
