use std::{
    ops::{Deref, Index, IndexMut, RangeBounds},
    slice::SliceIndex,
    sync::Arc,
};

/// Contiguous slice of box entries backed either by an owned `Vec` or a shared slab.
#[derive(Debug, Clone)]
pub struct SharedSlice<T>(Backing<T>);

#[derive(Debug, Clone)]
enum Backing<T> {
    Owned(Vec<T>),
    Shared {
        slab: Arc<[T]>,
        start: u32,
        len: u32,
    },
}

impl<T> Default for SharedSlice<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> SharedSlice<T> {
    /// Creates an empty owned slice without allocating.
    pub const fn new() -> Self {
        Self(Backing::Owned(Vec::new()))
    }

    /// Creates an empty owned slice with at least `capacity` elements reserved.
    pub fn with_capacity(capacity: usize) -> Self {
        Self(Backing::Owned(Vec::with_capacity(capacity)))
    }

    /// Creates a view over `slab[start..start + len]`.
    pub(crate) fn from_shared(slab: Arc<[T]>, start: u32, len: u32) -> Self {
        if len == 0 {
            return Self::new();
        }
        let end = (start as usize)
            .checked_add(len as usize)
            .expect("shared slice range overflowed usize");
        assert!(
            end <= slab.len(),
            "shared slice range {start}..{end} exceeds slab length {}",
            slab.len()
        );
        Self(Backing::Shared { slab, start, len })
    }

    /// Returns the elements as a contiguous slice.
    pub fn as_slice(&self) -> &[T] {
        match &self.0 {
            Backing::Owned(values) => values,
            Backing::Shared { slab, start, len } => {
                let start = *start as usize;
                &slab[start..start + *len as usize]
            }
        }
    }

    /// Removes all elements, keeping capacity when owned.
    pub fn clear(&mut self) {
        match &mut self.0 {
            Backing::Owned(values) => values.clear(),
            Backing::Shared { .. } => self.0 = Backing::Owned(Vec::new()),
        }
    }
}

impl<T: Clone> SharedSlice<T> {
    fn make_mut(&mut self) -> &mut Vec<T> {
        if let Backing::Shared { slab, start, len } = &self.0 {
            let start = *start as usize;
            let owned = slab[start..start + *len as usize].to_vec();
            self.0 = Backing::Owned(owned);
        }
        match &mut self.0 {
            Backing::Owned(values) => values,
            Backing::Shared { .. } => unreachable!("shared backing was just converted to owned"),
        }
    }

    /// Appends one element, cloning out of a shared slab if needed.
    pub fn push(&mut self, value: T) {
        self.make_mut().push(value);
    }

    /// Appends all elements from `iter`, cloning out of a shared slab if needed.
    pub fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        self.make_mut().extend(iter);
    }

    /// Appends all elements from `other`, cloning out of a shared slab if needed.
    pub fn append(&mut self, other: &mut Vec<T>) {
        self.make_mut().append(other);
    }

    /// Removes and yields the specified range, cloning out of a shared slab if needed.
    pub fn drain<R: RangeBounds<usize>>(&mut self, range: R) -> std::vec::Drain<'_, T> {
        self.make_mut().drain(range)
    }

    /// Returns a mutable iterator over the elements, cloning out of a shared slab if needed.
    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, T> {
        self.make_mut().iter_mut()
    }
}

impl<T> Deref for SharedSlice<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T> AsRef<[T]> for SharedSlice<T> {
    fn as_ref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, I: SliceIndex<[T]>> Index<I> for SharedSlice<T> {
    type Output = I::Output;

    fn index(&self, index: I) -> &Self::Output {
        &self.as_slice()[index]
    }
}

impl<T: Clone, I: SliceIndex<[T]>> IndexMut<I> for SharedSlice<T> {
    fn index_mut(&mut self, index: I) -> &mut Self::Output {
        &mut self.make_mut().as_mut_slice()[index]
    }
}

impl<T: PartialEq> PartialEq for SharedSlice<T> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Eq> Eq for SharedSlice<T> {}

impl<T: PartialEq> PartialEq<[T]> for SharedSlice<T> {
    fn eq(&self, other: &[T]) -> bool {
        self.as_slice() == other
    }
}

impl<T: PartialEq> PartialEq<Vec<T>> for SharedSlice<T> {
    fn eq(&self, other: &Vec<T>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T> From<Vec<T>> for SharedSlice<T> {
    fn from(values: Vec<T>) -> Self {
        Self(Backing::Owned(values))
    }
}

impl<T> FromIterator<T> for SharedSlice<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        Self(Backing::Owned(iter.into_iter().collect()))
    }
}

impl<'a, T> IntoIterator for &'a SharedSlice<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'a, T: Clone> IntoIterator for &'a mut SharedSlice<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

#[cfg(feature = "serde")]
impl<T: serde::Serialize> serde::Serialize for SharedSlice<T> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        self.as_slice().serialize(serializer)
    }
}
