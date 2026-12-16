//! BMP encoding of decoded frames for the app's image surface (task rd26).
//!
//! The Flutter app shows session frames with `Image.memory`, whose codec set
//! includes BMP (dart:ui decodes JPEG, PNG, GIF, WebP, BMP and WBMP), so the
//! controller worker turns every decoded frame into a BMP here and ships the
//! bytes over the bridge. Encoding is local — a bridge copy, never the
//! network — so the plainest layout a decoder accepts wins over a compressed
//! one that would need a dependency.
//!
//! The layout is 24-bit bottom-up: a 14-byte BITMAPFILEHEADER and a 40-byte
//! BITMAPINFOHEADER (BI_RGB, 24bpp, positive height), pixel data at offset
//! 54, rows stored bottom-to-top, each row padded to a multiple of four
//! bytes, pixels stored B, G, R. The frame's alpha is dropped.

use crate::{Result, SessionError};

/// Encode one packed BGRA frame (byte order B, G, R, A; `width` by `height`
/// pixels, `width * height * 4` bytes) as a 24-bit bottom-up BMP. A zero
/// dimension or a buffer that does not hold exactly the frame is refused
/// before anything is written.
pub fn bgra_to_bmp(bgra: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    if width == 0 || height == 0 {
        return Err(SessionError::Backend("zero-sized video dimensions".into()));
    }
    let need = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| SessionError::Backend("video dimensions overflow".into()))?;
    if bgra.len() != need {
        return Err(SessionError::Backend(format!(
            "frame is {} bytes, expected {need}",
            bgra.len()
        )));
    }

    let row_bytes = (width as usize) * 3;
    let stride = row_bytes.div_ceil(4) * 4;
    let total = 54 + stride * (height as usize);
    let mut out = Vec::with_capacity(total);

    // BITMAPFILEHEADER (14 bytes): magic, total size, reserved, pixel offset.
    out.extend_from_slice(b"BM");
    out.extend_from_slice(
        &u32::try_from(total)
            .map_err(|_| SessionError::Backend("BMP is larger than 4 GiB".into()))?
            .to_le_bytes(),
    );
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(&54u32.to_le_bytes());

    // BITMAPINFOHEADER (40 bytes): dimensions, one plane, 24bpp, BI_RGB and
    // the rest zero; the positive height means the rows run bottom-to-top.
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&[0u8; 24]);

    // Pixels: the image's last row first, B G R per pixel, each row padded
    // with zero bytes up to the four-byte stride.
    for row in (0..height).rev() {
        let base = (row as usize) * (width as usize) * 4;
        for x in 0..width {
            let i = base + (x as usize) * 4;
            out.push(bgra[i]);
            out.push(bgra[i + 1]);
            out.push(bgra[i + 2]);
        }
        out.extend(std::iter::repeat_n(0u8, stride - row_bytes));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(bytes: &[u8], start: usize, len: usize) -> u32 {
        let mut buf = [0u8; 4];
        buf[..len].copy_from_slice(&bytes[start..start + len]);
        u32::from_le_bytes(buf)
    }

    /// The BMP the encoder writes is what a decoder expects: the magic and
    /// the size fields agree, the pixel data starts at 54, the header says
    /// 24bpp bottom-up, and the rows run bottom-to-top in B, G, R with every
    /// row padded to a four-byte stride.
    #[test]
    fn the_bmp_encoder_writes_bottom_up_24_bit_rows_padded_to_four_bytes() {
        // Two rows of two pixels: red and green on top, blue and white below.
        let bgra = [
            0, 0, 255, 255, // red
            0, 255, 0, 255, // green
            255, 0, 0, 255, // blue
            255, 255, 255, 255, // white
        ];
        let bmp = bgra_to_bmp(&bgra, 2, 2).expect("encode");

        assert_eq!(&bmp[0..2], b"BM");
        assert_eq!(field(&bmp, 2, 4) as usize, bmp.len(), "size field");
        assert_eq!(field(&bmp, 10, 4), 54, "pixel data offset");
        assert_eq!(field(&bmp, 14, 4), 40, "info header size");
        assert_eq!(field(&bmp, 18, 4), 2, "width");
        assert_eq!(field(&bmp, 22, 4), 2, "height");
        assert_eq!(
            u16::from_le_bytes(bmp[26..28].try_into().unwrap()),
            1,
            "planes"
        );
        assert_eq!(
            u16::from_le_bytes(bmp[28..30].try_into().unwrap()),
            24,
            "bpp"
        );
        assert!(bmp[30..54].iter().all(|&b| b == 0), "header tail is zero");

        // A two-pixel row is six bytes, padded to eight: the file holds the
        // image's bottom row first (blue, white), then the top row (red,
        // green), each followed by two zero pad bytes.
        assert_eq!(bmp.len(), 54 + 8 * 2);
        assert_eq!(&bmp[54..57], &[255, 0, 0], "bottom-left is blue");
        assert_eq!(&bmp[57..60], &[255, 255, 255], "bottom-right is white");
        assert_eq!(&bmp[60..62], &[0, 0], "row padding");
        assert_eq!(&bmp[62..65], &[0, 0, 255], "top-left is red");
        assert_eq!(&bmp[65..68], &[0, 255, 0], "top-right is green");
        assert_eq!(&bmp[68..70], &[0, 0], "row padding");
    }

    /// A frame whose buffer does not hold exactly `width * height * 4` bytes,
    /// or a zero dimension, is refused before anything is written.
    #[test]
    fn the_bmp_encoder_refuses_zero_sized_or_mismatched_frames() {
        assert!(matches!(
            bgra_to_bmp(&[0u8; 4], 0, 2),
            Err(SessionError::Backend(_))
        ));
        assert!(matches!(
            bgra_to_bmp(&[0u8; 4], 2, 0),
            Err(SessionError::Backend(_))
        ));
        assert!(matches!(
            bgra_to_bmp(&[0u8; 4 * 4 - 1], 2, 2),
            Err(SessionError::Backend(_))
        ));
        assert!(matches!(
            bgra_to_bmp(&[0u8; 4 * 4 + 4], 2, 2),
            Err(SessionError::Backend(_))
        ));
    }
}
