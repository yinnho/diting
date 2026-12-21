//! # op glue — the standalone decode/encode helpers `#[diting_op]` emits
//!
//! **逐字拷贝自 deno_core 0.411.0**（`runtime/ops.rs` + `runtime/
//! ops_rust_to_v8.rs`，MIT，Copyright 2018-2026 the Deno authors）。
//! 战役方法论（2026-10-17 用户指示）：GitHub 上早有的轮子学习而不是硬
//! 重写——上游 N 多轮修的坑（数值回卷语义、latin1→utf8 快路、分配失败
//! 路径）跟着代码一起搬过来。改动只有三处：路径改名、只留矩阵用到的
//! 子集（其余成员随批增长，同宏的矩阵纪律）、每处删减都有注。
//!
//! 还留在 deno_core 的三张脸（OpDecl/OpCtx/reentrancy_check 与
//! `error::to_v8_error`/`throw_error_js_error_class`——后者依赖
//! JsRealm exception_state + JS 侧装的 custom error builder，属于宿主
//! 面）随宿主换批（步骤⑤→⑥）再认领。
//!
//! Copy source: `~/.cargo/registry/src/*/deno_core-0.411.0/runtime/ops.rs`
//! and `.../runtime/ops_rust_to_v8.rs`.
//!
//! serde_v8 也已吸收（2026-11-06，v8 150→152 批）：它锁 deno_v8→v8 ^150，
//! 我们一升 v8 图里就两份引擎。用到的面只有三张——`#[buffer]` 参数的
//! V8Slice（[`BufferSlice`]，u8 脸，clamp 逻辑照搬 serde_v8 0.320
//! `magic/v8slice.rs`）、编码失败的错误类型（[`EncodeError`]）、一个
//! `#[serde]` 返回（canvas 文字瓦片，换成手写的 [`ToV8Object`]）。

use std::borrow::Cow;
use std::cell::RefCell;
use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::ops::Range;

/// The default string buffer size on the stack that prevents mallocs in some
/// string functions. Keep in mind that Windows only offers 1MB stacks by default,
/// so this is a limited resource!
pub const STRING_STACK_BUFFER_SIZE: usize = 1024 * 8;

