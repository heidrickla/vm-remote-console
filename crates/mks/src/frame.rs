//! Big-endian reader over an in-memory buffer.

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("unexpected end of data (need {0} bytes, have {1})")]
    Underflow(usize, usize),
}

pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8], ReadError> {
        if self.remaining() < n {
            return Err(ReadError::Underflow(n, self.remaining()));
        }
        let out = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }

    pub fn u8(&mut self) -> Result<u8, ReadError> {
        Ok(self.take(1)?[0])
    }

    pub fn i8(&mut self) -> Result<i8, ReadError> {
        Ok(self.take(1)?[0] as i8)
    }

    pub fn u16(&mut self) -> Result<u16, ReadError> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    pub fn i16(&mut self) -> Result<i16, ReadError> {
        let b = self.take(2)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    pub fn u32(&mut self) -> Result<u32, ReadError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn i32(&mut self) -> Result<i32, ReadError> {
        let b = self.take(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn u64(&mut self) -> Result<u64, ReadError> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_be_bytes(a))
    }

    /// VNC Tight varint length: 1-3 bytes with continuation high bits.
    pub fn tight_len(&mut self) -> Result<usize, ReadError> {
        let mut len = self.u8()? as usize;
        if len & 0x80 != 0 {
            len &= 0x7f;
            len += (self.u8()? as usize) << 7;
            if len & 0x4000 != 0 {
                len &= 0x3fff;
                len += (self.u8()? as usize) << 14;
            }
        }
        Ok(len)
    }
}

/// Writer for outgoing client messages.
#[derive(Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn u8(mut self, v: u8) -> Self {
        self.buf.push(v);
        self
    }

    pub fn u16(mut self, v: u16) -> Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn i16(self, v: i16) -> Self {
        self.u16(v as u16)
    }

    pub fn u32(mut self, v: u32) -> Self {
        self.buf.extend_from_slice(&v.to_be_bytes());
        self
    }

    pub fn i32(self, v: i32) -> Self {
        self.u32(v as u32)
    }

    pub fn bytes(mut self, v: &[u8]) -> Self {
        self.buf.extend_from_slice(v);
        self
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_roundtrip() {
        let data = [0x01, 0x02, 0x00, 0x64, 0x00, 0x00, 0x01, 0x00];
        let mut r = Reader::new(&data);
        assert_eq!(r.u8().unwrap(), 1);
        assert_eq!(r.u16().unwrap(), 0x0200);
        assert_eq!(r.u32().unwrap(), 0x64000001);
        assert!(r.remaining() == 1);
    }

    #[test]
    fn writer_roundtrip() {
        let b = Writer::new().u8(127).u16(300).i32(-260).finish();
        assert_eq!(b, vec![127, 1, 44, 255, 255, 254, 252]);
    }

    #[test]
    fn tight_len() {
        let data = [160, 0x7f];
        let mut r = Reader::new(&data);
        assert_eq!(r.u8().unwrap(), 160);
        assert_eq!(r.tight_len().unwrap(), 0x7f);
        let data = [0xff, 0x02];
        let mut r = Reader::new(&data);
        assert_eq!(r.tight_len().unwrap(), 0x17f);
    }
}
