//! Pascal records, byte for byte as a 68000 Mac has them in memory, and so in its resources and preferences files.
//!
//! ```
//! beige::record! {
//!     #[derive(Debug, PartialEq)]
//!     pub struct Prefs {
//!         pub sound: bool = true,
//!         pub level: i32 = 1,
//!         pub best: beige::record::From1<i32, 3>,
//!     }
//! }
//! let bytes = beige::record::write(&Prefs::default());
//! assert_eq!(bytes, [1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
//! assert_eq!(beige::record::read(&bytes), Some(Prefs::default()));
//! ```

use std::ops::{Index, IndexMut};

/// What can stand in a record. `bool` is a BOOLEAN, `u32` is four bytes, and `i32` and `usize` are an INTEGER of two.
pub trait Field: Sized {
    /// Whether it starts at an even address, as everything longer than a byte does.
    const EVEN: bool = true;
    /// Takes its bytes from `b` at `at`, and moves `at` past them.
    fn take(b: &[u8], at: &mut usize) -> Option<Self>;
    /// Adds its bytes to the end of `b`.
    fn put(&self, b: &mut Vec<u8>);
}

/// None if the size is wrong.
pub fn read<T: Field>(b: &[u8]) -> Option<T> {
    let mut at = 0;
    T::take(b, &mut at).filter(|_| at == b.len())
}
/// The bytes of a record.
pub fn write<T: Field>(record: &T) -> Vec<u8> {
    let mut b = vec![];
    record.put(&mut b);
    b
}

fn bytes<const N: usize>(b: &[u8], at: &mut usize) -> Option<[u8; N]> {
    let found = b.get(*at..*at + N)?.try_into().ok();
    *at += N;
    found
}

impl Field for bool {
    const EVEN: bool = false;
    fn take(b: &[u8], at: &mut usize) -> Option<bool> {
        bytes(b, at).map(|[b]| b != 0)
    }
    fn put(&self, b: &mut Vec<u8>) {
        b.push(*self as u8);
    }
}
impl Field for i32 {
    fn take(b: &[u8], at: &mut usize) -> Option<i32> {
        bytes(b, at).map(|b| i16::from_be_bytes(b) as i32)
    }
    fn put(&self, b: &mut Vec<u8>) {
        b.extend((*self as i16).to_be_bytes());
    }
}
impl Field for usize {
    fn take(b: &[u8], at: &mut usize) -> Option<usize> {
        i32::take(b, at).map(|n| n as usize)
    }
    fn put(&self, b: &mut Vec<u8>) {
        (*self as i32).put(b);
    }
}
impl Field for u32 {
    fn take(b: &[u8], at: &mut usize) -> Option<u32> {
        bytes(b, at).map(u32::from_be_bytes)
    }
    fn put(&self, b: &mut Vec<u8>) {
        b.extend(self.to_be_bytes());
    }
}
impl<T: Field, const N: usize> Field for [T; N] {
    const EVEN: bool = T::EVEN;
    fn take(b: &[u8], at: &mut usize) -> Option<[T; N]> {
        (0..N)
            .map(|_| T::take(b, at))
            .collect::<Option<Vec<T>>>()?
            .try_into()
            .ok()
    }
    fn put(&self, b: &mut Vec<u8>) {
        self.iter().for_each(|x| x.put(b));
    }
}

/// ARRAY [1..N].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct From1<T, const N: usize>(pub [T; N]);

impl<T: Default, const N: usize> Default for From1<T, N> {
    fn default() -> Self {
        From1(std::array::from_fn(|_| T::default()))
    }
}
impl<T, const N: usize> Index<usize> for From1<T, N> {
    type Output = T;
    fn index(&self, i: usize) -> &T {
        &self.0[i - 1]
    }
}
impl<T, const N: usize> IndexMut<usize> for From1<T, N> {
    fn index_mut(&mut self, i: usize) -> &mut T {
        &mut self.0[i - 1]
    }
}
impl<T: Field, const N: usize> Field for From1<T, N> {
    const EVEN: bool = T::EVEN;
    fn take(b: &[u8], at: &mut usize) -> Option<Self> {
        Field::take(b, at).map(From1)
    }
    fn put(&self, b: &mut Vec<u8>) {
        self.0.put(b);
    }
}

/// Makes structs that are a `Field`, and have a `Default`: zeros, but for the fields with a value of their own.
#[macro_export]
macro_rules! record {
    ($($(#[$meta:meta])* $vis:vis struct $name:ident {
        $($(#[$about:meta])* $field_vis:vis $field:ident: $kind:ty $(= $value:expr)?),* $(,)?
    })*) => {$(
        $(#[$meta])*
        $vis struct $name { $($(#[$about])* $field_vis $field: $kind),* }

        impl Default for $name {
            fn default() -> Self {
                $name { $($field: $crate::record!(@or $($value)?)),* }
            }
        }
        impl $crate::record::Field for $name {
            fn take(b: &[u8], at: &mut usize) -> Option<Self> {
                $(
                    *at += *at % 2 * <$kind as $crate::record::Field>::EVEN as usize;
                    let $field = <$kind as $crate::record::Field>::take(b, at)?;
                )*
                *at += *at % 2;
                Some($name { $($field),* })
            }
            fn put(&self, b: &mut Vec<u8>) {
                $(
                    b.resize(b.len() + b.len() % 2 * <$kind as $crate::record::Field>::EVEN as usize, 0);
                    $crate::record::Field::put(&self.$field, b);
                )*
                b.resize(b.len() + b.len() % 2, 0);
            }
        }
    )*};
    (@or) => { Default::default() };
    (@or $value:expr) => { $value };
}