/// An op return value that failed to materialize in V8 (string/array over
/// v8's length limit, object build failure). Every message is static.
#[derive(Debug)]
pub struct EncodeError(pub &'static str);

impl std::fmt::Display for EncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

macro_rules! try_integer_some {
    ($n:ident $type:ident $is:ident) => {
        if $n.$is() {
            // SAFETY: v8 handles can be transmuted
            let n: &v8::$type = unsafe { std::mem::transmute($n) };
            // `n.value()` is already an integer here, so the `as` cast wraps on
            // overflow rather than saturating. That is deliberate.
            return Some(n.value() as _);
        }
    };
}

macro_rules! try_number_int_some {
    ($n:ident $type:ident $is:ident $trunc:ident) => {
        if $n.$is() {
            // SAFETY: v8 handles can be transmuted
            let n: &v8::$type = unsafe { std::mem::transmute($n) };
            // The inner `as $trunc` saturates the float; the outer `as _` narrows
            // the resulting integer with wrapping. Both are deliberate.
            return Some(n.value().trunc() as $trunc as _);
        }
    };
}

macro_rules! try_number_some {
    ($n:ident $type:ident $is:ident) => {
        if $n.$is() {
            // SAFETY: v8 handles can be transmuted
            let n: &v8::$type = unsafe { std::mem::transmute($n) };
            return Some(n.value() as _);
        }
    };
}

macro_rules! try_bignum {
    ($n:ident $method:ident) => {
        if $n.is_big_int() {
            // SAFETY: v8 handles can be transmuted
            let $n: &v8::BigInt = unsafe { std::mem::transmute($n) };
            return Some($n.$method().0 as _);
        }
    };
}

// Subset note: upstream also has to_u64/i64/f32_option — dropped, the
// matrix has no u64/i64/f32 params yet.

pub fn to_u32_option(number: &v8::Value) -> Option<u32> {
    try_integer_some!(number Integer is_uint32);
    try_integer_some!(number Int32 is_int32);
    try_number_int_some!(number Number is_number u64);
    try_bignum!(number u64_value);
    None
}

pub fn to_i32_option(number: &v8::Value) -> Option<i32> {
    try_integer_some!(number Uint32 is_uint32);
    try_integer_some!(number Int32 is_int32);
    try_number_int_some!(number Number is_number i64);
    try_bignum!(number i64_value);
    None
}

pub fn to_f64_option(number: &v8::Value) -> Option<f64> {
    try_number_some!(number Number is_number);
    try_bignum!(number i64_value);
    None
}

/// Upper bound on capacity retained in the thread-local string decode buffer
/// used by [`to_string`]. Larger transient strings (e.g. megabyte stylesheets
/// or `outerHTML` snapshots) are moved directly out to the caller and the TLS
/// buffer is reset so multi-MB allocations do not stay pinned per thread.
const MAX_TLS_STRING_BUF_CAPACITY: usize = 64 * 1024;

thread_local! {
    static TO_STRING_BUF: RefCell<String> = const { RefCell::new(String::new()) };
}

#[inline(always)]
fn extract_tls_string_buf(buf: &mut String) -> String {
    if buf.capacity() > MAX_TLS_STRING_BUF_CAPACITY {
        let mut out = std::mem::take(buf);
        if out.capacity() > out.len().saturating_add(MAX_TLS_STRING_BUF_CAPACITY) {
            out.shrink_to_fit();
        }
        out
    } else {
        buf.clone()
    }
}

/// Converts a [`v8::Value`] to an owned string.
///
/// Uses a thread-local reusable buffer with [`v8::String::write_utf8_into`] to
/// avoid repeated heap allocation for ordinary strings (<= 64 KiB). Oversized
/// strings transfer ownership directly out of the TLS buffer and reset it so
/// multi-MB buffers do not remain pinned on worker threads.
#[inline(always)]
pub fn to_string(scope: &mut v8::Isolate, string: &v8::Value) -> String {
    if !string.is_string() {
        return String::new();
    }

    // SAFETY: `is_string()` checked above; `v8::String` and `v8::Value` are
    // both transparent wrappers around the same V8 slot representation.
    let string: &v8::String = unsafe { std::mem::transmute(string) };

    TO_STRING_BUF.with(|buf| {
        let mut buf = buf.borrow_mut();
        string.write_utf8_into(scope, &mut buf);
        extract_tls_string_buf(&mut buf)
    })
}

/// Converts a [`v8::String`] to either an owned string, or a borrowed string, depending on whether it fits into the
/// provided buffer.
#[inline(always)]
pub fn to_str<'a, const N: usize>(
    scope: &mut v8::Isolate,
    string: &v8::Value,
    buffer: &'a mut [MaybeUninit<u8>; N],
) -> Cow<'a, str> {
    if !string.is_string() {
        return Cow::Borrowed("");
    }

    // SAFETY: We checked is_string above
    // SAFETY: `is_string()` checked above; `v8::String` and `v8::Value` are
    // both transparent wrappers around the same V8 slot representation.
    let string: &v8::String = unsafe { std::mem::transmute(string) };

    string.to_rust_cow_lossy(scope, buffer)
}

/// A `#[buffer]` argument: the view's backing store kept alive plus the
/// view's byte window into it.
pub struct BufferSlice {
    store: v8::SharedRef<v8::BackingStore>,
    range: Range<usize>,
}

impl AsRef<[u8]> for BufferSlice {
    fn as_ref(&self) -> &[u8] {
        // A detached buffer has no data pointer; a store that shrank since
        // the view was read clamps the window (serde_v8's as_slice law).
        let Some(ptr) = self.store.data() else {
            return &[];
        };
        let end = self.range.end.min(self.store.len());
        let len = end.saturating_sub(self.range.start);
        if len == 0 {
            return &[];
        }
        // SAFETY: the SharedRef keeps the store's heap bytes alive and fixed
        // in place (Arc<[u8]>-like); start..start+len lies inside them per
        // the clamp above. Ops only read the slice during the call.
        unsafe { std::slice::from_raw_parts(ptr.cast::<u8>().as_ptr().add(self.range.start), len) }
    }
}

