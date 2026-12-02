#![allow(dead_code)]

use core_foundation_sys::base::{CFRelease, CFTypeRef, kCFAllocatorDefault};
use core_foundation_sys::data::{CFDataGetBytePtr, CFDataGetLength, CFDataGetTypeID, CFDataRef};
use core_foundation_sys::dictionary::{
    CFDictionaryCreateMutable, CFDictionaryGetTypeID, CFDictionaryGetValue, CFDictionaryRef,
    CFDictionarySetValue, CFMutableDictionaryRef, kCFTypeDictionaryKeyCallBacks,
    kCFTypeDictionaryValueCallBacks,
};
use core_foundation_sys::number::{
    CFBooleanGetTypeID, CFBooleanGetValue, CFBooleanRef, CFNumberCreate, CFNumberGetTypeID,
    CFNumberGetValue, CFNumberRef, kCFNumberSInt32Type, kCFNumberSInt64Type,
};
use core_foundation_sys::string::{
    CFStringCreateWithBytes, CFStringGetCString, CFStringGetLength, CFStringGetTypeID,
    CFStringRef, kCFStringEncodingUTF8,
};
use io_kit_sys::types::io_object_t;
use io_kit_sys::IOObjectRelease;
use std::ffi::{CStr, c_char, c_void};

/// RAII wrapper for owned CoreFoundation objects (`Create`/`Copy` rule).
pub struct OwnedCF(CFTypeRef);

impl OwnedCF {
    pub unsafe fn from_raw(ptr: CFTypeRef) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self(ptr))
        }
    }

    pub fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for OwnedCF {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CFRelease(self.0);
            }
        }
    }
}

/// RAII wrapper for IOKit `io_object_t` handles.
pub struct OwnedIOObject(io_object_t);

impl OwnedIOObject {
    pub fn from_raw(obj: io_object_t) -> Option<Self> {
        if obj == 0 {
            None
        } else {
            Some(Self(obj))
        }
    }

    pub fn raw(&self) -> io_object_t {
        self.0
    }
}

impl Drop for OwnedIOObject {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                IOObjectRelease(self.0);
            }
        }
    }
}

pub fn cf_string_from_str(s: &str) -> Option<OwnedCF> {
    unsafe {
        let ptr = CFStringCreateWithBytes(
            kCFAllocatorDefault,
            s.as_ptr(),
            s.len() as isize,
            kCFStringEncodingUTF8,
            0,
        );
        OwnedCF::from_raw(ptr as CFTypeRef)
    }
}

pub unsafe fn cf_string_to_rust(cf_str: CFStringRef) -> Option<String> {
    if cf_str.is_null() {
        return None;
    }
    let len = CFStringGetLength(cf_str);
    if len < 0 {
        return None;
    }
    let cap = (len as usize) * 4 + 1;
    let mut buf = vec![0u8; cap];
    let ok = CFStringGetCString(
        cf_str,
        buf.as_mut_ptr() as *mut c_char,
        cap as isize,
        kCFStringEncodingUTF8,
    );
    if ok == 0 {
        return None;
    }
    let cstr = CStr::from_ptr(buf.as_ptr() as *const c_char);
    Some(cstr.to_string_lossy().into_owned())
}

pub unsafe fn cf_dict_get_raw(dict: CFDictionaryRef, key: &str) -> Option<CFTypeRef> {
    if dict.is_null() {
        return None;
    }
    let cf_key = cf_string_from_str(key)?;
    let val = CFDictionaryGetValue(dict, cf_key.as_ptr() as *const c_void);
    if val.is_null() {
        None
    } else {
        Some(val as CFTypeRef)
    }
}

pub unsafe fn cf_dict_get_i64(dict: CFDictionaryRef, key: &str) -> Option<i64> {
    let val = cf_dict_get_raw(dict, key)?;
    if core_foundation_sys::base::CFGetTypeID(val) != CFNumberGetTypeID() {
        return None;
    }
    let mut out: i64 = 0;
    let ok = CFNumberGetValue(
        val as CFNumberRef,
        kCFNumberSInt64Type,
        &mut out as *mut i64 as *mut c_void,
    );
    if ok { Some(out) } else { None }
}

pub unsafe fn cf_dict_get_bool(dict: CFDictionaryRef, key: &str) -> Option<bool> {
    let val = cf_dict_get_raw(dict, key)?;
    if core_foundation_sys::base::CFGetTypeID(val) != CFBooleanGetTypeID() {
        return None;
    }
    Some(CFBooleanGetValue(val as CFBooleanRef))
}

pub unsafe fn cf_dict_get_string(dict: CFDictionaryRef, key: &str) -> Option<String> {
    let val = cf_dict_get_raw(dict, key)?;
    if core_foundation_sys::base::CFGetTypeID(val) != CFStringGetTypeID() {
        return None;
    }
    cf_string_to_rust(val as CFStringRef)
}

pub unsafe fn cf_dict_get_dict(dict: CFDictionaryRef, key: &str) -> Option<CFDictionaryRef> {
    let val = cf_dict_get_raw(dict, key)?;
    if core_foundation_sys::base::CFGetTypeID(val) != CFDictionaryGetTypeID() {
        return None;
    }
    Some(val as CFDictionaryRef)
}

pub unsafe fn cf_dict_get_data(dict: CFDictionaryRef, key: &str) -> Option<Vec<u8>> {
    let val = cf_dict_get_raw(dict, key)?;
    if core_foundation_sys::base::CFGetTypeID(val) != CFDataGetTypeID() {
        return None;
    }
    let data = val as CFDataRef;
    let len = CFDataGetLength(data);
    if len <= 0 {
        return None;
    }
    let ptr = CFDataGetBytePtr(data);
    if ptr.is_null() {
        return None;
    }
    Some(std::slice::from_raw_parts(ptr, len as usize).to_vec())
}

pub fn cf_create_i32_matching_dict(pairs: &[(&str, i32)]) -> Option<OwnedCF> {
    unsafe {
        let dict: CFMutableDictionaryRef = CFDictionaryCreateMutable(
            kCFAllocatorDefault,
            pairs.len() as isize,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        );
        let owned = OwnedCF::from_raw(dict as CFTypeRef)?;
        for (k, v) in pairs {
            let cf_k = cf_string_from_str(k)?;
            let cf_v = OwnedCF::from_raw(CFNumberCreate(
                kCFAllocatorDefault,
                kCFNumberSInt32Type,
                v as *const i32 as *const c_void,
            ) as CFTypeRef)?;
            CFDictionarySetValue(
                owned.as_ptr() as CFMutableDictionaryRef,
                cf_k.as_ptr() as *const c_void,
                cf_v.as_ptr() as *const c_void,
            );
        }
        Some(owned)
    }
}
