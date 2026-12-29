// SPDX-License-Identifier: AGPL-3.0-only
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

/// Whether the file reaches its own end. A download can stop early, and a
/// header alone shows nothing.
pub(super) fn whole(bytes: &[u8]) -> bool {
    match bytes.first() {
        Some(0x89) => png_ends(bytes).is_some(),
        Some(0xff) => {
            // Encoded data never contains either marker. Cameras add more
            // data behind the picture.
            let last = |marker: u8| bytes.windows(2).rposition(|pair| pair == [0xff, marker]);
            let data = last(0xda).and_then(|scan| Some(scan + 2 + be16(bytes, scan + 2)? as usize));
            data.is_some_and(|data| last(0xd9).is_some_and(|end| data < end))
        }
        _ => webp_ends(bytes).is_some(),
    }
}

fn webp_ends(bytes: &[u8]) -> Option<()> {
    let end = 8 + le(bytes, 4, 4)? as usize;
    bytes.get(..end)?;
    let (mut at, mut data) = (12, false);
    while at < end {
        let length = le(bytes, at + 4, 4)? as usize;
        let kind = bytes.get(at..at + 4)?;
        data |= matches!(kind, b"VP8 " | b"VP8L" | b"ANMF") && length > 10;
        at = at.checked_add(8 + length + length % 2)?;
    }
    data.then_some(())
}

fn png_ends(bytes: &[u8]) -> Option<()> {
    let (mut at, mut data) = (8, false);
    loop {
        let length = (be16(bytes, at)? << 16 | be16(bytes, at + 2)?) as usize;
        let kind = bytes.get(at + 4..at + 8)?;
        // Its checksum follows the content.
        let next = at.checked_add(length)?.checked_add(12)?;
        bytes.get(..next)?;
        data |= kind == b"IDAT" && length > 0;
        if kind == b"IEND" {
            return data.then_some(());
        }
        at = next;
    }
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
    use super::{size, whole};

    #[test]
    fn sizes_come_from_the_file_and_other_bytes_have_none() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend([0, 1, 0, 0, 0, 0, 2, 0]);
        assert_eq!(size(&png), Some((65536, 512)));
        assert_eq!(size(&png[..20]), None);
        // Only a header.
        assert!(!whole(&png));
        let painted = crate::image::pixels::paint(3, 2, |_, _| [1, 2, 3]).unwrap();
        assert!(whole(&painted));
        assert!(!whole(&painted[..painted.len() - 1]));
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0, 4, 1, 1, 0xff, 0xff, 0xc2, 0, 11, 8, 2, 0, 3, 0,
        ];
        assert_eq!(size(&jpeg), Some((768, 512)));
        assert!(!whole(&jpeg));
        let scan = [&jpeg[..], &[0xff, 0xda, 0, 3, 1]].concat();
        assert!(!whole(&scan));
        // A scan without any data.
        assert!(!whole(&[&scan[..], &[0xff, 0xd9]].concat()));
        assert!(whole(&[&scan[..], &[7, 0xff, 0xd9, 0, 0]].concat()));
        let mut webp = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
        webp.extend([0xff, 3, 0, 0xff, 1, 0]);
        assert_eq!(size(&webp), Some((1024, 512)));
        assert!(!whole(&webp));
        webp.extend(b"VP8 \x0c\0\0\0............");
        webp[4] = (webp.len() - 8) as u8;
        assert!(whole(&webp));
        assert!(!whole(&webp[..webp.len() - 1]));
        assert_eq!(size(b"{\"width\":1024}"), None);
    }
}