/// Read a [`BufferSlice`] from a `Uint8Array` argument.
pub fn to_v8_slice(input: v8::Local<'_, v8::Value>) -> Result<BufferSlice, &'static str> {
    let Ok(buf) = v8::Local::<v8::Uint8Array>::try_from(input) else {
        return Err("expected typed ArrayBufferView");
    };
    let buf: v8::Local<v8::ArrayBufferView> = buf.into();
    let Some(store) = buf.get_backing_store() else {
        return Err("buffer missing");
    };
    let offset = buf.byte_offset();
    Ok(BufferSlice {
        store,
        range: offset..offset + buf.byte_length(),
    })
}

pub fn throw_error_one_byte_info(info: &v8::FunctionCallbackInfo, message: &str) {
    // SAFETY: `info` is a live V8 `FunctionCallbackInfo` reference from an active callback.
    v8::callback_scope!(unsafe scope, info);
    throw_error_one_byte(scope, message);
}

pub fn throw_error_one_byte<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, message: &str) {
    let msg = v8::String::new_from_one_byte(scope, message.as_bytes(), v8::NewStringType::Normal)
        .unwrap();
    let exc = v8::Exception::type_error(scope, msg);
    scope.throw_exception(exc);
}

/// The encode-failure throw: when `to_v8_fallible` fails (string/array over
/// v8's length limit, object build failure) the value never
/// materialized, so a plain Error is thrown — NOT the class-built JS error
/// machinery deno's `throw_error_js_error_class` routes through (that needs
/// the host's exception state + JS builder callback, a host face claimed
/// with the runtime-host swap). Deliberate divergence on a barely-observable
/// path; noted in the campaign plan.
pub fn throw_encode_error<'s, 'i>(scope: &mut v8::PinScope<'s, 'i>, err: &EncodeError) {
    let msg = err.to_string();
    let m = v8::String::new(scope, &msg).unwrap_or_else(|| {
        v8::String::new_from_one_byte(
            scope,
            b"failed to encode op return value",
            v8::NewStringType::Normal,
        )
        .unwrap()
    });
    let exc = v8::Exception::error(scope, m);
    scope.throw_exception(exc);
}

/// An op's `Err` face → a V8 exception value (10d flip; the shape deno_core
/// `error.rs::to_v8_error` gave the macro's `Result` arm). Deliberate
/// divergence on the same law as [`throw_encode_error`]: deno_core 0.411
/// builds classed errors through a JS builder callback stored in the
/// isolate's exception-state embedder data (`js_build_custom_error_cb`,
/// installed by its bootstrap) — a host face we never install. Instead this
/// uses the native constructors directly, the pre-builder shape deno_core
/// itself kept as a commented-out fallback (error.rs "match class" block):
/// class name selects the v8::Exception constructor, anything unknown is a
/// plain Error. `get_additional_properties` is dropped (our embedder's
/// error types set none).
pub fn to_v8_error<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    error: &dyn deno_error::JsErrorClass,
) -> v8::Local<'s, v8::Value> {
    let class = error.get_class();
    let message = v8::String::new(scope, &error.get_message()).unwrap_or_else(|| {
        v8::String::new_from_one_byte(scope, b"error", v8::NewStringType::Normal).unwrap()
    });
    match class.as_ref() {
        "TypeError" => v8::Exception::type_error(scope, message),
        "RangeError" => v8::Exception::range_error(scope, message),
        "ReferenceError" => v8::Exception::reference_error(scope, message),
        "SyntaxError" => v8::Exception::syntax_error(scope, message),
        _ => v8::Exception::error(scope, message),
    }
}

//
// Rust→V8 conversion traits (ops_rust_to_v8.rs subset)
//

/// Convert a value to a `v8::Local`, potentially allocating.
pub trait RustToV8<'a> {
    fn to_v8<'i>(self, scope: &mut v8::PinScope<'a, 'i>) -> v8::Local<'a, v8::Value>;
}

/// Places a value in a `v8::ReturnValue`, non-allocating.
pub trait RustToV8RetVal<'a>: RustToV8<'a> {
    fn to_v8_rv(self, rv: &mut v8::ReturnValue<'a>);
}

/// Convert a value to a `v8::Local`, potentially allocating or failing.
pub trait RustToV8Fallible<'a> {
    fn to_v8_fallible<'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError>;
}

/// Transparent marker struct that can be used to alter the conversion in various ways. The
/// main use of this is to mark a struct as returned via [`ToV8Object`].
#[repr(transparent)]
pub struct RustToV8Marker<M, T>(T, PhantomData<M>);
impl<M: Marker, T> From<T> for RustToV8Marker<M, T> {
    #[inline(always)]
    fn from(value: T) -> Self {
        RustToV8Marker(value, PhantomData)
    }
}

/// This struct is returned as a plain JS object ([`ToV8Object`]).
pub struct ObjectMarker;
impl Marker for ObjectMarker {}

/// This buffer should be serialized as an ArrayBuffer.
pub struct ArrayBufferMarker;
impl Marker for ArrayBufferMarker {}

