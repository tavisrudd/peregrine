// Embedded bat should color this Rust source.
pub struct LinkTarget {
    pub count: usize,
}

impl LinkTarget {
    pub fn source_marker(&self) -> usize {
        self.count + 1
    }
}

// Everything below this line exists to exercise source navigation, imenu paths,
// search, long-line rendering, and the embedded bat view. The first ten lines
// stay stable because links.org targets line 7 and `source_marker` by name.
// Follow a source-comment link: [[file:other.org::*Remote target][remote Org heading]].
// Or stay in source: [[file:source.rs::symbol:protocol/decode][protocol decoder]].

pub mod graph {
    use std::collections::{BTreeMap, BTreeSet, VecDeque};

    #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
    pub struct NodeId(pub u32);

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct Node<T> {
        pub id: NodeId,
        pub value: T,
        pub outgoing: Vec<NodeId>,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum WalkControl {
        Continue,
        SkipChildren,
        Stop,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub enum GraphError {
        Duplicate(NodeId),
        Missing(NodeId),
        SelfEdge(NodeId),
    }

    pub struct Graph<T> {
        nodes: BTreeMap<NodeId, Node<T>>,
        next_id: u32,
    }

    impl<T> Default for Graph<T> {
        fn default() -> Self {
            Self {
                nodes: BTreeMap::new(),
                next_id: 0,
            }
        }
    }

    impl<T> Graph<T> {
        pub fn insert(&mut self, value: T) -> NodeId {
            let id = NodeId(self.next_id);
            self.next_id += 1;
            self.nodes.insert(
                id,
                Node {
                    id,
                    value,
                    outgoing: Vec::new(),
                },
            );
            id
        }

        pub fn insert_at(&mut self, id: NodeId, value: T) -> Result<(), GraphError> {
            if self.nodes.contains_key(&id) {
                return Err(GraphError::Duplicate(id));
            }
            self.next_id = self.next_id.max(id.0.saturating_add(1));
            self.nodes.insert(
                id,
                Node {
                    id,
                    value,
                    outgoing: Vec::new(),
                },
            );
            Ok(())
        }

        pub fn connect(&mut self, from: NodeId, to: NodeId) -> Result<(), GraphError> {
            if from == to {
                return Err(GraphError::SelfEdge(from));
            }
            if !self.nodes.contains_key(&to) {
                return Err(GraphError::Missing(to));
            }
            let node = self.nodes.get_mut(&from).ok_or(GraphError::Missing(from))?;
            if !node.outgoing.contains(&to) {
                node.outgoing.push(to);
            }
            Ok(())
        }

        pub fn get(&self, id: NodeId) -> Option<&Node<T>> {
            self.nodes.get(&id)
        }

        pub fn iter(&self) -> impl Iterator<Item = &Node<T>> {
            self.nodes.values()
        }

        pub fn breadth_first(&self, root: NodeId) -> Vec<NodeId> {
            let mut queue = VecDeque::from([root]);
            let mut visited = BTreeSet::new();
            let mut order = Vec::new();
            while let Some(id) = queue.pop_front() {
                if !visited.insert(id) {
                    continue;
                }
                if let Some(node) = self.nodes.get(&id) {
                    order.push(id);
                    queue.extend(node.outgoing.iter().copied());
                }
            }
            order
        }

        pub fn walk<F>(&self, root: NodeId, mut visit: F)
        where
            F: FnMut(&Node<T>, usize) -> WalkControl,
        {
            let mut stack = vec![(root, 0)];
            let mut visited = BTreeSet::new();
            while let Some((id, depth)) = stack.pop() {
                if !visited.insert(id) {
                    continue;
                }
                let Some(node) = self.nodes.get(&id) else {
                    continue;
                };
                match visit(node, depth) {
                    WalkControl::Continue => {
                        stack.extend(node.outgoing.iter().rev().map(|id| (*id, depth + 1)));
                    }
                    WalkControl::SkipChildren => {}
                    WalkControl::Stop => break,
                }
            }
        }
    }

    pub mod algorithms {
        use super::{Graph, NodeId};
        use std::collections::{BTreeMap, BTreeSet};

        #[derive(Clone, Debug, Eq, PartialEq)]
        pub struct Route {
            pub nodes: Vec<NodeId>,
        }

        impl Route {
            pub fn hops(&self) -> usize {
                self.nodes.len().saturating_sub(1)
            }

            pub fn contains(&self, id: NodeId) -> bool {
                self.nodes.contains(&id)
            }
        }

        pub fn shortest_route<T>(graph: &Graph<T>, start: NodeId, goal: NodeId) -> Option<Route> {
            let mut parents = BTreeMap::new();
            let mut visited = BTreeSet::new();
            for id in graph.breadth_first(start) {
                visited.insert(id);
                if id == goal {
                    break;
                }
                for child in &graph.get(id)?.outgoing {
                    if !visited.contains(child) {
                        parents.entry(*child).or_insert(id);
                    }
                }
            }
            if !visited.contains(&goal) {
                return None;
            }
            let mut nodes = vec![goal];
            while *nodes.last()? != start {
                nodes.push(*parents.get(nodes.last()?)?);
            }
            nodes.reverse();
            Some(Route { nodes })
        }
    }
}

pub mod protocol {
    use std::fmt;

    pub const MAGIC: &[u8; 4] = b"OVFX";
    pub const VERSION: u8 = 2;
    const MAX_PAYLOAD: usize = 4096;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum Tag {
        Text = 1,
        Binary = 2,
        Heartbeat = 3,
    }

    impl TryFrom<u8> for Tag {
        type Error = DecodeError;

        fn try_from(value: u8) -> Result<Self, Self::Error> {
            match value {
                1 => Ok(Self::Text),
                2 => Ok(Self::Binary),
                3 => Ok(Self::Heartbeat),
                other => Err(DecodeError::UnknownTag(other)),
            }
        }
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct Frame<'a> {
        pub tag: Tag,
        pub sequence: u32,
        pub payload: &'a [u8],
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub enum DecodeError {
        Truncated { needed: usize, available: usize },
        BadMagic,
        UnsupportedVersion(u8),
        UnknownTag(u8),
        PayloadTooLarge(usize),
    }

    impl fmt::Display for DecodeError {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Truncated { needed, available } => {
                    write!(formatter, "need {needed} bytes, have {available}")
                }
                Self::BadMagic => write!(formatter, "invalid frame signature"),
                Self::UnsupportedVersion(version) => {
                    write!(formatter, "unsupported version {version}")
                }
                Self::UnknownTag(tag) => write!(formatter, "unknown tag {tag}"),
                Self::PayloadTooLarge(size) => write!(formatter, "payload exceeds limit: {size}"),
            }
        }
    }

    impl std::error::Error for DecodeError {}

    pub trait Encode {
        fn encode_into(&self, output: &mut Vec<u8>);

        fn encode(&self) -> Vec<u8> {
            let mut output = Vec::new();
            self.encode_into(&mut output);
            output
        }
    }

    impl Encode for Frame<'_> {
        fn encode_into(&self, output: &mut Vec<u8>) {
            output.extend_from_slice(MAGIC);
            output.push(VERSION);
            output.push(self.tag as u8);
            output.extend_from_slice(&self.sequence.to_le_bytes());
            output.extend_from_slice(&(self.payload.len() as u16).to_le_bytes());
            output.extend_from_slice(self.payload);
        }
    }

