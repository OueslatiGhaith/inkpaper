use std::{fs::File, io::BufWriter, path::Path};

use anyhow::{Context, Result, bail};

pub const PHYSICAL_WIDTH: usize = 800;
pub const PHYSICAL_HEIGHT: usize = 480;
pub const PHYSICAL_STRIDE: usize = PHYSICAL_WIDTH / 8;
pub const PLANE_LEN: usize = PHYSICAL_STRIDE * PHYSICAL_HEIGHT;

pub const LOGICAL_WIDTH: usize = 480;
pub const LOGICAL_HEIGHT: usize = 800;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FramebufferFormat {
    Binary1,
    Planar2,
}

impl FramebufferFormat {
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "binary1" => Ok(Self::Binary1),
            "planar2" => Ok(Self::Planar2),
            other => bail!("unsupported screenshot format `{other}`"),
        }
    }

    pub const fn expected_bytes(self) -> usize {
        match self {
            Self::Binary1 => PLANE_LEN,
            Self::Planar2 => PLANE_LEN * 2,
        }
    }
}

/// Decodes an X4 Pro physical `800x480` planar framebuffer (`Orientation::Portrait`)
/// into a logical `480x800` 8-bit grayscale image (`0`, `85`, `170`, `255`).
pub fn decode_portrait_gray8(format: FramebufferFormat, raw: &[u8]) -> Result<Vec<u8>> {
    let expected = format.expected_bytes();
    if raw.len() != expected {
        bail!(
            "unexpected framebuffer payload size: got {} bytes, expected {} for {:?}",
            raw.len(),
            expected,
            format
        );
    }

    let lsb = &raw[..PLANE_LEN];
    let msb = match format {
        FramebufferFormat::Binary1 => lsb,
        FramebufferFormat::Planar2 => &raw[PLANE_LEN..PLANE_LEN * 2],
    };

    let mut pixels = vec![0u8; LOGICAL_WIDTH * LOGICAL_HEIGHT];
    for y in 0..LOGICAL_HEIGHT {
        let phys_x = y;
        let byte_col = phys_x / 8;
        let mask = 0x80u8 >> (phys_x % 8);
        let row_offset = y * LOGICAL_WIDTH;

        for x in 0..LOGICAL_WIDTH {
            let phys_y = PHYSICAL_HEIGHT - 1 - x;
            let idx = phys_y * PHYSICAL_STRIDE + byte_col;
            let lo = u8::from((lsb[idx] & mask) != 0);
            let hi = u8::from((msb[idx] & mask) != 0);
            let level = lo | (hi << 1);
            pixels[row_offset + x] = level * 85;
        }
    }

    Ok(pixels)
}

pub fn write_portrait_png(path: &Path, format: FramebufferFormat, raw: &[u8]) -> Result<()> {
    let pixels = decode_portrait_gray8(format, raw)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }

    let file =
        File::create(path).with_context(|| format!("failed to create {}", path.display()))?;
    let mut encoder = png::Encoder::new(
        BufWriter::new(file),
        LOGICAL_WIDTH as u32,
        LOGICAL_HEIGHT as u32,
    );
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .context("failed to write PNG header")?;
    writer
        .write_image_data(&pixels)
        .context("failed to write PNG image data")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_portrait_pixel(lsb: &mut [u8], msb: &mut [u8], x: usize, y: usize, level: u8) {
        let phys_x = y;
        let phys_y = PHYSICAL_HEIGHT - 1 - x;
        let idx = phys_y * PHYSICAL_STRIDE + phys_x / 8;
        let mask = 0x80u8 >> (phys_x % 8);
        if level & 1 != 0 {
            lsb[idx] |= mask;
        } else {
            lsb[idx] &= !mask;
        }
        if level & 2 != 0 {
            msb[idx] |= mask;
        } else {
            msb[idx] &= !mask;
        }
    }

    #[test]
    fn decodes_binary_and_planar_portrait_pixels() {
        let mut lsb = vec![0xffu8; PLANE_LEN];
        let mut msb = vec![0xffu8; PLANE_LEN];

        set_portrait_pixel(&mut lsb, &mut msb, 0, 0, 0);
        set_portrait_pixel(&mut lsb, &mut msb, 10, 20, 1);
        set_portrait_pixel(&mut lsb, &mut msb, 479, 799, 2);

        let mut planar = Vec::with_capacity(PLANE_LEN * 2);
        planar.extend_from_slice(&lsb);
        planar.extend_from_slice(&msb);

        let gray = decode_portrait_gray8(FramebufferFormat::Planar2, &planar).unwrap();
        assert_eq!(gray[0], 0);
        assert_eq!(gray[20 * LOGICAL_WIDTH + 10], 85);
        assert_eq!(gray[799 * LOGICAL_WIDTH + 479], 170);
        assert_eq!(gray[1], 255);

        let bin = decode_portrait_gray8(FramebufferFormat::Binary1, &lsb).unwrap();
        assert_eq!(bin[0], 0);
        assert_eq!(bin[10 + 20 * LOGICAL_WIDTH], 255); // lsb=1 repeated into msb=1
        assert_eq!(bin[479 + 799 * LOGICAL_WIDTH], 0); // lsb=0 repeated into msb=0
    }
}
