//! Construction, inspection and worker settlement helpers shared by several suites.

use crate::tui::App;
use std::path::Path;

pub(super) struct ModelineFixture<'a> {
    pub(super) path: &'a str,
}

impl crate::tui::ModelineData for ModelineFixture<'_> {
    fn modeline_path(&self) -> &str {
        self.path
    }

    fn modeline_mode(&self) -> &'static crate::mode::MajorMode {
        crate::mode::mode_for(Path::new(self.path))
    }
}

pub(super) fn app() -> App {
    App::new(
        "* First\nA banana.\n** Child\nA berry.\n* Second\nA banana again.\n",
        Path::new("x.org"),
        80,
        24,
    )
}
