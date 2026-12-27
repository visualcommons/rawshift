//! The KLV layer: bounded reads, and items of a key, a length, and a value.

use std::io::{BufReader, ErrorKind, Read, Seek, SeekFrom};

use rawshift_video_core::VideoResult;

/// A universal label: a registered 16-byte name. Byte 7 is the version of the
/// register, which readers ignore, so labels are compared from byte 8.
pub type Label = [u8; 16];

/// What every universal label starts with.
const LABEL_PREFIX: [u8; 4] = [0x06, 0x0e, 0x2b, 0x34];

/// A file of known length. No read can ask for more than the file holds, so a
/// crafted length cannot cause a large allocation.
pub struct Source<R> {
    reader: BufReader<R>,
    position: u64,
    len: u64,
}

/// One item. The value may run past the end of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Klv {
    pub key: Label,
    /// Where the key starts.
    pub start: u64,
    /// Where the value starts.
    pub value: u64,
    /// Where the value ends, and the next item starts.
    pub end: u64,
}

impl Klv {
    /// The length of the value.
    pub fn len(&self) -> u64 {
        self.end - self.value
    }

    /// Whether this is a partition pack, which starts a partition.
    pub fn is_partition(&self) -> bool {
        self.is_structure() && matches!(self.key[13], 0x02..=0x04)
    }

    /// Whether this is a segment of an index table.
    pub fn is_index(&self) -> bool {
        self.is_structure() && self.key[13] == 0x10
    }

    /// Whether this is the random index pack, which ends a file.
    pub fn is_random_index(&self) -> bool {
        self.is_structure() && self.key[13] == 0x11
    }

    /// Whether the key is a universal label of `category`.
    fn is_registered(&self, category: u8) -> bool {
        self.key.starts_with(&LABEL_PREFIX) && self.key[4] == category
    }

    fn is_structure(&self) -> bool {
        self.is_registered(0x02) && self.key[8..13] == [0x0d, 0x01, 0x02, 0x01, 0x01]
    }

    /// The kind of set this is, for a set of header metadata.
    pub fn set_kind(&self) -> Option<u8> {
        (self.is_registered(0x02) && self.key[8..14] == [0x0d, 0x01, 0x01, 0x01, 0x01, 0x01])
            .then_some(self.key[14])
    }

    /// Whether this is in the essence container: an element of a track, or a
    /// system item, which describes the elements after it.
    pub fn is_essence(&self) -> bool {
        let is_system = self.is_registered(0x02) && self.key[8..12] == [0x0d, 0x01, 0x03, 0x01];
        is_system || self.element().is_some()
    }

    /// The number of the track that this is an element of.
    pub fn element(&self) -> Option<[u8; 4]> {
        let [.., a, b, c, d] = self.key;
        // The register's own keys, and those that Avid writes.
        (self.is_registered(0x01)
            && self.key[5] == 0x02
            && matches!(
                self.key[8..12],
                [0x0d, 0x01, 0x03, 0x01] | [0x0e, 0x04, 0x03, 0x01]
            ))
        .then_some([a, b, c, d])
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

    /// The bytes from `start` to `end`.
    pub fn read(&mut self, start: u64, end: u64) -> VideoResult<Vec<u8>> {
        let size = end
            .checked_sub(start)
            .filter(|_| end <= self.len)
            .and_then(|size| usize::try_from(size).ok())
            .ok_or_else(|| std::io::Error::from(ErrorKind::UnexpectedEof))?;
        let mut data = vec![0; size];
        self.read_into(start, &mut data)?;
        Ok(data)
    }

    /// The item at `offset`, or `None` when no item starts there before `end`.
    pub fn klv(&mut self, offset: u64, end: u64) -> VideoResult<Option<Klv>> {
        // The key, and the first byte of the length.
        const SHORTEST: u64 = 17;

        let end = end.min(self.len);
        if offset.checked_add(SHORTEST).is_none_or(|next| next > end) {
            return Ok(None);
        }
        let mut head = [0; SHORTEST as usize];
        self.read_into(offset, &mut head)?;
        let [key @ .., first] = head;
        // Keys of private items can be anything, but this is not one.
        if key.starts_with(&[0; 4]) {
            return Ok(None);
        }
        let mut value = offset + SHORTEST;
        // A length below 128 is in the first byte. Otherwise that byte counts
        // the bytes that hold it.
        let mut length = u64::from(first);
        if first >= 0x80 {
            let count = u64::from(first & 0x7f);
            if !(1..=8).contains(&count) || value + count > end {
                return Ok(None);
            }
            let mut bytes = [0; 8];
            self.read_into(value, &mut bytes[8 - count as usize..])?;
            length = u64::from_be_bytes(bytes);
            value += count;
        }
        Ok(value.checked_add(length).map(|end| Klv {
            key,
            start: offset,
            value,
            end,
        }))
    }
}

/// The items of a local set: a two-byte tag, a two-byte length, and a value.
///
/// Stops at the first item that runs past the end.
pub fn local_set(mut data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let ([a, b, c, d], rest) = data.split_first_chunk()?;
        let (value, rest) = rest.split_at_checked(u16::from_be_bytes([*c, *d]).into())?;
        data = rest;
        Some((u16::from_be_bytes([*a, *b]), value))
    })
}

