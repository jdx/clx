//! Local Windows mailslots preserve message boundaries across producers.
//! Never accept a user-supplied path, UNC host or arbitrary device name.
use super::*;
use std::{
    io::{self, Write},
    os::windows::fs::OpenOptionsExt,
};

pub fn slot() -> Option<String> {
    let v = std::env::var("CLX_PROGRESS_SLOT").ok()?;
    (std::env::var("CLX_PROTOCOL_VERSION").as_deref() == Ok(VERSION)
        && v.len() == 32
        && v.bytes().all(|b| b.is_ascii_hexdigit()))
    .then_some(v)
}

pub fn parent() -> String {
    std::env::var("CLX_PARENT_ID").unwrap_or_else(|_| ROOT.into())
}

pub fn child_env(id: &str) -> Option<[(&'static str, String); 3]> {
    if !valid_id(id) || disabled() {
        return None;
    }
    Some([
        ("CLX_PROTOCOL_VERSION", VERSION.into()),
        ("CLX_PROGRESS_SLOT", slot()?),
        ("CLX_PARENT_ID", id.into()),
    ])
}
fn disabled() -> bool {
    std::env::var("CLX_NO_PROGRESS").is_ok_and(|s| s == "1" || s.eq_ignore_ascii_case("true"))
}

pub fn send(value: &impl serde::Serialize) -> io::Result<()> {
    let Some(slot) = slot().filter(|_| !disabled()) else {
        return Ok(());
    };
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_RECORD {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // As for a full Unix pipe, report delivery failure as a dropped
    // observation. Keep malformed/oversized records as validation errors.
    deliver(&slot, &bytes).map_err(|e| io::Error::new(io::ErrorKind::WouldBlock, e))
}

fn deliver(slot: &str, bytes: &[u8]) -> io::Result<()> {
    // SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .share_mode(1 | 2)
        .security_qos_flags(0x10000)
        .open(format!(r"\\.\mailslot\clx-{slot}"))?;
    if file.write(bytes)? != bytes.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(())
}
