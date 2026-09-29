# File picker long-list experiment, 2026-09-28

The restore point is commit `2d8a254`. The adjacent patch records every
tracked-file change from that commit through the working tree immediately
before the rollback, including the final uncommitted Esc/C-g change. It also
records the dependency, documentation, and local guidance changes.

The experiment moved file discovery and filtering to background jobs, added
incremental result batches and an index for large lists, and changed prompt
and count rendering. It also changed the file walker to honor nested ignore
rules. The goal was a responsive `x f` picker on large projects.

The resulting picker was less reliable than the original. Typing, Space, and
Backspace could leave results blank or overfiltered; updates caused visual
flicker and cursor movement; and Esc/C-g stopped dismissing the picker in
some paths. The result count also changed distractingly during scans. These
regressions made the performance work unsuitable to keep deployed.

The patch is an archive for revisiting the approach, not a recommended fix.
It can be checked or applied from the `2d8a254` tree with
`git apply --check notes/file-picker-regression-2026-09-28.patch` and
`git apply notes/file-picker-regression-2026-09-28.patch`.

Before trying this again, retain the shared picker key handling and prompt
layout. Test input, cancellation, result correctness, and stable cursor
position on a large synthetic file list before measuring speed.