    pub fn decode(input: &[u8]) -> Result<(Frame<'_>, &[u8]), DecodeError> {
        const HEADER_LEN: usize = 12;
        if input.len() < HEADER_LEN {
            return Err(DecodeError::Truncated {
                needed: HEADER_LEN,
                available: input.len(),
            });
        }
        if &input[..4] != MAGIC {
            return Err(DecodeError::BadMagic);
        }
        if input[4] != VERSION {
            return Err(DecodeError::UnsupportedVersion(input[4]));
        }
        let tag = Tag::try_from(input[5])?;
        let sequence = u32::from_le_bytes(input[6..10].try_into().expect("checked header"));
        let length = u16::from_le_bytes(input[10..12].try_into().expect("checked header")) as usize;
        if length > MAX_PAYLOAD {
            return Err(DecodeError::PayloadTooLarge(length));
        }
        if input.len() < HEADER_LEN + length {
            return Err(DecodeError::Truncated {
                needed: HEADER_LEN + length,
                available: input.len(),
            });
        }
        let (payload, rest) = input[HEADER_LEN..].split_at(length);
        Ok((
            Frame {
                tag,
                sequence,
                payload,
            },
            rest,
        ))
    }
}

macro_rules! assert_route {
    ($route:expr, [$($node:expr),* $(,)?]) => {{
        let expected = vec![$($node),*];
        assert_eq!($route.nodes, expected);
        assert_eq!($route.hops(), expected.len().saturating_sub(1));
    }};
}

#[cfg(test)]
mod tests {
    use super::{graph, protocol, LinkTarget};
    use protocol::Encode;

    fn sample_graph() -> (graph::Graph<&'static str>, [graph::NodeId; 4]) {
        let mut graph = graph::Graph::default();
        let root = graph.insert("root");
        let left = graph.insert("left");
        let right = graph.insert("right");
        let leaf = graph.insert("leaf");
        graph.connect(root, left).unwrap();
        graph.connect(root, right).unwrap();
        graph.connect(left, leaf).unwrap();
        (graph, [root, left, right, leaf])
    }

    #[test]
    fn link_marker_remains_at_its_original_position() {
        assert_eq!(LinkTarget { count: 41 }.source_marker(), 42);
    }

    #[test]
    fn graph_navigation_has_multiple_levels() {
        let (graph, [root, left, right, leaf]) = sample_graph();
        assert_eq!(graph.breadth_first(root), vec![root, left, right, leaf]);
        let route = graph::algorithms::shortest_route(&graph, root, leaf).unwrap();
        assert_route!(route, [root, left, leaf]);
        let mut seen = Vec::new();
        graph.walk(root, |node, depth| {
            seen.push((node.id, depth));
            graph::WalkControl::Continue
        });
        assert_eq!(seen.len(), 4);
    }

    #[test]
    fn frame_round_trip_and_truncation() {
        let frame = protocol::Frame {
            tag: protocol::Tag::Text,
            sequence: 0x1020_3040,
            payload: b"a small payload",
        };
        let bytes = frame.encode();
        let (decoded, rest) = protocol::decode(&bytes).unwrap();
        assert_eq!(decoded, frame);
        assert!(rest.is_empty());
        assert!(matches!(
            protocol::decode(&bytes[..bytes.len() - 1]),
            Err(protocol::DecodeError::Truncated { .. })
        ));
    }
}
