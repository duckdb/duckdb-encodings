//! The dataset with the conversion tables of all encodings and the names they are registered under.
//!
//! `scripts/converter.py` generates it. All tables are compressed together in one ZSTD frame, since the tables of
//! different vendors for the same encoding are similar; a table is unpacked the first time it is used, and the
//! decompressed frame is dropped again. Layout (little endian):
//!
//! ```text
//! "DKENC001", u32 table_count, u32 name_count, u32 decompressed size of the frame
//! table_count x { u32 offset, u32 size, u32 map_size, u8 lookup_bytes, u8 max_output_bytes, u16 0 }
//! name_count x { u32 table, u16 name_length, name }
//! the ZSTD frame with the serialized tables, back to back
//! ```
//!
//! A serialized table stores its entries sorted by key, in columns: a u32 with the size of the key deltas, one byte
//! per entry with the length of its key, per entry the zigzag varint delta of its key (read as a big endian number)
//! to the previous key, and per entry the zigzag varint delta of its Unicode scalar value to the previous one.

use std::sync::OnceLock;

use crate::charmap::{CharMap, Entry, MAX_KEY_LENGTH};

const DATASET: &[u8] = include_bytes!("encodings_dataset.bin");
const MAGIC: &[u8] = b"DKENC001";

/// The dataset is not in the expected format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CorruptDataset;

impl std::fmt::Display for CorruptDataset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Corrupt encodings dataset")
    }
}

impl std::error::Error for CorruptDataset {}

type Result<T> = std::result::Result<T, CorruptDataset>;

/// A name an encoding is registered under, and the table it decodes with.
#[derive(Debug)]
pub struct EncodingName {
    pub name: String,
    pub table: usize,
}

/// A conversion table of the dataset, shared by every name it is registered under.
#[derive(Debug)]
pub struct EncodingTable {
    offset: usize,
    size: usize,
    map_size: usize,
    lookup_bytes: usize,
    max_output_bytes: usize,
    frame: &'static [u8],
    content_size: usize,
    charmap: OnceLock<Result<CharMap>>,
}

impl EncodingTable {
    /// The number of byte sequences in the table.
    pub fn map_size(&self) -> usize {
        self.map_size
    }

    /// The maximum number of input bytes that make up one character.
    pub fn lookup_bytes(&self) -> usize {
        self.lookup_bytes
    }

    /// The maximum number of UTF-8 bytes one byte sequence decodes to.
    pub fn max_output_bytes(&self) -> usize {
        self.max_output_bytes
    }

    /// The table, unpacked the first time it is needed.
    pub fn charmap(&self) -> Result<&CharMap> {
        self.charmap
            .get_or_init(|| self.unpack())
            .as_ref()
            .map_err(|error| *error)
    }

    fn unpack(&self) -> Result<CharMap> {
        let content =
            zstd::bulk::decompress(self.frame, self.content_size).map_err(|_| CorruptDataset)?;
        if content.len() != self.content_size {
            return Err(CorruptDataset);
        }
        let table = content
            .get(self.offset..self.offset + self.size)
            .ok_or(CorruptDataset)?;
        let mut reader = Reader::new(table);
        let key_deltas_size = reader.u32()? as usize;
        let key_lengths = reader.bytes(self.map_size)?;
        let mut key_deltas = Reader::new(reader.bytes(key_deltas_size)?);
        let mut value_deltas = reader;

        let mut entries = Vec::with_capacity(self.map_size);
        let mut key = 0i64;
        let mut value = 0i64;
        for &key_length in key_lengths {
            let key_length = key_length as usize;
            key = key.wrapping_add(key_deltas.signed_varint()?);
            value = value.wrapping_add(value_deltas.signed_varint()?);
            if !(1..=MAX_KEY_LENGTH).contains(&key_length) || !(0..=0x10FFFF).contains(&value) {
                return Err(CorruptDataset);
            }
            let key_bytes = (key as u64).to_be_bytes();
            let mut utf8 = [0; 4];
            let utf8_len = write_utf8(value as u32, &mut utf8);
            entries.push(Entry::new(&key_bytes[8 - key_length..], &utf8[..utf8_len]));
        }
        if entries
            .windows(2)
            .any(|pair| pair[0].key() >= pair[1].key())
        {
            return Err(CorruptDataset);
        }
        let charmap = CharMap::new(entries);
        if charmap.lookup_bytes() != self.lookup_bytes
            || charmap.max_output_bytes() != self.max_output_bytes
        {
            return Err(CorruptDataset);
        }
        Ok(charmap)
    }
}

/// The tables and names of the dataset, shared by all databases the extension is loaded into.
#[derive(Debug)]
pub struct Dataset {
    pub names: Vec<EncodingName>,
    pub tables: Vec<EncodingTable>,
}

