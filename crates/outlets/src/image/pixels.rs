// SPDX-License-Identifier: AGPL-3.0-only
//! Read and write PNG pixels.
use super::{ImageError, MAX_BYTES, MAX_PIXELS, size};
use png::{BitDepth, ColorType, Decoder, Encoder, Transformations};
use std::io::Cursor;

pub(crate) struct Pixels {
    pub width: u32,
    pub height: u32,
    /// Red, green, blue and opacity.
    data: Vec<[u8; 4]>,
}

impl Pixels {
    /// `None` for anything but a sound PNG file.
    pub fn read(file: &[u8]) -> Option<Self> {
        let (width, height) = size(file)?;
        if u64::from(width) * u64::from(height) > MAX_PIXELS || file.len() > MAX_BYTES {
            return None;
        }
        let mut decoder = Decoder::new(Cursor::new(file));
        decoder.set_transformations(Transformations::normalize_to_color8());
        let mut reader = decoder.read_info().ok()?;
        let mut raw = vec![0; reader.output_buffer_size()?];
        let frame = reader.next_frame(&mut raw).ok()?;
        raw.truncate(frame.buffer_size());
        let data: Vec<_> = match frame.color_type {
            ColorType::Rgba => raw.as_chunks().0.to_vec(),
            ColorType::Rgb => raw
                .as_chunks()
                .0
                .iter()
                .map(|&[r, g, b]| [r, g, b, 255])
                .collect(),
            ColorType::Grayscale => raw.iter().map(|&g| [g, g, g, 255]).collect(),
            ColorType::GrayscaleAlpha => raw
                .as_chunks()
                .0
                .iter()
                .map(|&[g, a]| [g, g, g, a])
                .collect(),
            ColorType::Indexed => return None,
        };
        (data.len() as u64 == u64::from(width) * u64::from(height)).then_some(Self {
            width,
            height,
            data,
        })
    }

    /// The share of matching pixels between two fractions of the width. The
    /// outermost tenth is left out, because a model may soften an edge.
    pub fn share(&self, from: f64, to: f64, matches: impl Fn([u8; 4]) -> bool) -> f64 {
        let (width, height) = (f64::from(self.width), f64::from(self.height));
        let (mut seen, mut matching) = (0_u64, 0_u64);
        for (at, pixel) in self.data.iter().enumerate() {
            let x = ((at % self.width as usize) as f64 + 0.5) / width;
            let y = ((at / self.width as usize) as f64 + 0.5) / height;
            if x > from + 0.05 && x < to - 0.05 && y > 0.1 && y < 0.9 {
                seen += 1;
                matching += u64::from(matches(*pixel));
            }
        }
        if seen == 0 {
            return 0.0;
        }
        matching as f64 / seen as f64
    }
}

fn write(width: u32, height: u32, color: ColorType, data: &[u8]) -> Option<Vec<u8>> {
    let mut file = Vec::new();
    let mut encoder = Encoder::new(&mut file, width, height);
    encoder.set_color(color);
    encoder.set_depth(BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(data).ok()?;
    writer.finish().ok()?;
    Some(file)
}

fn within(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && u64::from(width) * u64::from(height) <= MAX_PIXELS
}

pub(super) fn paint(
    width: u32,
    height: u32,
    paint: impl Fn(u32, u32) -> [u8; 3],
) -> Option<Vec<u8>> {
    if !within(width, height) {
        return None;
    }
    let paint = &paint;
    let data: Vec<u8> = (0..height)
        .flat_map(|y| (0..width).flat_map(move |x| paint(x, y)))
        .collect();
    write(width, height, ColorType::Rgb, &data)
}

/// Which pixels of a mask file mean "change this". Providers disagree, and the
/// wrong choice changes everything except the marked part.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Polarity {
    /// White is changed and black is kept.
    WhiteChanges,
    /// Transparent is changed and opaque is kept.
    TransparentChanges,
}

/// The part of a picture that may change. It has one meaning everywhere. Only
/// its file for a provider depends on that provider's [`Polarity`].
#[derive(Clone, PartialEq, Eq)]
pub struct Mask {
    width: u32,
    height: u32,
    changes: Vec<bool>,
}

