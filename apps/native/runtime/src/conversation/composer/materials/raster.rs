//! Cheap in-process checks on the actual bytes being handed to the adapter.
//! Run before the shared pixel decoder to reject bad framing and excessive dimensions.
use super::Error;

fn dimensions(w: u32, h: u32) -> Result<(), Error> {
    if w == 0 || h == 0 {
        return Err(Error::Unsupported);
    }
    if w > 8192 || h > 8192 || w * h > 16_777_216 {
        return Err(Error::Limit);
    }
    Ok(())
}
fn be(data: &[u8]) -> u32 {
    u32::from_be_bytes(data[..4].try_into().unwrap())
}
fn le16(data: &[u8]) -> u32 {
    u16::from_le_bytes([data[0], data[1]]) as u32
}
fn be16(data: &[u8]) -> u32 {
    u16::from_be_bytes([data[0], data[1]]) as u32
}

fn png(mut rest: &[u8]) -> Result<(), Error> {
    use flate2::{Crc, Decompress, FlushDecompress, Status};
    let bad = || Error::Unsupported;
    if rest.len() < 25 || be(rest) != 13 || &rest[4..8] != b"IHDR" {
        return Err(bad());
    }
    let (w, h) = (be(&rest[8..]), be(&rest[12..]));
    dimensions(w, h)?;
    let channels = match rest[17] {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return Err(bad()),
    };
    let depth = rest[16] as u32;
    if !matches!(depth, 1 | 2 | 4 | 8 | 16) || rest[18..20] != [0, 0] || rest[20] > 1 {
        return Err(bad());
    }
    let row = (w * depth * channels).div_ceil(8) as u64 + 1;
    let normal = rest[20] == 0;
    let expected = row * u64::from(h);
    let limit = if normal {
        expected
    } else {
        expected + 16 * u64::from(h)
    };
    let mut decoder = Decompress::new(true);
    let mut buf = [0; 16384];
    let mut ended = false;
    while rest.len() >= 12 {
        let n = be(rest) as usize;
        if n > rest.len() - 12 {
            return Err(bad());
        }
        let mut crc = Crc::new();
        crc.update(&rest[4..8 + n]);
        if crc.sum() != be(&rest[8 + n..]) {
            return Err(bad());
        }
        match &rest[4..8] {
            b"IDAT" => {
                let mut input = &rest[8..8 + n];
                // A decoder can consume the last compressed byte while it
                // still has scanlines buffered. Drain them before checking IEND.
                let mut drain = false;
                while !input.is_empty() || drain {
                    if ended {
                        return Err(bad());
                    }
                    let (start, offset) = (decoder.total_in(), decoder.total_out());
                    let status = decoder
                        .decompress(input, &mut buf, FlushDecompress::None)
                        .map_err(|_| bad())?;
                    let consumed = (decoder.total_in() - start) as usize;
                    let written = (decoder.total_out() - offset) as usize;
                    if input.is_empty() && written == 0 {
                        ended = status == Status::StreamEnd;
                        break;
                    }
                    if decoder.total_out() > limit || consumed + written == 0 {
                        return Err(bad());
                    }
                    if normal
                        && buf[..written]
                            .iter()
                            .skip(((row - offset % row) % row) as usize)
                            .step_by(row as usize)
                            .any(|&v| v > 4)
                    {
                        return Err(bad());
                    }
                    ended = status == Status::StreamEnd;
                    input = &input[consumed..];
                    drain = !ended && written == buf.len();
                }
            }
            b"IEND"
                if n == 0
                    && rest.len() == 12
                    && ended
                    && decoder.total_out() > 0
                    && (!normal || decoder.total_out() == expected) =>
            {
                return Ok(());
            }
            b"IEND" => return Err(bad()),
            _ => {}
        }
        rest = &rest[12 + n..];
    }
    Err(bad())
}

