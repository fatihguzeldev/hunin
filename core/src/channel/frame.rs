use super::{
    Acknowledgment, ChannelError, MAX_FRAME_BYTES, ProducerMessage,
    budget::{Budget, Reservation},
};
use serde::Serialize;
use std::{
    io::{self, Read, Write},
    net::TcpStream,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) fn remaining(until: Instant) -> Result<Duration, ChannelError> {
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(ChannelError::Deadline)
    } else {
        Ok(left)
    }
}

fn read_exact(
    stream: &mut TcpStream,
    bytes: &mut [u8],
    until: Instant,
) -> Result<(), ChannelError> {
    let mut position = 0;
    while position < bytes.len() {
        stream.set_read_timeout(Some(remaining(until)?))?;
        match stream.read(&mut bytes[position..]) {
            Ok(0) => {
                return Err(
                    io::Error::new(io::ErrorKind::UnexpectedEof, "partial producer frame").into(),
                );
            }
            Ok(n) => position += n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(ChannelError::Deadline);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn read_length(
    stream: &mut TcpStream,
    until: Instant,
    error: &'static str,
) -> Result<usize, ChannelError> {
    let mut prefix = [0; 4];
    read_exact(stream, &mut prefix, until)?;
    let size = u32::from_be_bytes(prefix) as usize;
    if !(1..=MAX_FRAME_BYTES).contains(&size) {
        return Err(ChannelError::Invalid(error));
    }
    Ok(size)
}

pub(super) fn read_message(
    stream: &mut TcpStream,
    until: Instant,
    budget: &Arc<Budget>,
) -> Result<(ProducerMessage, Reservation), ChannelError> {
    let size = read_length(stream, until, "frame length must be 1..=1048576 bytes")?;
    let reservation = budget.reserve(size)?;
    let mut bytes = vec![0; size];
    read_exact(stream, &mut bytes, until)?;
    Ok((
        serde_json::from_value(crate::knowledge::parse(&bytes)?)?,
        reservation,
    ))
}

pub(super) fn write_json<T: Serialize>(
    stream: &mut TcpStream,
    value: &T,
    until: Instant,
) -> Result<(), ChannelError> {
    let payload = serde_json::to_vec(value)?;
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES {
        return Err(ChannelError::Invalid("outgoing frame exceeds limit"));
    }
    let prefix = (payload.len() as u32).to_be_bytes();
    for mut bytes in [prefix.as_slice(), payload.as_slice()] {
        while !bytes.is_empty() {
            stream.set_write_timeout(Some(remaining(until)?))?;
            let written = stream.write(bytes)?;
            if written == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "producer frame write stopped",
                )
                .into());
            }
            bytes = &bytes[written..];
        }
    }
    Ok(())
}

pub fn send(
    stream: &mut TcpStream,
    message: &ProducerMessage,
    timeout: Duration,
) -> Result<Acknowledgment, ChannelError> {
    let until = Instant::now()
        .checked_add(timeout)
        .ok_or(ChannelError::Invalid("invalid message deadline"))?;
    write_json(stream, message, until)?;
    let size = read_length(stream, until, "invalid acknowledgment length")?;
    let mut bytes = vec![0; size];
    read_exact(stream, &mut bytes, until)?;
    Ok(serde_json::from_slice(&bytes)?)
}
