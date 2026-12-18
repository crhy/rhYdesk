//! Pure cursor-shape compositing for the DXGI desktop duplication capturer
//! (task rd46).
//!
//! The composition rules are the ones the DXGI duplication contract and
//! Microsoft's Desktop Duplication sample use (`Windows-classic-samples`,
//! `Samples/DXGIDesktopDuplication/cpp/OutputManager.cpp`,
//! `ProcessMonoMask`/`DrawMouse`):
//!
//! * a monochrome shape is a 1-bpp AND mask stacked above a 1-bpp XOR mask
//!   (DXGI's `Height` covers both planes), bits MSB first; a pixel is
//!   composited as `(screen & and_mask) ^ xor_mask`, so the XOR bit
//!   inverts the colour, the AND bit alone leaves it untouched, and
//!   neither bit paints the pixel black;
//! * a colour shape is raw 32-bit pixels copied over the screen;
//! * a masked-colour shape uses the alpha byte as a mask: 0 replaces the
//!   screen pixel, anything else XORs it, and both end up opaque.
//!
//! The shape's top-left pixel is drawn at the pointer position — the
//! duplication contract says the hot spot is not used to place the shape.
//! Pixels of the shape that fall outside the frame are clipped away.
//!
//! This module is pure and platform-independent so its tests run on every
//! platform's gate (AGENTS.md); the DXGI calls that feed it live in
//! `dxgi.rs`.

/// `DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME`: a 1-bpp AND mask stacked
/// above a 1-bpp XOR mask.
pub const SHAPE_MONOCHROME: u32 = 0x1;
/// `DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR`: raw 32-bit pixels.
pub const SHAPE_COLOR: u32 = 0x2;
/// `DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR`: 32-bit pixels whose
/// alpha byte masks (0 replaces the screen pixel, non-zero XORs it).
pub const SHAPE_MASKED_COLOR: u32 = 0x4;

/// One captured cursor shape exactly as `GetFramePointerShape` handed it
/// over: DXGI's own byte buffer plus the geometry it came with. For a
/// monochrome shape `height` is the stacked height covering both mask
/// planes.
pub struct CursorShape<'a> {
    pub shape_type: u32,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub bytes: &'a [u8],
}

/// Composite `shape` onto `frame` (packed BGRA, `frame_width` pixels per
/// row) with the shape's top-left pixel at (`left`, `top`) in frame
/// coordinates.
pub fn composite_cursor(
    frame: &mut [u8],
    frame_width: usize,
    frame_height: usize,
    shape: &CursorShape<'_>,
    left: i32,
    top: i32,
) {
    if shape.width == 0
        || shape.height == 0
        || shape.pitch == 0
        || frame_width == 0
        || frame_height == 0
    {
        return;
    }
    let width = i32::try_from(shape.width).unwrap_or(i32::MAX);
    let rows = if shape.shape_type == SHAPE_MONOCHROME {
        // The visible rows of a monochrome shape are half its stacked
        // height; the sample halves `Height` before compositing too.
        i32::try_from(shape.height / 2).unwrap_or(0)
    } else {
        i32::try_from(shape.height).unwrap_or(i32::MAX)
    };
    for sy in 0..rows {
        let ty = top + sy;
        if ty < 0 || ty >= frame_height as i32 {
            continue;
        }
        for sx in 0..width {
            let tx = left + sx;
            if tx < 0 || tx >= frame_width as i32 {
                continue;
            }
            let dst = (ty as usize * frame_width + tx as usize) * 4;
            let Some(end) = dst.checked_add(4) else {
                return;
            };
            if end > frame.len() {
                return;
            }
            match shape.shape_type {
                SHAPE_MONOCHROME => {
                    // The AND plane sits on top, the XOR plane below it
                    // (both `pitch` bytes per row), bits MSB first — the
                    // sample reads the XOR plane at `Row + Height / 2`.
                    let and_bit = mask_bit(shape, sy as usize, sx as usize);
                    let xor_bit = mask_bit(
                        shape,
                        (shape.height / 2) as usize + sy as usize,
                        sx as usize,
                    );
                    // The sample composites the two planes as
                    // `(screen & AndMask) ^ XorMask` with masks that keep
                    // the screen's alpha byte: XOR over a kept screen
                    // inverts the colour, XOR with the AND bit clear paints
                    // white, AND alone leaves the pixel, neither paints it
                    // black.
                    let and_mask: u32 = if and_bit { 0xFFFF_FFFF } else { 0xFF00_0000 };
                    let xor_mask: u32 = if xor_bit { 0x00FF_FFFF } else { 0 };
                    let screen = u32::from_le_bytes([
                        frame[dst],
                        frame[dst + 1],
                        frame[dst + 2],
                        frame[dst + 3],
                    ]);
                    let result = (screen & and_mask) ^ xor_mask;
                    frame[dst..dst + 4].copy_from_slice(&result.to_le_bytes());
                }
                SHAPE_MASKED_COLOR => {
                    if let Some(pixel) = shape_pixel(shape, sy as usize, sx as usize) {
                        if pixel[3] != 0 {
                            // The sample XORs the whole pixel and forces
                            // the result opaque.
                            for channel in 0..4 {
                                frame[dst + channel] ^= pixel[channel];
                            }
                            frame[dst + 3] = 0xFF;
                        } else {
                            frame[dst..dst + 4].copy_from_slice(&pixel);
                            frame[dst + 3] = 0xFF;
                        }
                    }
                }
                _ => {
                    // SHAPE_COLOR (and anything unknown): the sample draws
                    // the raw buffer over the screen.
                    if let Some(pixel) = shape_pixel(shape, sy as usize, sx as usize) {
                        frame[dst..dst + 4].copy_from_slice(&pixel);
                    }
                }
            }
        }
    }
}

