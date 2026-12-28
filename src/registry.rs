//! Reads and writes the registry.

use std::ptr::{null, null_mut};

use windows_sys::Win32::System::Registry::*;

use crate::engine::Error;
use crate::wlan::check;

pub fn read_number(root: HKEY, key: &str, name: &str) -> Option<u32> {
    let (mut value, mut size) = (0u32, 4u32);
    // SAFETY: RRF_RT_REG_DWORD limits the write to the 4 bytes of `value`.
    let code = unsafe {
        RegGetValueW(
            root,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    (code == 0).then_some(value)
}

/// The first byte of a binary value of up to 64 bytes.
pub fn read_first_byte(root: HKEY, key: &str, name: &str) -> Option<u8> {
    let mut buffer = [0u8; 64];
    let mut size = buffer.len() as u32;
    // SAFETY: `size` is the buffer's real size.
    let code = unsafe {
        RegGetValueW(
            root,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_BINARY,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (code == 0 && size > 0).then_some(buffer[0])
}

pub fn read_string(root: HKEY, key: &str, name: &str) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut size = size_of_val(&buffer) as u32;
    // SAFETY: `size` is the buffer's real size in bytes; Windows guarantees
    // NUL termination for RRF_RT_REG_SZ.
    let code = unsafe {
        RegGetValueW(
            root,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (code == 0).then(|| {
        let len = buffer.iter().position(|&c| c == 0).unwrap_or(0);
        String::from_utf16_lossy(&buffer[..len])
    })
}

/// The names of the keys right below this one.
pub fn keys_below(root: HKEY, key: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut buffer = [0u16; 256]; // no name is longer
                                  // SAFETY: the key is closed once, and `size` is the buffer's real size.
    unsafe {
        let mut opened = null_mut();
        let access = KEY_ENUMERATE_SUB_KEYS;
        if RegOpenKeyExW(root, wide(key).as_ptr(), 0, access, &mut opened) != 0 {
            return names;
        }
        loop {
            let mut size = buffer.len() as u32;
            let code = RegEnumKeyExW(
                opened,
                names.len() as u32,
                buffer.as_mut_ptr(),
                &mut size,
                null(),
                null_mut(),
                null_mut(),
                null_mut(),
            );
            if code != 0 {
                break;
            }
            names.push(String::from_utf16_lossy(&buffer[..size as usize]));
        }
        RegCloseKey(opened);
    }
    names
}

/// Creates the key if needed.
pub fn write(
    root: HKEY,
    key: &str,
    name: &str,
    kind: u32,
    data: *const u8,
    size: usize,
) -> Result<(), Error> {
    // SAFETY: callers pass a pointer to `size` readable bytes.
    let code = unsafe {
        RegSetKeyValueW(
            root,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            kind,
            data.cast(),
            size as u32,
        )
    };
    check("RegSetKeyValueW", code)
}

pub fn delete(root: HKEY, key: &str, name: &str) -> Result<(), Error> {
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let code = unsafe { RegDeleteKeyValueW(root, wide(key).as_ptr(), wide(name).as_ptr()) };
    check("RegDeleteKeyValueW", code)
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
