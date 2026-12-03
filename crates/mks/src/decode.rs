//! Framebuffer state and rect decoders.

use crate::consts::{enc, sub_enc};
use crate::frame::{ReadError, Reader};
use std::borrow::Cow;

pub const MAX_FRAMEBUFFER_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i16,
    pub y: i16,
    pub w: i16,
    pub h: i16,
}

/// The virtual machine screen. RGBA8, row-major, indexed by y*width+x.
#[derive(Debug)]
pub struct Framebuffer {
    pub width: u16,
    pub height: u16,
    pub name: String,
    pub pixels: Vec<u8>,
    pub revision: u64,
    pub cursor: crate::cursor::CursorState,
}

impl Framebuffer {
    pub fn new(width: u16, height: u16, name: String) -> Self {
        Self {
            width,
            height,
            name,
            pixels: opaque_black(width, height),
            revision: 0,
            cursor: Default::default(),
        }
    }

    pub fn resize(&mut self, width: u16, height: u16) -> Result<(), DecodeError> {
        if width == 0
            || height == 0
            || width > i16::MAX as u16
            || height > i16::MAX as u16
            || width as usize * height as usize * 4 > MAX_FRAMEBUFFER_BYTES
        {
            return Err(DecodeError::Invalid("unsupported framebuffer dimensions"));
        }
        if self.width != width || self.height != height {
            self.width = width;
            self.height = height;
            self.pixels = opaque_black(width, height);
            self.revision = self.revision.wrapping_add(1);
        }
        Ok(())
    }

    fn validate(&self, rect: Rect) -> Result<(), DecodeError> {
        if rect.x < 0
            || rect.y < 0
            || rect.w < 0
            || rect.h < 0
            || rect.x as u32 + rect.w as u32 > self.width as u32
            || rect.y as u32 + rect.h as u32 > self.height as u32
        {
            return Err(DecodeError::Invalid("rectangle outside framebuffer"));
        }
        Ok(())
    }

    fn blit(&mut self, rect: Rect, src: impl Fn(usize, usize) -> [u8; 4]) -> Result<(), ReadError> {
        let (w, h) = (rect.w.max(0) as usize, rect.h.max(0) as usize);
        let x0 = rect.x.max(0) as usize;
        let y0 = rect.y.max(0) as usize;
        for row in 0..h {
            for col in 0..w {
                let (dx, dy) = (x0 + col, y0 + row);
                if dx >= self.width as usize || dy >= self.height as usize {
                    continue;
                }
                let dst = (dy * self.width as usize + dx) * 4;
                let mut px = src(col, row);
                px[3] = 255;
                self.pixels[dst..dst + 4].copy_from_slice(&px);
            }
        }
        if w > 0 && h > 0 {
            self.revision = self.revision.wrapping_add(1);
        }
        Ok(())
    }
}

