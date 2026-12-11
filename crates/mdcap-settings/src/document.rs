//! Lossless physical records for settings files.
//!
//! The parser deliberately does not decode values. A view may interpret them, but writing an
//! unrelated field never requires interpreting, normalizing or regenerating the other records.

#[derive(Debug)]
pub(crate) struct Document {
    bom: bool,
    records: Vec<Vec<u8>>,
}

impl Document {
    pub fn parse(bytes: &[u8]) -> Self {
        let (bom, bytes) = match bytes.strip_prefix(b"\xef\xbb\xbf") {
            Some(rest) => (true, rest),
            None => (false, bytes),
        };
        Self {
            bom,
            records: bytes
                .split_inclusive(|byte| *byte == b'\n')
                .map(<[u8]>::to_vec)
                .collect(),
        }
    }

    pub fn records(&self) -> &[Vec<u8>] {
        &self.records
    }

    /// Identify a unique schema header after any preamble. An undecodable name or a duplicate
    /// known field makes the document ambiguous and therefore unsuitable for mutation.
    pub fn writable_version(&self, known: &[&str]) -> Result<u32, String> {
        let first_content = self
            .records
            .iter()
            .position(|record| !Self::is_comment_or_blank(Self::content(record)));
        let mut version = None;
        let mut seen = std::collections::BTreeSet::new();
        for (index, record) in self.records.iter().enumerate() {
            let Some(name) = Self::name(record) else {
                continue;
            };
            let name = std::str::from_utf8(name)
                .map_err(|_| format!("line {}: undecodable field name", index + 1))?;
            if name == "version" || known.contains(&name) {
                if !seen.insert(name) {
                    return Err(format!("duplicate settings field {name}"));
                }
                if name == "version" {
                    if Some(index) != first_content {
                        return Err("version must be the first nonblank, non-comment record".into());
                    }
                    version = std::str::from_utf8(Self::value(record, name.len()))
                        .ok()
                        .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
                        .and_then(|v| v.parse::<u32>().ok());
                }
            }
        }
        version.ok_or_else(|| "missing or invalid version".into())
    }

    /// The bytes before `=`, without interpreting invalid UTF-8 or whitespace.
    pub fn name(record: &[u8]) -> Option<&[u8]> {
        let content = Self::content(record);
        let pos = content.iter().position(|b| *b == b'=')?;
        if pos == 0 || Self::is_comment_or_blank(content) {
            return None;
        }
        Some(&content[..pos])
    }

    pub fn content(record: &[u8]) -> &[u8] {
        let content = record.strip_suffix(b"\n").unwrap_or(record);
        content.strip_suffix(b"\r").unwrap_or(content)
    }

    pub fn is_comment_or_blank(content: &[u8]) -> bool {
        let prefix = content.split(|b| *b == b'#').next().unwrap_or(content);
        std::str::from_utf8(prefix).is_ok_and(|text| text.trim().is_empty())
    }

    pub fn value(record: &[u8], name_len: usize) -> &[u8] {
        &Self::content(record)[name_len + 1..]
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        if self.bom {
            bytes.extend_from_slice(b"\xef\xbb\xbf");
        }
        for record in &self.records {
            bytes.extend_from_slice(record);
        }
        bytes
    }

