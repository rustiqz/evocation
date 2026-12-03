//! Messages on the wire: a 4-byte big-endian length, then that many bytes of
//! JSON. A length above [`MAX_FRAME`] is an error, so a bad peer cannot make
//! a node allocate without limit.

use std::io::{self, Read, Write};

/// The largest frame accepted: far more than any lock-service message.
pub const MAX_FRAME: usize = 1 << 20;

/// Write one frame.
pub fn write(out: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let len = u32::try_from(body.len())
        .ok()
        .filter(|&n| n as usize <= MAX_FRAME)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
    out.write_all(&len.to_be_bytes())?;
    out.write_all(body)?;
    out.flush()
}

/// Read one frame. `Ok(None)` at a clean end of the stream.
pub fn read(input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match input.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut body = vec![0u8; len];
    input.read_exact(&mut body)?;
    Ok(Some(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_back_to_back() {
        let mut wire = Vec::new();
        for body in [
            &b"{}"[..],
            b"",
            b"{\"from\":2,\"msg\":{\"Acquire\":{\"req\":1}}}",
        ] {
            write(&mut wire, body).unwrap();
        }
        let mut input = &wire[..];
        assert_eq!(read(&mut input).unwrap().unwrap(), b"{}");
        assert_eq!(read(&mut input).unwrap().unwrap(), b"");
        assert_eq!(read(&mut input).unwrap().unwrap().len(), 38);
        assert_eq!(read(&mut input).unwrap(), None);
    }

    #[test]
    fn an_oversized_or_cut_frame_is_an_error() {
        let mut input = &((MAX_FRAME as u32 + 1).to_be_bytes())[..];
        assert_eq!(
            read(&mut input).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        let mut cut = &[0, 0, 0, 9, b'{'][..];
        assert_eq!(
            read(&mut cut).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(write(&mut Vec::new(), &vec![0; MAX_FRAME + 1]).is_err());
    }
}
