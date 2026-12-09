//! Camera frames, as the scanner shows them and looks for QR codes in them.

/// A frame as the screen shows it: upright, `RGBA8888`, tightly packed.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The brightness of a frame, one byte a pixel, for the decoder.
pub struct Luma {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

/// The frame `src` (`RGBA8888`, `stride` bytes a row) turned `rotation` degrees clockwise, and its
/// brightness.
pub fn upright(
    src: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    rotation: u32,
) -> (Frame, Luma) {
    let (out_w, out_h) = if rotation % 180 == 90 {
        (height, width)
    } else {
        (width, height)
    };
    let mut rgba = vec![0; out_w * out_h * 4];
    let mut pixels = vec![0; out_w * out_h];
    for y in 0..height {
        let row = &src[y * stride..y * stride + width * 4];
        for x in 0..width {
            let (ox, oy) = match rotation {
                90 => (height - 1 - y, x),
                180 => (width - 1 - x, height - 1 - y),
                270 => (y, width - 1 - x),
                _ => (x, y),
            };
            let at = oy * out_w + ox;
            let px = &row[x * 4..x * 4 + 4];
            rgba[at * 4..at * 4 + 3].copy_from_slice(&px[..3]);
            rgba[at * 4 + 3] = 255;
            pixels[at] = ((u32::from(px[0]) * 77 + u32::from(px[1]) * 150 + u32::from(px[2]) * 29)
                >> 8) as u8;
        }
    }
    let frame = Frame {
        width: out_w as u32,
        height: out_h as u32,
        rgba,
    };
    let luma = Luma {
        width: out_w,
        height: out_h,
        pixels,
    };
    (frame, luma)
}

/// The contents of a QR code in `luma`, if there is one.
pub fn decode(luma: &Luma) -> Option<String> {
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(luma.width, luma.height, |x, y| {
        luma.pixels[y * luma.width + x]
    });
    image
        .detect_grids()
        .into_iter()
        .find_map(|grid| grid.decode().ok())
        .map(|(_, contents)| contents)
        .filter(|contents| !contents.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_frames_upright() {
        // A 2×1 frame, red then blue, in a row padded to 10 bytes.
        let src = [255, 0, 0, 255, 0, 0, 255, 255, 9, 9];
        let red_blue = [255, 0, 0, 255, 0, 0, 255, 255];
        let blue_red = [0, 0, 255, 255, 255, 0, 0, 255];

        let (frame, luma) = upright(&src, 2, 1, 10, 0);
        assert_eq!(
            (frame.width, frame.height, frame.rgba),
            (2, 1, red_blue.to_vec())
        );
        assert_eq!(luma.pixels, [76, 28]);
        let (frame, _) = upright(&src, 2, 1, 10, 90);
        assert_eq!(
            (frame.width, frame.height, frame.rgba),
            (1, 2, red_blue.to_vec())
        );
        let (frame, _) = upright(&src, 2, 1, 10, 180);
        assert_eq!(
            (frame.width, frame.height, frame.rgba),
            (2, 1, blue_red.to_vec())
        );
        let (frame, _) = upright(&src, 2, 1, 10, 270);
        assert_eq!(
            (frame.width, frame.height, frame.rgba),
            (1, 2, blue_red.to_vec())
        );
    }

    /// A camera-sized RGBA frame, `stride` bytes a row, with `text` as a QR code in it.
    fn frame_with_code(text: &str, width: usize, height: usize, stride: usize) -> Vec<u8> {
        let code = qrcode::QrCode::new(text).unwrap();
        let modules = code.to_colors();
        let side = code.width();
        // three pixels a module, with the quiet zone around it
        let scale = 3;
        let (left, top) = (
            (width - (side + 8) * scale) / 2,
            (height - (side + 8) * scale) / 2,
        );
        let mut src = vec![200; stride * height];
        for y in 0..height {
            for x in 0..width {
                let (mx, my) = (
                    (x as isize - left as isize) / scale as isize - 4,
                    (y as isize - top as isize) / scale as isize - 4,
                );
                let dark = (0..side as isize).contains(&mx)
                    && (0..side as isize).contains(&my)
                    && modules[my as usize * side + mx as usize] == qrcode::Color::Dark;
                let value = if dark { 20 } else { 230 };
                src[y * stride + x * 4..y * stride + x * 4 + 4]
                    .copy_from_slice(&[value, value, value, 255]);
            }
        }
        src
    }

    #[test]
    fn finds_tickets_in_any_rotation() {
        // as long as a peer's ticket, with its addresses
        let text = "endpointadcmuxr7v5u4rnoafsgkkmgc6q5ix6b6ibcm2ymvi6bsfxdmj4kcazaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let src = frame_with_code(text, 640, 480, 640 * 4 + 64);
        for rotation in [0, 90, 180, 270] {
            let (_, luma) = upright(&src, 640, 480, 640 * 4 + 64, rotation);
            assert_eq!(decode(&luma).as_deref(), Some(text), "rotation {rotation}");
        }
    }

    #[test]
    fn finds_nothing_in_a_blank_frame() {
        let (_, luma) = upright(&vec![128; 64 * 48 * 4], 64, 48, 64 * 4, 0);
        assert_eq!(decode(&luma), None);
    }
}
