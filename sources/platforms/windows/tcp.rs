//! Check an existing owner. No elevation or debug rights are requested.
use super::{Handle, open};
use anyhow::{Result, bail, ensure};
use std::{io, mem, time::Instant};
use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP_STATE_ESTAB, MIB_TCP_STATE_LISTEN, MIB_TCPROW_OWNER_PID,
        MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_ALL,
    },
    Networking::WinSock::AF_INET,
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

pub(crate) fn owns(pid: u32, port: u16, peer: Option<u16>, deadline: Instant) -> Result<bool> {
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
    ensure!(same != 0, "browser user differs from recording user");
    const {
        assert!(mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table) == 4);
        assert!(mem::size_of::<MIB_TCPROW_OWNER_PID>() == 24);
        assert!(MIB_TCP_STATE_LISTEN == 2 && MIB_TCP_STATE_ESTAB == 5);
    }
    let mut words = vec![0u32; 1024];
    for _ in 0..4 {
        ensure!(Instant::now() < deadline, "socket ownership check expired");
        let mut bytes = mem::size_of_val(words.as_slice()) as u32;
        let status = unsafe {
            GetExtendedTcpTable(
                words.as_mut_ptr().cast(),
                &mut bytes,
                0,
                AF_INET as u32,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        if status == 0 {
            return super::super::loopback::windows_owner(&words, pid, port, peer);
        }
        if status != ERROR_INSUFFICIENT_BUFFER {
            return Err(io::Error::from_raw_os_error(status as i32).into());
        }
        ensure!(bytes <= 16 << 20, "TCP table exceeds ownership check limit");
        words.resize((bytes as usize).div_ceil(4), 0);
    }
    bail!("could not read stable TCP ownership table")
}
