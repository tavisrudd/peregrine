//! Comments with links and a tree-sitter outline.
//!
//! Click a link or hover it. Try `t` for the symbol tree, `M-t` to search
//! symbols, and `/` to search text.
//!
//! Web link: https://example.com/docs/source-links (a bare URL in a comment).
//! Ends before punctuation: (see https://example.com/paren).
//! Bracket link: [[https://example.com/bracket][bracket link label]]
//! Local link: [[file:comments.rs::symbol:shapes/Circle/area][circle area]]

/* A block comment link: https://example.org/block-comment
 * and a second line with [[https://example.org/star-line][a bracket link]].
 */

pub mod shapes {
    // Docs: https://example.com/docs/shapes
    pub trait Shape {
        fn area(&self) -> f64;
        fn name(&self) -> &'static str {
            "shape"
        }
    }

    pub struct Circle {
        pub radius: f64,
    }

    impl Circle {
        pub fn new(radius: f64) -> Self {
            Self { radius }
        }

        pub fn diameter(&self) -> f64 {
            self.radius * 2.0
        }
    }

    impl Shape for Circle {
        fn area(&self) -> f64 {
            std::f64::consts::PI * self.radius * self.radius
        }
    }

    pub struct Rect {
        pub w: f64,
        pub h: f64,
    }

    impl Shape for Rect {
        fn area(&self) -> f64 {
            self.w * self.h
        }

        fn name(&self) -> &'static str {
            "rect"
        }
    }
}

pub mod parse {
    use std::collections::BTreeMap;

    // Spec: https://example.com/spec/config.
    pub fn parse_pairs(text: &str) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for line in text.lines() {
            // key = value; see https://example.com/format
            if let Some((k, v)) = line.split_once('=') {
                out.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        out
    }

    pub fn total_area(shapes: &[Box<dyn super::shapes::Shape>]) -> f64 {
        shapes.iter().map(|s| s.area()).sum()
    }
}

fn main() {
    let c = shapes::Circle::new(2.0);
    println!("{}", c.diameter());
}
