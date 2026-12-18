use super::win_error;
use crate::process::{Error, ErrorKind, Result};
use std::{mem, ptr};
use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS},
    System::Diagnostics::Etw::*,
};

pub(super) fn u32(event: &EVENT_RECORD, name: windows_sys::core::PCWSTR) -> Option<u32> {
    let descriptor = PROPERTY_DATA_DESCRIPTOR {
        PropertyName: name as u64,
        ArrayIndex: u32::MAX,
        Reserved: 0,
    };
    let mut value = [0; 4];
    let status =
        unsafe { TdhGetProperty(event, 0, ptr::null(), 1, &descriptor, 4, value.as_mut_ptr()) };
    (status == ERROR_SUCCESS).then(|| u32::from_le_bytes(value))
}

fn bounded_wide(bytes: &[u8], offset: usize) -> Result<Vec<u16>> {
    if !offset.is_multiple_of(2) || offset >= bytes.len() {
        return Err(Error::invalid("invalid tdh string offset"));
    }
    let mut result = Vec::new();
    for pair in bytes[offset..].chunks_exact(2).take(32768) {
        let n = u16::from_le_bytes([pair[0], pair[1]]);
        result.push(n);
        if n == 0 {
            return Ok(result);
        }
    }
    Err(Error::invalid("unterminated tdh property name"))
}
pub(super) fn fields(event: &EVENT_RECORD) -> Result<serde_json::Map<String, serde_json::Value>> {
    let mut size = 0;
    let status =
        unsafe { TdhGetEventInformation(event, 0, ptr::null(), ptr::null_mut(), &mut size) };
    if status != ERROR_INSUFFICIENT_BUFFER {
        return Err(win_error(status, "tdh schema size"));
    }
    if size as usize > 1024 * 1024 {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "tdh schema exceeds 1 mib",
        ));
    }
    let mut storage = vec![0u64; (size as usize).div_ceil(8)];
    let info = storage.as_mut_ptr().cast::<TRACE_EVENT_INFO>();
    let status = unsafe { TdhGetEventInformation(event, 0, ptr::null(), info, &mut size) };
    if status != 0 {
        return Err(win_error(status, "tdh schema"));
    }
    let info = unsafe { &*info };
    let bytes = unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), size as usize) };
    let offset = mem::offset_of!(TRACE_EVENT_INFO, EventPropertyInfoArray);
    let count = info.TopLevelPropertyCount as usize;
    if count > 256
        || offset
            .checked_add(count * mem::size_of::<EVENT_PROPERTY_INFO>())
            .is_none_or(|n| n > bytes.len())
    {
        return Err(Error::invalid("tdh property table exceeds bounds"));
    }
    let mut result = serde_json::Map::new();
    for i in 0..count {
        let property = unsafe {
            ptr::read_unaligned(
                bytes
                    .as_ptr()
                    .add(offset + i * mem::size_of::<EVENT_PROPERTY_INFO>())
                    .cast::<EVENT_PROPERTY_INFO>(),
            )
        };
        let name = bounded_wide(bytes, property.NameOffset as usize)?;
        let key = String::from_utf16_lossy(&name[..name.len() - 1]);
        let descriptor = PROPERTY_DATA_DESCRIPTOR {
            PropertyName: name.as_ptr() as u64,
            ArrayIndex: u32::MAX,
            Reserved: 0,
        };
        let mut length = 0;
        let status =
            unsafe { TdhGetPropertySize(event, 0, ptr::null(), 1, &descriptor, &mut length) };
        if status != 0 {
            return Err(win_error(status, "tdh property size"));
        }
        if length > 1024 * 1024 {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "tdh property exceeds 1 mib",
            ));
        }
        let mut value = vec![0; length as usize];
        let status = unsafe {
            TdhGetProperty(
                event,
                0,
                ptr::null(),
                1,
                &descriptor,
                length,
                value.as_mut_ptr(),
            )
        };
        if status != 0 {
            return Err(win_error(status, "tdh property value"));
        }
        let kind = unsafe { property.Anonymous1.nonStructType.InType } as i32;
        let decoded = match (
            if property.Flags & PropertyStruct != 0 {
                -1
            } else {
                kind
            },
            value.len(),
        ) {
            (TDH_INTYPE_UINT8, 1) => serde_json::json!(value[0]),
            (TDH_INTYPE_UINT16, 2) => {
                serde_json::json!(u16::from_le_bytes(value[..2].try_into().unwrap()))
            }
            (TDH_INTYPE_UINT32, 4) => {
                serde_json::json!(u32::from_le_bytes(value[..4].try_into().unwrap()))
            }
            (TDH_INTYPE_UINT64, 8) | (TDH_INTYPE_POINTER, 8) => {
                serde_json::json!(u64::from_le_bytes(value[..8].try_into().unwrap()))
            }
            (TDH_INTYPE_POINTER, 4) => {
                serde_json::json!(u32::from_le_bytes(value[..4].try_into().unwrap()))
            }
            (TDH_INTYPE_UNICODESTRING, _) => {
                if !value.len().is_multiple_of(2) {
                    return Err(Error::invalid("odd utf16 property"));
                }
                let words: Vec<u16> = value
                    .chunks_exact(2)
                    .map(|p| u16::from_le_bytes([p[0], p[1]]))
                    .take_while(|&n| n != 0)
                    .collect();
                serde_json::json!(String::from_utf16_lossy(&words))
            }
            _ => {
                serde_json::json!({"unsupported_in_type":kind,"flags":property.Flags,"bytes":value})
            }
        };
        result.insert(key, decoded);
    }
    Ok(result)
}