trait Marker {}

/// Helper macro for [`RustToV8`] to reduce boilerplate.
///
/// Implements a Rust-to-v8 conversion that cannot fail. Multiple types may be specified
/// to apply the same implementation.
macro_rules! to_v8 {
  (( $( $ty:ty ),+ ) : |$value:ident, $scope:ident| $block:expr_2021) => {
    $(
      impl <'a> RustToV8<'a> for $ty {
        #[inline(always)]
        fn to_v8<'i>(self, scope: &mut v8::PinScope<'a, 'i>) -> v8::Local<'a, v8::Value> {
          let $value = self;
          let $scope = scope;
          v8::Local::<v8::Value>::from($block)
        }
      }
    )+
  };
  ($ty:ty : |$value:ident, $scope:ident| $block:expr_2021) => {
    to_v8!(( $ty ) : |$value, $scope| $block);
  };
}

/// Helper macro for [`RustToV8RetVal`] to reduce boilerplate.
///
/// Implements a Rust-to-v8 conversion that cannot allocate or fail. Multiple types may be specified
/// to apply the same implementation. Places the return value in a `v8::ReturnValue`.
macro_rules! to_v8_retval {
  (( $( $ty:ty ),+ ) : |$value:ident, $rv:ident| $block:expr_2021) => {
    $(
      impl <'a> RustToV8RetVal<'a> for $ty {
        #[inline(always)]
        fn to_v8_rv(self, rv: &mut v8::ReturnValue<'a>) {
          let $value = self;
          let $rv = rv;
          $block
        }
      }
    )+
  };
  ($ty:ty : |$rv:ident, $scope:ident| $block:expr_2021) => {
    to_v8_retval!(( $ty ) : |$rv, $scope| $block);
  };
}

/// Helper macro for [`RustToV8Fallible`] to reduce boilerplate.
///
/// Implements a Rust-to-v8 conversion that can fail. Multiple types may be specified
/// to apply the same implementation.
macro_rules! to_v8_fallible {
  (( $( $ty:ty ),+ ) : |$value:ident, $scope:ident| $block:expr_2021) => {
    $(
      #[allow(clippy::needless_borrow, reason = "borrow may be needed depending on macro instantiation type")]
      impl <'a> RustToV8Fallible<'a> for $ty {
        #[inline(always)]
        fn to_v8_fallible<'i>(self, scope: &mut v8::PinScope<'a, 'i>) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
          let $value = self;
          let $scope = scope;
          let res = $block;
          match res {
            Ok(v) => Ok(v.into()),
            Err(err) => Err(err),
          }
        }
      }
    )+
  };
  ($ty:ty : |$value:ident, $scope:ident| $block:expr_2021) => {
    to_v8_fallible!(( $ty ) : |$value, $scope| $block);
  };
}

//
// Integer/primitive conversions (cheap) — subset: the matrix's retval faces
//

to_v8!(bool: |value, scope| v8::Boolean::new(scope, value as _));
to_v8_retval!(bool: |value, rv| rv.set_bool(value));
to_v8!((f32, f64): |value, scope| v8::Number::new(scope, value as _));
to_v8_retval!((f32, f64): |value, rv| rv.set_double(value as _));
to_v8!((i8, i16, i32): |value, scope| v8::Integer::new(scope, value as _));
to_v8_retval!((i8, i16, i32): |value, rv| rv.set_int32(value as _));

//
// Strings
//

to_v8_fallible!((String, Cow<'a, str>, &'a str): |value, scope| v8::String::new(scope, &value).ok_or(EncodeError("failed to allocate string; buffer exceeds maximum length")));

//
// Buffers — subset: u8 only (the matrix's Vec<u8> #[buffer] face)
//

macro_rules! typedarray {
  ($rty:ty, $v8ty:ident) => {
    to_v8!(RustToV8Marker<ArrayBufferMarker, Box<[$rty]>>: |buf, scope| {
      let buf = buf.0;
      if buf.is_empty() {
        v8::ArrayBuffer::new(scope, 0)
      } else {
        let backing_store =
          v8::ArrayBuffer::new_backing_store_from_bytes(buf);
        let backing_store_shared = backing_store.make_shared();
        v8::ArrayBuffer::with_backing_store(scope, &backing_store_shared)
      }
    });
    to_v8_fallible!(Box<[$rty]>: |buf, scope| {
      let len = buf.len();
      // SAFETY: `ArrayBufferMarker::to_v8` always returns a `v8::ArrayBuffer`.
      let ab = unsafe {
        v8::Local::cast_unchecked(RustToV8Marker::<ArrayBufferMarker, _>::from(buf).to_v8(scope))
      };
      v8::$v8ty::new(scope, ab, 0, len).ok_or(EncodeError("failed to allocate array"))
    });
    to_v8!(RustToV8Marker<ArrayBufferMarker, Vec<$rty>>: |value, scope| {
      RustToV8Marker::<ArrayBufferMarker, _>::from(value.0.into_boxed_slice()).to_v8(scope)
    });
    to_v8_fallible!(Vec<$rty>: |value, scope| value.into_boxed_slice().to_v8_fallible(scope));
  }
}

