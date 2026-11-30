use std::io::{self, Write};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Bitfield {
    pub offset: u32,
    pub length: u32,
    pub msb_right: u32,
}

impl Bitfield {
    fn mask(self) -> Option<u32> {
        if self.length == 0 || self.length > 32_u32.checked_sub(self.offset)? {
            return None;
        }
        Some(u32::MAX >> (32 - self.length))
    }

    fn extract(self, pixel: u32, mask: u32) -> u8 {
        let mut value = (pixel >> self.offset) & mask;
        if self.msb_right != 0 {
            value = value.reverse_bits() >> (32 - self.length);
        }
        if self.length == 8 {
            return value as u8;
        }
        let (value, mask) = (u64::from(value), u64::from(mask));
        ((value * 255 + mask / 2) / mask) as u8
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Region {
    pub fn validate(self, width: u32, height: u32) -> Result<(), &'static str> {
        let fits = |start: u32, len: u32, limit| {
            len != 0 && start.checked_add(len).is_some_and(|end| end <= limit)
        };
        if !fits(self.x, self.width, width) || !fits(self.y, self.height, height) {
            return Err("region must have positive dimensions and fit inside the screen");
        }
        Ok(())
    }
}

pub struct Image {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

impl Image {
    /// Convert packed little-endian framebuffer pixels, optionally cropping in
    /// screen coordinates. The channels describe red, green, and blue in order.
    pub fn from_framebuffer(
        pixels: &[u8],
        width: u32,
        height: u32,
        channels: [Bitfield; 3],
        region: Option<Region>,
    ) -> Result<Self, &'static str> {
        let region = region.unwrap_or(Region {
            x: 0,
            y: 0,
            width,
            height,
        });
        region.validate(width, height)?;
        let stride = (width as usize)
            .checked_mul(4)
            .ok_or("screen is too wide")?;
        if stride.checked_mul(height as usize) != Some(pixels.len()) {
            return Err("framebuffer data length does not match screen dimensions");
        }
        let [red, green, blue] = channels;
        let [Some(red_mask), Some(green_mask), Some(blue_mask)] = channels.map(Bitfield::mask)
        else {
            return Err("invalid framebuffer RGB bitfields");
        };

        let mut rgb = Vec::new();
        rgb.try_reserve_exact(region.width as usize * region.height as usize * 3)
            .map_err(|_| "could not allocate RGB image")?;
        let left = region.x as usize * 4;
        let right = left + region.width as usize * 4;
        for row in pixels
            .chunks_exact(stride)
            .skip(region.y as usize)
            .take(region.height as usize)
        {
            for &bytes in row[left..right].as_chunks::<4>().0 {
                let pixel = u32::from_le_bytes(bytes);
                rgb.extend_from_slice(&[
                    red.extract(pixel, red_mask),
                    green.extract(pixel, green_mask),
                    blue.extract(pixel, blue_mask),
                ]);
            }
        }
        Ok(Self {
            width: region.width,
            height: region.height,
            rgb,
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn write_png(&self, output: impl Write) -> Result<(), png::EncodingError> {
        let mut encoder = png::Encoder::new(output, self.width, self.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fastest);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&self.rgb)?;
        writer.finish()
    }

    pub fn write_ppm(&self, mut output: impl Write) -> io::Result<()> {
        write!(output, "P6\n{} {}\n255\n", self.width, self.height)?;
        output.write_all(&self.rgb)?;
        output.flush()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn channels(offsets: [u32; 3]) -> [Bitfield; 3] {
        offsets.map(|offset| Bitfield {
            offset,
            length: 8,
            msb_right: 0,
        })
    }

    #[test]
    fn converts_bgrx_and_rgbx() {
        let bgrx = Image::from_framebuffer(&[33, 22, 11, 255], 1, 1, channels([16, 8, 0]), None);
        let rgbx = Image::from_framebuffer(&[11, 22, 33, 255], 1, 1, channels([0, 8, 16]), None);
        assert_eq!(bgrx.unwrap().rgb, [11, 22, 33]);
        assert_eq!(rgbx.unwrap().rgb, [11, 22, 33]);
    }

    #[test]
    fn scales_and_reverses_bitfields() {
        let mut fields = channels([0, 8, 16]);
        fields[0].length = 2;
        fields[0].msb_right = 1;
        let image = Image::from_framebuffer(&[1, 2, 3, 4], 1, 1, fields, None).unwrap();
        assert_eq!(image.rgb, [170, 2, 3]);
    }

    #[test]
    fn crops_packed_rows_and_checks_bounds() {
        let data: Vec<u8> = (0..24).collect();
        let region = Region {
            x: 1,
            y: 0,
            width: 1,
            height: 2,
        };
        let crop =
            |region| Image::from_framebuffer(&data, 3, 2, channels([0, 8, 16]), Some(region));
        let image = crop(region).unwrap();
        assert_eq!(image.dimensions(), (1, 2));
        assert_eq!(image.rgb, [4, 5, 6, 16, 17, 18]);
        assert!(crop(Region { width: 2, ..region }).is_ok());
        assert!(crop(Region { x: 3, ..region }).is_err());
        assert!(crop(Region { y: 1, ..region }).is_err());
        assert!(crop(Region { width: 0, ..region }).is_err());
        assert!(
            crop(Region {
                x: u32::MAX,
                ..region
            })
            .is_err()
        );
    }

    #[test]
    fn png_round_trip() {
        let data = [11, 22, 33, 0, 44, 55, 66, 0];
        let image = Image::from_framebuffer(&data, 2, 1, channels([0, 8, 16]), None).unwrap();
        let mut encoded = Vec::new();
        image.write_png(&mut encoded).unwrap();

        let mut decoder = png::Decoder::new(Cursor::new(encoded)).read_info().unwrap();
        let mut decoded = vec![0; decoder.output_buffer_size().unwrap()];
        let info = decoder.next_frame(&mut decoded).unwrap();
        assert_eq!((info.width, info.height), (2, 1));
        assert_eq!(info.color_type, png::ColorType::Rgb);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        assert_eq!(&decoded[..info.buffer_size()], &[11, 22, 33, 44, 55, 66]);
    }

    #[test]
    fn writes_binary_ppm() {
        let image =
            Image::from_framebuffer(&[1, 2, 3, 0], 1, 1, channels([0, 8, 16]), None).unwrap();
        let mut encoded = Vec::new();
        image.write_ppm(&mut encoded).unwrap();
        assert_eq!(encoded, b"P6\n1 1\n255\n\x01\x02\x03");
    }
}