/// The big-endian `u32` at `at`.
pub fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..)?.first_chunk()?;
    Some(u32::from_be_bytes(*bytes))
}

/// The big-endian `u64` at `at`.
pub fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    let bytes = data.get(at..)?.first_chunk()?;
    Some(u64::from_be_bytes(*bytes))
}

/// The items of a batch or an array: a count, the size of an item, the items.
pub fn batch(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let count = u32_at(data, 0).unwrap_or(0) as usize;
    let size = u32_at(data, 4).unwrap_or(0) as usize;
    data.get(8..)
        .unwrap_or_default()
        .chunks_exact(size.max(1))
        .take(count)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn item(length: &[u8], value: &[u8]) -> Vec<u8> {
        let key = [
            6, 0x0e, 0x2b, 0x34, 1, 2, 1, 1, 0x0d, 1, 3, 1, 0x15, 1, 5, 1,
        ];
        [&key, length, value].concat()
    }

    fn read(file: Vec<u8>) -> Option<(u64, u64)> {
        let mut source = Source::new(Cursor::new(file)).unwrap();
        let klv = source.klv(0, u64::MAX).unwrap()?;
        Some((klv.value, klv.len()))
    }

    #[test]
    fn lengths_are_short_or_counted() {
        assert_eq!(read(item(&[3], b"abc")), Some((17, 3)));
        assert_eq!(read(item(&[0x83, 0, 0, 3], b"abc")), Some((20, 3)));
        let long = [0x88, 0, 0, 0, 1, 0, 0, 0, 0];
        assert_eq!(read(item(&long, &[])), Some((25, 1 << 32)));
    }

    #[test]
    fn what_is_not_an_item_is_none() {
        assert_eq!(read(vec![0; 40]), None, "no key");
        assert_eq!(read(item(&[0x80], &[0; 9])), None, "no fixed length");
        assert_eq!(read(item(&[0x89], &[0; 9])), None, "too wide");
        assert_eq!(read(item(&[0x84, 0], &[])), None, "cut off");
        assert_eq!(read(item(&[0x88], &[0xff; 8])), None, "past any file");
        assert_eq!(read(item(&[], &[])), None);
    }

    #[test]
    fn private_items_are_read_but_mean_nothing() {
        let mut file = item(&[0], &[]);
        let klv = |file| Source::new(Cursor::new(file)).unwrap().klv(0, 99).unwrap();
        assert!(klv(file.clone()).unwrap().is_essence());
        file[0] = 0x80;
        let private = klv(file).unwrap();
        assert!(!private.is_essence() && !private.is_partition());
        assert_eq!((private.element(), private.set_kind()), (None, None));
    }

    #[test]
    fn a_local_set_ends_at_a_damaged_item() {
        let data = [0x3c, 0x0a, 0, 2, 7, 8, 0x48, 0x01, 0, 9, 1];
        let items: Vec<_> = local_set(&data).collect();
        assert_eq!(items, [(0x3c0a, &[7, 8][..])]);
    }

    #[test]
    fn a_batch_never_reads_past_its_value() {
        let data = [0xff, 0, 0, 0, 0, 0, 0, 2, 1, 2, 3, 4, 5];
        assert_eq!(batch(&data).collect::<Vec<_>>(), [[1, 2], [3, 4]]);
        assert_eq!(batch(&data[..6]).count(), 0);
    }

    #[test]
    fn a_read_past_the_end_is_refused_before_it_allocates() {
        let mut source = Source::new(Cursor::new([1u8, 2, 3])).unwrap();
        assert!(source.read(1, u64::MAX).is_err());
        assert!(source.read(2, 1).is_err());
        assert_eq!(source.read(1, 3).unwrap(), [2, 3]);
        assert_eq!(source.read(0, 1).unwrap(), [1]);
    }
}