    /// Replace exactly one unique named record. Duplicates are ambiguous and rejected.
    /// Existing line endings are retained; a missing field is appended with a newline.
    pub fn replace(&mut self, name: &[u8], value: &[u8]) -> Result<(), &'static str> {
        if name.is_empty()
            || name.iter().any(|b| matches!(*b, b'=' | b'\r' | b'\n'))
            || value.iter().any(|b| matches!(*b, b'\r' | b'\n'))
        {
            return Err("field must fit in one record");
        }
        let mut matches = self
            .records
            .iter()
            .enumerate()
            .filter_map(|(index, record)| (Self::name(record) == Some(name)).then_some(index));
        let found = matches.next();
        if matches.next().is_some() {
            return Err("duplicate field");
        }
        let mut replacement = Vec::new();
        replacement.extend_from_slice(name);
        replacement.push(b'=');
        replacement.extend_from_slice(value);
        if let Some(index) = found {
            let previous = &self.records[index];
            if previous.ends_with(b"\r\n") {
                replacement.extend_from_slice(b"\r\n");
            } else if previous.ends_with(b"\n") {
                replacement.push(b'\n');
            } else if previous.ends_with(b"\r") {
                replacement.push(b'\r');
            }
            self.records[index] = replacement;
        } else {
            if let Some(last) = self.records.last_mut()
                && !last.ends_with(b"\n")
            {
                last.push(b'\n');
            }
            replacement.push(b'\n');
            self.records.push(replacement);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arbitrary_record_bytes_round_trip() {
        let mut state = 0x1729_u64;
        for length in 0..4096 {
            let mut input = Vec::new();
            if length % 3 == 0 {
                input.extend_from_slice(b"\xef\xbb\xbf");
            }
            for _ in 0..length % 257 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                input.push(state as u8);
            }
            assert_eq!(Document::parse(&input).bytes(), input);
        }
    }

    #[test]
    fn changing_a_field_retains_every_other_record_byte_for_byte() {
        let input = b"\xef\xbb\xbfversion=1\r\n# comment\n\n\xff=one\nunknown=one\r\nunknown=two\ntheme=light\r\nkeys=F1%20%3D%20select%0A%23notes\nlast=unterminated";
        let mut document = Document::parse(input);
        document.replace(b"theme", b"dark").unwrap();
        let expected = input
            .windows(b"theme=light".len())
            .position(|w| w == b"theme=light")
            .unwrap();
        let mut want = input[..expected].to_vec();
        want.extend_from_slice(b"theme=dark");
        want.extend_from_slice(&input[expected + b"theme=light".len()..]);
        assert_eq!(document.bytes(), want);
        assert!(document.replace(b"unknown", b"three").is_err());
    }

    #[test]
    fn refuses_ambiguous_headers_and_undecodable_names() {
        let known = &["theme", "keys"];
        assert_eq!(
            Document::parse(b"\xef\xbb\xbfversion=9\ntheme=dark\n").writable_version(known),
            Ok(9)
        );
        for bytes in [
            b"\xef\xbb\xbfversion=9\nversion=0\n".as_slice(),
            b"# comment\nmalformed\nversion=1\n",
            b"version=1\nkeys=x\nkeys=y\n",
            b"version=1\n\xff=value\n",
        ] {
            assert!(Document::parse(bytes).writable_version(known).is_err());
        }
    }

    #[test]
    fn random_documents_keep_unedited_records_exactly() {
        let mut seed = 0x7654_3210_u64;
        for case in 0..2000 {
            let mut input = if case % 2 == 0 {
                b"\xef\xbb\xbfversion=1\r\n".to_vec()
            } else {
                b"version=1\n".to_vec()
            };
            let mut original_records = Vec::new();
            for i in 0..(case % 13) {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let record = match seed % 5 {
                    0 => b"# ignored comment\r\n".to_vec(),
                    1 => b"\n".to_vec(),
                    2 => b"unknown=repeated\n".to_vec(),
                    3 => vec![0xff, b'=', b'0' + (seed % 10) as u8, b'\n'],
                    _ => format!("field{i}={seed:x}\r\n").into_bytes(),
                };
                input.extend_from_slice(&record);
                original_records.push(record);
            }
            input.extend_from_slice(b"theme=light\n");
            let mut doc = Document::parse(&input);
            doc.replace(b"theme", b"dark").unwrap();
            let records = doc.records();
            assert_eq!(&records[1..1 + original_records.len()], original_records);
            assert_eq!(records.last().unwrap(), b"theme=dark\n");
        }
    }
}
