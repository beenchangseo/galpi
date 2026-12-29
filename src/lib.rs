/// The stack of every thread that reads code or follows types: functions that call themselves take one frame for each call of a chain and each `else if`, and a thread has 2 MB otherwise.
/// Only what is used is taken from memory.
// shortcut: 14,000 nested calls of Rust and 20,000 of TypeScript are read with it, a Rust file nested 20,000 deep still ends the process; count the depth of the tree and leave such a file unread if one turns up.
pub const DEEP: usize = 64 << 20;

pub mod change;
mod components;
mod cycles;
mod diff;
pub mod extract;
mod go_sets;
pub mod hierarchy;
pub mod index;
pub mod install;
pub mod lang;
mod go_read;
mod go_types;
mod java;
mod java_types;
mod links;
mod list;
mod mentions;
mod node_packages;
mod others;
mod overview;
pub mod properties;
mod python_read;
mod python_refresh;
mod python_types;
pub mod query;
pub(crate) mod rust;
mod rust_macros;
mod rust_read;
mod rust_shared;
mod rust_types;
pub mod serve;
pub mod upgrade;
mod several;
mod ts_read;
mod ts_types;
mod typescript;
pub mod uses;
mod walk;
mod words;
