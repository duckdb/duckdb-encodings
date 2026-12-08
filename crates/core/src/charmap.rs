//! A conversion table of an encoding, with the indexes it is decoded and encoded with.
//!
//! Decoding prefers the longest byte sequence of the table that matches. An ASCII byte that starts no sequence is
//! passed through as is, and any other such byte is an error, so decoding always produces valid UTF-8. Single bytes are found with one array lookup, runs of ASCII that decode to themselves are copied
//! 8 bytes at a time, and two byte sequences have a lookup table per lead byte; longer sequences are searched among
//! the entries that share their lead byte.

use std::sync::OnceLock;

/// The longest byte sequence a table can map, and the longest UTF-8 character.
pub const MAX_KEY_LENGTH: usize = 8;
pub const MAX_VALUE_LENGTH: usize = 4;

const LOW_BITS: u64 = 0x0101_0101_0101_0101;
const HIGH_BITS: u64 = 0x8080_8080_8080_8080;
/// Marks a two byte prefix in `pairs` that starts a longer sequence of the table.
const STARTS_LONGER: u32 = 1 << 31;
const PAGE_BITS: u32 = 8;
const PAGE_COUNT: usize = (char::MAX as usize >> PAGE_BITS) + 1;

/// A byte sequence of an encoding and the character it decodes to, stored as UTF-8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    key: [u8; MAX_KEY_LENGTH],
    value: [u8; MAX_VALUE_LENGTH],
    key_len: u8,
    value_len: u8,
}

impl Entry {
    /// Panics unless the key has 1 to 8 bytes.
    pub fn new(key: &[u8], value: char) -> Self {
        assert!((1..=MAX_KEY_LENGTH).contains(&key.len()));
        let mut entry = Entry {
            key: [0; MAX_KEY_LENGTH],
            value: [0; MAX_VALUE_LENGTH],
            key_len: key.len() as u8,
            value_len: value.len_utf8() as u8,
        };
        entry.key[..key.len()].copy_from_slice(key);
        value.encode_utf8(&mut entry.value);
        entry
    }

    pub fn key(&self) -> &[u8] {
        &self.key[..self.key_len as usize]
    }

    /// The UTF-8 encoding of the character.
    pub fn value(&self) -> &[u8] {
        &self.value[..self.value_len as usize]
    }
}

/// A byte of the input that is not ASCII and starts no byte sequence of the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnmappedByte {
    pub offset: usize,
    pub byte: u8,
}

/// The inverse of a table: per code point, 1 + the index of the entry it encodes to, or 0 if there is none, in pages
/// of 256 code points that are only stored if they hold an entry. Of several byte sequences that decode to the same
/// character, the smallest is used.
struct EncodeIndex {
    page_of: Vec<u16>,
    pages: Vec<u32>,
}

/// A conversion table: its entries, sorted by key, and what decoding and encoding look them up with.
pub struct CharMap {
    entries: Vec<Entry>,
    lookup_bytes: usize,
    max_output_bytes: usize,
    /// Per lead byte, the range of multi-byte entries that start with it
    multi_begin: [u32; 256],
    multi_end: [u32; 256],
    /// What a byte that starts no multi-byte sequence decodes to: its single byte entry, or for ASCII the byte
    /// itself. A length of 0 marks a byte without either.
    single_value: [[u8; MAX_VALUE_LENGTH]; 256],
    single_len: [u8; 256],
    /// The ASCII bytes that decode to themselves
    ascii_identity: [bool; 256],
    /// The other ASCII bytes, broadcast to every byte of a word. Runs of ASCII are copied 8 bytes at a time if
    /// there are only a few of them.
    ascii_exceptions: [u64; 4],
    ascii_exception_count: usize,
    copy_ascii_words: bool,
    /// Per lead byte that starts multi-byte sequences, the offset of its 256 slots in `pairs`
    pair_offset: [u32; 256],
    /// Per lead byte and second byte: 1 + the index of the two byte entry, or 0 if there is none, combined with
    /// `STARTS_LONGER` if a longer sequence starts with the two bytes
    pairs: Vec<u32>,
    encode_index: OnceLock<EncodeIndex>,
}

