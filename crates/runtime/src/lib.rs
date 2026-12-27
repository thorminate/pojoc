pub mod decode;
pub mod delta;
pub mod encode;
pub mod error;
pub mod intern;
#[doc(hidden)]
pub mod sidecar;
#[doc(hidden)]
pub mod stream;
pub mod varint;

pub use decode::*;
pub use delta::*;
pub use encode::*;
pub use error::*;
pub use intern::*;
pub use varint::*;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};
#[cfg(feature = "serde")]
pub use serde_bytes::Bytes as SerdeBytes;
use smallvec::SmallVec;
use std::borrow::Borrow;

pub type PojocVec<T> = SmallVec<[T; 8]>;

#[cfg(not(feature = "secure-hasher"))]
pub type PojocHasher = ahash::RandomState;
#[cfg(feature = "secure-hasher")]
pub type PojocHasher = std::collections::hash_map::RandomState;

pub type PojocMap<K, V> = std::collections::HashMap<K, V, PojocHasher>;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct PojocFixedMap<K, V, const N: usize = 0> {
    pub inner: PojocVec<(K, V)>,
}

impl<K, V, const N: usize> PojocFixedMap<K, V, N> {
    #[inline]
    pub const fn new() -> Self {
        Self { inner: PojocVec::new_const() }
    }
    #[inline]
    pub fn with_capacity(n: usize) -> Self {
        Self { inner: PojocVec::with_capacity(n) }
    }
    #[inline]
    pub fn push(&mut self, val: (K, V)) {
        self.inner.push(val);
    }
    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = &(K, V)> {
        self.inner.iter()
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.inner.len()
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
    #[inline]
    pub fn clear(&mut self) {
        self.inner.clear();
    }
    #[inline]
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.inner.iter().map(|(k, _)| k)
    }
    #[inline]
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.inner.iter().map(|(_, v)| v)
    }
    #[inline]
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.inner.iter_mut().map(|(_, v)| v)
    }
}

impl<K: Eq, V, const N: usize> PojocFixedMap<K, V, N> {
    #[inline]
    pub fn get<Q: Eq + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.inner.iter().find(|(k, _)| k.borrow() == key).map(|(_, v)| v)
    }
    #[inline]
    pub fn get_mut<Q: Eq + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        self.inner.iter_mut().find(|(k, _)| k.borrow() == key).map(|(_, v)| v)
    }
    #[inline]
    pub fn contains_key<Q: Eq + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.get(key).is_some()
    }
    #[inline]
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        if let Some((_, v)) = self.inner.iter_mut().find(|(k, _)| *k == key) {
            Some(std::mem::replace(v, value))
        } else {
            self.inner.push((key, value));
            None
        }
    }
    #[inline]
    pub fn remove<Q: Eq + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let idx = self.inner.iter().position(|(k, _)| k.borrow() == key)?;
        Some(self.inner.swap_remove(idx).1)
    }
}

impl<K: Default, V: Default, const N: usize> Default for PojocFixedMap<K, V, N> {
    #[inline]
    fn default() -> Self {
        let mut map = Self::with_capacity(N);
        for _ in 0..N {
            map.push((K::default(), V::default()));
        }
        map
    }
}

macro_rules! impl_fixed_map_into_iter {
    ([$($lt:lifetime,)?] $self_ty:ty, $item:ty, $iter:ty, $method:ident) => {
        impl<$($lt,)? K, V, const N: usize> IntoIterator for $self_ty {
            type Item = $item;
            type IntoIter = $iter;
            #[inline]
            fn into_iter(self) -> Self::IntoIter {
                self.inner.$method()
            }
        }
    };
}
impl_fixed_map_into_iter!([] PojocFixedMap<K, V, N>, (K, V), smallvec::IntoIter<[(K, V); 8]>, into_iter);
impl_fixed_map_into_iter!(['a,] &'a PojocFixedMap<K, V, N>, &'a (K, V), std::slice::Iter<'a, (K, V)>, iter);
impl_fixed_map_into_iter!(['a,] &'a mut PojocFixedMap<K, V, N>, &'a mut (K, V), std::slice::IterMut<'a, (K, V)>, iter_mut);

impl<K: Eq, V, const N: usize> FromIterator<(K, V)> for PojocFixedMap<K, V, N> {
    #[inline]
    fn from_iter<T: IntoIterator<Item = (K, V)>>(iter: T) -> Self {
        let mut map = Self::new();
        for (k, v) in iter {
            map.insert(k, v);
        }
        map
    }
}

pub enum LazyView<'buf, T> {
    Raw { buf: &'buf [u8], decode_fn: fn(&'buf [u8], &mut usize) -> PojocResult<T> },
    Owned(T),
}

impl<'buf, T> LazyView<'buf, T> {
    #[inline]
    pub const fn new(buf: &'buf [u8], decode_fn: fn(&'buf [u8], &mut usize) -> PojocResult<T>) -> Self {
        Self::Raw { buf, decode_fn }
    }
    #[inline]
    pub fn get(self) -> PojocResult<T> {
        match self {
            Self::Raw { buf, decode_fn } => decode_fn(buf, &mut 0),
            Self::Owned(val) => Ok(val),
        }
    }
    #[inline]
    pub fn raw_bytes(&self) -> Option<&'buf [u8]> {
        match self {
            Self::Raw { buf, .. } => Some(buf),
            Self::Owned(_) => None,
        }
    }
}

