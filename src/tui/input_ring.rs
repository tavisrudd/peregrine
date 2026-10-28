//! One producer and one consumer; record payloads are physical terminal reads.
//! The cursor lines live with the monitored doorbell. Neither input endpoint
//! performs a read-modify-write, allocates, locks or wakes the other endpoint.

use crate::wake::UiLines;
use std::{
    cell::UnsafeCell,
    io,
    sync::{atomic::Ordering, Arc},
};

pub(super) const CAPACITY: usize = 64 * 1024;
pub(super) const READ_SIZE: usize = 1024;
const HEADER: usize = 32;
const ALIGN: usize = HEADER;
const DATA: u8 = 0;
const WRAP: u8 = 1;
pub(super) const RESIZE: u8 = 2;
pub(super) const END: u8 = 3;
pub(super) const ERROR: u8 = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Record {
    pub at: u64,
    pub len: u16,
    pub kind: u8,
    pub flags: u8,
    pub detail: i32,
    pub published: u64,
    padding: u64,
}
const _: () = {
    assert!(std::mem::size_of::<Record>() == HEADER);
    assert!(std::mem::offset_of!(Record, at) == 0);
    assert!(std::mem::offset_of!(Record, detail) == 12);
    assert!(std::mem::offset_of!(Record, published) == 16);
    assert!(std::mem::offset_of!(Record, padding) == 24);
    assert!(ALIGN >= HEADER && ALIGN.is_power_of_two());
    assert!(CAPACITY.is_power_of_two());
    assert!(CAPACITY.is_multiple_of(ALIGN));
    assert!(CAPACITY < (u64::MAX / 2) as usize);
};

struct Storage {
    bytes: Box<[UnsafeCell<u8>]>,
    lines: Arc<UiLines>,
    capacity: usize,
}
// SAFETY: split() alone creates the unique, non-cloneable endpoints. Producer
// writes only free unpublished records; Consumer reads only acquired published
// records. Consumer releases head only after copying; Producer acquires head
// before reuse. Arc is lifetime ownership, never a second producer/consumer.
unsafe impl Sync for Storage {}

pub(super) struct Producer {
    storage: Arc<Storage>,
    tail: u64,
    head: u64,
}
pub(super) struct Consumer {
    storage: Arc<Storage>,
    head: u64,
    tail: u64,
    drained: usize,
}

pub(super) fn split(lines: Arc<UiLines>) -> (Producer, Consumer) {
    with_capacity(lines, CAPACITY)
}
fn with_capacity(lines: Arc<UiLines>, capacity: usize) -> (Producer, Consumer) {
    assert!(capacity.is_power_of_two() && capacity >= 2 * (HEADER + READ_SIZE));
    let storage = Arc::new(Storage {
        bytes: std::iter::repeat_with(|| UnsafeCell::new(0))
            .take(capacity)
            .collect::<Vec<_>>()
            .into_boxed_slice(),
        lines,
        capacity,
    });
    let head = storage.lines.head.value.load(Ordering::Acquire);
    let tail = storage.lines.doorbell.tail.load(Ordering::Acquire);
    (
        Producer {
            storage: storage.clone(),
            head,
            tail,
        },
        Consumer {
            storage,
            head,
            tail,
            drained: 0,
        },
    )
}