impl std::fmt::Debug for CharMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CharMap")
            .field("entries", &self.entries.len())
            .field("lookup_bytes", &self.lookup_bytes)
            .field("max_output_bytes", &self.max_output_bytes)
            .finish_non_exhaustive()
    }
}

impl CharMap {
    /// The entries must be sorted by key, without duplicates.
    pub fn new(entries: Vec<Entry>) -> Self {
        debug_assert!(entries.windows(2).all(|pair| pair[0].key() < pair[1].key()));
        let lookup_bytes = entries
            .iter()
            .map(|entry| entry.key().len())
            .max()
            .unwrap_or(1);
        let max_output_bytes = entries
            .iter()
            .map(|entry| entry.value().len())
            .max()
            .unwrap_or(1);

        let mut single = [None; 256];
        let mut multi_begin = [0u32; 256];
        let mut multi_end = [0u32; 256];
        for (index, entry) in entries.iter().enumerate() {
            let first = entry.key[0] as usize;
            if entry.key_len == 1 {
                single[first] = Some(index);
                continue;
            }
            // Sorted by key, so all multi-byte entries with the same first byte are contiguous
            if multi_end[first] == multi_begin[first] {
                multi_begin[first] = index as u32;
            }
            multi_end[first] = index as u32 + 1;
        }
        let has_multi = |byte: usize| multi_end[byte] > multi_begin[byte];

        let mut single_value = [[0u8; MAX_VALUE_LENGTH]; 256];
        let mut single_len = [1u8; 256];
        let mut ascii_identity = [false; 256];
        let mut ascii_exceptions = [0u64; 4];
        let mut exception_count = 0;
        for byte in 0..256 {
            match single[byte] {
                Some(index) => {
                    let value = entries[index].value();
                    single_value[byte][..value.len()].copy_from_slice(value);
                    single_len[byte] = value.len() as u8;
                }
                None if byte < 0x80 => single_value[byte][0] = byte as u8,
                None => single_len[byte] = 0,
            }
            if byte >= 0x80 {
                continue;
            }
            if !has_multi(byte) && single_len[byte] == 1 && single_value[byte][0] == byte as u8 {
                ascii_identity[byte] = true;
            } else {
                if exception_count < ascii_exceptions.len() {
                    ascii_exceptions[exception_count] = LOW_BITS * byte as u64;
                }
                exception_count += 1;
            }
        }
        let copy_ascii_words = exception_count <= ascii_exceptions.len();

        let mut pair_offset = [0u32; 256];
        let mut pairs = vec![0u32];
        for first in 0..256 {
            if !has_multi(first) {
                continue;
            }
            let offset = pairs.len();
            pair_offset[first] = offset as u32;
            pairs.resize(offset + 256, 0);
            for index in multi_begin[first]..multi_end[first] {
                let entry = &entries[index as usize];
                let slot = &mut pairs[offset + entry.key[1] as usize];
                if entry.key_len > 2 {
                    *slot |= STARTS_LONGER;
                } else if *slot & !STARTS_LONGER == 0 {
                    *slot |= index + 1;
                }
            }
        }

        CharMap {
            entries,
            lookup_bytes,
            max_output_bytes,
            multi_begin,
            multi_end,
            single_value,
            single_len,
            ascii_identity,
            ascii_exceptions,
            ascii_exception_count: if copy_ascii_words { exception_count } else { 0 },
            copy_ascii_words,
            pair_offset,
            pairs,
            encode_index: OnceLock::new(),
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The maximum number of input bytes that make up one character.
    pub fn lookup_bytes(&self) -> usize {
        self.lookup_bytes
    }

    /// The maximum number of UTF-8 bytes one byte sequence decodes to.
    pub fn max_output_bytes(&self) -> usize {
        self.max_output_bytes
    }

    /// The output size `decode_prefix` needs for `input_len` bytes.
    pub fn decode_capacity(&self, input_len: usize) -> usize {
        input_len * self.max_output_bytes
    }

    /// Decodes a prefix of `input` into `output` and returns how many bytes were consumed, and the decoded text.
    /// Unless `is_last` is set, a character that may be incomplete at the end of the input is left unconsumed.
    ///
    /// Panics if `output` is shorter than [`Self::decode_capacity`].
    pub fn decode_prefix<'o>(
        &self,
        input: &[u8],
        is_last: bool,
        output: &'o mut [u8],
    ) -> Result<(usize, &'o str), UnmappedByte> {
        assert!(output.len() >= self.decode_capacity(input.len()));
        // A character that starts in the last lookup_bytes - 1 bytes may continue in the next input
        let decode_end = if is_last {
            input.len()
        } else {
            input.len().saturating_sub(self.lookup_bytes - 1)
        };
        let mut pos = 0;
        let mut out = 0;
        while pos < decode_end {
            let first = input[pos] as usize;
            if self.ascii_identity[first] {
                if self.copy_ascii_words {
                    while pos + 8 <= decode_end {
                        let word: [u8; 8] = input[pos..pos + 8].try_into().unwrap();
                        if !self.is_identity_word(u64::from_ne_bytes(word)) {
                            break;
                        }
                        output[out..out + 8].copy_from_slice(&word);
                        pos += 8;
                        out += 8;
                    }
                }
                while pos < decode_end && self.ascii_identity[input[pos] as usize] {
                    output[out] = input[pos];
                    pos += 1;
                    out += 1;
                }
                continue;
            }
            match self.match_multi_byte(&input[pos..]) {
                Some((entry, key_len)) => {
                    let value = entry.value();
                    output[out..out + value.len()].copy_from_slice(value);
                    out += value.len();
                    pos += key_len;
                }
                None => {
                    let len = self.single_len[first] as usize;
                    if len == 0 {
                        return Err(UnmappedByte {
                            offset: pos,
                            byte: input[pos],
                        });
                    }
                    output[out..out + len].copy_from_slice(&self.single_value[first][..len]);
                    out += len;
                    pos += 1;
                }
            }
        }
        let decoded = &output[..out];
        debug_assert!(std::str::from_utf8(decoded).is_ok());
        // SAFETY: the output only holds ASCII bytes and the UTF-8 encodings of the entries' characters.
        Ok((pos, unsafe { std::str::from_utf8_unchecked(decoded) }))
    }

    /// The longest multi-byte entry that `input` starts with.
    fn match_multi_byte(&self, input: &[u8]) -> Option<(&Entry, usize)> {
        let first = input[0] as usize;
        let (begin, end) = (
            self.multi_begin[first] as usize,
            self.multi_end[first] as usize,
        );
        if begin == end {
            return None;
        }
        if input.len() < 2 {
            return None;
        }
        let pair = self.pairs[self.pair_offset[first] as usize + input[1] as usize];
        if pair & STARTS_LONGER != 0 {
            let candidates = &self.entries[begin..end];
            for len in (3..=self.lookup_bytes.min(input.len())).rev() {
                let key = &input[..len];
                if let Ok(index) = candidates.binary_search_by(|entry| entry.key().cmp(key)) {
                    return Some((&candidates[index], len));
                }
            }
        }
        match pair & !STARTS_LONGER {
            0 => None,
            index => Some((&self.entries[index as usize - 1], 2)),
        }
    }

    /// Whether all 8 bytes of the word are ASCII that decodes to itself.
    fn is_identity_word(&self, word: u64) -> bool {
        if word & HIGH_BITS != 0 {
            return false;
        }
        // Whether a byte of the word equals an exception, see "Determine if a word has a zero byte"
        self.ascii_exceptions[..self.ascii_exception_count]
            .iter()
            .all(|exception| {
                let diff = word ^ exception;
                diff.wrapping_sub(LOW_BITS) & !diff & HIGH_BITS == 0
            })
    }

    /// Builds the index `encode` looks up characters with, if that has not happened yet.
    pub fn prepare_encode(&self) {
        self.encode_index();
    }

    /// Appends the encoding of the UTF-8 `input` to `output`. Returns the offset of the first character the
    /// encoding cannot represent, or of invalid UTF-8, as the error.
    pub fn encode(&self, input: &[u8], output: &mut Vec<u8>) -> Result<(), usize> {
        let index = self.encode_index();
        let mut pos = 0;
        while pos < input.len() {
            let Some((character, len)) = next_char(&input[pos..]) else {
                return Err(pos);
            };
            let code_point = character as u32;
            let page = index.page_of[(code_point >> PAGE_BITS) as usize] as usize;
            let slot = index.pages[(page << PAGE_BITS) + (code_point & 0xff) as usize];
            if slot == 0 {
                return Err(pos);
            }
            output.extend_from_slice(self.entries[slot as usize - 1].key());
            pos += len;
        }
        Ok(())
    }

    fn encode_index(&self) -> &EncodeIndex {
        self.encode_index.get_or_init(|| {
            // Page 0 is the empty page every unused page refers to
            let mut page_of = vec![0u16; PAGE_COUNT];
            let mut pages = vec![0u32; 1 << PAGE_BITS];
            // The entries are sorted by key, so the first entry of a character has its smallest key
            for (entry_index, entry) in self.entries.iter().enumerate() {
                let (character, _) = next_char(entry.value()).expect("entries hold a character");
                let code_point = character as u32;
                let page_slot = &mut page_of[(code_point >> PAGE_BITS) as usize];
                if *page_slot == 0 {
                    *page_slot = (pages.len() >> PAGE_BITS) as u16;
                    pages.resize(pages.len() + (1 << PAGE_BITS), 0);
                }
                let slot =
                    &mut pages[((*page_slot as usize) << PAGE_BITS) + (code_point & 0xff) as usize];
                if *slot == 0 {
                    *slot = entry_index as u32 + 1;
                }
            }
            pages.shrink_to_fit();
            EncodeIndex { page_of, pages }
        })
    }
}

/// The character `input` starts with and its length in bytes, or `None` if it does not start with valid UTF-8.
fn next_char(input: &[u8]) -> Option<(char, usize)> {
    let first = *input.first()?;
    if first < 0x80 {
        return Some((first as char, 1));
    }
    let len = match first {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => return None,
    };
    let character = std::str::from_utf8(input.get(..len)?)
        .ok()?
        .chars()
        .next()?;
    Some((character, len))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn charmap(pairs: &[(&[u8], char)]) -> CharMap {
        let mut entries: Vec<Entry> = pairs
            .iter()
            .map(|&(key, value)| Entry::new(key, value))
            .collect();
        entries.sort_by(|a, b| a.key().cmp(b.key()));
        CharMap::new(entries)
    }

    fn decode(map: &CharMap, input: &[u8], is_last: bool) -> Result<(usize, String), UnmappedByte> {
        let mut output = vec![0; map.decode_capacity(input.len())];
        map.decode_prefix(input, is_last, &mut output)
            .map(|(consumed, decoded)| (consumed, decoded.to_owned()))
    }

    fn unmapped(offset: usize, byte: u8) -> Result<(usize, String), UnmappedByte> {
        Err(UnmappedByte { offset, byte })
    }

    /// A Shift-JIS like table: two byte characters, and ASCII bytes that do not decode to themselves.
    fn sjis() -> CharMap {
        charmap(&[
            (b"\x5c", '¥'),
            (b"\x7e", '‾'),
            (b"\x61", 'a'),
            (b"\x62", 'b'),
            (b"\x93\xfa", '日'),
            (b"\x96\x7b", '本'),
        ])
    }

    #[test]
    fn decodes_single_and_double_bytes() {
        let map = sjis();
        assert_eq!(
            decode(&map, b"a\x93\xfab\x5c\x7e", true),
            Ok((6, "a日b¥‾".into()))
        );
    }

    #[test]
    fn passes_only_ascii_without_entry_through() {
        let map = charmap(&[(b"\x80", '€')]);
        assert_eq!(decode(&map, b"\x80z\n", true), Ok((3, "€z\n".into())));
        assert_eq!(decode(&map, b"\x80z\x81", true), unmapped(2, 0x81));
    }

    #[test]
    fn leaves_an_incomplete_character_unconsumed() {
        let map = sjis();
        assert_eq!(decode(&map, b"aa\x93", false), Ok((2, "aa".into())));
        assert_eq!(decode(&map, b"aa\x93\xfa", false), Ok((4, "aa日".into())));
        // At the end of the input, a lead byte without its second byte has no mapping
        assert_eq!(decode(&map, b"aa\x93", true), unmapped(2, 0x93));
        assert_eq!(decode(&map, b"a\x93\x30b", true), unmapped(1, 0x93));
    }

    #[test]
    fn finds_exceptions_at_every_offset_of_an_ascii_run() {
        let map = sjis();
        for n in 0..20 {
            let mut input = vec![b'a'; n];
            input.push(0x5c);
            input.extend_from_slice(&[b'b'; 9]);
            let expected = format!("{}¥{}", "a".repeat(n), "b".repeat(9));
            assert_eq!(decode(&map, &input, true), Ok((input.len(), expected)));
        }
    }

    #[test]
    fn copies_words_only_with_few_exceptions() {
        let pairs: Vec<([u8; 1], char)> =
            (0..6u8).map(|i| ([b'0' + i], (b'A' + i) as char)).collect();
        let pairs: Vec<(&[u8], char)> = pairs
            .iter()
            .map(|(key, value)| (key.as_slice(), *value))
            .collect();
        let map = charmap(&pairs);
        assert!(!map.copy_ascii_words);
        assert_eq!(
            decode(&map, b"xxxxxxxxx012345", true),
            Ok((15, "xxxxxxxxxABCDEF".into()))
        );
    }

    #[test]
    fn prefers_the_longest_sequence() {
        let map = charmap(&[(b"\x81\x30", 'x'), (b"\x81\x30\x81\x30", 'Ā'), (b"a", 'a')]);
        assert_eq!(
            decode(&map, b"a\x81\x30\x81\x30a", true),
            Ok((6, "aĀa".into()))
        );
        assert_eq!(decode(&map, b"\x81\x30\x81", true), unmapped(2, 0x81));
        // Unless it is the last input, the last 3 bytes may start a 4 byte sequence
        assert_eq!(decode(&map, b"\x81\x30\x81", false), Ok((0, String::new())));
    }

    #[test]
    fn encodes_with_the_smallest_key() {
        let map = charmap(&[(b"\x41", 'A'), (b"\x93\xfa", '日'), (b"\xfa\x00", '日')]);
        let mut output = Vec::new();
        assert_eq!(map.encode("A日A".as_bytes(), &mut output), Ok(()));
        assert_eq!(output, b"\x41\x93\xfa\x41");
        assert_eq!(map.encode("A😀".as_bytes(), &mut Vec::new()), Err(1));
    }

    #[test]
    fn rejects_invalid_utf8_when_encoding() {
        let map = charmap(&[(b"\x41", 'A'), (b"\x93\xfa", '日')]);
        for (input, offset) in [
            (&b"A\xff"[..], 1),
            (b"A\xe6\x97", 1),
            (b"\xe6\x97\xa5A\xc0\x80", 4),
        ] {
            assert_eq!(map.encode(input, &mut Vec::new()), Err(offset));
        }
    }

    #[test]
    fn decodes_two_bytes_next_to_longer_sequences() {
        // 0x81 0x30 starts a four byte sequence, 0x81 0x40 is a character of its own
        let map = charmap(&[
            (b"\x81\x40", 'x'),
            (b"\x81\x30\x81\x30", 'Ā'),
            (b"\x81\x30\x81\x31", 'ā'),
        ]);
        assert_eq!(
            decode(&map, b"\x81\x40\x81\x30\x81\x31\x81\x40", true),
            Ok((8, "xāx".into()))
        );
        assert_eq!(decode(&map, b"\x81\x30\x81\x32", true), unmapped(0, 0x81));
    }
}
