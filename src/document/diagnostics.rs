#[cfg(test)]
use std::sync::atomic::AtomicU64;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Immutable messages with one disposition shared by a canonical preparation.
#[derive(Clone, Default)]
pub(crate) struct Diagnostics(Option<Arc<DiagnosticMessages>>);
struct DiagnosticMessages {
    messages: Vec<String>,
    reported: AtomicBool,
    #[cfg(test)]
    report_attempts: AtomicU64,
}
impl From<Vec<String>> for Diagnostics {
    fn from(messages: Vec<String>) -> Self {
        if messages.is_empty() {
            return Self::default();
        }
        Self(Some(Arc::new(DiagnosticMessages {
            messages: messages
                .into_iter()
                .map(pere_text::sanitize_label_owned)
                .collect(),
            reported: AtomicBool::new(false),
            #[cfg(test)]
            report_attempts: AtomicU64::new(0),
        })))
    }
}
impl std::ops::Deref for Diagnostics {
    type Target = [String];
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().map_or(&[], |messages| &messages.messages)
    }
}
impl Diagnostics {
    /// These messages and `message` after them.
    pub(crate) fn with(self, message: String) -> Self {
        let mut messages = self.to_vec();
        messages.push(message);
        Self::from(messages)
    }

    pub(crate) fn claim(&self) -> Option<&[String]> {
        let messages = self.0.as_ref()?;
        if messages.reported.load(Ordering::Acquire) {
            return None;
        }
        #[cfg(test)]
        messages.report_attempts.fetch_add(1, Ordering::Relaxed);
        (!messages.reported.swap(true, Ordering::AcqRel)).then_some(&messages.messages)
    }
}

#[cfg(test)]
mod tests;