typedarray!(u8, Uint8Array);

//
// Objects
//

/// A struct an `#[object]` op returns, built field by field into a plain JS
/// object. Replaces serde_v8's serializer: one op returned a struct (the
/// canvas text tile), and its hand-written impl is a dozen lines.
pub trait ToV8Object {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError>;
}

impl<T: ToV8Object> ToV8Object for Vec<T> {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let arr = v8::Array::new(scope, self.len() as i32);
        for (i, item) in self.into_iter().enumerate() {
            let v = item.to_v8_object(scope)?;
            let _ = arr.set_index(scope, i as u32, v);
        }
        Ok(arr.into())
    }
}

impl<T: ToV8Object> ToV8Object for Option<T> {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        match self {
            Some(v) => v.to_v8_object(scope),
            None => Ok(v8::null(scope).into()),
        }
    }
}

/// Decode a JS argument directly from a V8 value into a typed Rust value
/// (`#[from_v8]` in `#[diting_op]`), bypassing JSON serialization.
pub trait FromV8Arg: Sized {
    fn from_v8_arg(scope: &mut v8::PinScope<'_, '_>, val: v8::Local<'_, v8::Value>) -> Self;
}

pub fn v8_val_to_string_vec(
    scope: &mut v8::PinScope<'_, '_>,
    val: v8::Local<'_, v8::Value>,
) -> Vec<String> {
    const MAX_LEN: u32 = 1_000_000;
    let Ok(arr) = v8::Local::<v8::Array>::try_from(val) else {
        return Vec::new();
    };
    let len = arr.length().min(MAX_LEN);
    let mut out = Vec::with_capacity((len as usize).min(1024));
    for i in 0..len {
        if scope.is_execution_terminating() {
            break;
        }
        if let Some(v) = arr.get_index(scope, i) {
            out.push(to_string(scope, &v));
        }
    }
    out
}

pub fn v8_val_to_string_map(
    scope: &mut v8::PinScope<'_, '_>,
    val: v8::Local<'_, v8::Value>,
) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let Ok(obj) = v8::Local::<v8::Object>::try_from(val) else {
        return out;
    };
    if obj.is_null_or_undefined() {
        return out;
    }
    let Some(keys) = obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) else {
        return out;
    };
    for i in 0..keys.length() {
        let Some(k) = keys.get_index(scope, i) else {
            continue;
        };
        let Some(v) = obj.get(scope, k) else {
            continue;
        };
        if v.is_undefined() {
            continue;
        }
        let ks = to_string(scope, &k);
        let vs = to_string(scope, &v);
        out.insert(ks, vs);
    }
    out
}

impl FromV8Arg for Vec<String> {
    fn from_v8_arg(scope: &mut v8::PinScope<'_, '_>, val: v8::Local<'_, v8::Value>) -> Self {
        v8_val_to_string_vec(scope, val)
    }
}

impl FromV8Arg for std::collections::HashMap<String, String> {
    fn from_v8_arg(scope: &mut v8::PinScope<'_, '_>, val: v8::Local<'_, v8::Value>) -> Self {
        v8_val_to_string_map(scope, val)
    }
}

#[inline]
pub fn v8_set_val(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &str,
    val: v8::Local<'_, v8::Value>,
) {
    if let Some(k) = v8::String::new(scope, key) {
        let _ = obj.set(scope, k.into(), val);
    }
}

#[inline]
pub fn v8_set_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &str,
    val: &str,
) {
    if let (Some(k), Some(v)) = (v8::String::new(scope, key), v8::String::new(scope, val)) {
        let _ = obj.set(scope, k.into(), v.into());
    }
}

#[inline]
pub fn v8_set_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &str,
    val: bool,
) {
    let v = v8::Boolean::new(scope, val);
    v8_set_val(scope, obj, key, v.into());
}

