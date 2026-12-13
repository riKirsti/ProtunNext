//! Optional PCAP writer for raw IP packets. Disabled unless a caller supplies a writer.
use std::io::{self, Write};
use std::time::Duration;
pub struct Capture<W: Write> {
    writer: W,
    written: u64,
    limit: u64,
}
impl<W: Write> Capture<W> {
    pub(crate) fn resume(writer: W, written: u64, limit: u64) -> io::Result<Self> {
        if written < 24 || written > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "capture append bounds",
            ));
        }
        Ok(Self {
            writer,
            written,
            limit,
        })
    }
    pub fn new(mut writer: W, limit: u64) -> io::Result<Self> {
        if limit < 24 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "capture limit"));
        }
        writer.write_all(&0xa1b2c3d4u32.to_le_bytes())?;
        writer.write_all(&2u16.to_le_bytes())?;
        writer.write_all(&4u16.to_le_bytes())?;
        writer.write_all(&[0; 8])?;
        writer.write_all(&65535u32.to_le_bytes())?;
        writer.write_all(&101u32.to_le_bytes())?;
        Ok(Self {
            writer,
            written: 24,
            limit,
        })
    }
    pub fn packet(&mut self, wall: Duration, packet: &[u8]) -> io::Result<bool> {
        if packet.len() > 65535 || wall.as_secs() > u32::MAX as u64 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "pcap packet"));
        }
        let size = 16 + packet.len() as u64;
        if size > self.limit - self.written {
            return Ok(false);
        }
        let mut header = [0; 16];
        header[..4].copy_from_slice(&(wall.as_secs() as u32).to_le_bytes());
        header[4..8].copy_from_slice(&wall.subsec_micros().to_le_bytes());
        let length = (packet.len() as u32).to_le_bytes();
        header[8..12].copy_from_slice(&length);
        header[12..].copy_from_slice(&length);
        self.writer.write_all(&header)?;
        self.writer.write_all(packet)?;
        self.written += size;
        Ok(true)
    }
    pub fn finish(mut self) -> io::Result<W> {
        self.writer.flush()?;
        Ok(self.writer)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn append_capacity_is_exact_even_at_the_counter_limit() {
        for written in [24, 4096, u64::MAX - 65_551, u64::MAX - 16, u64::MAX] {
            for len in [0, 1, 20, 1500, 65_535] {
                let size = 16 + len as u64;
                for space in [0, size - 1, size, size + 1] {
                    let limit = written.saturating_add(space);
                    let mut capture = Capture::resume(Vec::new(), written, limit).unwrap();
                    let accepted = capture.packet(Duration::ZERO, &vec![7; len]).unwrap();
                    assert_eq!(
                        accepted,
                        u128::from(written) + u128::from(size) <= u128::from(limit)
                    );
                    let bytes = capture.finish().unwrap();
                    assert_eq!(bytes.len(), if accepted { size as usize } else { 0 });
                }
            }
        }
    }

    #[test]
    fn record_layout_survives_short_writes() {
        #[derive(Default)]
        struct Short(Vec<u8>, usize);
        impl Write for Short {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let n = bytes.len().min(self.1);
                self.0.extend_from_slice(&bytes[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        for chunk in 1..=17 {
            let mut capture = Capture::resume(Short(Vec::new(), chunk), 24, 43).unwrap();
            assert!(
                capture
                    .packet(Duration::new(42, 123_456_789), &[1, 2, 3])
                    .unwrap()
            );
            let bytes = capture.finish().unwrap().0;
            assert_eq!(
                bytes,
                [42, 0, 0, 0, 64, 226, 1, 0, 3, 0, 0, 0, 3, 0, 0, 0, 1, 2, 3]
            );
        }
    }

    #[test]
    fn stops_at_boundary_without_partial_record() {
        let mut c = Capture::new(Vec::new(), 60).unwrap();
        assert!(c.packet(Duration::from_secs(1), &[0x45; 20]).unwrap());
        assert!(!c.packet(Duration::from_secs(2), &[0x45; 20]).unwrap());
        let bytes = c.finish().unwrap();
        assert_eq!(bytes.len(), 60);
        assert_eq!(&bytes[20..24], &101u32.to_le_bytes());
    }
}