fn gif(mut data: &[u8]) -> Result<(), Error> {
    let bad = || Error::Unsupported;
    if data.len() < 13 {
        return Err(bad());
    }
    dimensions(le16(&data[6..]), le16(&data[8..]))?;
    let table = |flags: u8| {
        if flags & 128 == 0 {
            0
        } else {
            6usize << (flags & 7)
        }
    };
    data = data.get(13 + table(data[10])..).ok_or_else(bad)?;
    let mut frame = false;
    while !data.is_empty() {
        match data[0] {
            0x3b if frame && data.len() == 1 => return Ok(()),
            0x21 if data.len() >= 2 => data = &data[2..],
            0x2c if data.len() >= 10 => {
                dimensions(le16(&data[5..]), le16(&data[7..]))?;
                data = data.get(10 + table(data[9])..).ok_or_else(bad)?;
                if data.len() < 3 || !(2..=8).contains(&data[0]) || data[1] == 0 {
                    return Err(bad());
                }
                frame = true;
                data = &data[1..];
            }
            _ => return Err(bad()),
        }
        loop {
            let n = *data.first().ok_or_else(bad)? as usize;
            data = data.get(n + 1..).ok_or_else(bad)?;
            if n == 0 {
                break;
            }
        }
    }
    Err(bad())
}

fn jpeg(mut data: &[u8]) -> Result<(), Error> {
    let mut frame = false;
    while data.len() >= 4 && data[0] == 255 {
        if data[1] == 255 {
            data = &data[1..];
            continue;
        }
        let n = be16(&data[2..]) as usize;
        if n < 2 || n + 2 > data.len() {
            break;
        }
        match data[1] {
            0xc0..=0xc2 if n >= 11 => {
                dimensions(be16(&data[7..]), be16(&data[5..]))?;
                frame = true
            }
            0xda if frame && n >= 8 && data.len() > n + 4 && data.ends_with(&[255, 217]) => {
                return Ok(());
            }
            _ => {}
        }
        data = &data[n + 2..];
    }
    Err(Error::Unsupported)
}

fn webp(data: &[u8]) -> Result<(), Error> {
    if data.len() < 20
        || u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize != data.len() - 8
    {
        return Err(Error::Unsupported);
    }
    let mut rest = &data[12..];
    let mut frame = false;
    while rest.len() >= 8 {
        let n = u32::from_le_bytes(rest[4..8].try_into().unwrap()) as usize;
        if n > rest.len() - 8 {
            return Err(Error::Unsupported);
        }
        let chunk = &rest[8..8 + n];
        match &rest[..4] {
            b"VP8 " if n > 10 && chunk[3..6] == [157, 1, 42] => {
                dimensions(le16(&chunk[6..]) & 16383, le16(&chunk[8..]) & 16383)?;
                frame = true
            }
            b"VP8L" if n > 5 && chunk[0] == 47 => {
                let v = u32::from_le_bytes(chunk[1..5].try_into().unwrap());
                dimensions(1 + (v & 16383), 1 + ((v >> 14) & 16383))?;
                frame = true
            }
            b"VP8X" if n == 10 => {
                let size = |v: &[u8]| 1 + le16(v) + ((v[2] as u32) << 16);
                dimensions(size(&chunk[4..]), size(&chunk[7..]))?
            }
            _ => {}
        }
        rest = rest.get(8 + n + (n % 2)..).ok_or(Error::Unsupported)?;
    }
    if frame && rest.is_empty() {
        Ok(())
    } else {
        Err(Error::Unsupported)
    }
}
#[test]
fn png_checks_all_scanlines_even_when_the_compressed_chunk_fits_in_one_read() {
    use std::io::Write;
    use flate2::{Compression, Crc, write::ZlibEncoder};
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        bytes.extend((data.len() as u32).to_be_bytes());
        bytes.extend(kind);
        bytes.extend(data);
        let mut crc = Crc::new();
        crc.update(kind);
        crc.update(data);
        bytes.extend(crc.sum().to_be_bytes());
    };
    chunk(b"IHDR", &[0,0,1,144,0,0,0,180,8,2,0,0,0]);
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    for _ in 0..180 {
        encoder.write_all(&[0; 1201]).unwrap();
    }
    chunk(b"IDAT", &encoder.finish().unwrap());
    chunk(b"IEND", &[]);
    assert!(image::load_from_memory(&bytes).is_ok());
    assert_eq!(validate("image/png", &bytes), Ok(()));
    bytes.pop();
    assert!(validate("image/png", &bytes).is_err());
}

pub(super) fn validate(mime: &str, data: &[u8]) -> Result<(), Error> {
    match mime {
        "image/png" => png(&data[8..]),
        "image/gif" => gif(data),
        "image/jpeg" => jpeg(&data[2..]),
        "image/webp" => webp(data),
        _ => Err(Error::Unsupported),
    }
}
