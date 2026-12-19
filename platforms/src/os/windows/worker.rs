use std::{
    ffi::OsStr,
    fs::File,
    io::{self, PipeWriter},
    mem::{size_of, size_of_val},
    os::windows::{ffi::OsStrExt, io::AsRawHandle},
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE_FLAG_INHERIT, SetHandleInformation},
    System::Threading::{
        CREATE_NEW_PROCESS_GROUP, CreateProcessW, DeleteProcThreadAttributeList,
        EXTENDED_STARTUPINFO_PRESENT, InitializeProcThreadAttributeList,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
        STARTUPINFOEXW, UpdateProcThreadAttribute,
    },
};

// the executable and optional settings are file names, not shell fragments.
fn argument(line: &mut Vec<u16>, value: &OsStr) -> io::Result<()> {
    if value.encode_wide().any(|c| c == 0 || c == b'"' as u16) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    if !line.is_empty() {
        line.push(b' ' as u16);
    }
    line.push(b'"' as u16);
    line.extend(value.encode_wide());
    let trailing = line
        .iter()
        .rev()
        .take_while(|&&c| c == b'\\' as u16)
        .count();
    line.extend(std::iter::repeat_n(b'\\' as u16, trailing));
    line.push(b'"' as u16);
    Ok(())
}

/// restrict inheritance to the admission pipe and a single null device.
/// redirecting the standard streams alone also transfers unrelated client pipes.
pub fn spawn_worker(
    executable: &Path,
    operation: &str,
    settings: Option<&Path>,
) -> io::Result<(u32, PipeWriter)> {
    let mut line = Vec::new();
    argument(&mut line, executable.as_os_str())?;
    argument(&mut line, operation.as_ref())?;
    if let Some(path) = settings {
        argument(&mut line, path.as_os_str())?;
    }
    line.push(0);
    let image: Vec<_> = executable.as_os_str().encode_wide().chain([0]).collect();
    let (reader, writer) = io::pipe()?;
    let sink = File::options().write(true).open(r"\\.\NUL")?;
    let handles = [reader.as_raw_handle(), sink.as_raw_handle()];
    let mut size = 0;
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handles[0];
    startup.StartupInfo.hStdOutput = handles[1];
    startup.StartupInfo.hStdError = handles[1];
    let mut info = PROCESS_INFORMATION::default();
    // safety: both handles belong exclusively to this launch. the aligned
    // attribute storage and its handle array outlive the call to CreateProcessW.
    unsafe {
        for handle in handles {
            if SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size);
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = storage.as_mut_ptr().cast();
        if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
            return Err(io::Error::last_os_error());
        }
        startup.lpAttributeList = list;
        let created = UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_ptr().cast(),
            size_of_val(&handles),
            null_mut(),
            null(),
        ) != 0
            && CreateProcessW(
                image.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_NEW_PROCESS_GROUP,
                null(),
                null(),
                &startup.StartupInfo,
                &mut info,
            ) != 0;
        let error = (!created).then(io::Error::last_os_error);
        DeleteProcThreadAttributeList(list);
        if let Some(error) = error {
            return Err(error);
        }
        CloseHandle(info.hThread);
        CloseHandle(info.hProcess);
    }
    Ok((info.dwProcessId, writer))
}
