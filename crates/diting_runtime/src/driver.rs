//! V8 specialization of [`diting_runtime_core::driver::OpDriver`] and
//! [`diting_runtime_core::driver::AfterTicks`] over [`crate::vm::Triplet`].

pub type OpDriver = diting_runtime_core::driver::OpDriver<crate::vm::Triplet>;
pub type AfterTicks = diting_runtime_core::driver::AfterTicks<crate::vm::Triplet>;
