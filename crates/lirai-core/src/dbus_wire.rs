//! Minimal native D-Bus binary wire-protocol v1 client over Unix domain sockets.
//!
//! Eliminates all `qdbus`/`qdbus6`/`dbus-send` CLI process forks (Plan Section 0 #9)
//! while remaining 100% pure Rust using only the workspace-cached dependencies so it
//! compiles and unit-tests cleanly on both Linux and Windows.

use std::fmt;
use thiserror::Error;

/// D-Bus message types per the D-Bus Wire Protocol Specification v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DbusMessageType {
    MethodCall = 1,
    MethodReturn = 2,
    Error = 3,
    Signal = 4,
}

/// D-Bus header field codes.
#[repr(u8)]
enum HeaderField {
    Path = 1,
    Interface = 2,
    Member = 3,
    ErrorName = 4,
    ReplySerial = 5,
    Destination = 6,
    Signature = 8,
}

/// Errors produced by native D-Bus address parsing, wire marshaling, or socket I/O.
#[derive(Debug, Error)]
pub enum DbusWireError {
    #[error("invalid D-Bus address '{0}'")]
    InvalidAddress(String),

    #[error("D-Bus transport unavailable on this platform")]
    UnsupportedPlatform,

    #[error("D-Bus SASL authentication rejected: {0}")]
    AuthFailed(String),

    #[error("D-Bus remote error {name}: {message}")]
    RemoteError { name: String, message: String },

    #[error("malformed D-Bus wire message: {0}")]
    MalformedMessage(String),

    #[error("I/O error communicating with D-Bus socket: {0}")]
    Io(#[from] std::io::Error),
}

/// Parsed D-Bus Unix transport address (`unix:path=...`, `unix:abstract=...`, `unix:runtime=yes`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbusAddress {
    UnixPath(String),
    UnixAbstract(String),
}

impl DbusAddress {
    /// Parses a `DBUS_SESSION_BUS_ADDRESS` or system bus address string.
    pub fn parse(raw: &str) -> Result<Self, DbusWireError> {
        let first = raw
            .split(';')
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| DbusWireError::InvalidAddress(raw.to_string()))?;

        let rest = first
            .strip_prefix("unix:")
            .ok_or_else(|| DbusWireError::InvalidAddress(raw.to_string()))?;

        for pair in rest.split(',') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            match k.trim() {
                "path" => return Ok(Self::UnixPath(unescape_dbus_value(v)?)),
                "abstract" => return Ok(Self::UnixAbstract(unescape_dbus_value(v)?)),
                "runtime" if v.trim() == "yes" => {
                    let xdg = std::env::var("XDG_RUNTIME_DIR")
                        .map_err(|_| DbusWireError::InvalidAddress("XDG_RUNTIME_DIR unset".into()))?;
                    return Ok(Self::UnixPath(format!("{xdg}/bus")));
                }
                _ => {}
            }
        }

        Err(DbusWireError::InvalidAddress(raw.to_string()))
    }

    /// Resolves the active session bus address from `$DBUS_SESSION_BUS_ADDRESS` or `$XDG_RUNTIME_DIR/bus`.
    pub fn session_bus() -> Result<Self, DbusWireError> {
        if let Ok(addr) = std::env::var("DBUS_SESSION_BUS_ADDRESS") {
            if !addr.trim().is_empty() {
                return Self::parse(&addr);
            }
        }
        if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
            if !xdg.trim().is_empty() {
                return Ok(Self::UnixPath(format!("{xdg}/bus")));
            }
        }
        Err(DbusWireError::InvalidAddress(
            "DBUS_SESSION_BUS_ADDRESS and XDG_RUNTIME_DIR are unset".to_string(),
        ))
    }

    /// Standard Linux system D-Bus socket path.
    #[must_use]
    pub fn system_bus() -> Self {
        Self::UnixPath("/run/dbus/system_bus_socket".to_string())
    }
}

fn unescape_dbus_value(input: &str) -> Result<String, DbusWireError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex_slice = &input[i + 1..i + 3];
            let val = u8::from_str_radix(hex_slice, 16)
                .map_err(|_| DbusWireError::InvalidAddress(input.to_string()))?;
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| DbusWireError::InvalidAddress(input.to_string()))
}

