// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::failure::malformed;
use psyche_types::ModelError;
use std::collections::VecDeque;

const MAX_EVENT: usize = 16 * 1024 * 1024;

/// Frame bytes before decoding UTF-8. CRLF can straddle two HTTP chunks.
#[derive(Default)]
pub(crate) struct Frames {
    line: Vec<u8>,
    data: Vec<u8>,
    cr: bool,
    pub ready: VecDeque<String>,
}

impl Frames {
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), ModelError> {
        for &byte in bytes {
            let second = self.cr && byte == b'\n';
            self.cr = byte == b'\r';
            if second {
                continue;
            }
            if !matches!(byte, b'\n' | b'\r') {
                if self.data.len() + self.line.len() >= MAX_EVENT {
                    return Err(ModelError::Fatal("Model event exceeds size limit".into()));
                }
                self.line.push(byte);
            } else {
                if self.line.is_empty() && !self.data.is_empty() {
                    self.data.pop();
                    self.ready.push_back(
                        String::from_utf8(std::mem::take(&mut self.data))
                            .map_err(|_| malformed())?,
                    );
                } else if let Some(value) = self.line.strip_prefix(b"data:") {
                    self.data
                        .extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
                    self.data.push(b'\n');
                }
                self.line.clear();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_network_split_preserves_multiline_unicode_and_event_order() {
        let bytes=": ping\r\nevent: test\r\ndata: {\"v\":\r\ndata:\"봄\"}\r\n\r\ndata: two\n\ndata: incomplete".as_bytes();
        for i in 0..=bytes.len() {
            let mut frames = Frames::default();
            frames.feed(&bytes[..i]).unwrap();
            frames.feed(&bytes[i..]).unwrap();
            assert_eq!(frames.ready, ["{\"v\":\n\"봄\"}", "two"]);
        }
    }
}