impl Dataset {
    /// The dataset embedded in the extension.
    pub fn get() -> Result<&'static Dataset> {
        static DATASET_CELL: OnceLock<Result<Dataset>> = OnceLock::new();
        DATASET_CELL
            .get_or_init(|| Dataset::parse(DATASET))
            .as_ref()
            .map_err(|error| *error)
    }

    fn parse(dataset: &'static [u8]) -> Result<Dataset> {
        let mut reader = Reader::new(dataset);
        if reader.bytes(MAGIC.len())? != MAGIC {
            return Err(CorruptDataset);
        }
        let table_count = reader.u32()? as usize;
        let name_count = reader.u32()? as usize;
        let content_size = reader.u32()? as usize;

        let mut records = Vec::new();
        for _ in 0..table_count {
            let offset = reader.u32()? as usize;
            let size = reader.u32()? as usize;
            let map_size = reader.u32()? as usize;
            let sizes = reader.u32()?;
            let lookup_bytes = (sizes & 0xff) as usize;
            let max_output_bytes = ((sizes >> 8) & 0xff) as usize;
            if offset + size > content_size
                || size < 4
                || lookup_bytes == 0
                || max_output_bytes == 0
            {
                return Err(CorruptDataset);
            }
            records.push((offset, size, map_size, lookup_bytes, max_output_bytes));
        }

        let mut names = Vec::new();
        for _ in 0..name_count {
            let table = reader.u32()? as usize;
            let length = reader.u16()? as usize;
            if table >= table_count {
                return Err(CorruptDataset);
            }
            let name = std::str::from_utf8(reader.bytes(length)?).map_err(|_| CorruptDataset)?;
            names.push(EncodingName {
                name: name.to_owned(),
                table,
            });
        }

        let frame = reader.rest();
        let tables = records
            .into_iter()
            .map(
                |(offset, size, map_size, lookup_bytes, max_output_bytes)| EncodingTable {
                    offset,
                    size,
                    map_size,
                    lookup_bytes,
                    max_output_bytes,
                    frame,
                    content_size,
                    charmap: OnceLock::new(),
                },
            )
            .collect();
        Ok(Dataset { names, tables })
    }
}

fn write_utf8(value: u32, target: &mut [u8; 4]) -> usize {
    if value < 0x80 {
        target[0] = value as u8;
        1
    } else if value < 0x800 {
        target[0] = 0xC0 | (value >> 6) as u8;
        target[1] = 0x80 | (value & 0x3F) as u8;
        2
    } else if value < 0x10000 {
        target[0] = 0xE0 | (value >> 12) as u8;
        target[1] = 0x80 | ((value >> 6) & 0x3F) as u8;
        target[2] = 0x80 | (value & 0x3F) as u8;
        3
    } else {
        target[0] = 0xF0 | (value >> 18) as u8;
        target[1] = 0x80 | ((value >> 12) & 0x3F) as u8;
        target[2] = 0x80 | ((value >> 6) & 0x3F) as u8;
        target[3] = 0x80 | (value & 0x3F) as u8;
        4
    }
}

struct Reader<'a> {
    data: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader { data }
    }

    fn bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        if self.data.len() < len {
            return Err(CorruptDataset);
        }
        let (bytes, rest) = self.data.split_at(len);
        self.data = rest;
        Ok(bytes)
    }

    fn rest(self) -> &'a [u8] {
        self.data
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }

    fn varint(&mut self) -> Result<u64> {
        let mut result = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.bytes(1)?[0];
            result |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(result);
            }
        }
        Err(CorruptDataset)
    }

    fn signed_varint(&mut self) -> Result<i64> {
        let value = self.varint()?;
        Ok((value >> 1) as i64 ^ -((value & 1) as i64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_embedded_dataset() {
        let dataset = Dataset::get().unwrap();
        assert_eq!(dataset.tables.len(), 692);
        assert_eq!(dataset.names.len(), 1409);
        assert_eq!(dataset.names[0].name, "ibm-1285_P100-1996");
    }

    #[test]
    fn unpacks_every_table() {
        let dataset = Dataset::get().unwrap();
        for table in &dataset.tables {
            let charmap = table.charmap().unwrap();
            assert_eq!(charmap.entries().len(), table.map_size());
        }
    }

    fn table(name: &str) -> &'static CharMap {
        let dataset = Dataset::get().unwrap();
        let entry = dataset
            .names
            .iter()
            .find(|entry| entry.name == name)
            .unwrap();
        dataset.tables[entry.table].charmap().unwrap()
    }

    fn decode(map: &CharMap, input: &[u8]) -> Vec<u8> {
        let mut output = vec![0; map.decode_capacity(input.len())];
        let (consumed, written) = map.decode_prefix(input, true, &mut output);
        assert_eq!(consumed, input.len());
        output.truncate(written);
        output
    }

    #[test]
    fn decodes_and_encodes_shift_jis() {
        let map = table("shift_jis");
        assert_eq!(
            decode(map, b"\x93\xfa\x96\x7b\x8c\xea"),
            "日本語".as_bytes()
        );
        let mut encoded = Vec::new();
        map.encode("日本語".as_bytes(), &mut encoded).unwrap();
        assert_eq!(encoded, b"\x93\xfa\x96\x7b\x8c\xea");
    }

    #[test]
    fn decodes_four_byte_gb18030() {
        let map = table("gb18030");
        let mut encoded = Vec::new();
        map.encode("aĀb".as_bytes(), &mut encoded).unwrap();
        assert_eq!(encoded.len(), 6);
        assert_eq!(decode(map, &encoded), "aĀb".as_bytes());
    }

    #[test]
    fn rejects_a_truncated_dataset() {
        assert_eq!(Dataset::parse(&DATASET[..100]).unwrap_err(), CorruptDataset);
        assert_eq!(Dataset::parse(b"DKENC002").unwrap_err(), CorruptDataset);
    }

    #[test]
    fn rejects_a_corrupt_frame() {
        let mut dataset = Dataset::parse(DATASET).unwrap();
        let table = &mut dataset.tables[0];
        table.frame = &table.frame[..table.frame.len() / 2];
        assert_eq!(table.charmap().unwrap_err(), CorruptDataset);
    }
}