/// D-Bus typed value subset sufficient for KWin, AT-SPI2, NetworkManager, BlueZ, UPower, and XDG Portals.
#[derive(Debug, Clone, PartialEq)]
pub enum DbusArg {
    String(String),
    ObjectPath(String),
    Bool(bool),
    Int32(i32),
    Uint32(u32),
    Double(f64),
    StringArray(Vec<String>),
}

impl DbusArg {
    #[must_use]
    pub fn signature(&self) -> &'static str {
        match self {
            Self::String(_) => "s",
            Self::ObjectPath(_) => "o",
            Self::Bool(_) => "b",
            Self::Int32(_) => "i",
            Self::Uint32(_) => "u",
            Self::Double(_) => "d",
            Self::StringArray(_) => "as",
        }
    }

    fn marshal_le(&self, out: &mut Vec<u8>) {
        match self {
            Self::String(s) | Self::ObjectPath(s) => write_dbus_string(out, s),
            Self::Bool(b) => {
                align_buf(out, 4);
                out.extend_from_slice(&u32::from(*b).to_le_bytes());
            }
            Self::Int32(v) => {
                align_buf(out, 4);
                out.extend_from_slice(&v.to_le_bytes());
            }
            Self::Uint32(v) => {
                align_buf(out, 4);
                out.extend_from_slice(&v.to_le_bytes());
            }
            Self::Double(v) => {
                align_buf(out, 8);
                out.extend_from_slice(&v.to_le_bytes());
            }
            Self::StringArray(items) => {
                align_buf(out, 4);
                let len_pos = out.len();
                out.extend_from_slice(&0u32.to_le_bytes());
                let start = out.len();
                for item in items {
                    write_dbus_string(out, item);
                }
                let array_len = (out.len() - start) as u32;
                out[len_pos..len_pos + 4].copy_from_slice(&array_len.to_le_bytes());
            }
        }
    }
}

/// Structured D-Bus `METHOD_CALL` descriptor.
#[derive(Debug, Clone)]
pub struct DbusMethodCall {
    pub destination: String,
    pub path: String,
    pub interface: String,
    pub member: String,
    pub args: Vec<DbusArg>,
}

/// Decoded D-Bus reply header + raw body bytes.
#[derive(Debug, Clone)]
pub struct DbusReply {
    pub msg_type: DbusMessageType,
    pub reply_serial: Option<u32>,
    pub error_name: Option<String>,
    pub signature: String,
    pub body: Vec<u8>,
    pub little_endian: bool,
}

impl DbusReply {
    /// Reads the first UTF-8 string value from the D-Bus reply body, if present.
    #[must_use]
    pub fn first_string(&self) -> Option<String> {
        if self.body.len() < 5 {
            return None;
        }
        let len = if self.little_endian {
            u32::from_le_bytes(self.body[0..4].try_into().ok()?) as usize
        } else {
            u32::from_be_bytes(self.body[0..4].try_into().ok()?) as usize
        };
        if 4 + len > self.body.len() {
            return None;
        }
        std::str::from_utf8(&self.body[4..4 + len])
            .ok()
            .map(ToOwned::to_owned)
    }

    /// Reads an array of strings (`as`) from the reply body.
    #[must_use]
    pub fn string_array(&self) -> Vec<String> {
        if self.body.len() < 4 {
            return Vec::new();
        }
        let total_len = if self.little_endian {
            u32::from_le_bytes(self.body[0..4].try_into().unwrap_or([0; 4])) as usize
        } else {
            u32::from_be_bytes(self.body[0..4].try_into().unwrap_or([0; 4])) as usize
        };
        let end = (4 + total_len).min(self.body.len());
        let mut cursor = 4usize;
        let mut items = Vec::new();
        while cursor + 4 <= end {
            cursor = align_offset(cursor, 4);
            if cursor + 4 > end {
                break;
            }
            let len = if self.little_endian {
                u32::from_le_bytes(self.body[cursor..cursor + 4].try_into().unwrap_or([0; 4]))
                    as usize
            } else {
                u32::from_be_bytes(self.body[cursor..cursor + 4].try_into().unwrap_or([0; 4]))
                    as usize
            };
            cursor += 4;
            if cursor + len > end {
                break;
            }
            if let Ok(s) = std::str::from_utf8(&self.body[cursor..cursor + len]) {
                items.push(s.to_string());
            }
            cursor += len + 1; // NUL terminator
        }
        items
    }
}

