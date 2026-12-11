//! Compilable cdylib boundary only; host exports are added with the audited ABI adapter.

#![deny(unsafe_op_in_unsafe_fn)]

pub use xcmcp_core as core;
