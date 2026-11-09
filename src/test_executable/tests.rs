use super::test_executable::copy_executable;
use super::{publish_executable, FixtureDir, InheritedWriter};
use std::process::Command;

fn status_of(path: &std::path::Path) -> std::io::Result<Option<i32>> {
    Command::new(path).status().map(|status| status.code())
}

#[cfg(target_os = "linux")]
#[test]
fn republication_replaces_an_inode_with_an_inherited_writer() {
    let fixture = FixtureDir::new(&[]);
    fixture.executable("client", b"#!/bin/sh\nexit 17\n");
    let path = fixture.path().join("client");
    assert_eq!(status_of(&path).unwrap(), Some(17));
    let holder = InheritedWriter::hold(&path);
    // Closing the test's writer is insufficient while its inherited open file
    // description remains alive in the sibling child.
    assert_eq!(
        status_of(&path).unwrap_err().raw_os_error(),
        Some(libc::ETXTBSY)
    );
    // An in-place rewrite (fs::write) would keep the busy inode.
    publish_executable(&path, b"#!/bin/sh\nexit 23\n");
    assert_eq!(status_of(&path).unwrap(), Some(23));
    holder.release();
}

#[test]
fn copies_publish_executable_and_leave_no_staging_file() {
    let fixture = FixtureDir::new(&[("source", b"#!/bin/sh\nexit 29\n")]);
    let path = fixture.path().join("copy");
    copy_executable(&path, &fixture.path().join("source"));
    assert_eq!(status_of(&path).unwrap(), Some(29));
    let mut names: Vec<_> = std::fs::read_dir(fixture.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["copy", "source"]);
}