/// Encodes a D-Bus binary wire-protocol v1 `METHOD_CALL` packet (little-endian).
#[must_use]
pub fn encode_method_call(serial: u32, call: &DbusMethodCall) -> Vec<u8> {
    let mut body = Vec::new();
    let mut sig = String::new();
    for arg in &call.args {
        sig.push_str(arg.signature());
        arg.marshal_le(&mut body);
    }

    let mut fields = Vec::new();
    write_header_field_str(&mut fields, HeaderField::Path, "o", &call.path);
    write_header_field_str(&mut fields, HeaderField::Interface, "s", &call.interface);
    write_header_field_str(&mut fields, HeaderField::Member, "s", &call.member);
    write_header_field_str(&mut fields, HeaderField::Destination, "s", &call.destination);
    if !sig.is_empty() {
        write_header_field_sig(&mut fields, HeaderField::Signature, &sig);
    }

    let mut msg = Vec::with_capacity(16 + fields.len() + 8 + body.len());
    msg.push(b'l'); // little-endian
    msg.push(DbusMessageType::MethodCall as u8);
    msg.push(0); // flags
    msg.push(1); // protocol version 1
    msg.extend_from_slice(&(body.len() as u32).to_le_bytes());
    msg.extend_from_slice(&serial.to_le_bytes());
    msg.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    msg.extend_from_slice(&fields);
    align_buf(&mut msg, 8);
    msg.extend_from_slice(&body);
    msg
}

