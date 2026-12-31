pub mod builtin_core;
pub mod builtin_hard;
pub mod remote_a;
pub mod remote_b;
pub mod remote_c;
pub mod remote_d;
use crate::plugin::Registry;
pub fn registry() -> Registry {
    let mut plugins = vec![];
    plugins.extend(builtin_core::plugins());
    plugins.extend(builtin_hard::plugins());
    plugins.extend(remote_a::plugins());
    plugins.extend(remote_b::plugins());
    plugins.extend(remote_c::plugins());
    plugins.extend(remote_d::plugins());
    Registry { plugins }
}
