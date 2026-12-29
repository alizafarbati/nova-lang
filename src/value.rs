//! Nova runtime values.
//!
//! Representation: a compact 16-byte tagged struct `{ tag: u8, payload: u64 }`.
//!  - `Int` keeps the full `i64` range inline (payload = two's-complement bits).
//!  - `Float` keeps its IEEE-754 bits inline (payload = `f64::to_bits`).
//!  - `Bool` / `Function` / `Builtin` are inline in the payload.
//!  - Heap-bearing kinds (`Str`, `Array`, `Range`, `Map`) store an owned `Rc`
//!    raw pointer in the payload; `Clone` and `Drop` are implemented manually
//!    to maintain the reference counts (no leaks, no double-frees).
//!  - `Map` is an insertion-ordered `Rc<RefCell<Vec<(Value, Value)>>>`.
//!
//! The public surface is frozen for v0.2: constructors are callable in
//! expression position (`Value::Int(1)`, `Value::Nil`, ...) exactly like the
//! original enum variants, and all accessor methods are unchanged.
//!
//! Maps keep their ordered pair vector as the single source of truth; a
//! per-thread side index (`MAP_INDEX`, keyed by the cell address) makes
//! `map_get` / `map_set` / `map_del` O(1) average instead of O(n) for maps
//! larger than [`SMALL_MAP`]. The index is derived state: it is validated
//! against the vector on every use and rebuilt when it can be stale, so the
//! observable behaviour is exactly the linear scan's.
//!
//! Reference cycles (an array that contains itself, a map holding an array
//! that holds the map) cannot be reclaimed by `Rc`. [`collect_cycles`] runs a
//! trial-deletion sweep over the tracked container graph and frees only
//! cycles that nothing outside the graph references; [`gc_stats`] exposes its
//! counters. See the "cycle collection" section below.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::{BuildHasherDefault, Hasher};
use std::marker::PhantomData;
use std::rc::{Rc, Weak};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
enum Tag {
    Nil = 0,
    Bool = 1,
    Int = 2,
    Float = 3,
    Str = 4,
    Array = 5,
    Range = 6,
    Function = 7,
    Builtin = 8,
    Map = 9,
}

/// Tagged runtime value (16 bytes).
pub struct Value {
    tag: Tag,
    payload: u64,
    /// Keeps `Value` `!Send` + `!Sync` (it owns `Rc`s), matching the
    /// thread-affinity of the enum representation it replaces.
    _marker: PhantomData<*const ()>,
}

// ---------------------------------------------------------------------------
// raw payload helpers (payload is only interpreted when `tag` says so)
// ---------------------------------------------------------------------------

/// Backing storage for Nova arrays (`Tag::Array`).
///
/// Empty arrays and homogeneous `i64`/`f64` arrays stay unboxed without
/// registering in the cycle collector; heterogeneous inserts or calls to
/// `Value::as_array()` promote the cell in place to `Boxed` and register it.
pub enum ArrayKind {
    Empty,
    Ints(Vec<i64>),
    Floats(Vec<f64>),
    Boxed(Rc<RefCell<Vec<Value>>>),
}

impl ArrayKind {
    #[inline(always)]
    pub fn len(&self) -> usize {
        match self {
            ArrayKind::Empty => 0,
            ArrayKind::Ints(v) => v.len(),
            ArrayKind::Floats(v) => v.len(),
            ArrayKind::Boxed(rc) => rc.borrow().len(),
        }
    }

    #[inline]
    pub fn get_opt(&self, idx: usize) -> Option<Value> {
        match self {
            ArrayKind::Empty => None,
            ArrayKind::Ints(v) => v.get(idx).copied().map(Value::Int),
            ArrayKind::Floats(v) => v.get(idx).copied().map(Value::Float),
            ArrayKind::Boxed(rc) => rc.borrow().get(idx).cloned(),
        }
    }
}

#[inline(always)]
unsafe fn str_ref_raw(payload: u64) -> &'static String {
    &*(payload as usize as *const String)
}

#[inline(always)]
unsafe fn array_ref_raw(payload: u64) -> &'static RefCell<ArrayKind> {
    &*(payload as usize as *const RefCell<ArrayKind>)
}

#[inline(always)]
unsafe fn range_val_raw(payload: u64) -> (i64, i64) {
    *(payload as usize as *const (i64, i64))
}

type MapRef = RefCell<Vec<(Value, Value)>>;

// ---------------------------------------------------------------------------
// recursion hardening limits
// ---------------------------------------------------------------------------

/// Maximum container nesting rendered by `display` / `Debug`. Containers
/// deeper than this render as `...` instead of recursing further.
const MAX_DISPLAY_DEPTH: usize = 100;

/// Maximum container nesting compared by `eq_value`. Beyond it, containers
/// compare equal only when they are the same allocation (pointer identity);
/// see `eq_value` for the rationale.
const MAX_EQ_DEPTH: usize = 100;

#[inline(always)]
unsafe fn map_ref_raw(payload: u64) -> &'static MapRef {
    &*(payload as usize as *const MapRef)
}

// ---------------------------------------------------------------------------
// constructors — named like the original enum variants so callers compile
// unchanged in expression position (`Value::Int(x)`, `Value::Nil`, ...).
// ---------------------------------------------------------------------------

#[allow(non_snake_case)]
impl Value {
    #[allow(non_upper_case_globals)]
    pub const Nil: Value = Value {
        tag: Tag::Nil,
        payload: 0,
        _marker: PhantomData,
    };