/// Decodes a raw D-Bus wire-protocol message header + body.
pub fn decode_message(raw: &[u8]) -> Result<DbusReply, DbusWireError> {
    if raw.len() < 16 {
        return Err(DbusWireError::MalformedMessage(
            "message shorter than 16-byte fixed header".to_string(),
        ));
    }
    let little_endian = match raw[0] {
        b'l' => true,
        b'B' => false,
        other => {
            return Err(DbusWireError::MalformedMessage(format!(
                "invalid endianness marker {other}"
            )));
        }
    };
    let msg_type = match raw[1] {
        1 => DbusMessageType::MethodCall,
        2 => DbusMessageType::MethodReturn,
        3 => DbusMessageType::Error,
        4 => DbusMessageType::Signal,
        other => {
            return Err(DbusWireError::MalformedMessage(format!(
                "unknown message type {other}"
            )));
        }
    };
    let read_u32 = |slice: &[u8]| -> u32 {
        let bytes: [u8; 4] = slice.try_into().unwrap_or([0; 4]);
        if little_endian {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    };

    let body_len = read_u32(&raw[4..8]) as usize;
    let fields_len = read_u32(&raw[12..16]) as usize;
    let fields_end = 16usize
        .checked_add(fields_len)
        .ok_or_else(|| DbusWireError::MalformedMessage("header overflow".into()))?;
    let body_start = align_offset(fields_end, 8);
    let body_end = body_start
        .checked_add(body_len)
        .ok_or_else(|| DbusWireError::MalformedMessage("body overflow".into()))?;

    if body_end > raw.len() {
        return Err(DbusWireError::MalformedMessage(format!(
            "truncated message: expected {body_end} bytes, got {}",
            raw.len()
        )));
    }

    let mut reply_serial = None;
    let mut error_name = None;
    let mut signature = String::new();

    let mut pos = 16usize;
    while pos < fields_end {
        pos = align_offset(pos, 8);
        if pos + 3 > fields_end {
            break;
        }
        let code = raw[pos];
        pos += 1;
        let sig_len = raw[pos] as usize;
        pos += 1;
        if pos + sig_len + 1 > fields_end {
            break;
        }
        let val_sig = &raw[pos..pos + sig_len];
        pos += sig_len + 1; // NUL

        match val_sig {
            b"u" => {
                pos = align_offset(pos, 4);
                if pos + 4 <= fields_end {
                    let v = read_u32(&raw[pos..pos + 4]);
                    if code == HeaderField::ReplySerial as u8 {
                        reply_serial = Some(v);
                    }
                    pos += 4;
                }
            }
            b"s" | b"o" => {
                pos = align_offset(pos, 4);
                if pos + 4 <= fields_end {
                    let slen = read_u32(&raw[pos..pos + 4]) as usize;
                    pos += 4;
                    if pos + slen + 1 <= fields_end {
                        if let Ok(s) = std::str::from_utf8(&raw[pos..pos + slen]) {
                            if code == HeaderField::ErrorName as u8 {
                                error_name = Some(s.to_string());
                            }
                        }
                        pos += slen + 1;
                    }
                }
            }
            b"g" => {
                if pos < fields_end {
                    let glen = raw[pos] as usize;
                    pos += 1;
                    if pos + glen + 1 <= fields_end {
                        if let Ok(s) = std::str::from_utf8(&raw[pos..pos + glen]) {
                            if code == HeaderField::Signature as u8 {
                                signature = s.to_string();
                            }
                        }
                        pos += glen + 1;
                    }
                }
            }
            _ => break,
        }
    }

    Ok(DbusReply {
        msg_type,
        reply_serial,
        error_name,
        signature,
        body: raw[body_start..body_end].to_vec(),
        little_endian,
    })
}

fn align_offset(offset: usize, alignment: usize) -> usize {
    let rem = offset % alignment;
    if rem == 0 {
        offset
    } else {
        offset + (alignment - rem)
    }
}

fn align_buf(out: &mut Vec<u8>, alignment: usize) {
    let target = align_offset(out.len(), alignment);
    out.resize(target, 0);
}

fn write_dbus_string(out: &mut Vec<u8>, s: &str) {
    align_buf(out, 4);
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

fn write_header_field_str(out: &mut Vec<u8>, field: HeaderField, sig: &str, value: &str) {
    align_buf(out, 8);
    out.push(field as u8);
    out.push(sig.len() as u8);
    out.extend_from_slice(sig.as_bytes());
    out.push(0);
    write_dbus_string(out, value);
}

fn write_header_field_sig(out: &mut Vec<u8>, field: HeaderField, sig_value: &str) {
    align_buf(out, 8);
    out.push(field as u8);
    out.push(1);
    out.push(b'g');
    out.push(0);
    out.push(sig_value.len() as u8);
    out.extend_from_slice(sig_value.as_bytes());
    out.push(0);
}

/// Native async D-Bus Unix-socket session/system client (zero CLI process forks).
pub struct DbusWireClient {
    address: DbusAddress,
    #[cfg(unix)]
    next_serial: std::sync::atomic::AtomicU32,
}

impl fmt::Debug for DbusWireClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DbusWireClient")
            .field("address", &self.address)
            .finish()
    }
}

impl DbusWireClient {
    /// Creates a client bound to an explicit D-Bus address.
    #[must_use]
    pub fn new(address: DbusAddress) -> Self {
        Self {
            address,
            #[cfg(unix)]
            next_serial: std::sync::atomic::AtomicU32::new(2),
        }
    }

    /// Creates a client for the user session bus (`$DBUS_SESSION_BUS_ADDRESS`).
    pub fn session() -> Result<Self, DbusWireError> {
        Ok(Self::new(DbusAddress::session_bus()?))
    }

    /// Creates a client for the system bus (`/run/dbus/system_bus_socket`).
    #[must_use]
    pub fn system() -> Self {
        Self::new(DbusAddress::system_bus())
    }

    /// Returns the configured D-Bus transport address.
    #[must_use]
    pub fn address(&self) -> &DbusAddress {
        &self.address
    }