impl Mask {
    #[must_use]
    pub fn new(width: u32, height: u32, changes: impl Fn(u32, u32) -> bool) -> Option<Self> {
        if !within(width, height) {
            return None;
        }
        let changes = &changes;
        Some(Self {
            width,
            height,
            changes: (0..height)
                .flat_map(|y| (0..width).map(move |x| changes(x, y)))
                .collect(),
        })
    }

    /// # Errors
    /// Fails if the file is no PNG, or marks nothing or everything. Such a file
    /// was usually made for the other polarity.
    pub fn read(file: &[u8], polarity: Polarity) -> Result<Self, ImageError> {
        let pixels =
            Pixels::read(file).ok_or(ImageError::Invalid("A mask has to be a PNG file"))?;
        let changes: Vec<_> = pixels
            .data
            .iter()
            .map(|&[r, g, b, a]| match polarity {
                Polarity::WhiteChanges => (u16::from(r) + u16::from(g) + u16::from(b)) / 3 > 127,
                Polarity::TransparentChanges => a < 128,
            })
            .collect();
        if changes.iter().all(|change| *change == changes[0]) {
            return Err(ImageError::Invalid(
                "A mask has to mark one part of the picture and leave another",
            ));
        }
        Ok(Self {
            width: pixels.width,
            height: pixels.height,
            changes,
        })
    }

    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Whether the pixel may change. Outside the mask nothing may.
    #[must_use]
    pub fn changes(&self, x: u32, y: u32) -> bool {
        let at = y as usize * self.width as usize + x as usize;
        x < self.width && self.changes.get(at).copied().unwrap_or(false)
    }

    /// A PNG file in the provider's polarity.
    #[must_use]
    pub fn png(&self, polarity: Polarity) -> Vec<u8> {
        let changes = self.changes.iter();
        let (color, data): (_, Vec<u8>) = match polarity {
            Polarity::WhiteChanges => (
                ColorType::Grayscale,
                changes
                    .map(|&change| if change { 255 } else { 0 })
                    .collect(),
            ),
            Polarity::TransparentChanges => (
                ColorType::Rgba,
                changes
                    .flat_map(|&change| [0, 0, 0, if change { 0 } else { 255 }])
                    .collect(),
            ),
        };
        // Writing to memory with a checked size cannot fail.
        write(self.width, self.height, color, &data).unwrap_or_default()
    }
}

impl std::fmt::Debug for Mask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Mask({}x{})", self.width, self.height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_mask_has_opposite_files_and_one_meaning() {
        let right = Mask::new(6, 2, |x, _| x >= 3).unwrap();
        for polarity in [Polarity::WhiteChanges, Polarity::TransparentChanges] {
            let file = right.png(polarity);
            assert_eq!(Mask::read(&file, polarity).unwrap(), right);
        }
        let white = Pixels::read(&right.png(Polarity::WhiteChanges)).unwrap();
        assert_eq!((white.data[0], white.data[5]), ([0, 0, 0, 255], [255; 4]));
        let clear = Pixels::read(&right.png(Polarity::TransparentChanges)).unwrap();
        assert_eq!((clear.data[0][3], clear.data[5][3]), (255, 0));
        assert!(right.changes(3, 1) && !right.changes(2, 1) && !right.changes(6, 0));
    }

    #[test]
    fn a_mask_read_with_the_wrong_polarity_is_refused() {
        let right = Mask::new(6, 2, |x, _| x >= 3).unwrap();
        // An opaque black and white file marks nothing as transparent.
        let white = right.png(Polarity::WhiteChanges);
        assert!(Mask::read(&white, Polarity::TransparentChanges).is_err());
        // A black file with a hole marks nothing as white.
        let clear = right.png(Polarity::TransparentChanges);
        assert!(Mask::read(&clear, Polarity::WhiteChanges).is_err());
        assert!(Mask::read(b"\xff\xd8\xff", Polarity::WhiteChanges).is_err());
    }
}
