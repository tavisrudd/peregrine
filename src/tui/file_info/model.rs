//! Complete records retained independently of terminal dimensions and colors.

pub(super) struct GitEntry {
    pub(super) sha: String,
    pub(super) date: String,
    pub(super) subject: String,
}

pub(super) struct FileFacts {
    pub(super) path: String,
    pub(super) permissions: String,
    pub(super) modified: String,
    pub(super) id: Option<String>,
    pub(super) git: Vec<GitEntry>,
}
