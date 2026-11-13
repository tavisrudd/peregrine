//! Commands over source bytes and generic preorder node facts.
wit_bindgen::generate!({ world: "command-mode", path: "../../wit" });
use exports::peregrine::ext::command::{Guest, Invocation, Packed};
mod logic;
struct Commands;
impl Guest for Commands {
    fn run(name: String, snapshot: Invocation) -> Result<Packed, Vec<u8>> {
        logic::run(&name, &snapshot)
    }
}
export!(Commands);