impl Storage {
    fn index(&self, cursor: u64) -> usize {
        cursor as usize & (self.capacity - 1)
    }
    fn stride(len: usize) -> usize {
        (HEADER + len + ALIGN - 1) & !(ALIGN - 1)
    }
    /// UnsafeCell<u8> has the same layout as u8. The shared slice explicitly
    /// permits interior mutation; no reference to the payload bytes is formed.
    fn pointer(&self) -> *mut u8 {
        self.bytes.as_ptr().cast::<u8>().cast_mut()
    }
    fn header(&self, index: usize, record: Record) {
        debug_assert!(index + HEADER <= self.capacity);
        // SAFETY: called by Producer for a reserved, contiguous free record.
        // Record is exactly 32 initialized bytes, with no padding.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (&record as *const Record).cast::<u8>(),
                self.pointer().add(index),
                HEADER,
            );
        }
    }
}
impl Producer {
    fn reservation(&mut self) -> Option<(usize, usize)> {
        let index = self.storage.index(self.tail);
        let rest = self.storage.capacity - index;
        let padding = if rest < HEADER + READ_SIZE { rest } else { 0 };
        let needed = padding + HEADER + READ_SIZE;
        if self.storage.capacity - (self.tail.wrapping_sub(self.head) as usize) < needed {
            self.head = self.storage.lines.head.value.load(Ordering::Acquire);
            if self.storage.capacity - (self.tail.wrapping_sub(self.head) as usize) < needed {
                return None;
            }
        }
        Some((if padding == 0 { index } else { 0 }, padding))
    }
    pub(super) fn has_space(&mut self) -> bool {
        self.reservation().is_some()
    }
    fn commit(&mut self, index: usize, padding: usize, record: Record) {
        if padding != 0 {
            let wrap_at = self.storage.index(self.tail);
            // SAFETY: the reservation includes all end padding. Initialize it
            // before publishing; no stale bytes can become record contents.
            unsafe {
                std::ptr::write_bytes(self.storage.pointer().add(wrap_at), 0, padding);
            }
            self.storage.header(
                wrap_at,
                Record {
                    at: 0,
                    len: 0,
                    kind: WRAP,
                    flags: 0,
                    detail: 0,
                    published: 0,
                    padding: 0,
                },
            );
        }
        self.storage.header(index, record);
        let stride = Storage::stride(usize::from(record.len));
        let initialized = HEADER + usize::from(record.len);
        // SAFETY: remaining stride padding belongs to this same reservation.
        unsafe {
            std::ptr::write_bytes(
                self.storage.pointer().add(index + initialized),
                0,
                stride - initialized,
            );
        }
        self.tail = self.tail.wrapping_add((padding + stride) as u64);
    }
    /// None means full, Err(WouldBlock) means no committed record. Callers
    /// publish any earlier batch before blocking, WouldBlock or control ack.
    pub(super) fn read(
        &mut self,
        read: impl FnOnce(&mut [u8]) -> io::Result<usize>,
        clock: impl FnOnce() -> u64,
    ) -> io::Result<Option<usize>> {
        let Some((index, padding)) = self.reservation() else {
            return Ok(None);
        };
        // SAFETY: unique Producer owns the entire unpublished reservation.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(self.storage.pointer().add(index + HEADER), READ_SIZE)
        };
        let len = read(bytes)?;
        assert!(len <= READ_SIZE);
        let at = clock();
        self.commit(
            index,
            padding,
            Record {
                at,
                len: len as u16,
                kind: if len == 0 { END } else { DATA },
                flags: 0,
                detail: 0,
                published: 0,
                padding: 0,
            },
        );
        Ok(Some(len))
    }
    pub(super) fn status(&mut self, kind: u8, flags: u8, detail: i32, at: u64) -> bool {
        let Some((index, padding)) = self.reservation() else {
            return false;
        };
        self.commit(
            index,
            padding,
            Record {
                at,
                len: 0,
                kind,
                flags,
                detail,
                published: 0,
                padding: 0,
            },
        );
        true
    }
    pub(super) fn publish(&mut self, clock: impl FnOnce() -> u64) -> bool {
        let mut cursor = self.storage.lines.doorbell.tail.load(Ordering::Relaxed);
        if cursor == self.tail {
            return false;
        }
        let published = clock();
        while cursor != self.tail {
            let index = self.storage.index(cursor);
            // SAFETY: this is the producer's unpublished batch. Consumer tail
            // still ends before these records, including wrap padding.
            let mut record = unsafe {
                std::ptr::read_unaligned(self.storage.pointer().add(index).cast::<Record>())
            };
            record.published = published;
            self.storage.header(index, record);
            cursor = cursor.wrapping_add(if record.kind == WRAP {
                (self.storage.capacity - index) as u64
            } else {
                Storage::stride(usize::from(record.len)) as u64
            });
        }
        self.storage
            .lines
            .doorbell
            .tail
            .store(self.tail, Ordering::Release);
        true
    }
}
impl Consumer {
    pub(super) fn ready(&mut self) -> bool {
        if self.head == self.tail {
            self.tail = self.storage.lines.doorbell.tail.load(Ordering::Acquire);
        }
        self.head != self.tail
    }
    pub(super) fn read(&mut self, bytes: &mut [u8; READ_SIZE]) -> Option<Record> {
        loop {
            if !self.ready() {
                return None;
            }
            let index = self.storage.index(self.head);
            // SAFETY: tail Acquire covers this initialized header. Producer
            // cannot reuse it until head Release, after the following copy.
            let record = unsafe {
                std::ptr::read_unaligned(self.storage.pointer().add(index).cast::<Record>())
            };
            if record.kind == WRAP {
                self.head = self
                    .head
                    .wrapping_add((self.storage.capacity - index) as u64);
                continue;
            }
            let len = usize::from(record.len);
            assert!(len <= READ_SIZE);
            // SAFETY: header and payload are in the acquired record. `bytes`
            // is uniquely UI-owned and cannot alias ring storage.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.storage.pointer().add(index + HEADER),
                    bytes.as_mut_ptr(),
                    len,
                );
            }
            self.head = self.head.wrapping_add(Storage::stride(len) as u64);
            self.drained += 1;
            if self.head == self.tail || self.drained == 4 {
                self.storage
                    .lines
                    .head
                    .value
                    .store(self.head, Ordering::Release);
                self.drained = 0;
            }
            return Some(record);
        }
    }
}

#[cfg(test)]
#[path = "input_ring/tests.rs"]
mod tests;