    /// Executes a native D-Bus method call directly over Unix domain socket wire protocol.
    #[cfg(unix)]
    pub async fn call(&self, method: &DbusMethodCall) -> Result<DbusReply, DbusWireError> {
        use std::sync::atomic::Ordering;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixStream;

        let path = match &self.address {
            DbusAddress::UnixPath(p) => p.as_str(),
            DbusAddress::UnixAbstract(name) => {
                // Abstract Linux Unix sockets start with a leading NUL byte.
                return Err(DbusWireError::InvalidAddress(format!(
                    "abstract socket '{name}' requires direct socket connect"
                )));
            }
        };

        let stream = UnixStream::connect(path).await?;
        let mut reader = BufReader::new(stream);

        // SASL EXTERNAL authentication using numeric effective UID encoded in ASCII hex.
        let uid_str = current_uid_string();
        let uid_hex: String = uid_str
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let auth_cmd = format!("\0AUTH EXTERNAL {uid_hex}\r\n");
        reader.get_mut().write_all(auth_cmd.as_bytes()).await?;

        let mut line = String::new();
        reader.read_line(&mut line).await?;
        if !line.starts_with("OK ") {
            return Err(DbusWireError::AuthFailed(line.trim().to_string()));
        }
        reader.get_mut().write_all(b"BEGIN\r\n").await?;

        // 1. Register bus connection via org.freedesktop.DBus.Hello (serial 1).
        let hello = DbusMethodCall {
            destination: "org.freedesktop.DBus".to_string(),
            path: "/org/freedesktop/DBus".to_string(),
            interface: "org.freedesktop.DBus".to_string(),
            member: "Hello".to_string(),
            args: Vec::new(),
        };
        let hello_bytes = encode_method_call(1, &hello);
        reader.get_mut().write_all(&hello_bytes).await?;
        let _hello_reply = read_reply_for_serial(&mut reader, 1).await?;

        // 2. Dispatch the requested method call.
        let serial = self.next_serial.fetch_add(1, Ordering::Relaxed);
        let call_bytes = encode_method_call(serial, method);
        reader.get_mut().write_all(&call_bytes).await?;

        let reply = read_reply_for_serial(&mut reader, serial).await?;
        if reply.msg_type == DbusMessageType::Error {
            return Err(DbusWireError::RemoteError {
                name: reply
                    .error_name
                    .clone()
                    .unwrap_or_else(|| "org.freedesktop.DBus.Error.Failed".to_string()),
                message: reply.first_string().unwrap_or_default(),
            });
        }
        Ok(reply)
    }

    /// Platform fallback on non-Unix hosts (Windows test runs use trait-based in-memory backends).
    #[cfg(not(unix))]
    pub async fn call(&self, _method: &DbusMethodCall) -> Result<DbusReply, DbusWireError> {
        Err(DbusWireError::UnsupportedPlatform)
    }
}

#[cfg(unix)]
fn current_uid_string() -> String {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                if let Some(uid) = rest.split_whitespace().next() {
                    return uid.to_string();
                }
            }
        }
    }
    std::env::var("UID").unwrap_or_else(|_| "1000".to_string())
}

#[cfg(unix)]
async fn read_reply_for_serial<R>(
    reader: &mut R,
    expected_serial: u32,
) -> Result<DbusReply, DbusWireError>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;

    for _ in 0..32 {
        let mut header = [0u8; 16];
        reader.read_exact(&mut header).await?;
        let little_endian = header[0] == b'l';
        let read_u32 = |s: &[u8]| -> u32 {
            let b: [u8; 4] = s.try_into().unwrap_or([0; 4]);
            if little_endian {
                u32::from_le_bytes(b)
            } else {
                u32::from_be_bytes(b)
            }
        };
        let body_len = read_u32(&header[4..8]) as usize;
        let fields_len = read_u32(&header[12..16]) as usize;
        let padded_fields = align_offset(16 + fields_len, 8) - 16;
        let remaining = padded_fields + body_len;

        let mut full = Vec::with_capacity(16 + remaining);
        full.extend_from_slice(&header);
        full.resize(16 + remaining, 0);
        reader.read_exact(&mut full[16..]).await?;

        let decoded = decode_message(&full)?;
        if decoded.reply_serial == Some(expected_serial) {
            return Ok(decoded);
        }
    }
    Err(DbusWireError::MalformedMessage(format!(
        "no D-Bus reply received for serial {expected_serial}"
    )))
}
