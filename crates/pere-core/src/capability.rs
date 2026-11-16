//! Typed capability records: what a major mode can do beyond its plain
//! data, as an Emacs symbol's property list (window plan,
//! `decision-capability-slots`).
//!
//! Each capability family has a key, a type that implements
//! [`Capability`] and names the value a mode supplies. The trait's owner
//! declares the key beside the trait, usually as the trait object itself
//! (`impl Capability for dyn Document { type Value = Self; }`), so a new
//! family needs no edit here. A mode lists its capabilities as
//! [`Entry`] values ([`capabilities!`]); a lookup scans that list comparing
//! keys and makes one type check on the entry it finds.

use std::any::{Any, TypeId};

/// A capability family: the key type (a trait object, a descriptor type,
/// or a marker where neither can carry the impl), and the type of the value
/// a mode supplies for it.
pub trait Capability: 'static {
    /// What a mode supplies: usually `dyn Trait`, else a slice or a plain
    /// descriptor.
    type Value: ?Sized + Sync + 'static;
}

/// One capability of one mode: its key and its value.
#[derive(Clone, Copy)]
pub struct Entry {
    key: TypeId,
    /// The `&'static K::Value` of key `K`.
    value: &'static (dyn Any + Send + Sync),
}

impl Entry {
    /// Key `K`'s capability with `value`. Constant, so a mode descriptor
    /// in a `static` lists its capabilities in place ([`capabilities!`]).
    pub const fn new<K: Capability + ?Sized>(value: &'static &'static K::Value) -> Self {
        Self {
            key: TypeId::of::<K>(),
            value,
        }
    }

    /// Key `K`'s capability with `value`, for a descriptor built at run
    /// time; the reference is leaked, as session-lifetime descriptors are.
    pub fn leaked<K: Capability + ?Sized>(value: &'static K::Value) -> Self {
        Self::new::<K>(Box::leak(Box::new(value)))
    }

    /// Its value, if this is key `K`'s capability.
    pub fn get<K: Capability + ?Sized>(&self) -> Option<&'static K::Value> {
        if self.key != TypeId::of::<K>() {
            return None;
        }
        self.value.downcast_ref::<&'static K::Value>().copied()
    }

    /// Whether this is the same family's capability as `other`.
    pub fn same_key(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

/// `value` as key `K`'s value type: the coercion site [`capabilities!`]
/// passes each value through.
pub const fn value<K: Capability + ?Sized>(value: &'static K::Value) -> &'static K::Value {
    value
}

/// Key `K`'s capability among `entries`, if they list one.
pub fn find<K: Capability + ?Sized>(entries: &[Entry]) -> Option<&'static K::Value> {
    entries.iter().find_map(Entry::get::<K>)
}

/// A mode's capability list: `capabilities![dyn Document => &ORG_DOCUMENT]`
/// lists key `dyn Document` with that value, coerced to the key's value
/// type.
#[macro_export]
macro_rules! capabilities {
    ($($key:ty => $value:expr),* $(,)?) => {
        &[$($crate::capability::Entry::new::<$key>(
            &$crate::capability::value::<$key>($value),
        )),*]
    };
}

#[cfg(test)]
mod tests;
