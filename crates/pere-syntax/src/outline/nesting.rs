//! Where a source's items nest, from a lexical scan its mode supplies. The
//! bounded outline ([`super::bounded`]) parses only the items around a
//! target's name; these facts say where an item may begin and which braces
//! hold it, without a parse of the whole source.

/// A mode's lexical scan of its source into [`Nesting`].
pub type NestingScan = fn(&[u8]) -> Option<Nesting>;

/// The braces of a source and the line starts where an item may begin.
pub struct Nesting {
    /// Each `{ … }`: its open and close bytes and the enclosing block, in
    /// order of opening.
    pub blocks: Vec<Block>,
    /// For the top level (index 0) and each block (its index + 1), the line
    /// starts directly inside it where an item may begin, in order.
    pub starts: Vec<Vec<usize>>,
}

#[derive(Clone, Copy)]
pub struct Block {
    pub open: usize,
    pub close: usize,
    pub parent: Option<usize>,
}

impl Nesting {
    /// The blocks holding byte `at`, outermost first.
    pub fn enclosing(&self, at: usize) -> Vec<usize> {
        let mut next = self
            .blocks
            .partition_point(|block| block.open < at)
            .checked_sub(1);
        // The last block opened before `at` may have closed before it; its
        // ancestors are the candidates then.
        while let Some(index) = next {
            if self.blocks[index].close > at {
                break;
            }
            next = self.blocks[index].parent;
        }
        let mut chain: Vec<usize> =
            std::iter::successors(next, |index| self.blocks[*index].parent).collect();
        chain.reverse();
        chain
    }

    /// The bytes inside `block` (None: the top level) that an item there may
    /// span: from after its open brace to its close brace.
    pub fn body(&self, block: Option<usize>, len: usize) -> std::ops::Range<usize> {
        block.map_or(0..len, |index| {
            self.blocks[index].open + 1..self.blocks[index].close
        })
    }

    /// The item starts directly inside `block` (None: the top level).
    pub fn starts_in(&self, block: Option<usize>) -> &[usize] {
        &self.starts[block.map_or_default(|index| index + 1)]
    }

    /// The run of whole items inside `block` that holds byte `at`: from the
    /// last item start at or before it to the next, or to the block's ends.
    pub fn items_around(
        &self,
        block: Option<usize>,
        at: usize,
        len: usize,
    ) -> std::ops::Range<usize> {
        let body = self.body(block, len);
        let starts = self.starts_in(block);
        let next = starts.partition_point(|start| *start <= at);
        let start = next
            .checked_sub(1)
            .map_or(body.start, |index| starts[index].max(body.start));
        let end = starts
            .get(next)
            .map_or(body.end, |end| (*end).min(body.end));
        start..end
    }
}
