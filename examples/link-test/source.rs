// Embedded bat should color this Rust source.
pub struct LinkTarget {
    pub count: usize,
}

impl LinkTarget {
    pub fn source_marker(&self) -> usize {
        self.count + 1
    }
}