impl<T: Clone> Clone for LazyView<'_, T> {
    fn clone(&self) -> Self {
        match self {
            Self::Raw { buf, decode_fn } => Self::Raw { buf, decode_fn: *decode_fn },
            Self::Owned(val) => Self::Owned(val.clone()),
        }
    }
}

#[cfg(feature = "serde")]
impl<T: Serialize> Serialize for LazyView<'_, T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Raw { buf, decode_fn } => decode_fn(buf, &mut 0).map_err(serde::ser::Error::custom)?.serialize(s),
            Self::Owned(v) => v.serialize(s),
        }
    }
}

#[cfg(feature = "serde")]
impl<'de: 'buf, 'buf, T: Deserialize<'de>> Deserialize<'de> for LazyView<'buf, T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        T::deserialize(d).map(Self::Owned)
    }
}

impl<T> std::fmt::Debug for LazyView<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Raw { buf, .. } => write!(f, "LazyView::Raw(<{} bytes>)", buf.len()),
            Self::Owned(_) => f.write_str("LazyView::Owned"),
        }
    }
}

#[doc(hidden)]
#[inline]
pub fn __safe_cast<T, U>(x: T) -> U
where
    T: TryInto<U>,
    T::Error: std::fmt::Debug,
{
    x.try_into().expect("pojvec!: conversion failed")
}

/// ```
/// use pojoc::{PojocVec, pojvec};
///
/// let empty: PojocVec<i32> = pojvec![];
/// let typed_empty: PojocVec<u32> = pojvec![u32 =>];
/// let filled: [u32; 4] = pojvec![u32 =>; 4];
/// let typed: PojocVec<u32> = pojvec![u32 => 1, 2, 3];
/// let typed_arr: [u32; 3] = pojvec![u32 => 1, 2, 3; 3];
/// let arr: [i32; 3] = pojvec![1, 2, 3; 3];
/// let inferred: PojocVec<i32> = pojvec![1, 2, 3];
/// ```
#[macro_export]
macro_rules! pojvec {
    () => { $crate::PojocVec::new() };
    ($t:ty =>) => { $crate::PojocVec::<$t>::new() };
    ($t:ty =>; $n:literal) => { ::core::array::from_fn::<$t, $n, _>(|_| <$t as Default>::default()) };
    ($t:ty => $($x:expr),+ $(,)?) => { $crate::PojocVec::from_vec(vec![$($crate::__safe_cast::<_, $t>($x)),+]) };
    ($t:ty => $($x:expr),+ $(,)?; $n:literal) => {{ let a: [$t; $n] = [$($crate::__safe_cast::<_, $t>($x)),+]; a }};
    ($($x:expr),+ $(,)?; $n:literal) => {{ let a: [_; $n] = [$($crate::__safe_cast($x)),+]; a }};
    ($($x:expr),+ $(,)?) => { $crate::PojocVec::from_vec(vec![$($crate::__safe_cast($x)),+]) };
}

/// ```
/// use pojoc::pojstr;
///
/// let name: [u8; 5] = pojstr!("hello", 5);
/// assert_eq!(&name, b"hello");
/// ```
#[macro_export]
macro_rules! pojstr {
    ($s:literal, $n:expr) => {{
        const _: () = assert!($s.as_bytes().len() == $n, "pojstr!: string length does not match expected size");
        *$s.as_bytes().first_chunk::<$n>().unwrap()
    }};
}

/// ```
/// use pojoc::{PojocFixedMap, PojocMap, pojmap};
///
/// let empty: PojocMap<i32, i32> = pojmap!();
/// let typed_empty: PojocMap<i32, i32> = pojmap!(i32, i32);
/// let map: PojocMap<i32, i32> = pojmap!(1 => 10, 2 => 20);
/// let fixed_empty: PojocFixedMap<i32, i32> = pojmap!(2);
/// let fixed_typed_empty: PojocFixedMap<i32, i32> = pojmap!(i32, i32; 2);
/// let fixed: PojocFixedMap<i32, i32> = pojmap!(1 => 10, 2 => 20; 2);
/// ```
#[macro_export]
macro_rules! pojmap {
    () => { $crate::PojocMap::default() };
    ($k:ty, $v:ty) => { $crate::PojocMap::<$k, $v>::default() };
    ($($k:expr => $v:expr),+ $(,)?) => {{
        let mut m = $crate::PojocMap::default();
        $(m.insert(Into::into($k), Into::into($v));)+
        m
    }};
    ($n:literal) => { $crate::PojocFixedMap::with_capacity($n) };
    ($k:ty, $v:ty; $n:literal) => { $crate::PojocFixedMap::<$k, $v>::with_capacity($n) };
    ($($k:expr => $v:expr),+ $(,)?; $n:literal) => {{
        const _: () = assert!([$(stringify!($k)),+].len() == $n, "pojmap!: entry count does not match declared size");
        let mut m = $crate::PojocFixedMap::with_capacity($n);
        $(m.push((Into::into($k), Into::into($v)));)+
        m
    }};
}

/// ```
/// use pojoc::pojtup;
///
/// let pair: (i64, i64) = pojtup!(1i32, 2i32);
/// let triple: (i64, i64, i64) = pojtup!(1i32, 2i32, 3i32);
/// assert_eq!(pair, (1, 2));
/// assert_eq!(triple, (1, 2, 3));
/// ```
#[macro_export]
macro_rules! pojtup {
    ($($x:expr),+ $(,)?) => { ($(::core::convert::Into::into($x)),+) };
}
