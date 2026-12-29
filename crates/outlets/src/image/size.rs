// SPDX-License-Identifier: MIT
//! Read the size of an image from its own bytes, never from what a provider
//! says about it.

fn be16(bytes: &[u8], at: usize) -> Option<u32> {
    let pair = bytes.get(at..at + 2)?;
    Some(u32::from(pair[0]) << 8 | u32::from(pair[1]))
}

fn le(bytes: &[u8], at: usize, count: usize) -> Option<u32> {
    let part = bytes.get(at..at + count)?;
    Some(part.iter().rev().fold(0, |n, &b| n << 8 | u32::from(b)))
}

/// Width and height of a PNG, JPEG or WebP file.
#[must_use]
pub fn size(bytes: &[u8]) -> Option<(u32, u32)> {
    let found = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        (bytes.get(12..16)? == b"IHDR").then_some(())?;
        let long = |at| Some(be16(bytes, at)? << 16 | be16(bytes, at + 2)?);
        (long(16)?, long(20)?)
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        jpeg(bytes)?
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12)? == b"WEBP" {
        match bytes.get(12..16)? {
            b"VP8X" => (le(bytes, 24, 3)? + 1, le(bytes, 27, 3)? + 1),
            b"VP8 " => (le(bytes, 26, 2)? & 0x3fff, le(bytes, 28, 2)? & 0x3fff),
            b"VP8L" => {
                let packed = le(bytes, 21, 4)?;
                ((packed & 0x3fff) + 1, (packed >> 14 & 0x3fff) + 1)
            }
            _ => return None,
        }
    } else {
        return None;
    };
    (found.0 > 0 && found.1 > 0).then_some(found)
}

fn jpeg(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        if *bytes.get(at)? != 0xff {
            return None;
        }
        let marker = *bytes.get(at + 1)?;
        match marker {
            // A fill byte before a marker.
            0xff => at += 1,
            0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                return Some((be16(bytes, at + 7)?, be16(bytes, at + 5)?));
            }
            _ => at += 2 + be16(bytes, at + 2)? as usize,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::size;

    #[test]
    fn sizes_come_from_the_file_and_other_bytes_have_none() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend([0, 1, 0, 0, 0, 0, 2, 0]);
        assert_eq!(size(&png), Some((65536, 512)));
        assert_eq!(size(&png[..20]), None);
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0, 4, 1, 1, 0xff, 0xff, 0xc2, 0, 11, 8, 2, 0, 3, 0,
        ];
        assert_eq!(size(&jpeg), Some((768, 512)));
        let mut webp = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
        webp.extend([0xff, 3, 0, 0xff, 1, 0]);
        assert_eq!(size(&webp), Some((1024, 512)));
        assert_eq!(size(b"{\"width\":1024}"), None);
    }
}