    #[inline(always)]
    pub fn Bool(b: bool) -> Value {
        Value {
            tag: Tag::Bool,
            payload: b as u64,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub fn Int(i: i64) -> Value {
        Value {
            tag: Tag::Int,
            payload: i as u64,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub fn Float(f: f64) -> Value {
        Value {
            tag: Tag::Float,
            payload: f.to_bits(),
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub fn Str(s: Rc<String>) -> Value {
        Value {
            tag: Tag::Str,
            payload: Rc::into_raw(s) as usize as u64,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub fn Array(a: Rc<RefCell<Vec<Value>>>) -> Value {
        let outer = Rc::new(RefCell::new(ArrayKind::Boxed(a)));
        gc_register(
            Rc::as_ptr(&outer) as usize,
            GcKind::Array,
            GcOwner::Array(Rc::downgrade(&outer)),
        );
        Value {
            tag: Tag::Array,
            payload: Rc::into_raw(outer) as usize as u64,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub fn fast_array_empty() -> Value {
        let outer = Rc::new(RefCell::new(ArrayKind::Empty));
        Value {
            tag: Tag::Array,
            payload: Rc::into_raw(outer) as usize as u64,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub fn fast_array_ints(v: Vec<i64>) -> Value {
        let outer = Rc::new(RefCell::new(if v.is_empty() {
            ArrayKind::Empty
        } else {
            ArrayKind::Ints(v)
        }));
        Value {
            tag: Tag::Array,
            payload: Rc::into_raw(outer) as usize as u64,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub fn fast_array_floats(v: Vec<f64>) -> Value {
        let outer = Rc::new(RefCell::new(if v.is_empty() {
            ArrayKind::Empty
        } else {
            ArrayKind::Floats(v)
        }));
        Value {
            tag: Tag::Array,
            payload: Rc::into_raw(outer) as usize as u64,
            _marker: PhantomData,
        }
    }

    #[inline]
    pub fn fast_array_from_vec(v: Vec<Value>) -> Value {
        if v.is_empty() {
            return Value::fast_array_empty();
        }
        if v.iter().all(|x| x.as_int().is_some()) {
            let ints: Vec<i64> = v.into_iter().map(|x| x.as_int().unwrap()).collect();
            return Value::fast_array_ints(ints);
        }
        if v.iter().all(|x| x.as_float().is_some()) {
            let floats: Vec<f64> = v.into_iter().map(|x| x.as_float().unwrap()).collect();
            return Value::fast_array_floats(floats);
        }
        Value::Array(Rc::new(RefCell::new(v)))
    }

    /// Empty map value (insertion-ordered key/value pairs).
    #[inline]
    pub fn map() -> Value {
        Value::Map(Rc::new(RefCell::new(Vec::new())))
    }

    /// Map value wrapping an existing shared pair vector.
    #[inline(always)]
    pub fn Map(m: Rc<RefCell<Vec<(Value, Value)>>>) -> Value {
        gc_register(
            Rc::as_ptr(&m) as usize,
            GcKind::Map,
            GcOwner::Map(Rc::downgrade(&m)),
        );
        Value {
            tag: Tag::Map,
            payload: Rc::into_raw(m) as usize as u64,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub fn Range(a: i64, b: i64) -> Value {
        let r = Rc::new((a, b));
        Value {
            tag: Tag::Range,
            payload: Rc::into_raw(r) as usize as u64,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub fn Function(i: usize) -> Value {
        Value {
            tag: Tag::Function,
            payload: i as u64,
            _marker: PhantomData,
        }
    }

    #[inline(always)]
    pub fn Builtin(i: u8) -> Value {
        Value {
            tag: Tag::Builtin,
            payload: i as u64,
            _marker: PhantomData,
        }
    }
}

// ---------------------------------------------------------------------------
// Rc refcounting for Clone / Drop
// ---------------------------------------------------------------------------

impl Clone for Value {
    #[inline]
    fn clone(&self) -> Value {
        match self.tag {
            Tag::Str => unsafe {
                Rc::increment_strong_count(self.payload as usize as *const String);
            },
            Tag::Array => unsafe {
                Rc::increment_strong_count(self.payload as usize as *const RefCell<ArrayKind>);
            },
            Tag::Range => unsafe {
                Rc::increment_strong_count(self.payload as usize as *const (i64, i64));
            },
            Tag::Map => unsafe {
                Rc::increment_strong_count(self.payload as usize as *const MapRef);
            },
            _ => {}
        }
        Value {
            tag: self.tag,
            payload: self.payload,
            _marker: PhantomData,
        }
    }
}

impl Drop for Value {
    #[inline]
    fn drop(&mut self) {
        match self.tag {
            Tag::Str => unsafe {
                drop(Rc::from_raw(self.payload as usize as *const String));
            },
            Tag::Range => unsafe {
                drop(Rc::from_raw(self.payload as usize as *const (i64, i64)));
            },
            Tag::Array => unsafe {
                drop_array(Rc::from_raw(
                    self.payload as usize as *const RefCell<ArrayKind>,
                ));
            },
            Tag::Map => unsafe {
                drop_map(Rc::from_raw(self.payload as usize as *const MapRef));
            },
            _ => {}
        }
    }
}

/// Drop an array handle. Shared handles just decrement the count; the last
/// owner hands its elements to the iterative teardown instead of letting
/// `Rc` drop them recursively.
#[inline]
fn drop_array(rc: Rc<RefCell<ArrayKind>>) {
    if Rc::strong_count(&rc) == 1 {
        let inner = {
            let mut kind = rc.borrow_mut();
            match std::mem::replace(&mut *kind, ArrayKind::Empty) {
                ArrayKind::Empty | ArrayKind::Ints(_) | ArrayKind::Floats(_) => None,
                ArrayKind::Boxed(inner) => Some(inner),
            }
        };
        if let Some(inner) = inner {
            gc_unregister(Rc::as_ptr(&rc) as usize);
            drop(rc);
            if Rc::strong_count(&inner) == 1 {
                let children = std::mem::take(&mut *inner.borrow_mut());
                drop(inner);
                drain_nested(children);
            } else {
                drop(inner);
            }
        } else {
            drop(rc);
        }
    } else {
        drop(rc);
    }
}

/// Drop a map handle; same scheme, flattening key/value pairs.
#[inline]
fn drop_map(rc: Rc<MapRef>) {
    if Rc::strong_count(&rc) == 1 {
        index_remove(Rc::as_ptr(&rc) as usize);
        gc_unregister(Rc::as_ptr(&rc) as usize);
        let pairs = std::mem::take(&mut *rc.borrow_mut());
        drop(rc);
        let mut worklist: Vec<Value> = Vec::with_capacity(pairs.len() * 2);
        for (k, v) in pairs {
            worklist.push(k);
            worklist.push(v);
        }
        drain_nested(worklist);
    } else {
        drop(rc);
    }
}

/// Iteratively release a worklist of values: nested arrays/maps are drained
/// into the same worklist when this handle is their last owner, so teardown
/// depth is bounded by the heap, not by the call stack.
#[inline(never)]
fn drain_nested(mut worklist: Vec<Value>) {
    while let Some(mut v) = worklist.pop() {
        release_payload(&mut v, &mut worklist);
        // `v` is now `Nil`, so its own `Drop` is a no-op.
    }
}

/// Release one value's heap payload, pushing any owned children onto the
/// worklist. Mirrors `Value::drop` exactly, but never recurses.
fn release_payload(v: &mut Value, worklist: &mut Vec<Value>) {
    match v.tag {
        Tag::Str => unsafe {
            drop(Rc::from_raw(v.payload as usize as *const String));
        },
        Tag::Range => unsafe {
            drop(Rc::from_raw(v.payload as usize as *const (i64, i64)));
        },
        Tag::Array => unsafe {
            let rc = Rc::from_raw(v.payload as usize as *const RefCell<ArrayKind>);
            if Rc::strong_count(&rc) == 1 {
                let inner = {
                    let mut kind = rc.borrow_mut();
                    match std::mem::replace(&mut *kind, ArrayKind::Empty) {
                        ArrayKind::Empty | ArrayKind::Ints(_) | ArrayKind::Floats(_) => None,
                        ArrayKind::Boxed(inner) => Some(inner),
                    }
                };
                if let Some(inner) = inner {
                    gc_unregister(Rc::as_ptr(&rc) as usize);
                    drop(rc);
                    if Rc::strong_count(&inner) == 1 {
                        let children = std::mem::take(&mut *inner.borrow_mut());
                        drop(inner);
                        worklist.extend(children);
                    } else {
                        drop(inner);
                    }
                } else {
                    drop(rc);
                }
            } else {
                drop(rc);
            }
        },
        Tag::Map => unsafe {
            let rc = Rc::from_raw(v.payload as usize as *const MapRef);
            if Rc::strong_count(&rc) == 1 {
                index_remove(Rc::as_ptr(&rc) as usize);
                gc_unregister(Rc::as_ptr(&rc) as usize);
                let pairs = std::mem::take(&mut *rc.borrow_mut());
                drop(rc);
                for (k, val) in pairs {
                    worklist.push(k);
                    worklist.push(val);
                }
            } else {
                drop(rc);
            }
        },
        _ => {}
    }
    // Defuse the value: its payload is released, so its own `Drop` must not
    // run a second time.
    v.tag = Tag::Nil;
    v.payload = 0;
}

// ---------------------------------------------------------------------------
// frozen v0.2 value API
// ---------------------------------------------------------------------------

impl Value {
    #[inline(always)]
    pub fn truthy(&self) -> bool {
        match self.tag {
            Tag::Nil => false,
            Tag::Bool => self.payload != 0,
            Tag::Int => (self.payload as i64) != 0,
            Tag::Float => f64::from_bits(self.payload) != 0.0,
            Tag::Str => unsafe { !str_ref_raw(self.payload).is_empty() },
            _ => true,
        }
    }

    #[inline]
    pub fn type_name(&self) -> &'static str {
        match self.tag {
            Tag::Nil => "nil",
            Tag::Bool => "bool",
            Tag::Int => "int",
            Tag::Float => "float",
            Tag::Str => "string",
            Tag::Array => "array",
            Tag::Range => "range",
            Tag::Function => "function",
            Tag::Builtin => "builtin",
            Tag::Map => "map",
        }
    }

    pub fn display(&self) -> String {
        self.display_at(0)
    }

    /// Depth-limited display: containers nested deeper than
    /// [`MAX_DISPLAY_DEPTH`] render as `...`, so pathological values cannot
    /// overflow the stack.
    fn display_at(&self, depth: usize) -> String {
        match self.tag {
            Tag::Nil => "nil".to_string(),
            Tag::Bool => {
                if self.payload != 0 {
                    "true".to_string()
                } else {
                    "false".to_string()
                }
            }
            Tag::Int => (self.payload as i64).to_string(),
            Tag::Float => format_float(f64::from_bits(self.payload)),
            Tag::Str => unsafe { str_ref_raw(self.payload).to_string() },
            Tag::Array => unsafe {
                if depth >= MAX_DISPLAY_DEPTH {
                    return "...".to_string();
                }
                display_array_raw(self.payload, depth)
            },
            Tag::Range => {
                let (a, b) = unsafe { range_val_raw(self.payload) };
                format!("{}..{}", a, b)
            }
            Tag::Function => "<function>".to_string(),
            Tag::Builtin => "<builtin>".to_string(),
            Tag::Map => unsafe {
                if depth >= MAX_DISPLAY_DEPTH {
                    return "...".to_string();
                }
                display_map_raw(self.payload, depth)
            },
        }
    }

    /// Deep equality. Recursion is capped at [`MAX_EQ_DEPTH`] nesting levels:
    /// beyond the cap two containers are equal only when they are the same
    /// allocation (pointer identity), otherwise they compare unequal. The
    /// conservative "not equal unless proven" choice keeps the relation
    /// deterministic and the comparison stack-safe on adversarial values.
    pub fn eq_value(&self, other: &Value) -> bool {
        self.eq_at(other, 0)
    }

    fn eq_at(&self, other: &Value, depth: usize) -> bool {
        if self.tag == other.tag {
            return match self.tag {
                Tag::Nil => true,
                Tag::Bool | Tag::Int | Tag::Function | Tag::Builtin => {
                    self.payload == other.payload
                }
                Tag::Float => {
                    f64::from_bits(self.payload) == f64::from_bits(other.payload)
                }
                Tag::Str => unsafe {
                    // Pointer equality is a cheap, exact short-circuit: the
                    // same buffer trivially has equal contents.
                    self.payload == other.payload
                        || *str_ref_raw(self.payload) == *str_ref_raw(other.payload)
                },
                Tag::Array => unsafe {
                    if self.payload == other.payload {
                        return true;
                    }
                    if depth >= MAX_EQ_DEPTH {
                        return false;
                    }
                    let a = array_ref_raw(self.payload).borrow();
                    let b = array_ref_raw(other.payload).borrow();
                    array_kind_eq(&a, &b, depth)
                },
                Tag::Range => unsafe {
                    range_val_raw(self.payload) == range_val_raw(other.payload)
                },
                Tag::Map => unsafe {
                    if depth >= MAX_EQ_DEPTH {
                        self.payload == other.payload
                    } else {
                        map_eq_raw(self.payload, other.payload, depth)
                    }
                },
            };
        }
        // Cross-type numeric equality (Int == Float by value, like the enum).
        if self.tag == Tag::Int && other.tag == Tag::Float {
            return ((self.payload as i64) as f64) == f64::from_bits(other.payload);
        }
        if self.tag == Tag::Float && other.tag == Tag::Int {
            return f64::from_bits(self.payload) == ((other.payload as i64) as f64);
        }
        false
    }

    // --- accessor API (v0.2 frozen contract; representation-independent) ---
    #[inline(always)]
    pub fn is_nil(&self) -> bool {
        self.tag == Tag::Nil
    }
    #[inline(always)]
    pub fn as_bool(&self) -> Option<bool> {
        if self.tag == Tag::Bool {
            Some(self.payload != 0)
        } else {
            None
        }
    }
    #[inline(always)]
    pub fn as_int(&self) -> Option<i64> {
        if self.tag == Tag::Int {
            Some(self.payload as i64)
        } else {
            None
        }
    }
    #[inline(always)]
    pub fn as_float(&self) -> Option<f64> {
        if self.tag == Tag::Float {
            Some(f64::from_bits(self.payload))
        } else {
            None
        }
    }
    #[inline(always)]
    pub fn as_num(&self) -> Option<f64> {
        match self.tag {
            Tag::Int => Some((self.payload as i64) as f64),
            Tag::Float => Some(f64::from_bits(self.payload)),
            _ => None,
        }
    }
    #[inline]
    pub fn as_str(&self) -> Option<Rc<String>> {
        if self.tag == Tag::Str {
            unsafe {
                let p = self.payload as usize as *const String;
                Rc::increment_strong_count(p);
                Some(Rc::from_raw(p))
            }
        } else {
            None
        }
    }
    #[inline]
    pub fn as_array(&self) -> Option<Rc<RefCell<Vec<Value>>>> {
        if self.tag != Tag::Array {
            return None;
        }
        let cell = unsafe { array_ref_raw(self.payload) };
        if let ArrayKind::Boxed(ref rc) = *cell.borrow() {
            return Some(rc.clone());
        }
        let rc = {
            let mut kind = cell.borrow_mut();
            match &mut *kind {
                ArrayKind::Boxed(rc) => return Some(rc.clone()),
                ArrayKind::Empty => {
                    let rc = Rc::new(RefCell::new(Vec::new()));
                    *kind = ArrayKind::Boxed(rc.clone());
                    rc
                }
                ArrayKind::Ints(v) => {
                    let vec: Vec<Value> = v.drain(..).map(Value::Int).collect();
                    let rc = Rc::new(RefCell::new(vec));
                    *kind = ArrayKind::Boxed(rc.clone());
                    rc
                }
                ArrayKind::Floats(v) => {
                    let vec: Vec<Value> = v.drain(..).map(Value::Float).collect();
                    let rc = Rc::new(RefCell::new(vec));
                    *kind = ArrayKind::Boxed(rc.clone());
                    rc
                }
            }
        };
        gc_register_array_cell(cell);
        Some(rc)
    }
    /// Shared handle to a map's insertion-ordered pair vector.
    #[inline]
    pub fn as_map(&self) -> Option<Rc<RefCell<Vec<(Value, Value)>>>> {
        if self.tag == Tag::Map {
            unsafe {
                let p = self.payload as usize as *const MapRef;
                Rc::increment_strong_count(p);
                Some(Rc::from_raw(p))
            }
        } else {
            None
        }
    }
    #[inline(always)]
    pub fn as_range(&self) -> Option<(i64, i64)> {
        if self.tag == Tag::Range {
            unsafe { Some(range_val_raw(self.payload)) }
        } else {
            None
        }
    }
    #[inline(always)]
    pub fn as_function(&self) -> Option<usize> {
        if self.tag == Tag::Function {
            Some(self.payload as usize)
        } else {
            None
        }
    }
    #[inline(always)]
    pub fn as_builtin(&self) -> Option<u8> {
        if self.tag == Tag::Builtin {
            Some(self.payload as u8)
        } else {
            None
        }
    }

    // --- internal borrowed accessors used by the VM hot path (no Rc churn) ---
    #[inline(always)]
    pub fn as_str_ref(&self) -> Option<&str> {
        if self.tag == Tag::Str {
            unsafe { Some(str_ref_raw(self.payload).as_str()) }
        } else {
            None
        }
    }
    /// Consume a string value and hand back its buffer handle without
    /// touching the reference count. Non-strings are returned unchanged.
    /// Used by the VM's string-concatenation fast path.
    #[inline]
    pub(crate) fn into_str(self) -> Result<Rc<String>, Value> {
        if self.tag == Tag::Str {
            let p = self.payload as usize as *const String;
            std::mem::forget(self);
            Ok(unsafe { Rc::from_raw(p) })
        } else {
            Err(self)
        }
    }
    /// For strings, the raw buffer pointer (also the `Rc` address); `None`
    /// for every other kind. Used by the VM to prove that two handles own
    /// the same allocation.
    #[inline(always)]
    pub(crate) fn str_ptr(&self) -> Option<u64> {
        if self.tag == Tag::Str {
            Some(self.payload)
        } else {
            None
        }
    }
    /// Strong owners of a string's buffer, observed without changing the
    /// count. `None` for non-strings.
    #[inline]
    pub(crate) fn str_strong_count(&self) -> Option<usize> {
        if self.tag == Tag::Str {
            // ManuallyDrop: observing the count must not release the handle.
            let rc = std::mem::ManuallyDrop::new(unsafe {
                Rc::from_raw(self.payload as usize as *const String)
            });
            Some(Rc::strong_count(&rc))
        } else {
            None
        }
    }
    #[inline(always)]
    pub fn as_fast_array(&self) -> Option<&RefCell<ArrayKind>> {
        if self.tag == Tag::Array {
            unsafe { Some(array_ref_raw(self.payload)) }
        } else {
            None
        }
    }
    #[inline(always)]
    pub fn as_map_cell(&self) -> Option<&RefCell<Vec<(Value, Value)>>> {
        if self.tag == Tag::Map {
            unsafe { Some(map_ref_raw(self.payload)) }
        } else {
            None
        }
    }
}

#[inline]
fn format_float(f: f64) -> String {
    if f.is_finite() && f == f.trunc() && f.abs() < 1e15 {
        format!("{:.0}", f)
    } else {
        format!("{}", f)
    }
}

unsafe fn display_array_raw(payload: u64, depth: usize) -> String {
    match &*array_ref_raw(payload).borrow() {
        ArrayKind::Empty => "[]".to_string(),
        ArrayKind::Ints(xs) => {
            if xs.is_empty() {
                return "[]".to_string();
            }
            let parts: Vec<String> = xs.iter().map(|x| x.to_string()).collect();
            format!("[{}]", parts.join(", "))
        }
        ArrayKind::Floats(xs) => {
            if xs.is_empty() {
                return "[]".to_string();
            }
            let parts: Vec<String> = xs.iter().map(|&f| format_float(f)).collect();
            format!("[{}]", parts.join(", "))
        }
        ArrayKind::Boxed(rc) => {
            let parts: Vec<String> = rc
                .borrow()
                .iter()
                .map(|v| v.display_at(depth + 1))
                .collect();
            format!("[{}]", parts.join(", "))
        }
    }
}

fn array_kind_eq(a: &ArrayKind, b: &ArrayKind, depth: usize) -> bool {
    match (a, b) {
        (ArrayKind::Empty, ArrayKind::Empty) => true,
        (ArrayKind::Empty, ArrayKind::Ints(v)) | (ArrayKind::Ints(v), ArrayKind::Empty) => {
            v.is_empty()
        }
        (ArrayKind::Empty, ArrayKind::Floats(v)) | (ArrayKind::Floats(v), ArrayKind::Empty) => {
            v.is_empty()
        }
        (ArrayKind::Empty, ArrayKind::Boxed(rc)) | (ArrayKind::Boxed(rc), ArrayKind::Empty) => {
            rc.borrow().is_empty()
        }
        (ArrayKind::Ints(x), ArrayKind::Ints(y)) => x == y,
        (ArrayKind::Floats(x), ArrayKind::Floats(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(m, n)| m == n)
        }
        (ArrayKind::Ints(x), ArrayKind::Floats(y))
        | (ArrayKind::Floats(y), ArrayKind::Ints(x)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(&m, &n)| (m as f64) == n)
        }
        (ArrayKind::Ints(x), ArrayKind::Boxed(rc))
        | (ArrayKind::Boxed(rc), ArrayKind::Ints(x)) => {
            let y = rc.borrow();
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|(&m, n)| Value::Int(m).eq_at(n, depth + 1))
        }
        (ArrayKind::Floats(x), ArrayKind::Boxed(rc))
        | (ArrayKind::Boxed(rc), ArrayKind::Floats(x)) => {
            let y = rc.borrow();
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|(&m, n)| Value::Float(m).eq_at(n, depth + 1))
        }
        (ArrayKind::Boxed(rx), ArrayKind::Boxed(ry)) => {
            let x = rx.borrow();
            let y = ry.borrow();
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|(m, n)| m.eq_at(n, depth + 1))
        }
    }
}

fn weak_for_array(cell: &RefCell<ArrayKind>) -> Weak<RefCell<ArrayKind>> {
    unsafe {
        let ptr = cell as *const RefCell<ArrayKind>;
        Rc::increment_strong_count(ptr);
        let rc = Rc::from_raw(ptr);
        let w = Rc::downgrade(&rc);
        drop(rc);
        w
    }
}

#[inline]
pub fn gc_register_array_cell(cell: &RefCell<ArrayKind>) {
    gc_register(
        cell as *const RefCell<ArrayKind> as usize,
        GcKind::Array,
        GcOwner::Array(weak_for_array(cell)),
    );
}

#[inline]
pub fn array_push_cell(cell: &RefCell<ArrayKind>, val: Value) {
    let need_gc = {
        let mut kind = cell.borrow_mut();
        match &mut *kind {
            ArrayKind::Empty => {
                if let Some(i) = val.as_int() {
                    *kind = ArrayKind::Ints(vec![i]);
                    false
                } else if let Some(f) = val.as_float() {
                    *kind = ArrayKind::Floats(vec![f]);
                    false
                } else {
                    *kind = ArrayKind::Boxed(Rc::new(RefCell::new(vec![val])));
                    true
                }
            }
            ArrayKind::Ints(v) => {
                if let Some(i) = val.as_int() {
                    v.push(i);
                    false
                } else {
                    let mut vec = Vec::with_capacity(v.len() + 1);
                    vec.extend(v.drain(..).map(Value::Int));
                    vec.push(val);
                    *kind = ArrayKind::Boxed(Rc::new(RefCell::new(vec)));
                    true
                }
            }
            ArrayKind::Floats(v) => {
                if let Some(f) = val.as_float() {
                    v.push(f);
                    false
                } else {
                    let mut vec = Vec::with_capacity(v.len() + 1);
                    vec.extend(v.drain(..).map(Value::Float));
                    vec.push(val);
                    *kind = ArrayKind::Boxed(Rc::new(RefCell::new(vec)));
                    true
                }
            }
            ArrayKind::Boxed(rc) => {
                rc.borrow_mut().push(val);
                false
            }
        }
    };
    if need_gc {
        gc_register_array_cell(cell);
    }
}

#[inline]
pub fn array_pop_cell(cell: &RefCell<ArrayKind>) -> Result<Value, String> {
    let mut kind = cell.borrow_mut();
    match &mut *kind {
        ArrayKind::Empty => Err("pop from empty array".to_string()),
        ArrayKind::Ints(v) => v
            .pop()
            .map(Value::Int)
            .ok_or_else(|| "pop from empty array".to_string()),
        ArrayKind::Floats(v) => v
            .pop()
            .map(Value::Float)
            .ok_or_else(|| "pop from empty array".to_string()),
        ArrayKind::Boxed(rc) => rc
            .borrow_mut()
            .pop()
            .ok_or_else(|| "pop from empty array".to_string()),
    }
}

#[inline]
pub fn array_get_index(cell: &RefCell<ArrayKind>, i: i64) -> Result<Value, String> {
    let kind = cell.borrow();
    let len = kind.len() as i64;
    let ii = if i < 0 { i + len } else { i };
    if ii < 0 || ii >= len {
        return Err(format!("index {} out of range (length {})", i, len));
    }
    let idx = ii as usize;
    Ok(match &*kind {
        ArrayKind::Empty => unreachable!(),
        ArrayKind::Ints(v) => Value::Int(v[idx]),
        ArrayKind::Floats(v) => Value::Float(v[idx]),
        ArrayKind::Boxed(rc) => rc.borrow()[idx].clone(),
    })
}

#[inline]
pub fn array_set_index(cell: &RefCell<ArrayKind>, i: i64, val: Value) -> Result<(), String> {
    let mut need_gc = false;
    {
        let mut kind = cell.borrow_mut();
        let len = kind.len() as i64;
        let ii = if i < 0 { i + len } else { i };
        if ii < 0 || ii >= len {
            return Err(format!("index {} out of range (length {})", i, len));
        }
        let idx = ii as usize;
        match &mut *kind {
            ArrayKind::Empty => unreachable!(),
            ArrayKind::Ints(v) => {
                if let Some(x) = val.as_int() {
                    v[idx] = x;
                } else {
                    let mut vec: Vec<Value> = v.drain(..).map(Value::Int).collect();
                    vec[idx] = val;
                    *kind = ArrayKind::Boxed(Rc::new(RefCell::new(vec)));
                    need_gc = true;
                }
            }
            ArrayKind::Floats(v) => {
                if let Some(f) = val.as_float() {
                    v[idx] = f;
                } else {
                    let mut vec: Vec<Value> = v.drain(..).map(Value::Float).collect();
                    vec[idx] = val;
                    *kind = ArrayKind::Boxed(Rc::new(RefCell::new(vec)));
                    need_gc = true;
                }
            }
            ArrayKind::Boxed(rc) => {
                rc.borrow_mut()[idx] = val;
            }
        }
    }
    if need_gc {
        gc_register_array_cell(cell);
    }
    Ok(())
}

// Keep the (cold) map display/equality code out of the hot `display` /
// `eq_value` bodies so array/int/string paths keep their v0.2 code shape.
#[cold]
#[inline(never)]
unsafe fn display_map_raw(payload: u64, depth: usize) -> String {
    let pairs = map_ref_raw(payload).borrow();
    let parts: Vec<String> = pairs
        .iter()
        .map(|(k, v)| {
            let key = if k.as_str_ref().is_some() {
                format!("\"{}\"", k.display_at(depth + 1))
            } else {
                k.display_at(depth + 1)
            };
            format!("{}: {}", key, v.display_at(depth + 1))
        })
        .collect();
    format!("{{{}}}", parts.join(", "))
}

#[cold]
#[inline(never)]
unsafe fn map_eq_raw(a: u64, b: u64, depth: usize) -> bool {
    if a == b {
        return true;
    }
    let x = map_ref_raw(a).borrow();
    let y = map_ref_raw(b).borrow();
    if x.len() != y.len() {
        return false;
    }
    // Deep comparison, insensitive to insertion order.
    for (k, v) in x.iter() {
        match y.iter().find(|(k2, _)| k.eq_at(k2, depth + 1)) {
            Some((_, v2)) => {
                if !v.eq_at(v2, depth + 1) {
                    return false;
                }
            }
            None => return false,
        }
    }
    true
}

// ---------------------------------------------------------------------------
// frozen v0.3 map API
// ---------------------------------------------------------------------------
//
// The ordered pair vector stays the source of truth (iteration order, display
// and equality all read it directly). A per-thread side index keyed by the
// cell's address accelerates point lookups:
//
//   * The index is *derived* state: any doubt about its consistency (length
//     mismatch, failed verification) discards and rebuilds it from the vector.
//   * Only keys with an exact hashable identity are indexed (nil, bool, ints,
//     floats and strings). A map holding any other key (array, map, range,
//     function, NaN, ...) is marked incomplete and served by the linear scan,
//     so behaviour is always the linear scan's.
//   * Entries are removed when the last map handle drops, so addresses are
//     recycled only after their index is gone; `MAX_INDEXED_MAPS` bounds the
//     table against any stale leftovers.

/// Maps at or below this size use the plain linear scan: the hash overhead is
/// not worth it for a handful of entries (struct fields are 2-3 keys).
const SMALL_MAP: usize = 8;

/// Upper bound on live index entries; the table is cleared past this point and
/// indexes rebuild lazily.
const MAX_INDEXED_MAPS: usize = 4096;

/// Canonical hashable identity of a map key. Two keys that `eq_value` can
/// consider equal map to the same `MapKey` (when both are representable).
#[derive(Clone, PartialEq, Eq, Hash)]
enum MapKey {
    Nil,
    Bool(bool),
    Int(i64),
    Float(u64),
    Str(Rc<String>),
}

/// FNV-1a: the project is zero-dependency and map keys are short, so the
/// default SipHash is needless cost.
struct FnvHasher(u64);

impl Default for FnvHasher {
    #[inline]
    fn default() -> Self {
        FnvHasher(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher for FnvHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.0 = h;
    }
}

type FnvBuild = BuildHasherDefault<FnvHasher>;

struct MapIndex {
    /// Liveness proof for the key: while this `Weak` exists the allocation
    /// header cannot be freed, so its address cannot be recycled. Upgrading
    /// decides whether the index still describes the same map, which makes
    /// the optimistic `Miss` authoritative.
    owner: Weak<MapRef>,
    pos: HashMap<MapKey, usize, FnvBuild>,
    /// False when some entry key has no hashable identity; the map is then
    /// served by the linear scan.
    complete: bool,
    /// Vector length the index describes (cheap staleness check).
    len: usize,
}

thread_local! {
    static MAP_INDEX: RefCell<HashMap<usize, MapIndex, FnvBuild>> =
        RefCell::new(HashMap::default());
}

#[inline(always)]
fn map_addr(cell: &RefCell<Vec<(Value, Value)>>) -> usize {
    cell as *const RefCell<Vec<(Value, Value)>> as usize
}

const TWO63: f64 = 9223372036854775808.0;

/// True when `i` and `i as f64` round-trip exactly, so `Int(i)` can only be
/// `eq_value`-equal to floats that normalize to the same integer.
#[inline]
fn int_is_exact(i: i64) -> bool {
    let f = i as f64;
    f >= -TWO63 && f < TWO63 && f as i64 == i
}

/// Canonical hashable identity of `k`, or `None` when only deep linear
/// equality can decide (arrays, maps, ranges, functions, builtins, NaNs, and
/// numbers whose equality class spans values the index cannot unify).
#[inline]
fn map_key(k: &Value) -> Option<MapKey> {
    match k.tag {
        Tag::Nil => Some(MapKey::Nil),
        Tag::Bool => Some(MapKey::Bool(k.payload != 0)),
        Tag::Int => {
            let i = k.payload as i64;
            if int_is_exact(i) {
                Some(MapKey::Int(i))
            } else {
                None
            }
        }
        Tag::Float => {
            let x = f64::from_bits(k.payload);
            if x.is_nan() {
                return None;
            }
            if x == 0.0 {
                // ±0.0 are equal to each other and to Int(0).
                return Some(MapKey::Int(0));
            }
            if x.is_finite() && x == x.trunc() && x >= -TWO63 && x < TWO63 {
                let i = x as i64;
                if i as f64 == x {
                    return Some(MapKey::Int(i));
                }
            }
            // Non-integral (or unrepresentable) values: bit equality is value
            // equality for every non-NaN float that is not ±0.
            Some(MapKey::Float(x.to_bits()))
        }
        Tag::Str => k.as_str().map(MapKey::Str),
        _ => None,
    }
}

/// Inline fast path for the small-map linear scan: decides the common
/// scalar comparisons without entering the recursive [`Value::eq_value`].
/// It falls back to `eq_value` whenever the answer is not obvious, so its
/// result is always exactly `eq_value`'s.
#[inline(always)]
fn key_eq(a: &Value, b: &Value) -> bool {
    if a.tag == b.tag {
        match a.tag {
            Tag::Nil => return true,
            Tag::Bool | Tag::Int | Tag::Function | Tag::Builtin => {
                return a.payload == b.payload;
            }
            Tag::Float => return f64::from_bits(a.payload) == f64::from_bits(b.payload),
            Tag::Str => unsafe {
                // Pointer equality is a cheap, exact short-circuit.
                return a.payload == b.payload
                    || *str_ref_raw(a.payload) == *str_ref_raw(b.payload);
            },
            _ => return a.eq_value(b),
        }
    }
    // Cross-type numeric equality (Int vs Float) and every other mismatch
    // are decided by the general routine.
    a.eq_value(b)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Probe {
    Hit(usize),
    /// Authoritative absence: the index is complete and describes this map.
    Miss,
    /// The map has unhashable keys; use the linear scan.
    Incomplete,
    /// No index (or a stale one was discarded).
    NotIndexed,
}

fn probe_index(addr: usize, len: usize, key: &MapKey) -> Probe {
    MAP_INDEX.with(|t| {
        let mut t = t.borrow_mut();
        let (stale, incomplete, hit) = match t.get(&addr) {
            None => return Probe::NotIndexed,
            // `owner` keeps the header alive, so a successful upgrade proves
            // this is the very map the index was built for.
            Some(ix) => (
                ix.owner.upgrade().is_none() || ix.len != len,
                !ix.complete,
                ix.pos.get(key).copied(),
            ),
        };
        if stale {
            t.remove(&addr);
            return Probe::NotIndexed;
        }
        if incomplete {
            return Probe::Incomplete;
        }
        match hit {
            Some(p) if p < len => Probe::Hit(p),
            Some(_) => Probe::NotIndexed,
            None => Probe::Miss,
        }
    })
}

/// Weak handle for `cell` without claiming ownership: the cell lives inside
/// an `Rc` by the `MapRef` invariant, so its address is a valid allocation.
fn weak_for(cell: &RefCell<Vec<(Value, Value)>>) -> Weak<MapRef> {
    unsafe {
        let ptr = cell as *const RefCell<Vec<(Value, Value)>>;
        Rc::increment_strong_count(ptr);
        let rc = Rc::from_raw(ptr);
        let w = Rc::downgrade(&rc);
        // Balance the temporary strong count; the weak count keeps the
        // header (and therefore the address) reserved.
        drop(rc);
        w
    }
}

/// (Re)build the index for `addr` from the authoritative pair vector.
fn build_index(addr: usize, cell: &RefCell<Vec<(Value, Value)>>, pairs: &[(Value, Value)]) {
    let mut pos: HashMap<MapKey, usize, FnvBuild> = HashMap::default();
    let mut complete = true;
    for (i, (k, _)) in pairs.iter().enumerate() {
        match map_key(k) {
            // First occurrence wins: the linear scan finds the earliest match.
            Some(kr) => {
                pos.entry(kr).or_insert(i);
            }
            None => complete = false,
        }
    }
    let owner = weak_for(cell);
    MAP_INDEX.with(|t| {
        let mut t = t.borrow_mut();
        if t.len() >= MAX_INDEXED_MAPS {
            t.clear();
        }
        t.insert(addr, MapIndex { owner, pos, complete, len: pairs.len() });
    });
}

/// Record a push of `key` at position `len_before` without rehashing.
fn index_note_push(addr: usize, len_before: usize, key: Option<&MapKey>) {
    MAP_INDEX.with(|t| {
        let mut t = t.borrow_mut();
        if let Some(ix) = t.get_mut(&addr) {
            if ix.len == len_before {
                ix.len = len_before + 1;
                match key {
                    Some(k) if ix.complete => {
                        ix.pos.insert(k.clone(), len_before);
                    }
                    Some(_) => {}
                    None => ix.complete = false,
                }
            } else {
                t.remove(&addr);
            }
        }
    });
}

fn index_remove(addr: usize) {
    MAP_INDEX.with(|t| {
        t.borrow_mut().remove(&addr);
    });
}

fn index_replace(addr: usize, cell: &RefCell<Vec<(Value, Value)>>, pairs: &[(Value, Value)]) {
    if pairs.len() > SMALL_MAP {
        build_index(addr, cell, pairs);
    } else {
        index_remove(addr);
    }
}

/// Look up `key` in a map (by deep `eq_value`); returns a clone of the value.
pub fn map_get(m: &Rc<RefCell<Vec<(Value, Value)>>>, key: &Value) -> Option<Value> {
    map_get_cell(m, key)
}

/// Insert or update `key` (update keeps the original insertion position).
pub fn map_set(m: &Rc<RefCell<Vec<(Value, Value)>>>, key: Value, val: Value) {
    map_set_cell(m, key, val)
}

/// Remove `key`; returns the previous value when the key was present.
pub fn map_del(m: &Rc<RefCell<Vec<(Value, Value)>>>, key: &Value) -> Option<Value> {
    map_del_cell(m, key)
}

/// Borrowed-cell variants used by the VM hot path (no `Rc` churn).
#[inline]
pub fn map_get_cell(cell: &RefCell<Vec<(Value, Value)>>, key: &Value) -> Option<Value> {
    let pairs = cell.borrow();
    let len = pairs.len();
    if len > SMALL_MAP {
        let addr = map_addr(cell);
        let kr = map_key(key);
        if let Some(k) = kr.as_ref() {
            match probe_index(addr, len, k) {
                Probe::Hit(p) => {
                    if pairs.get(p).map_or(false, |(k2, _)| key_eq(k2, key)) {
                        return Some(pairs[p].1.clone());
                    }
                    index_remove(addr);
                }
                Probe::Miss => return None,
                Probe::Incomplete => {}
                Probe::NotIndexed => build_index(addr, cell, &pairs),
            }
            // A hashable key over a freshly built index: one more probe is
            // cheap and turns the first lookup of an externally built map
            // into O(1).
            if let Probe::Hit(p) = probe_index(addr, len, k) {
                if pairs.get(p).map_or(false, |(k2, _)| key_eq(k2, key)) {
                    return Some(pairs[p].1.clone());
                }
            }
        }
    }
    pairs
        .iter()
        .find(|(k2, _)| key_eq(k2, key))
        .map(|(_, v)| v.clone())
}

#[inline]
pub fn map_set_cell(cell: &RefCell<Vec<(Value, Value)>>, key: Value, val: Value) {
    let addr = map_addr(cell);
    let mut pairs = cell.borrow_mut();
    let len = pairs.len();
    let kr = map_key(&key);
    if len > SMALL_MAP {
        if let Some(k) = kr.as_ref() {
            match probe_index(addr, len, k) {
                Probe::Hit(p) => {
                    if pairs.get(p).map_or(false, |(k2, _)| key_eq(k2, &key)) {
                        pairs[p].1 = val;
                        return;
                    }
                    index_remove(addr);
                }
                Probe::Miss => {
                    pairs.push((key, val));
                    index_note_push(addr, len, Some(k));
                    return;
                }
                Probe::Incomplete => {}
                Probe::NotIndexed => build_index(addr, cell, &pairs),
            }
        }
    }
    for (k2, v2) in pairs.iter_mut() {
        if key_eq(k2, &key) {
            *v2 = val;
            return;
        }
    }
    pairs.push((key, val));
    index_note_push(addr, len, kr.as_ref());
}

#[inline]
pub fn map_del_cell(cell: &RefCell<Vec<(Value, Value)>>, key: &Value) -> Option<Value> {
    let addr = map_addr(cell);
    let mut pairs = cell.borrow_mut();
    let len = pairs.len();
    if len > SMALL_MAP {
        if let Some(k) = map_key(key) {
            match probe_index(addr, len, &k) {
                Probe::Hit(p) => {
                    if pairs.get(p).map_or(false, |(k2, _)| key_eq(k2, key)) {
                        let (_, v) = pairs.remove(p);
                        index_replace(addr, cell, &pairs);
                        return Some(v);
                    }
                    index_remove(addr);
                }
                Probe::Miss => return None,
                Probe::Incomplete => {}
                Probe::NotIndexed => build_index(addr, cell, &pairs),
            }
        }
    }
    let pos = pairs.iter().position(|(k2, _)| key_eq(k2, key))?;
    let (_, v) = pairs.remove(pos);
    index_replace(addr, cell, &pairs);
    Some(v)
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.display())
    }
}

// ---------------------------------------------------------------------------
// cycle collection
// ---------------------------------------------------------------------------
//
// `Rc` cannot reclaim reference cycles: an array that contains itself (or a
// map holding an array that holds the map) keeps its own strong count above
// zero forever. This section adds a mark-sweep collector for exactly those
// cycles, without changing any observable `Value` behaviour.
//
// Registry
//   Every heap container (array or map) registers by address when a `Value`
//   wraps it, and unregisters when its last strong owner is released. Each
//   entry carries a `Weak` handle: `upgrade()` is an authoritative liveness
//   test, so a recycled address can never be mistaken for a live object
//   (dead entries are pruned on the next sweep). Strings and ranges are not
//   tracked: they are leaves and cannot participate in a cycle.
//
// Sweep (trial deletion)
//   1. Snapshot the candidate set.
//   2. Count the references that come from *inside* the set.
//   3. An object whose strong count exceeds its internal references is
//      referenced from outside the set (VM stack, globals, Rust locals,
//      caller roots): it is a root. Mark everything reachable from roots.
//   4. Unmarked objects can only be reached from each other: they are
//      unreachable cycles. Pin them, clear their contents, and let `Rc`
//      free them.
//
// The sweep is conservative: if a container is mutably borrowed while the
// graph is read, the whole sweep aborts and frees nothing. It never frees an
// object reachable from outside the candidate set, and it never touches the
// contents of a reachable object.
//
// `Value` is `!Send`/`!Sync`, so the graph never crosses a thread and the
// registry is thread-local: no locking, no global state.

/// Default base allocation count that triggers an automatic sweep.
const GC_THRESHOLD: usize = 10_000;

/// Effective base allocation count: `NOVA_GC_THRESHOLD` when set to a valid
/// integer (clamped to >= 100), else [`GC_THRESHOLD`].
fn gc_threshold() -> usize {
    static OVERRIDE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        std::env::var("NOVA_GC_THRESHOLD")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|n| n.max(100))
            .unwrap_or(GC_THRESHOLD)
    })
}

/// Kind of tracked heap container. Only arrays and maps hold `Value`s, so
/// only they can form cycles; strings and ranges are leaves.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum GcKind {
    Array,
    Map,
}

/// Liveness proof for one tracked allocation: a weak handle to it. While the
/// handle exists the allocation header cannot be freed, so the recorded
/// address cannot be recycled, and `upgrade()` is an authoritative liveness
/// test (it returns `None` once the value is gone).
enum GcOwner {
    Array(Weak<RefCell<ArrayKind>>),
    Map(Weak<MapRef>),
}

impl GcOwner {
    #[inline]
    fn alive(&self) -> bool {
        match self {
            GcOwner::Array(w) => w.upgrade().is_some(),
            GcOwner::Map(w) => w.upgrade().is_some(),
        }
    }
}

struct GcSlot {
    kind: GcKind,
    owner: GcOwner,
}

struct GcState {
    /// Live tracked containers, keyed by allocation address.
    live: HashMap<usize, GcSlot, FnvBuild>,
    /// Objects reclaimed by cycle collection so far (cumulative).
    collected: usize,
    /// Allocation count that triggers the next automatic sweep.
    threshold: usize,
    /// Floor for `threshold` when it is recomputed after a sweep.
    base: usize,
    /// Re-entrancy guard: a sweep never triggers a nested sweep.
    in_gc: bool,
}

thread_local! {
    static GC: RefCell<GcState> = RefCell::new(GcState {
        live: HashMap::default(),
        collected: 0,
        threshold: gc_threshold(),
        base: gc_threshold(),
        in_gc: false,
    });
}

/// Record a container allocation. Called by the `Value::Array` / `Value::Map`
/// constructors.
#[inline]
fn gc_register(addr: usize, kind: GcKind, owner: GcOwner) {
    let sweep = GC.with(|g| {
        let mut g = g.borrow_mut();
        g.live.insert(addr, GcSlot { kind, owner });
        !g.in_gc && g.live.len() > g.threshold
    });
    if sweep {
        // No VM roots are visible from here; references held outside the
        // candidate set are discovered from the strong counts instead.
        collect_cycles(&[]);
    }
}

/// Forget a container whose last strong owner is being released.
#[inline]
fn gc_unregister(addr: usize) {
    GC.with(|g| {
        let mut g = g.borrow_mut();
        g.live.remove(&addr);
        // Large teardown: lower the trigger again so cycles accumulated
        // after it do not wait for the old (much larger) threshold.
        if g.live.len() < g.base {
            g.threshold = g.base;
        }
    });
}

/// The tracked address and kind of a container value.
#[inline(always)]
fn container_addr(v: &Value) -> Option<(usize, GcKind)> {
    match v.tag {
        Tag::Array => Some((v.payload as usize, GcKind::Array)),
        Tag::Map => Some((v.payload as usize, GcKind::Map)),
        _ => None,
    }
}

/// Visit every container child of `addr` (array elements; map keys and
/// values). Returns `false` when the cell cannot be borrowed right now.
fn gc_visit_children(addr: usize, kind: GcKind, mut visit: impl FnMut(usize, GcKind)) -> bool {
    match kind {
        GcKind::Array => {
            let cell = unsafe { &*(addr as *const RefCell<ArrayKind>) };
            match cell.try_borrow() {
                Ok(kind) => match &*kind {
                    ArrayKind::Empty | ArrayKind::Ints(_) | ArrayKind::Floats(_) => true,
                    ArrayKind::Boxed(rc) => match rc.try_borrow() {
                        Ok(children) => {
                            for v in children.iter() {
                                if let Some((child, ckind)) = container_addr(v) {
                                    visit(child, ckind);
                                }
                            }
                            true
                        }
                        Err(_) => false,
                    },
                },
                Err(_) => false,
            }
        }
        GcKind::Map => {
            let cell = unsafe { &*(addr as *const MapRef) };
            match cell.try_borrow() {
                Ok(pairs) => {
                    for (k, v) in pairs.iter() {
                        if let Some((child, ckind)) = container_addr(k) {
                            visit(child, ckind);
                        }
                        if let Some((child, ckind)) = container_addr(v) {
                            visit(child, ckind);
                        }
                    }
                    true
                }
                Err(_) => false,
            }
        }
    }
}

/// Strong owners of `addr`, observed without taking (or releasing) one.
/// Only valid while the allocation is live, which the registry guarantees.
#[inline]
unsafe fn gc_strong_count(addr: usize, kind: GcKind) -> usize {
    match kind {
        GcKind::Array => {
            let rc = std::mem::ManuallyDrop::new(Rc::from_raw(addr as *const RefCell<ArrayKind>));
            Rc::strong_count(&rc)
        }
        GcKind::Map => {
            let rc = std::mem::ManuallyDrop::new(Rc::from_raw(addr as *const MapRef));
            Rc::strong_count(&rc)
        }
    }
}

/// Run a cycle-collection sweep. `roots` are values the caller knows are
/// reachable right now (VM stack, globals, frames); they are marked in
/// addition to every object the reference counts already show as externally
/// owned, so an empty slice is safe too. Returns the number of containers
/// reclaimed.
pub fn collect_cycles(roots: &[Value]) -> usize {
    let nested = GC.with(|g| {
        let mut g = g.borrow_mut();
        if g.in_gc {
            true
        } else {
            g.in_gc = true;
            false
        }
    });
    if nested {
        return 0;
    }
    let outcome = gc_collect_inner(roots);
    GC.with(|g| {
        let mut g = g.borrow_mut();
        g.in_gc = false;
        if let Some(freed) = outcome {
            g.collected += freed;
        }
        // Grow the trigger geometrically: repeated sweeps stay amortised
        // O(1) per allocation while a large live set persists, and an
        // aborted sweep backs off instead of retrying at every allocation.
        g.threshold = (g.live.len() * 2).max(g.base);
    });
    outcome.unwrap_or(0)
}

/// The sweep itself. `None` means it aborted (nothing was freed); `Some(n)`
/// is the number of containers reclaimed.
fn gc_collect_inner(roots: &[Value]) -> Option<usize> {
    // ---- 1. snapshot the candidate set, pruning dead entries ----
    let mut candidates: HashMap<usize, GcKind, FnvBuild> = HashMap::default();
    GC.with(|g| {
        let mut g = g.borrow_mut();
        g.live.retain(|_, slot| slot.owner.alive());
        candidates.reserve(g.live.len());
        for (addr, slot) in g.live.iter() {
            candidates.insert(*addr, slot.kind);
        }
    });
    if candidates.is_empty() {
        return Some(0);
    }

    // ---- 2. count references from inside the candidate set ----
    // `strong - internal` is then the number of owners outside it.
    let mut internal: HashMap<usize, usize, FnvBuild> = HashMap::default();
    for (addr, kind) in candidates.iter() {
        let ok = gc_visit_children(*addr, *kind, |child, _| {
            if candidates.contains_key(&child) {
                *internal.entry(child).or_insert(0) += 1;
            }
        });
        if !ok {
            // A container is mutably borrowed right now: any guess about its
            // children could free a reachable object, so free nothing.
            return None;
        }
    }

    // ---- 3. mark everything reachable from a root ----
    let mut visited: HashSet<usize, FnvBuild> = HashSet::default();
    let mut stack: Vec<(usize, GcKind)> = Vec::new();
    for (addr, kind) in candidates.iter() {
        let strong = unsafe { gc_strong_count(*addr, *kind) };
        if strong > internal.get(addr).copied().unwrap_or(0) {
            stack.push((*addr, *kind));
        }
    }
    for r in roots {
        if let Some((addr, kind)) = container_addr(r) {
            // Declared roots are traversed even if unregistered.
            stack.push((addr, kind));
        }
    }
    while let Some((addr, kind)) = stack.pop() {
        if !visited.insert(addr) {
            continue;
        }
        if !gc_visit_children(addr, kind, |child, ckind| stack.push((child, ckind))) {
            return None;
        }
    }

    // ---- 4. free the unmarked remainder: unreachable cycles ----
    let dead: Vec<(usize, GcKind)> = candidates
        .iter()
        .filter(|(addr, _)| !visited.contains(addr))
        .map(|(addr, kind)| (*addr, *kind))
        .collect();
    if dead.is_empty() {
        return Some(0);
    }
    Some(gc_free(&dead))
}

/// Clear the contents of every dead object so `Rc` can reclaim it.
fn gc_free(dead: &[(usize, GcKind)]) -> usize {
    enum Pin {
        Array(Rc<RefCell<ArrayKind>>),
        Map(Rc<MapRef>),
    }

    // Pin every dead object before clearing any of them: draining one
    // object's contents may drop the last ordinary reference to another, and
    // the pin keeps the object (and its address) valid until its own
    // contents have been drained too.
    let mut pins: Vec<(usize, Pin)> = Vec::with_capacity(dead.len());
    for (addr, kind) in dead {
        unsafe {
            match kind {
                GcKind::Array => {
                    let p = *addr as *const RefCell<ArrayKind>;
                    Rc::increment_strong_count(p);
                    pins.push((*addr, Pin::Array(Rc::from_raw(p))));
                }
                GcKind::Map => {
                    let p = *addr as *const MapRef;
                    Rc::increment_strong_count(p);
                    pins.push((*addr, Pin::Map(Rc::from_raw(p))));
                }
            }
        }
    }

    let mut worklist: Vec<Value> = Vec::new();
    let mut freed = 0;
    for (addr, pin) in pins.iter() {
        match pin {
            Pin::Array(rc) => {
                if let Ok(mut kind) = rc.try_borrow_mut() {
                    if let ArrayKind::Boxed(inner) = &*kind {
                        if let Ok(mut cell) = inner.try_borrow_mut() {
                            worklist.extend(cell.drain(..));
                        } else {
                            continue;
                        }
                    }
                    gc_unregister(*addr);
                    *kind = ArrayKind::Empty;
                    freed += 1;
                }
            }
            Pin::Map(rc) => {
                if let Ok(mut cell) = rc.try_borrow_mut() {
                    gc_unregister(*addr);
                    index_remove(*addr);
                    for (k, v) in cell.drain(..) {
                        worklist.push(k);
                        worklist.push(v);
                    }
                    freed += 1;
                }
            }
        }
    }
    // Release the drained children iteratively, then the pins themselves.
    drain_nested(worklist);
    drop(pins);
    freed
}

/// Compute live heap bytes reachable from `roots`, deduplicating shared `Rc`
/// allocations. Inline scalars, functions, and builtins contribute 0 bytes.
pub fn live_bytes(roots: &[&[Value]]) -> usize {
    let mut seen: HashSet<usize, FnvBuild> = HashSet::default();
    let mut total: usize = 0;
    let mut worklist: Vec<Value> = Vec::new();
    for slice in roots {
        for v in *slice {
            if matches!(v.tag, Tag::Str | Tag::Array | Tag::Map | Tag::Range) {
                worklist.push(v.clone());
            }
        }
    }
    while let Some(v) = worklist.pop() {
        match v.tag {
            Tag::Str => {
                if seen.insert(v.payload as usize) {
                    if let Some(s) = v.as_str_ref() {
                        total = total
                            .saturating_add(std::mem::size_of::<String>() + s.len());
                    }
                }
            }
            Tag::Array => {
                if let Some(arr) = v.as_fast_array() {
                    let addr = arr as *const RefCell<ArrayKind> as usize;
                    if seen.insert(addr) {
                        total = total.saturating_add(std::mem::size_of::<RefCell<ArrayKind>>());
                        if let Ok(kind) = arr.try_borrow() {
                            match &*kind {
                                ArrayKind::Empty => {}
                                ArrayKind::Ints(xs) => {
                                    total = total.saturating_add(
                                        xs.capacity() * std::mem::size_of::<i64>(),
                                    );
                                }
                                ArrayKind::Floats(xs) => {
                                    total = total.saturating_add(
                                        xs.capacity() * std::mem::size_of::<f64>(),
                                    );
                                }
                                ArrayKind::Boxed(rc) => {
                                    if let Ok(vec) = rc.try_borrow() {
                                        total = total.saturating_add(
                                            std::mem::size_of::<RefCell<Vec<Value>>>()
                                                + vec.capacity() * std::mem::size_of::<Value>(),
                                        );
                                        for item in vec.iter() {
                                            if matches!(
                                                item.tag,
                                                Tag::Str | Tag::Array | Tag::Map | Tag::Range
                                            ) {
                                                worklist.push(item.clone());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Tag::Map => {
                if let Some(m) = v.as_map_cell() {
                    let addr = m as *const RefCell<Vec<(Value, Value)>> as usize;
                    if seen.insert(addr) {
                        if let Ok(pairs) = m.try_borrow() {
                            total = total.saturating_add(
                                std::mem::size_of::<RefCell<Vec<(Value, Value)>>>()
                                    + pairs.capacity() * std::mem::size_of::<(Value, Value)>(),
                            );
                            for (k, val) in pairs.iter() {
                                if matches!(
                                    k.tag,
                                    Tag::Str | Tag::Array | Tag::Map | Tag::Range
                                ) {
                                    worklist.push(k.clone());
                                }
                                if matches!(
                                    val.tag,
                                    Tag::Str | Tag::Array | Tag::Map | Tag::Range
                                ) {
                                    worklist.push(val.clone());
                                }
                            }
                        }
                    }
                }
            }
            Tag::Range => {
                if seen.insert(v.payload as usize) {
                    total = total.saturating_add(std::mem::size_of::<(i64, i64)>());
                }
            }
            _ => {}
        }
    }
    total
}

/// Cycle-collector counters: `(live tracked allocations, objects reclaimed so
/// far)`. The first number counts every array/map whose storage still exists,
/// including garbage no sweep has reached yet; the second is cumulative over
/// the life of the thread.
// Public API for embedders and the VM; the binary's private module copy has
// no caller until the VM hooks the collector up.
#[allow(dead_code)]
pub fn gc_stats() -> (usize, usize) {
    GC.with(|g| {
        let g = g.borrow();
        (g.live.len(), g.collected)
    })
}

/// Test hook: lower (or restore) the automatic sweep trigger.
#[cfg(test)]
fn gc_set_threshold(base: usize) {
    GC.with(|g| {
        let mut g = g.borrow_mut();
        g.base = base;
        g.threshold = base;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(x: &str) -> Value {
        Value::Str(Rc::new(x.to_string()))
    }

    #[test]
    fn map_basic_display_and_type() {
        let m = Value::map();
        assert_eq!(m.type_name(), "map");
        assert_eq!(m.display(), "{}");
        assert!(m.truthy());
        let rc = m.as_map().unwrap();
        map_set(&rc, s("a"), Value::Int(1));
        map_set(&rc, s("b"), Value::Array(Rc::new(RefCell::new(vec![
            Value::Int(2),
            Value::Int(3),
        ]))));
        assert_eq!(m.display(), "{\"a\": 1, \"b\": [2, 3]}");
        // non-string keys display raw
        map_set(&rc, Value::Int(7), Value::Bool(true));
        assert_eq!(m.display(), "{\"a\": 1, \"b\": [2, 3], 7: true}");
    }

    #[test]
    fn map_update_delete_and_order() {
        let m = Value::map();
        let rc = m.as_map().unwrap();
        map_set(&rc, s("x"), Value::Int(1));
        map_set(&rc, s("y"), Value::Int(2));
        map_set(&rc, s("x"), Value::Int(9)); // update in place
        assert_eq!(m.display(), "{\"x\": 9, \"y\": 2}");
        assert_eq!(map_get(&rc, &s("x")).and_then(|v| v.as_int()), Some(9));
        assert!(map_get(&rc, &s("z")).is_none());
        assert_eq!(map_del(&rc, &s("y")).and_then(|v| v.as_int()), Some(2));
        assert!(map_del(&rc, &s("y")).is_none());
        assert_eq!(m.display(), "{\"x\": 9}");
        let _ = rc;
    }

    #[test]
    fn map_equality_is_deep_and_order_insensitive() {
        let a = Value::map();
        let b = Value::map();
        let ar = a.as_map().unwrap();
        let br = b.as_map().unwrap();
        map_set(&ar, s("k1"), Value::Int(1));
        map_set(&ar, s("k2"), Value::Array(Rc::new(RefCell::new(vec![Value::Int(2)]))));
        map_set(&br, s("k2"), Value::Array(Rc::new(RefCell::new(vec![Value::Int(2)]))));
        map_set(&br, s("k1"), Value::Int(1));
        assert!(a.eq_value(&b));
        assert!(a.eq_value(&a));
        map_set(&br, s("k1"), Value::Int(5));
        assert!(!a.eq_value(&b));
        assert!(!a.eq_value(&Value::Array(Rc::new(RefCell::new(vec![])))));
    }

    #[test]
    fn map_clone_shares_storage() {
        let m = Value::map();
        let m2 = m.clone();
        {
            let rc = m.as_map().unwrap();
            map_set(&rc, s("a"), Value::Int(1));
        }
        let rc2 = m2.as_map().unwrap();
        assert_eq!(map_get(&rc2, &s("a")).unwrap().as_int(), Some(1));
        drop(m2);
        let rc3 = m.as_map().unwrap();
        assert_eq!(map_get(&rc3, &s("a")).unwrap().as_int(), Some(1));
    }

    // --- recursion hardening ------------------------------------------------

    /// `depth` nested single-element arrays around an empty array.
    fn nested_array(depth: usize) -> Value {
        let mut v = Value::Array(Rc::new(RefCell::new(Vec::new())));
        for _ in 0..depth {
            v = Value::Array(Rc::new(RefCell::new(vec![v])));
        }
        v
    }

    #[test]
    fn display_is_depth_limited() {
        let deep = nested_array(MAX_DISPLAY_DEPTH + 50).display();
        assert_eq!(
            deep,
            format!(
                "{}...{}",
                "[".repeat(MAX_DISPLAY_DEPTH),
                "]".repeat(MAX_DISPLAY_DEPTH)
            )
        );
        // Shallow values keep their exact old formatting.
        assert_eq!(nested_array(3).display(), "[[[[]]]]");
    }

    #[test]
    fn map_display_is_depth_limited() {
        let mut v = Value::Int(1);
        for _ in 0..MAX_DISPLAY_DEPTH + 5 {
            let m = Value::map();
            let rc = m.as_map().unwrap();
            map_set(&rc, s("k"), v);
            v = m;
        }
        let out = v.display();
        assert!(out.contains("..."), "deep map display must truncate: {}", out);
        assert_eq!(out.matches("\"k\"").count(), MAX_DISPLAY_DEPTH);
    }

    #[test]
    fn eq_is_depth_limited_but_identity_short_circuits() {
        let a = nested_array(MAX_EQ_DEPTH + 20);
        let b = nested_array(MAX_EQ_DEPTH + 20);
        assert!(
            !a.eq_value(&b),
            "distinct allocations beyond the cap compare unequal"
        );
        assert!(a.eq_value(&a), "pointer identity still holds at any depth");
        assert!(
            nested_array(3).eq_value(&nested_array(3)),
            "shallow deep-equality is unchanged"
        );
        // A shared deep child compares by identity, so wrappers still match.
        let wa = Value::Array(Rc::new(RefCell::new(vec![a.clone()])));
        let wb = Value::Array(Rc::new(RefCell::new(vec![a])));
        assert!(wa.eq_value(&wb));
    }

    #[test]
    fn drop_respects_shared_handles() {
        let shared = Value::Array(Rc::new(RefCell::new(vec![Value::Int(1)])));
        let outer = Value::Array(Rc::new(RefCell::new(vec![
            shared.clone(),
            shared.clone(),
        ])));
        drop(outer);
        assert_eq!(shared.display(), "[1]");
        assert_eq!(shared.as_array().unwrap().borrow().len(), 1);
        drop(shared);
    }

    #[test]
    fn deep_nested_drop_is_iterative() {
        // Recursive Drop would overflow the test thread stack at this depth.
        let mut v = Value::Array(Rc::new(RefCell::new(Vec::new())));
        for _ in 0..100_000 {
            v = Value::Array(Rc::new(RefCell::new(vec![v])));
        }
        drop(v);
    }

    #[test]
    fn deep_mixed_map_drop_is_iterative() {
        let mut v = Value::Int(0);
        for i in 0..50_000 {
            if i % 2 == 0 {
                v = Value::Array(Rc::new(RefCell::new(vec![v])));
            } else {
                let m = Value::map();
                let rc = m.as_map().unwrap();
                map_set(&rc, s("k"), v);
                v = m;
            }
        }
        drop(v);
    }

    // --- cycle collection ---------------------------------------------------

    fn array(items: Vec<Value>) -> Value {
        Value::Array(Rc::new(RefCell::new(items)))
    }

    /// An array that contains itself: after the last external handle is
    /// dropped this is one unreachable cycle.
    fn self_cycle_array() -> Value {
        let a = array(Vec::new());
        let cell = a.as_array().unwrap();
        cell.borrow_mut().push(a.clone());
        drop(cell);
        a
    }

    fn addr_of(v: &Value) -> Option<usize> {
        container_addr(v).map(|(addr, _)| addr)
    }

    fn children_of(v: &Value) -> Vec<Value> {
        match v.tag {
            Tag::Array => v
                .as_fast_array()
                .map(|c| match &*c.borrow() {
                    ArrayKind::Empty => Vec::new(),
                    ArrayKind::Ints(xs) => xs.iter().copied().map(Value::Int).collect(),
                    ArrayKind::Floats(xs) => xs.iter().copied().map(Value::Float).collect(),
                    ArrayKind::Boxed(rc) => rc.borrow().clone(),
                })
                .unwrap_or_default(),
            Tag::Map => v
                .as_map_cell()
                .map(|c| {
                    c.borrow()
                        .iter()
                        .flat_map(|(k, val)| [k.clone(), val.clone()])
                        .collect()
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    /// Addresses of every container reachable from `roots`.
    fn reachable_set(roots: &[Value]) -> HashSet<usize> {
        let mut seen = HashSet::new();
        let mut stack: Vec<Value> = roots.to_vec();
        while let Some(v) = stack.pop() {
            if let Some(addr) = addr_of(&v) {
                if seen.insert(addr) {
                    stack.extend(children_of(&v));
                }
            }
        }
        seen
    }

    fn push_child(parent: &mut Value, child: Value) {
        match parent.tag {
            Tag::Array => parent.as_array().unwrap().borrow_mut().push(child),
            Tag::Map => {
                let i = parent.as_map().unwrap().borrow().len() as i64;
                map_set(&parent.as_map().unwrap(), Value::Int(i), child);
            }
            _ => unreachable!("test nodes are always containers"),
        }
    }

    #[test]
    fn gc_collects_self_referential_array() {
        let (live0, _) = gc_stats();
        let a = self_cycle_array();
        let (live1, coll1) = gc_stats();
        assert_eq!(live1, live0 + 1, "the cycle is one tracked allocation");
        // While `a` is live the cycle is reachable: the sweep must keep it.
        assert_eq!(collect_cycles(&[a.clone()]), 0);
        assert_eq!(gc_stats(), (live1, coll1));

        // Drop the last external handle: only the cycle itself remains.
        drop(a);
        let freed = collect_cycles(&[]);
        let (live2, coll2) = gc_stats();
        println!(
            "self-cycle array: live {live1} -> {live2}, collected {coll1} -> {coll2}, freed {freed}"
        );
        assert_eq!(freed, 1);
        assert_eq!(live2, live0);
        assert_eq!(coll2, coll1 + 1);
    }

    #[test]
    fn gc_collects_self_referential_map() {
        let (live0, coll0) = gc_stats();
        let m = Value::map();
        let rc = m.as_map().unwrap();
        map_set(&rc, s("self"), m.clone());
        drop(rc);
        let (live_cycle, _) = gc_stats();
        assert_eq!(
            collect_cycles(&[m.clone()]),
            0,
            "reachable map cycle must survive"
        );
        drop(m);
        assert_eq!(collect_cycles(&[]), 1);
        let (live, coll) = gc_stats();
        println!("self-cycle map: live {live_cycle} -> {live}, collected {coll0} -> {coll}, freed 1");
        assert_eq!(live, live0);
        assert_eq!(coll, coll0 + 1);
    }

    #[test]
    fn gc_collects_mutual_array_map_cycle() {
        let a = array(Vec::new());
        let m = Value::map();
        a.as_array().unwrap().borrow_mut().push(m.clone());
        map_set(&m.as_map().unwrap(), s("a"), a.clone());
        drop(a);
        drop(m);
        assert_eq!(collect_cycles(&[]), 2);
        assert_eq!(collect_cycles(&[]), 0, "second sweep has nothing left");
    }

    #[test]
    fn gc_keeps_cycle_reachable_from_external_container() {
        let cycle = self_cycle_array();
        let holder = array(vec![cycle.clone()]);
        drop(cycle);
        let before = gc_stats();
        assert_eq!(collect_cycles(&[]), 0);
        assert_eq!(gc_stats(), before);
        {
            // The reachable cycle is intact and usable.
            let inner = holder.as_array().unwrap().borrow()[0].clone();
            assert_eq!(inner.as_array().unwrap().borrow().len(), 1);
        }
        drop(holder);
        assert_eq!(collect_cycles(&[]), 1);
        assert_eq!(gc_stats().0, 0);
    }

    #[test]
    fn gc_aborts_while_a_container_is_borrowed() {
        let dead = self_cycle_array();
        drop(dead); // now unreachable garbage
        let busy = array(vec![Value::Int(1)]);
        let busy_rc = busy.as_array().unwrap();
        let guard = busy_rc.borrow_mut();
        let before = gc_stats();
        assert_eq!(collect_cycles(&[]), 0, "sweep must abort while a cell is borrowed");
        assert_eq!(gc_stats(), before, "an aborted sweep frees nothing");
        drop(guard);
        assert_eq!(collect_cycles(&[]), 1);
    }

    #[test]
    fn gc_large_map_cycle_clears_side_index() {
        let m = Value::map();
        let rc = m.as_map().unwrap();
        for i in 0..32 {
            map_set(&rc, Value::Int(i), Value::Int(i));
        }
        let addr = map_addr(&rc);
        assert!(
            MAP_INDEX.with(|t| t.borrow().contains_key(&addr)),
            "large map must be indexed"
        );
        map_set(&rc, s("self"), m.clone());
        drop(rc);
        drop(m);
        assert_eq!(collect_cycles(&[]), 1);
        assert!(
            !MAP_INDEX.with(|t| t.borrow().contains_key(&addr)),
            "a collected map must leave the side index"
        );
    }

    #[test]
    fn gc_collects_long_cycle_iteratively() {
        // Recursive freeing would overflow the test thread stack here.
        let n = 10_000;
        let head = array(Vec::new());
        let mut cur = head.clone();
        for _ in 0..n {
            cur = array(vec![cur]);
        }
        // Close the loop: head -> cur, so the whole chain is one cycle.
        head.as_array().unwrap().borrow_mut().push(cur.clone());
        drop(cur);
        drop(head);
        assert_eq!(collect_cycles(&[]), n + 1);
    }

    #[test]
    fn gc_auto_sweeps_past_threshold() {
        gc_set_threshold(64);
        for _ in 0..200 {
            let a = array(Vec::new());
            a.as_array().unwrap().borrow_mut().push(a.clone());
        }
        let (live, collected) = gc_stats();
        gc_set_threshold(GC_THRESHOLD);
        assert!(collected >= 150, "auto sweep collected {collected}");
        assert!(live <= 64, "auto sweep left {live} live containers");
        // Finish the leftovers so the thread-local registry is clean.
        assert_eq!(collect_cycles(&[]), live);
        assert_eq!(gc_stats().0, 0);
    }

    #[test]
    fn gc_property_random_graphs_never_free_reachable() {
        // Deterministic LCG: zero-dependency property testing.
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };
        for round in 0..100 {
            let n = 24;
            let mut nodes: Vec<Value> = (0..n)
                .map(|i| {
                    if i % 3 == 0 {
                        Value::map()
                    } else {
                        array(Vec::new())
                    }
                })
                .collect();
            // Random edges: duplicates and self loops included on purpose.
            for _ in 0..48 {
                let a = next() % n;
                let b = next() % n;
                let child = nodes[b].clone();
                push_child(&mut nodes[a], child);
            }
            // A few nodes stay externally reachable.
            let roots: Vec<Value> = (0..3).map(|_| nodes[next() % n].clone()).collect();
            let reachable = reachable_set(&roots);
            // Drop every other external handle.
            drop(nodes);
            let freed = collect_cycles(&roots);
            let survivors = reachable_set(&roots);
            assert!(
                reachable.is_subset(&survivors),
                "round {round}: a reachable container was freed"
            );
            let (live, _) = gc_stats();
            assert_eq!(
                live,
                reachable.len(),
                "round {round}: every live container must be reachable"
            );
            assert!(
                freed <= n - reachable.len(),
                "round {round}: freed {freed} of {} unreachable containers",
                n - reachable.len()
            );
            // Fixpoint: an immediate second sweep has nothing left to do.
            assert_eq!(
                collect_cycles(&roots),
                0,
                "round {round}: sweep is not a fixpoint"
            );
            // Tear the round down; reachable cycles must still be reclaimable.
            drop(roots);
            let _ = collect_cycles(&[]);
            assert_eq!(gc_stats().0, 0, "round {round}: registry not empty after teardown");
        }
    }

    #[test]
    fn fast_array_unboxed_equality_display_and_promotion() {
        let empty = Value::fast_array_empty();
        let ints = Value::fast_array_ints(vec![1, 2, 3]);
        let floats = Value::fast_array_floats(vec![1.0, 2.0, 3.0]);
        let boxed = Value::Array(Rc::new(RefCell::new(vec![
            Value::Int(1),
            Value::Float(2.0),
            Value::Int(3),
        ])));

        assert_eq!(empty.display(), "[]");
        assert_eq!(ints.display(), "[1, 2, 3]");
        assert_eq!(floats.display(), "[1, 2, 3]");
        assert!(ints.eq_value(&floats));
        assert!(floats.eq_value(&ints));
        assert!(ints.eq_value(&boxed));
        assert!(floats.eq_value(&boxed));
        assert!(empty.eq_value(&Value::Array(Rc::new(RefCell::new(vec![])))));

        // Aliased in-place materialization via as_array()
        let alias = ints.clone();
        let rc = ints.as_array().unwrap();
        rc.borrow_mut().push(Value::Int(4));
        assert_eq!(alias.display(), "[1, 2, 3, 4]");
        assert_eq!(alias.as_fast_array().unwrap().borrow().len(), 4);

        // Heterogeneous promotion via array_push_cell and array_set_index + GC cycle
        let a = Value::fast_array_empty();
        let a_alias = a.clone();
        let cell = a.as_fast_array().unwrap();
        array_push_cell(cell, Value::Int(10));
        assert!(matches!(*cell.borrow(), ArrayKind::Ints(_)));
        array_push_cell(cell, Value::Float(2.5));
        assert!(matches!(*cell.borrow(), ArrayKind::Boxed(_)));
        assert_eq!(a_alias.display(), "[10, 2.5]");

        let f_arr = Value::fast_array_floats(vec![1.5, 2.5]);
        array_set_index(f_arr.as_fast_array().unwrap(), -1, Value::Str(Rc::new("x".into()))).unwrap();
        assert_eq!(f_arr.display(), "[1.5, x]");

        // Promoted fast array can form and be collected as a cycle
        let cyc = Value::fast_array_empty();
        array_push_cell(cyc.as_fast_array().unwrap(), Value::Int(1));
        array_push_cell(cyc.as_fast_array().unwrap(), cyc.clone());
        drop(cyc);
        assert!(collect_cycles(&[]) >= 1);
    }
}
