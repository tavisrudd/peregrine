//! Tests of the runtime services (`pere-runtime`) that need the application:
//! its openers, entry views and document stages as workloads, and the guard
//! that every thread the workspace starts is named. The runtime's own tests
//! live with its modules in that crate.

mod event_trace;
mod pool;
mod thread_names;
mod worker;
