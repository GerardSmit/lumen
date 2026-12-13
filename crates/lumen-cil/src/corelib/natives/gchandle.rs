//! GC handles: `GCHandle` and the per-type handle `RuntimeType` keeps its cache in.
//!
//! A handle is the address of a leaked word that holds a counted reference, so CoreLib's
//! `GCHandle.InternalGet` (a read through the address) works unchanged. Every handle kind is
//! strong: weak and pinned handles keep their target alive until freed.

use crate::bind::Addr;
use crate::corelib::mem;
use crate::heap::value_of_word;
use crate::objects::store;
use crate::types::Store;
use crate::value::Value;

fn new_slot(target: &Value) -> usize {
    let slot = Box::into_raw(Box::new(0usize)) as usize;
    set_slot(slot, target);
    slot
}

fn set_slot(slot: usize, target: &Value) {
    // SAFETY: `slot` is a word `new_slot` leaked; a reference store counts the new target and
    // releases the old one.
    unsafe { store(slot as *mut u8, Store::Ref, target) };
}

fn free_slot(slot: usize) {
    if slot == 0 {
        return;
    }
    set_slot(slot, &Value::Null);
    // SAFETY: `slot` came from `new_slot` and is freed once.
    drop(unsafe { Box::from_raw(slot as *mut usize) });
}

/// A dependent handle: two adjacent reference words, the target and the dependent.
fn new_pair(target: &Value, dependent: &Value) -> usize {
    let slot = Box::into_raw(Box::new([0usize; 2])) as usize;
    set_slot(slot, target);
    set_slot(slot + 8, dependent);
    slot
}

fn free_pair(slot: usize) {
    if slot == 0 {
        return;
    }
    set_slot(slot, &Value::Null);
    set_slot(slot + 8, &Value::Null);
    // SAFETY: `slot` came from `new_pair` and is freed once.
    drop(unsafe { Box::from_raw(slot as *mut [usize; 2]) });
}

fn read_slot(slot: usize) -> Value {
    // SAFETY: `slot` is a live handle word.
    unsafe { value_of_word(mem::read::<usize>(slot)) }
}

/// The object an `ObjectHandleOnStack` refers to.
fn on_stack(h: Addr) -> Value {
    if h.0 == 0 {
        return Value::Null;
    }
    // SAFETY: the struct's word is the address of a managed reference slot.
    unsafe { value_of_word(mem::read::<usize>(mem::read::<usize>(h.0))) }
}

#[lumen_bind::module(name = "gchandle")]
pub mod gchandle {
    use super::*;

    #[op(rename(cil = "System.Runtime.InteropServices.GCHandle::_InternalAlloc"))]
    pub fn alloc(target: Value, _kind: i32) -> Addr {
        Addr(new_slot(&target))
    }

    #[op(rename(cil = "QCall!GCHandle_InternalAllocWithGCTransition"))]
    pub fn alloc_slow(target: Addr, _kind: i32) -> Addr {
        Addr(new_slot(&on_stack(target)))
    }

    #[op(rename(cil = "System.Runtime.InteropServices.GCHandle::_InternalFree"))]
    pub fn free(handle: Addr) -> bool {
        free_slot(handle.0);
        true
    }

    #[op(rename(cil = "QCall!GCHandle_InternalFreeWithGCTransition"))]
    pub fn free_slow(handle: Addr) {
        free_slot(handle.0);
    }

    #[op(rename(cil = "System.Runtime.InteropServices.GCHandle::InternalSet"))]
    pub fn set(handle: Addr, target: Value) {
        set_slot(handle.0, &target);
    }

    #[op(rename(cil = "System.Runtime.InteropServices.GCHandle::InternalCompareExchange"))]
    pub fn compare_exchange(handle: Addr, value: Value, comparand: Value) -> Value {
        let old = read_slot(handle.0);
        if old.identity() == comparand.identity() {
            set_slot(handle.0, &value);
        }
        old
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalAlloc"))]
    pub fn dependent_alloc(target: Value, dependent: Value) -> Addr {
        Addr(new_pair(&target, &dependent))
    }

    #[op(rename(cil = "QCall!DependentHandle_InternalAllocWithGCTransition"))]
    pub fn dependent_alloc_slow(target: Addr, dependent: Addr) -> Addr {
        Addr(new_pair(&on_stack(target), &on_stack(dependent)))
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalFree"))]
    pub fn dependent_free(handle: Addr) -> bool {
        free_pair(handle.0);
        true
    }

    #[op(rename(cil = "QCall!DependentHandle_InternalFreeWithGCTransition"))]
    pub fn dependent_free_slow(handle: Addr) {
        free_pair(handle.0);
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalGetDependent"))]
    pub fn dependent_get(handle: Addr) -> Value {
        read_slot(handle.0 + 8)
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalGetTargetAndDependent"))]
    pub fn dependent_get_both(handle: Addr, dependent: Addr) -> Value {
        // SAFETY: `dependent` addresses a managed reference slot.
        unsafe { store(dependent.0 as *mut u8, Store::Ref, &read_slot(handle.0 + 8)) };
        read_slot(handle.0)
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalSetDependent"))]
    pub fn dependent_set(handle: Addr, dependent: Value) {
        set_slot(handle.0 + 8, &dependent);
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalSetTargetToNull"))]
    pub fn dependent_clear_target(handle: Addr) {
        set_slot(handle.0, &Value::Null);
    }

    #[op(rename(cil = "QCall!QCall_GetGCHandleForTypeHandle"))]
    pub fn type_handle_slot(_type: Addr, _kind: i32) -> Addr {
        Addr(new_slot(&Value::Null))
    }

    #[op(rename(cil = "QCall!QCall_FreeGCHandleForTypeHandle"))]
    pub fn free_type_handle_slot(_type: Addr, handle: Addr) -> Addr {
        free_slot(handle.0);
        Addr(0)
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<gchandle::Module>(table);
}
