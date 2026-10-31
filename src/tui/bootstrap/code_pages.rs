//! Best-effort Linux executable prefaulting, entirely on a startup worker.

use crate::{event_trace, worker::WorkerPermit};
use std::{io, ops::Range};

// Bound each uninterruptible kernel request; cancellation is checked between them.
const CHUNK: usize = 1024 * 1024;

pub(super) fn populate(permit: &WorkerPermit) -> Result<(), String> {
    permit.check()?;
    let ranges = executable_ranges().map_err(|error| error.to_string())?;
    let bytes: usize = ranges.iter().map(|range| range.end - range.start).sum();
    event_trace::attribute(
        "pere.code_pages.bytes",
        event_trace::AttributeValue::U64(bytes as u64),
    );
    let fallback = populate_ranges(permit, &ranges, |start, length, advice| {
        // SAFETY: the loader supplied this page-aligned readable text
        // range of the main image. It stays mapped for the process's
        // lifetime. Both advice values preserve contents/protections;
        // neither locks pages. No Rust reference into it is formed.
        if unsafe { libc::madvise(start as *mut libc::c_void, length, advice) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    })?;
    event_trace::attribute(
        "pere.code_pages.willneed",
        event_trace::AttributeValue::Bool(fallback),
    );
    Ok(())
}

fn populate_ranges(
    permit: &WorkerPermit,
    ranges: &[Range<usize>],
    mut call: impl FnMut(usize, usize, libc::c_int) -> io::Result<()>,
) -> Result<bool, String> {
    let mut fallback = false;
    for range in ranges {
        let mut start = range.start;
        while start < range.end {
            permit.check()?;
            let length = (range.end - start).min(CHUNK);
            fallback |= advise(|advice| call(start, length, advice))
                .map_err(|error| format!("Executable code pages: {error}"))?;
            start += length;
        }
    }
    Ok(fallback)
}

/// Old kernels reject POPULATE_READ with EINVAL. WILLNEED is a weaker,
/// asynchronous readahead hint: it does not promise resident page-table entries.
fn advise(mut call: impl FnMut(libc::c_int) -> io::Result<()>) -> io::Result<bool> {
    match call(libc::MADV_POPULATE_READ) {
        Ok(()) => Ok(false),
        Err(error) if error.raw_os_error() == Some(libc::EINVAL) => {
            call(libc::MADV_WILLNEED)?;
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

fn text_range(
    base: usize,
    address: usize,
    length: usize,
    flags: u32,
    page: usize,
) -> Option<Range<usize>> {
    if flags & (libc::PF_R | libc::PF_X) != libc::PF_R | libc::PF_X
        || length == 0
        || !page.is_power_of_two()
    {
        return None;
    }
    let start = base.checked_add(address)?;
    let end = start.checked_add(length)?.checked_add(page - 1)? & !(page - 1);
    Some((start & !(page - 1))..end)
}

struct MappingWalk {
    page: usize,
    ranges: Vec<Range<usize>>,
    found: bool,
    invalid: bool,
}

unsafe extern "C" fn collect(
    info: *mut libc::dl_phdr_info,
    _size: usize,
    data: *mut libc::c_void,
) -> libc::c_int {
    // SAFETY: dl_iterate_phdr calls synchronously with its valid loader record
    // and the exclusive MappingWalk pointer passed below. Its name and program
    // headers remain valid throughout this callback. The main image has an
    // empty name; shared libraries (which may unload) are never retained.
    let (info, walk) = unsafe { (&*info, &mut *data.cast::<MappingWalk>()) };
    if info.dlpi_name.is_null() || unsafe { *info.dlpi_name } != 0 {
        return 0;
    }
    walk.found = true;
    if info.dlpi_phdr.is_null() {
        walk.invalid = true;
        return 1;
    }
    // SAFETY: the loader provides exactly dlpi_phnum valid program headers.
    let headers = unsafe { std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize) };
    for header in headers {
        if header.p_type != libc::PT_LOAD || header.p_flags & libc::PF_X == 0 {
            continue;
        }
        let range = usize::try_from(header.p_vaddr).ok().and_then(|address| {
            usize::try_from(header.p_memsz).ok().and_then(|length| {
                text_range(
                    info.dlpi_addr as usize,
                    address,
                    length,
                    header.p_flags,
                    walk.page,
                )
            })
        });
        match range {
            Some(range) => walk.ranges.push(range),
            None => walk.invalid = true,
        }
    }
    1
}

fn executable_ranges() -> io::Result<Vec<Range<usize>>> {
    // SAFETY: sysconf takes no pointer and has no memory-safety preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page = usize::try_from(page)
        .ok()
        .filter(|page| page.is_power_of_two())
        .ok_or_else(|| io::Error::other("invalid page size"))?;
    let mut walk = MappingWalk {
        page,
        ranges: Vec::new(),
        found: false,
        invalid: false,
    };
    // SAFETY: collect only borrows walk during this synchronous call, copies
    // ranges from the loader and returns. Population happens after the loader
    // lock has been released, never inside its callback.
    unsafe { libc::dl_iterate_phdr(Some(collect), (&mut walk as *mut MappingWalk).cast()) };
    if !walk.found || walk.invalid || walk.ranges.is_empty() {
        return Err(io::Error::other(
            "main executable has no readable text mapping",
        ));
    }
    Ok(walk.ranges)
}

#[cfg(test)]
#[path = "code_pages/tests.rs"]
mod tests;
