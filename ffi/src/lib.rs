//! Versioned C boundary for the managed download queue.

#![deny(unsafe_op_in_unsafe_fn)]

mod api;
mod registry;
#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod tests;

use std::panic::{AssertUnwindSafe, catch_unwind};

fn guarded(operation: impl FnOnce() -> u32) -> u32 {
    catch_unwind(AssertUnwindSafe(operation)).unwrap_or(DM_PANIC)
}

macro_rules! abi {
    (
        constants { $($constant:ident = $value:literal;)* }
        records { $($rust:ident => $c:ident { $($field:ident: $field_ty:ty,)* })* }
        functions { $($entry:ident($($arg:ident: $ty:ty),*) = $implementation:ident;)* }
    ) => {
        $(pub const $constant: u32 = $value;)*
        $(
            #[repr(C)]
            #[derive(Clone, Copy, Default)]
            pub struct $rust {
                $(pub $field: $field_ty,)*
            }
        )*
        $(
            /// # Safety
            /// Callers must satisfy the pointer, lifetime and aliasing requirements in docs/ffi.md.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn $entry($($arg: $ty),*) -> u32 {
                // SAFETY: each implementation validates ABI values. Dereferenceability of
                // non-null foreign pointers remains a caller obligation.
                guarded(|| unsafe { api::$implementation($($arg),*) })
            }
        )*
    };
}

include!("../abi/v1.rs");
