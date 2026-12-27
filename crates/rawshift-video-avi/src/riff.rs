//! The chunk layer: bounded reads, and the walk over RIFF chunks.

use std::io::{BufReader, ErrorKind, Read, Seek, SeekFrom};

use rawshift_video_core::VideoResult;

/// A file of known length. No read can ask for more than the file holds, so a
/// crafted size cannot cause a large allocation.
pub struct Source<R> {
    reader: BufReader<R>,
    position: u64,
    len: u64,
}

/// One chunk: a four-character id, a size, and that many bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    pub id: [u8; 4],
    /// Where the body starts.
    pub body: u64,
    /// The size the header states.
    pub size: u32,
}

impl Chunk {
    /// Where the body ends, by the stated size.
    pub fn end(&self) -> u64 {
        self.body + u64::from(self.size)
    }

    /// Where the next chunk starts. Bodies are padded to an even length.
    pub fn next(&self) -> u64 {
        self.end() + u64::from(self.size & 1)
    }

    /// Where the children of this list end, in a parent that ends at `parent`.
    ///
    /// A recorder that was cut off never filled the size in. It left 0 or the
    /// largest value there, and both mean that the list runs on.
    pub fn list_end(&self, parent: u64) -> u64 {
        if self.size < 4 {
            parent
        } else {
            self.end().min(parent)
        }
    }
}

impl<R: Read + Seek> Source<R> {
    pub fn new(mut reader: R) -> VideoResult<Self> {
        let len = reader.seek(SeekFrom::End(0))?;
        reader.seek(SeekFrom::Start(0))?;
        Ok(Self {
            reader: BufReader::new(reader),
            position: 0,
            len,
        })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    /// Fill `out` from `offset`.
    fn read_into(&mut self, offset: u64, out: &mut [u8]) -> VideoResult<()> {
        // Within one buffer this moves without a system call.
        let result = match i64::try_from(i128::from(offset) - i128::from(self.position)) {
            Ok(distance) => self.reader.seek_relative(distance),
            Err(_) => self.reader.seek(SeekFrom::Start(offset)).map(drop),
        }
        .and_then(|()| self.reader.read_exact(out));
        if let Err(error) = result {
            // Where a failed read leaves the reader is not specified.
            self.position = self.reader.seek(SeekFrom::Start(0))?;
            return Err(error.into());
        }
        self.position = offset + out.len() as u64;
        Ok(())
    }

    /// The `size` bytes at `offset`.
    pub fn read(&mut self, offset: u64, size: u32) -> VideoResult<Vec<u8>> {
        if offset
            .checked_add(size.into())
            .is_none_or(|end| end > self.len)
        {
            return Err(std::io::Error::from(ErrorKind::UnexpectedEof).into());
        }
        let mut data = vec![0; size as usize];
        self.read_into(offset, &mut data)?;
        Ok(data)
    }

    /// The four bytes at `offset`, such as the type of a list.
    pub fn four(&mut self, offset: u64) -> VideoResult<[u8; 4]> {
        let mut out = [0; 4];
        self.read_into(offset, &mut out)?;
        Ok(out)
    }

    /// The chunk at `offset`, or `None` when no chunk header fits before `end`.
    pub fn chunk(&mut self, offset: u64, end: u64) -> VideoResult<Option<Chunk>> {
        if offset
            .checked_add(8)
            .is_none_or(|body| body > end.min(self.len))
        {
            return Ok(None);
        }
        let mut header = [0; 8];
        self.read_into(offset, &mut header)?;
        let [a, b, c, d, size @ ..] = header;
        Ok(Some(Chunk {
            id: [a, b, c, d],
            body: offset + 8,
            size: u32::from_le_bytes(size),
        }))
    }
}

/// The little-endian `u16` at `at`.
pub fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..)?.first_chunk()?;
    Some(u16::from_le_bytes(*bytes))
}

/// The little-endian `u32` at `at`.
pub fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..)?.first_chunk()?;
    Some(u32::from_le_bytes(*bytes))
}

/// The little-endian `u64` at `at`.
pub fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    let bytes = data.get(at..)?.first_chunk()?;
    Some(u64::from_le_bytes(*bytes))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use rawshift_video_core::VideoError;

    use super::*;

    #[test]
    fn chunks_are_padded_to_an_even_length() {
        let mut source = Source::new(Cursor::new(b"abcd\x03\0\0\0xyz\0next\0\0\0\0")).unwrap();
        let chunk = source.chunk(0, 100).unwrap().unwrap();
        assert_eq!((chunk.body, chunk.size, chunk.end()), (8, 3, 11));
        let next = source.chunk(chunk.next(), 100).unwrap().unwrap();
        assert_eq!(next.id, *b"next");
        assert_eq!(source.chunk(next.next(), 100).unwrap(), None);
        assert_eq!(source.chunk(u64::MAX, u64::MAX).unwrap(), None);
    }

    #[test]
    fn a_list_without_a_size_runs_to_the_end_of_its_parent() {
        let list = |size| Chunk {
            id: *b"LIST",
            body: 8,
            size,
        };
        assert_eq!(list(0).list_end(500), 500);
        assert_eq!(list(u32::MAX).list_end(500), 500);
        assert_eq!(list(40).list_end(500), 48);
    }

    #[test]
    fn a_read_past_the_end_is_refused_before_it_allocates() {
        let mut source = Source::new(Cursor::new([1u8, 2, 3, 4, 5])).unwrap();
        assert!(matches!(
            source.read(2, u32::MAX),
            Err(VideoError::Io(e)) if e.kind() == ErrorKind::UnexpectedEof
        ));
        assert!(source.read(u64::MAX, 1).is_err());
        assert_eq!(source.read(3, 2).unwrap(), [4, 5]);
        assert_eq!(source.read(0, 2).unwrap(), [1, 2]);
    }
}
