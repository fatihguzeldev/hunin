//! Check an existing owner. No elevation or debug rights are requested.
use super::{Handle, open, sockets::Table};
use anyhow::{Result, ensure};
use std::{io, mem, time::Instant};
use windows_sys::Win32::{
    Foundation::HANDLE,
    Security::{EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

// Keep the backing store alive at a stable address while comparing both SIDs.
fn identity(process: HANDLE) -> Result<Box<[usize; 32]>> {
    let mut handle = std::ptr::null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut handle) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let token = Handle(handle);
    let mut data = Box::new([0usize; 32]);
    let mut len = 0;
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            data.as_mut_ptr().cast(),
            mem::size_of_val(&*data) as u32,
            &mut len,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(
        len as usize >= mem::size_of::<TOKEN_USER>(),
        "short process identity"
    );
    Ok(data)
}

pub(super) fn same_user_process(pid: u32) -> Result<Handle> {
    let process = open(pid)?;
    let user = identity(process.0)?;
    let caller = identity(unsafe { GetCurrentProcess() })?;
    // TokenUser fills aligned TOKEN_USER records whose SID pointers reference
    // the same allocated buffers. Both allocations remain live here.
    let same = unsafe {
        EqualSid(
            (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            (*caller.as_ptr().cast::<TOKEN_USER>()).User.Sid,
        )
    };
    ensure!(same != 0, "process user differs from recording user");
    Ok(process)
}

pub(crate) fn owns(pid: u32, port: u16, peer: Option<u16>, deadline: Instant) -> Result<bool> {
    let process = same_user_process(pid)?;
    let words = Table::Tcp4.read(Some(deadline))?;
    super::ensure_live(process.0)?;
    super::super::loopback::windows_owner(&words, pid, port, peer)
}
