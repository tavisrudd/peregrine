//! The TUI root's unit tests, one child module per suite.

mod bench_harness;
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
mod body_mouse;
mod chrome;
mod companion;
mod document_scan;
mod drawers;
mod echo;
mod editor;
pub(super) mod element_cycle;
mod external;
mod fold_depth;
mod frame_focus;
mod generated;
mod header;
mod heading_search;
mod highlight;
mod initial_targets;
mod input;
mod jump_landing;
mod layout;
mod link_activation;
mod link_hits;
mod link_pulse;
mod link_resolution;
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
mod loop_harness;
mod mark_picker;
mod marks;
mod meta_minus_quits;
#[cfg(not(all(target_os = "wasi", target_vendor = "wasmer")))]
mod minibuffer_growth;
mod modeline;
mod named_commands;
mod native_panel;
mod navigation_fit;
mod outline_motion;
mod overlay;
mod pacing;
mod point_origins;
mod pointer;
mod position_notice;
mod provider;
mod search;
mod stage_adoption;
mod staged_search;
mod startup;
mod styling;
pub(super) mod support;
mod title;
mod tree_search;

mod command_routing;
