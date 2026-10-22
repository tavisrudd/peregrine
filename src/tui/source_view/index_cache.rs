//! Sparse source-line and syntax-chunk caches with multiplicative integer hashing.
//! Keys are internal indices, never input-controlled strings.
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

pub(super) type IndexMap<T> = HashMap<usize, T, BuildHasherDefault<IndexHasher>>;

#[derive(Default)]
pub(super) struct IndexHasher(u64);

impl Hasher for IndexHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write_usize(&mut self, index: usize) {
        self.0 = (index as u64).wrapping_mul(0x9E3779B97F4A7C15);
    }

    fn write(&mut self, _: &[u8]) {
        unreachable!("source index caches accept only usize keys")
    }
}
