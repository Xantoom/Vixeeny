// SPDX-License-Identifier: GPL-3.0-or-later
//! What a thread keeps from one use to the next.

use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    fn RtlDllShutdownInProgress() -> u8;
}

/// A value of a `thread_local!` that holds Direct3D, DXGI or Direct2D objects. Dropped with its thread, but left to
/// Windows when the whole process ends: the other libraries are then closing too, and DXGI raises an exception for a
/// factory released at that point, which ends the process as a crash.
#[derive(Debug, Default)]
pub struct Kept<T>(ManuallyDrop<T>);

impl<T> Kept<T> {
    pub const fn new(value: T) -> Self {
        Self(ManuallyDrop::new(value))
    }
}

impl<T> Deref for Kept<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Kept<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T> Drop for Kept<T> {
    fn drop(&mut self) {
        // SAFETY: a plain query; the value is dropped once, here, and never used after.
        unsafe {
            if RtlDllShutdownInProgress() == 0 {
                ManuallyDrop::drop(&mut self.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    #[test]
    fn a_value_replaced_or_left_by_its_thread_is_dropped() {
        let value = Rc::new(());
        let mut kept = Kept::new(Some(Rc::clone(&value)));
        *kept = None;
        assert_eq!(Rc::strong_count(&value), 1);
        drop(Kept::new(Rc::clone(&value)));
        assert_eq!(Rc::strong_count(&value), 1);
    }
}