/// The MSB-first bit at (`row`, `col`) of a 1-bpp mask plane.
fn mask_bit(shape: &CursorShape<'_>, row: usize, col: usize) -> bool {
    let Some(start) = row
        .checked_mul(shape.pitch as usize)
        .and_then(|r| r.checked_add(col / 8))
    else {
        return false;
    };
    shape
        .bytes
        .get(start)
        .is_some_and(|byte| byte & (0x80 >> (col & 7)) != 0)
}

/// The 32-bit pixel at (`row`, `col`) of a shape buffer, or `None` when the
/// buffer is too short for it.
fn shape_pixel(shape: &CursorShape<'_>, row: usize, col: usize) -> Option<[u8; 4]> {
    let start = row
        .checked_mul(shape.pitch as usize)?
        .checked_add(col.checked_mul(4)?)?;
    shape
        .bytes
        .get(start..start.checked_add(4)?)
        .map(|slice| [slice[0], slice[1], slice[2], slice[3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 2x2 frame of one known BGRA colour.
    fn frame(filler: [u8; 4]) -> Vec<u8> {
        filler.iter().copied().cycle().take(2 * 2 * 4).collect()
    }

    fn monochrome(and: u8, xor: u8) -> CursorShape<'static> {
        CursorShape {
            shape_type: SHAPE_MONOCHROME,
            // One visible row, so the stacked height is two rows.
            width: 2,
            height: 2,
            pitch: 1,
            // Owned leak: the tests never drop these shapes.
            bytes: Box::leak(vec![and, xor].into_boxed_slice()),
        }
    }

    #[test]
    fn a_monochrome_cursor_inverts_the_screen_where_xor_and_and_are_set_and_keeps_it_elsewhere() {
        // and=0b1100_0000, xor=0b1000_0000: pixel 0 has both bits set (the
        // sample's formula inverts the colour and keeps the alpha byte),
        // pixel 1 only AND (the pixel is left alone).
        let mut pixels = frame([10, 20, 30, 0]);
        composite_cursor(
            &mut pixels,
            2,
            2,
            &monochrome(0b1100_0000, 0b1000_0000),
            0,
            0,
        );
        assert_eq!(&pixels[0..4], &[!10u8, !20, !30, 0]);
        assert_eq!(&pixels[4..8], &[10, 20, 30, 0]);
    }

    #[test]
    fn a_monochrome_cursor_paints_xor_pixels_white_and_the_rest_black() {
        // and=0, xor=0b1000_0000: pixel 0 (XOR set, AND clear) comes out
        // white and pixel 1 (neither bit) black; the alpha byte survives
        // both.
        let mut pixels = frame([10, 20, 30, 7]);
        composite_cursor(
            &mut pixels,
            2,
            2,
            &monochrome(0b0000_0000, 0b1000_0000),
            0,
            0,
        );
        assert_eq!(&pixels[0..4], &[0xFF, 0xFF, 0xFF, 7]);
        assert_eq!(&pixels[4..8], &[0, 0, 0, 7]);
    }

    #[test]
    fn a_colour_cursor_is_copied_over_the_screen_pixel_for_pixel() {
        let mut pixels = frame([10, 20, 30, 0]);
        let shape = CursorShape {
            shape_type: SHAPE_COLOR,
            width: 2,
            height: 1,
            pitch: 8,
            bytes: Box::leak(
                vec![
                    0xAA, 0xBB, 0xCC, 0xDD, // pixel 0
                    0x11, 0x22, 0x33, 0x44, // pixel 1
                ]
                .into_boxed_slice(),
            ),
        };
        composite_cursor(&mut pixels, 2, 2, &shape, 0, 0);
        assert_eq!(&pixels[0..4], &[0xAA, 0xBB, 0xCC, 0xDD]);
        assert_eq!(&pixels[4..8], &[0x11, 0x22, 0x33, 0x44]);
    }

    #[test]
    fn a_masked_colour_cursor_replaces_where_its_alpha_is_zero_and_xirs_otherwise() {
        let mut pixels = frame([10, 20, 30, 0]);
        let shape = CursorShape {
            shape_type: SHAPE_MASKED_COLOR,
            width: 2,
            height: 1,
            pitch: 8,
            bytes: Box::leak(
                vec![
                    0x01, 0x02, 0x03, 0x00, // alpha 0 -> replace
                    0xFF, 0xEE, 0xDD, 0xFF, // alpha 0xFF -> XOR, then opaque
                ]
                .into_boxed_slice(),
            ),
        };
        composite_cursor(&mut pixels, 2, 2, &shape, 0, 0);
        assert_eq!(&pixels[0..4], &[0x01, 0x02, 0x03, 0xFF]);
        // XOR with the screen: (10^0xFF, 20^0xEE, 30^0xDD, 0^0xFF|0xFF).
        assert_eq!(&pixels[4..8], &[10u8 ^ 0xFF, 20 ^ 0xEE, 30 ^ 0xDD, 0xFF]);
    }

    #[test]
    fn a_cursor_hanging_off_every_edge_of_the_frame_is_clipped() {
        let mut pixels = frame([10, 20, 30, 0]);
        // A 4x4 colour shape whose pixel (row, col) is a distinct colour, so a
        // wrap-around from a clipping bug would show.
        let mut shape_bytes = Vec::new();
        for row in 0..4u32 {
            for col in 0..4u32 {
                shape_bytes.push((0x10 * (row + 1) + col) as u8);
                shape_bytes.extend_from_slice(&[0, 0, 0xFF]);
            }
        }
        let shape = CursorShape {
            shape_type: SHAPE_COLOR,
            width: 4,
            height: 4,
            pitch: 16,
            // Owned leak: the tests never drop these shapes.
            bytes: Box::leak(shape_bytes.into_boxed_slice()),
        };
        // The shape hangs off all four edges of the 2x2 frame: only its middle
        // 2x2 (shape pixels (1,1) through (2,2)) lands on the frame.
        composite_cursor(&mut pixels, 2, 2, &shape, -1, -1);
        // frame (0,0) <- shape (1,1) = 0x21, (1,0) <- (1,2) = 0x22,
        // (0,1) <- (2,1) = 0x31, (1,1) <- (2,2) = 0x32.
        assert_eq!(&pixels[0..4], &[0x21, 0, 0, 0xFF]);
        assert_eq!(&pixels[4..8], &[0x22, 0, 0, 0xFF]);
        assert_eq!(&pixels[8..12], &[0x31, 0, 0, 0xFF]);
        assert_eq!(&pixels[12..16], &[0x32, 0, 0, 0xFF]);
        // A cursor fully outside leaves the frame untouched.
        let before = pixels.clone();
        composite_cursor(&mut pixels, 2, 2, &shape, 100, 100);
        assert_eq!(pixels, before);
    }

    #[test]
    fn a_cursor_pitch_wider_than_its_width_reads_every_row_at_the_right_offset() {
        let mut pixels = frame([0, 0, 0, 0]);
        let shape = CursorShape {
            shape_type: SHAPE_COLOR,
            width: 1,
            height: 2,
            pitch: 12, // 4 valid bytes + 8 padding per row
            bytes: Box::leak(
                vec![
                    0x01, 0x02, 0x03, 0xFF, 0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x00, 0x00, 0x00, //
                    0x04, 0x05, 0x06, 0xFF, 0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x00, 0x00, 0x00, //
                ]
                .into_boxed_slice(),
            ),
        };
        composite_cursor(&mut pixels, 2, 2, &shape, 0, 0);
        assert_eq!(&pixels[0..4], &[0x01, 0x02, 0x03, 0xFF]);
        // The pitch padding is not pixel data: row 1 of the shape lands in
        // row 1 of the frame, not in the frame column next to row 0.
        assert_eq!(&pixels[4..8], &[0, 0, 0, 0]);
        assert_eq!(&pixels[8..12], &[0x04, 0x05, 0x06, 0xFF]);
    }
}