#[inline]
pub fn v8_set_u32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &str,
    val: u32,
) {
    let v = v8::Integer::new_from_unsigned(scope, val);
    v8_set_val(scope, obj, key, v.into());
}

#[inline]
pub fn v8_set_i32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &str,
    val: i32,
) {
    let v = v8::Integer::new(scope, val);
    v8_set_val(scope, obj, key, v.into());
}

#[inline]
pub fn v8_set_f64(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &str,
    val: f64,
) {
    let v = v8::Number::new(scope, val);
    v8_set_val(scope, obj, key, v.into());
}

pub fn v8_str_array<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    items: &[String],
) -> v8::Local<'a, v8::Array> {
    let arr = v8::Array::new(scope, items.len() as i32);
    for (i, s) in items.iter().enumerate() {
        if let Some(vs) = v8::String::new(scope, s) {
            let _ = arr.set_index(scope, i as u32, vs.into());
        }
    }
    arr
}

pub fn v8_str_map_obj<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    map: &std::collections::HashMap<String, String>,
) -> v8::Local<'a, v8::Object> {
    let obj = v8::Object::new(scope);
    for (k, v) in map {
        v8_set_str(scope, obj, k, v);
    }
    obj
}

pub fn v8_obj_get_opt_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &str,
) -> Option<String> {
    let k = v8::String::new(scope, key)?;
    let v = obj.get(scope, k.into())?;
    if v.is_null_or_undefined() {
        return None;
    }
    Some(to_string(scope, &v))
}

pub fn v8_obj_get_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &str,
) -> String {
    v8_obj_get_opt_str(scope, obj, key).unwrap_or_default()
}

pub fn v8_obj_get_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &str,
) -> Option<bool> {
    let k = v8::String::new(scope, key)?;
    let v = obj.get(scope, k.into())?;
    if v.is_null_or_undefined() {
        return None;
    }
    Some(v.boolean_value(scope))
}

pub fn v8_obj_get_u64(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &str,
) -> Option<u64> {
    let k = v8::String::new(scope, key)?;
    let v = obj.get(scope, k.into())?;
    if v.is_null_or_undefined() {
        return None;
    }
    v.number_value(scope)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n as u64)
}

pub fn v8_obj_get_map(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &str,
) -> std::collections::HashMap<String, String> {
    let Some(k) = v8::String::new(scope, key) else {
        return std::collections::HashMap::new();
    };
    let Some(v) = obj.get(scope, k.into()) else {
        return std::collections::HashMap::new();
    };
    v8_val_to_string_map(scope, v)
}

impl<'a, T: ToV8Object> RustToV8Fallible<'a> for RustToV8Marker<ObjectMarker, T> {
    #[inline(always)]
    fn to_v8_fallible<'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        self.0.to_v8_object(scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_string_buffer_caps_oversized_capacity() {
        let mut vm = crate::vm::Vm::new();
        let small = "hello world";
        let huge = "x".repeat(MAX_TLS_STRING_BUF_CAPACITY * 4);

        let (got_small, cap_after_small, got_huge, cap_after_huge, got_small_again, cap_after_next) =
            vm.with_scope(|scope| {
                let s_v8: v8::Local<v8::Value> = v8::String::new(scope, small).unwrap().into();
                let got_small = to_string(scope.as_mut(), &s_v8);
                let cap_after_small = TO_STRING_BUF.with(|b| b.borrow().capacity());

                let h_v8: v8::Local<v8::Value> = v8::String::new(scope, &huge).unwrap().into();
                let got_huge = to_string(scope.as_mut(), &h_v8);
                let cap_after_huge = TO_STRING_BUF.with(|b| b.borrow().capacity());

                let got_small_again = to_string(scope.as_mut(), &s_v8);
                let cap_after_next = TO_STRING_BUF.with(|b| b.borrow().capacity());

                (
                    got_small,
                    cap_after_small,
                    got_huge,
                    cap_after_huge,
                    got_small_again,
                    cap_after_next,
                )
            });

        assert_eq!(got_small, small);
        assert!(cap_after_small <= MAX_TLS_STRING_BUF_CAPACITY);
        assert_eq!(got_huge, huge);
        assert_eq!(
            cap_after_huge, 0,
            "oversized string must reset TLS buffer instead of pinning multi-MB capacity"
        );
        assert_eq!(got_small_again, small);
        assert!(cap_after_next <= MAX_TLS_STRING_BUF_CAPACITY);
    }
}
