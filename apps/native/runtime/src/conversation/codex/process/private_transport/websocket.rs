//! RFC 6455 client subset for `app-server proxy` pipes only. No network,
//! extensions, redirects, binary messages or reconnect. Any error is terminal.
use super::MAX_FRAME_BYTES;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::{self, BufRead, Read, Write};

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| io::ErrorKind::Other)?;
    Ok(bytes)
}

pub(super) fn handshake(writer: &mut impl Write, reader: &mut impl BufRead) -> io::Result<()> {
    let key = STANDARD.encode(random::<16>()?);
    write!(
        writer,
        "GET / HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    )?;
    writer.flush()?;
    upgrade(reader, &key)
}

pub(super) fn upgrade(reader: &mut impl BufRead, key: &str) -> io::Result<()> {
    let digest =
        sha1_smol::Sha1::from(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11")).digest();
    let expected = STANDARD.encode(digest.bytes());
    let mut headers = reader.take(16384);
    let mut line = String::new();
    headers.read_line(&mut line)?;
    if !line.starts_with("HTTP/1.1 101 ") || !line.ends_with("\r\n") {
        return Err(invalid());
    }
    let (mut accept, mut connection, mut websocket) = (false, false, false);
    loop {
        line.clear();
        headers.read_line(&mut line)?;
        let line = line.strip_suffix("\r\n").ok_or_else(invalid)?;
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').ok_or_else(invalid)?;
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "sec-websocket-accept" if !accept && value == expected => accept = true,
            "connection" if !connection && value.eq_ignore_ascii_case("upgrade") => {
                connection = true
            }
            "upgrade" if !websocket && value.eq_ignore_ascii_case("websocket") => websocket = true,
            "sec-websocket-accept"
            | "connection"
            | "upgrade"
            | "sec-websocket-extensions"
            | "sec-websocket-protocol" => return Err(invalid()),
            _ => (),
        }
    }
    if accept && connection && websocket {
        Ok(())
    } else {
        Err(invalid())
    }
}

pub(super) fn send(writer: &mut impl Write, opcode: u8, data: &[u8]) -> io::Result<()> {
    if data.len() as u64 > MAX_FRAME_BYTES {
        return Err(invalid());
    }
    let mask = random::<4>()?;
    let mut frame = Vec::with_capacity(data.len() + 14);
    frame.push(0x80 | opcode);
    match data.len() {
        n @ 0..=125 => frame.push(0x80 | n as u8),
        n @ 126..=65535 => {
            frame.push(0xfe);
            frame.extend((n as u16).to_be_bytes());
        }
        n => {
            frame.push(0xff);
            frame.extend((n as u64).to_be_bytes());
        }
    }
    frame.extend(mask);
    frame.extend(data.iter().enumerate().map(|(i, byte)| byte ^ mask[i % 4]));
    writer.write_all(&frame)?;
    writer.flush()
}

fn read<const N: usize>(reader: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub(super) fn message(
    reader: &mut impl Read,
    mut pong: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<String> {
    read_message::<false>(reader, &mut pong)?.ok_or_else(invalid)
}

#[cfg(test)]
pub(super) fn client_message(
    reader: &mut impl Read,
    pong: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<String> {
    let mut pong = pong;
    loop {
        if let Some(message) = read_message::<true>(reader, &mut pong)? {
            return Ok(message);
        }
    }
}

pub(super) fn read_message<const MASKED: bool>(
    reader: &mut impl Read,
    mut pong: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<Option<String>> {
    let mut data = Vec::new();
    let mut fragmented = false;
    loop {
        let [first, second] = read(reader)?;
        let fin = first & 128 != 0;
        let opcode = first & 15;
        if (second & 128 != 0) != MASKED {
            return Err(invalid());
        }
        let second = second & 127;
        if first & 0x70 != 0 || (opcode >= 8 && (!fin || second > 125)) {
            return Err(invalid());
        }
        let length = match second {
            126 => u16::from_be_bytes(read(reader)?) as u64,
            127 => u64::from_be_bytes(read(reader)?),
            n => n as u64,
        };
        if (second == 126 && length < 126) || (second == 127 && length <= 65535) {
            return Err(invalid());
        }
        let mask: [u8; 4] = if MASKED { read(reader)? } else { [0; 4] };
        let mut payload_read = |bytes: &mut [u8]| -> io::Result<()> {
            reader.read_exact(bytes)?;
            if MASKED {
                for (i, v) in bytes.iter_mut().enumerate() {
                    *v ^= mask[i % 4];
                }
            }
            Ok(())
        };
        match opcode {
            8 => return Err(io::ErrorKind::UnexpectedEof.into()),
            9 | 10 => {
                let mut payload = [0; 125];
                let payload = &mut payload[..length as usize];
                payload_read(payload)?;
                if opcode == 9 {
                    pong(payload)?;
                }
                // Yield between complete client frames, never mid-message:
                // the relay must poll freeze even during a heartbeat burst.
                if MASKED && !fragmented { return Ok(None); }
                continue;
            }
            0 if fragmented => (),
            1 if !fragmented => (),
            _ => return Err(invalid()),
        }
        let offset = data.len();
        if length > MAX_FRAME_BYTES - offset as u64 {
            return Err(invalid());
        }
        data.resize(offset + length as usize, 0);
        payload_read(&mut data[offset..])?;
        if fin {
            return String::from_utf8(data).map(Some).map_err(|_| invalid());
        }
        fragmented = true;
    }
}

#[test]
fn quit15_control_yields_without_waiting_for_text_but_not_mid_fragment() {
    let mut bytes = Vec::new();
    send(&mut bytes, 9, b"ping").unwrap();
    send(&mut bytes, 10, b"pong").unwrap();
    let mut input = &bytes[..];
    let mut pongs = Vec::new();
    for _ in 0..2 {
        let frame = read_message::<true>(&mut input, |v| { pongs.push(v.to_vec()); Ok(()) });
        assert_eq!(frame.unwrap(), None);
    }
    assert_eq!(pongs, [b"ping"]);
    assert!(input.is_empty());
    bytes.clear();
    send(&mut bytes, 1, b"a").unwrap();
    bytes[0] &= 0x7f;
    send(&mut bytes, 9, b"").unwrap();
    assert!(client_message(&mut &bytes[..], |_| Ok(())).is_err());
    send(&mut bytes, 0, b"b").unwrap();
    assert_eq!(client_message(&mut &bytes[..], |_| Ok(())).unwrap(), "ab");
}
