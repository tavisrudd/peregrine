//! Initial navigation intents shared by CLI routing and window adapters.
//! These values do not prove source positions or grant installation authority.

pub(crate) enum InitialTarget {
    Jump(JumpTarget),
    Search(String),
}

pub(crate) enum JumpTarget {
    Line(usize),
    Id(String),
    Heading(String),
    Anchor(String),
}
