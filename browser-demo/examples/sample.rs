//! A small source file for the browser demo.

/// Return a greeting for a visitor.
fn greet(name: &str) -> String {
    format!("Hello, {name}")
}

fn main() {
    let message = greet("nebula");
    println!("{message}");
}