fn opaque_black(width: u16, height: u16) -> Vec<u8> {
    [0, 0, 0, 255].repeat(width as usize * height as usize)
}

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("read error: {0}")]
    Read(#[from] ReadError),
    #[error("png decode failed: {0}")]
    Png(#[from] image::ImageError),
    #[error("unsupported encoding {0}")]
    UnsupportedEncoding(i32),
    #[error("bad tight fill rect")]
    BadFill,
    #[error("invalid framebuffer data: {0}")]
    Invalid(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RectKind {
    /// Rect consumed, framebuffer may have changed.
    Done,
    /// Encoding changed the desktop size; no pixels.
    DesktopSize(u16, u16),
    /// Cursor metadata was updated; no pixels.
    Cursor,
    /// Message consumed; no observable change (e.g. LED state, typematic).
    Ignored,
}

/// Decode one rect body from `data` (exactly the rect's payload) into the framebuffer.
/// `last_jpeg` is the previous JPEG rect's data, required for diff-compressed JPEG.
pub fn decode_rect_body(
    fb: &mut Framebuffer,
    rect: Rect,
    encoding: i32,
    data: &[u8],
    mut last_jpeg: Option<&mut Vec<u8>>,
) -> Result<RectKind, DecodeError> {
    if matches!(encoding, enc::RAW | enc::COPY_RECT | enc::TIGHT_PNG) {
        fb.validate(rect)?;
    }
    let mut r = Reader::new(data);
    match encoding {
        enc::RAW => {
            let pixels = r.take(rect.w as usize * rect.h as usize * 4)?;
            fb.blit(rect, |col, row| {
                let off = (row * rect.w as usize + col) * 4;
                [
                    pixels[off],
                    pixels[off + 1],
                    pixels[off + 2],
                    pixels[off + 3],
                ]
            })?;
            Ok(RectKind::Done)
        }
        enc::COPY_RECT => {
            let src_x = r.u16()?;
            let src_y = r.u16()?;
            if src_x as u32 + rect.w as u32 > fb.width as u32
                || src_y as u32 + rect.h as u32 > fb.height as u32
            {
                return Err(DecodeError::Invalid("CopyRect source outside framebuffer"));
            }
            let stride = fb.width as usize * 4;
            let rows = 0..rect.h as usize;
            let copy_row = |fb: &mut Framebuffer, row: usize| {
                let start = (src_y as usize + row) * stride + src_x as usize * 4;
                let dest = (rect.y as usize + row) * stride + rect.x as usize * 4;
                fb.pixels
                    .copy_within(start..start + rect.w as usize * 4, dest);
            };
            if rect.y as u16 > src_y {
                for row in rows.rev() {
                    copy_row(fb, row);
                }
            } else {
                for row in rows {
                    copy_row(fb, row);
                }
            }
            if rect.w > 0 && rect.h > 0 {
                fb.revision = fb.revision.wrapping_add(1);
            }
            Ok(RectKind::Done)
        }
        enc::DESKTOP_SIZE => Ok(RectKind::DesktopSize(rect.w as u16, rect.h as u16)),
        enc::TIGHT_PNG => {
            let sub = r.u8()?;
            match sub & sub_enc::MASK {
                sub_enc::FILL => {
                    let cr = r.u8()?;
                    let cg = r.u8()?;
                    let cb = r.u8()?;
                    fb.blit(rect, |_, _| [cr, cg, cb, 255])?;
                    Ok(RectKind::Done)
                }
                sub_enc::PNG | sub_enc::JPEG | sub_enc::DIFF_JPEG => {
                    let len = r.tight_len()?;
                    let img = r.take(len)?;
                    let img: Cow<'_, [u8]> = match sub & sub_enc::MASK {
                        sub_enc::DIFF_JPEG => {
                            let prev = last_jpeg
                                .as_deref()
                                .filter(|prev| !prev.is_empty())
                                .ok_or(DecodeError::Invalid("diff JPEG without prior image"))?;
                            Cow::Owned(decode_diff_comp(prev, img)?)
                        }
                        _ => Cow::Borrowed(img),
                    };
                    let format = if sub & sub_enc::MASK == sub_enc::PNG {
                        image::ImageFormat::Png
                    } else {
                        image::ImageFormat::Jpeg
                    };
                    let mut reader =
                        image::ImageReader::with_format(std::io::Cursor::new(&*img), format);
                    let mut limits = image::Limits::default();
                    limits.max_alloc = Some(MAX_FRAMEBUFFER_BYTES as u64);
                    limits.max_image_width = Some(rect.w as u32);
                    limits.max_image_height = Some(rect.h as u32);
                    reader.limits(limits);
                    let decoded = reader.decode()?;
                    if decoded.width() != rect.w as u32 || decoded.height() != rect.h as u32 {
                        return Err(DecodeError::Invalid(
                            "image dimensions differ from rectangle",
                        ));
                    }
                    let rgba = decoded.into_rgba8().into_raw();
                    let pw = rect.w.max(0) as usize;
                    fb.blit(rect, |col, row| {
                        let off = (row * pw + col) * 4;
                        [rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]]
                    })?;
                    if format == image::ImageFormat::Jpeg {
                        if let Some(cache) = last_jpeg.as_mut() {
                            cache.clear();
                            cache.extend_from_slice(&img);
                        }
                    }
                    Ok(RectKind::Done)
                }
                _ => Err(DecodeError::BadFill),
            }
        }
        enc::VMW_DEFINE_CURSOR => {
            fb.cursor.shape = Some(std::sync::Arc::new(
                crate::cursor::CursorShape::decode(rect, data).map_err(DecodeError::Invalid)?,
            ));
            fb.cursor.shape_revision = fb.cursor.shape_revision.wrapping_add(1);
            Ok(RectKind::Cursor)
        }
        enc::VMW_CURSOR_STATE => {
            fb.cursor.visible = r.u16()? & 1 != 0;
            Ok(RectKind::Cursor)
        }
        enc::VMW_CURSOR_POSITION => {
            fb.cursor.position = Some((rect.x, rect.y));
            Ok(RectKind::Cursor)
        }
        enc::VMW_TYPEMATIC_INFO
        | enc::VMW_LED_STATE
        | enc::VMW_FRAME_STAMP
        | enc::VMW_SERVER_CAPS => Ok(RectKind::Ignored),
        other => Err(DecodeError::UnsupportedEncoding(other)),
    }
}

/// Payload sizes for encodings that have a fixed body size, or None when
/// the body must be parsed to find its end (Tight).
pub fn rect_body_len(
    encoding: i32,
    w: usize,
    h: usize,
    bytes_per_pixel: usize,
) -> Result<Option<usize>, DecodeError> {
    let n = match encoding {
        enc::RAW => w
            .checked_mul(h)
            .and_then(|n| n.checked_mul(bytes_per_pixel))
            .ok_or(DecodeError::Invalid("rectangle size overflow"))?,
        enc::COPY_RECT => 4,
        enc::DESKTOP_SIZE => return Ok(Some(0)),
        enc::VMW_DEFINE_CURSOR => 0, // variable; parsed inline
        enc::VMW_CURSOR_STATE => 2,
        enc::VMW_CURSOR_POSITION => 0,
        enc::VMW_TYPEMATIC_INFO => 10,
        enc::VMW_LED_STATE => 4,
        enc::VMW_FRAME_STAMP => 8,
        enc::VMW_SERVER_CAPS => 0,
        enc::TIGHT_PNG => 0, // variable
        other => return Err(DecodeError::UnsupportedEncoding(other)),
    };
    Ok((n > 0).then_some(n))
}

/// VMware diff-compression opcodes (WMKS._decodeDiffComp):
/// 1 = copy `n` bytes from the previous image, 2 = append `n` bytes,
/// 3 = append the remainder.
fn decode_diff_comp(prev: &[u8], comp: &[u8]) -> Result<Vec<u8>, DecodeError> {
    let mut out: Vec<u8> = Vec::with_capacity(prev.len().max(comp.len()));
    let mut d = 0usize;
    while d < comp.len() {
        match comp[d] {
            1 => {
                d += 1;
                if d >= comp.len() {
                    return Err(DecodeError::Read(ReadError::Underflow(1, 0)));
                }
                let n = comp[d] as usize;
                d += 1;
                let start = out.len();
                let end = start + n;
                let bytes = prev
                    .get(start..end)
                    .ok_or(DecodeError::Invalid("diff copy outside prior image"))?;
                out.extend_from_slice(bytes);
            }
            2 => {
                d += 1;
                if d >= comp.len() {
                    return Err(DecodeError::Read(ReadError::Underflow(1, 0)));
                }
                let n = comp[d] as usize;
                d += 1;
                let end = d + n;
                let bytes = comp
                    .get(d..end)
                    .ok_or(DecodeError::Invalid("truncated diff literal"))?;
                out.extend_from_slice(bytes);
                d = end;
            }
            3 => {
                d += 1;
                out.extend_from_slice(&comp[d..]);
                return Ok(out);
            }
            other => {
                return Err(DecodeError::Read(ReadError::Underflow(0, other as usize)));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_first_update_and_resize_keep_the_entire_guest_canvas_opaque() {
        let mut f = fb(1920, 1080);
        for rect in [
            Rect {
                x: 0,
                y: 0,
                w: 1600,
                h: 480,
            },
            Rect {
                x: 0,
                y: 480,
                w: 640,
                h: 200,
            },
        ] {
            decode_rect_body(
                &mut f,
                rect,
                enc::TIGHT_PNG,
                &[sub_enc::FILL, 0, 0, 0],
                None,
            )
            .unwrap();
        }
        if let Some(path) = std::env::var_os("VMRC_TEST_FRAME_OUTPUT") {
            image::save_buffer_with_format(
                path,
                &f.pixels,
                f.width.into(),
                f.height.into(),
                image::ColorType::Rgba8,
                image::ImageFormat::Png,
            )
            .unwrap();
        }
        assert!(
            f.pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [0, 0, 0, 255]),
            "untouched pixels must be opaque black"
        );
        let revision = f.revision;
        f.resize(800, 600).unwrap();
        assert!(f.revision > revision);
        assert!(f
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [0, 0, 0, 255]));
    }
    #[test]
    fn raw_and_png_guest_pixels_are_opaque_even_if_source_alpha_is_zero() {
        let mut f = fb(2, 1);
        let rect = Rect {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
        };
        decode_rect_body(&mut f, rect, enc::RAW, &[10, 20, 30, 0], None).unwrap();
        assert_eq!(&f.pixels[..4], &[10, 20, 30, 255]);
        let png = image::RgbaImage::from_pixel(1, 1, image::Rgba([40, 50, 60, 0]));
        let mut encoded = std::io::Cursor::new(Vec::new());
        png.write_to(&mut encoded, image::ImageFormat::Png).unwrap();
        let png = encoded.into_inner();
        assert!(png.len() < 128);
        let mut data = vec![sub_enc::PNG, png.len() as u8];
        data.extend(png);
        decode_rect_body(&mut f, rect, enc::TIGHT_PNG, &data, None).unwrap();
        assert_eq!(&f.pixels[..4], &[40, 50, 60, 255]);
    }

    fn fb(w: u16, h: u16) -> Framebuffer {
        Framebuffer::new(w, h, String::from("test"))
    }

    #[test]
    fn raw_rect_writes_pixels() {
        let mut f = fb(4, 2);
        // 2x1 rect at (1,1): red, green, blue, white
        let data: Vec<u8> = vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        decode_rect_body(
            &mut f,
            Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 1,
            },
            enc::RAW,
            &data,
            None,
        )
        .unwrap();
        let idx = (4 + 1) * 4;
        assert_eq!(&f.pixels[idx..idx + 4], &[255, 0, 0, 255]);
        let idx2 = (4 + 2) * 4;
        assert_eq!(&f.pixels[idx2..idx2 + 4], &[0, 255, 0, 255]);
    }

    #[test]
    fn tight_fill() {
        let mut f = fb(4, 4);
        let data = vec![128, 10, 20, 30];
        decode_rect_body(
            &mut f,
            Rect {
                x: 0,
                y: 0,
                w: 4,
                h: 4,
            },
            enc::TIGHT_PNG,
            &data,
            None,
        )
        .unwrap();
        assert_eq!(&f.pixels[0..4], &[10, 20, 30, 255]);
        assert_eq!(&f.pixels[f.pixels.len() - 4..], &[10, 20, 30, 255]);
    }

    #[test]
    fn copy_rect_clones_region() {
        let mut f = fb(4, 2);
        // fill whole screen with red
        let red: Vec<u8> = std::iter::repeat_n([255u8, 0, 0, 255], 4 * 2)
            .flatten()
            .collect();
        decode_rect_body(
            &mut f,
            Rect {
                x: 0,
                y: 0,
                w: 4,
                h: 2,
            },
            enc::RAW,
            &red,
            None,
        )
        .unwrap();
        // copy 2x1 from (0,0) to (2,1)
        let data = vec![0, 0, 0, 0];
        decode_rect_body(
            &mut f,
            Rect {
                x: 2,
                y: 1,
                w: 2,
                h: 1,
            },
            enc::COPY_RECT,
            &data,
            None,
        )
        .unwrap();
        let idx = (4 + 2) * 4;
        assert_eq!(&f.pixels[idx..idx + 4], &[255, 0, 0, 255]);
    }

    #[test]
    fn desktop_size_reported() {
        let mut f = fb(4, 4);
        let data = vec![];
        let kind = decode_rect_body(
            &mut f,
            Rect {
                x: 0,
                y: 0,
                w: 10,
                h: 5,
            },
            enc::DESKTOP_SIZE,
            &data,
            None,
        )
        .unwrap();
        assert_eq!(kind, RectKind::DesktopSize(10, 5));
    }

    #[test]
    fn malformed_rectangles_do_not_mutate_or_panic() {
        let mut f = fb(2, 2);
        let original = f.pixels.clone();
        for rect in [
            Rect {
                x: -1,
                y: 0,
                w: 1,
                h: 1,
            },
            Rect {
                x: 0,
                y: 0,
                w: -1,
                h: 1,
            },
            Rect {
                x: 1,
                y: 0,
                w: 2,
                h: 1,
            },
        ] {
            for encoding in [enc::RAW, enc::COPY_RECT, enc::TIGHT_PNG] {
                assert!(decode_rect_body(&mut f, rect, encoding, &[0; 16], None).is_err());
                assert_eq!(f.pixels, original);
            }
        }
        let mut empty = fb(0, 0);
        assert!(decode_rect_body(
            &mut empty,
            Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1
            },
            enc::COPY_RECT,
            &[0; 4],
            None
        )
        .is_err());
        assert!(f.resize(u16::MAX, u16::MAX).is_err());
    }

    #[test]
    fn copy_rect_preserves_overlapping_rows_in_both_directions() {
        for (src, dest) in [(0, 1), (1, 0)] {
            let mut f = fb(2, 3);
            f.pixels = (0..24).collect();
            let original = f.pixels.clone();
            decode_rect_body(
                &mut f,
                Rect {
                    x: 0,
                    y: dest,
                    w: 2,
                    h: 2,
                },
                enc::COPY_RECT,
                &[0, 0, 0, src],
                None,
            )
            .unwrap();
            assert_eq!(
                &f.pixels[dest as usize * 8..dest as usize * 8 + 16],
                &original[src as usize * 8..src as usize * 8 + 16]
            );
        }
    }

    #[test]
    fn png_rgb_is_normalized_to_rgba_and_dimensions_checked() {
        let image = image::RgbImage::from_raw(1, 1, vec![10, 20, 30]).unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        assert!(png.len() < 128);
        let mut payload = vec![sub_enc::PNG, png.len() as u8];
        payload.extend(png);
        let mut f = fb(2, 1);
        decode_rect_body(
            &mut f,
            Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            },
            enc::TIGHT_PNG,
            &payload,
            None,
        )
        .unwrap();
        assert_eq!(&f.pixels[..4], &[10, 20, 30, 255]);
        assert!(decode_rect_body(
            &mut f,
            Rect {
                x: 0,
                y: 0,
                w: 2,
                h: 1
            },
            enc::TIGHT_PNG,
            &payload,
            None
        )
        .is_err());
    }

    #[test]
    fn truncated_diff_copy_and_literals_fail() {
        assert!(decode_diff_comp(&[1, 2], &[1, 3]).is_err());
        assert!(decode_diff_comp(&[], &[2, 3, 1]).is_err());
        assert_eq!(
            decode_diff_comp(&[1, 2, 3], &[1, 2, 3, 9]).unwrap(),
            vec![1, 2, 9]
        );
    }
}
