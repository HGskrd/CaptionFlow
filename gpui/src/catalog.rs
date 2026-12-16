//! Runtime pins are generated from the same file packaged with Python.
pub struct ModelSpec {
    pub repo: &'static str,
    pub revision: &'static str,
    pub file: &'static str,
    pub sha256: &'static str,
}
include!(concat!(env!("OUT_DIR"), "/catalog.rs"));
