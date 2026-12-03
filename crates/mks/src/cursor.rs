//! VMware cursor metadata is separate from framebuffer pixels.
use crate::decode::Rect;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorShape {
    pub size: [usize; 2],
    pub hotspot: [usize; 2],
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct CursorState {
    pub shape: Option<Arc<CursorShape>>,
    pub shape_revision: u64,
    pub visible: bool,
    pub position: Option<(i16, i16)>,
}

impl Default for CursorState {
    fn default() -> Self {
        Self {
            shape: None,
            shape_revision: 0,
            visible: true,
            position: None,
        }
    }
}

impl CursorShape {
    pub fn payload_len(rect: Rect, kind: u8) -> Result<usize, &'static str> {
        if !(0..=512).contains(&rect.w)
            || !(0..=512).contains(&rect.h)
            || rect.x < 0
            || rect.y < 0
            || (rect.w > 0 && rect.x >= rect.w)
            || (rect.h > 0 && rect.y >= rect.h)
            || (rect.w == 0 && rect.x != 0)
            || (rect.h == 0 && rect.y != 0)
        {
            return Err("invalid cursor dimensions or hotspot");
        }
        let bytes = rect.w as usize * rect.h as usize * 4;
        match kind {
            0 => Ok(bytes * 2),
            1 => Ok(bytes),
            _ => Err("unsupported cursor format"),
        }
    }

    pub fn decode(rect: Rect, data: &[u8]) -> Result<Self, &'static str> {
        let kind = *data.first().ok_or("missing cursor header")?;
        let length = Self::payload_len(rect, kind)?;
        if data.len() != length + 2 {
            return Err("invalid cursor payload length");
        }
        let count = rect.w as usize * rect.h as usize;
        let body = &data[2..];
        let (mask, pixels) = if kind == 0 {
            body.split_at(count * 4)
        } else {
            (&[][..], body)
        };
        let mut rgba = Vec::with_capacity(count * 4);
        for (index, bgra) in pixels.as_chunks::<4>().0.iter().enumerate() {
            let pixel = if kind == 1 {
                [bgra[2], bgra[1], bgra[0], bgra[3]]
            } else if mask[index * 4..index * 4 + 4] == [255; 4] {
                // Match WMKS's monochrome XOR representation with black ink.
                [
                    0,
                    0,
                    0,
                    if bgra.iter().any(|value| *value != 0) {
                        255
                    } else {
                        0
                    },
                ]
            } else {
                [bgra[2], bgra[1], bgra[0], 255]
            };
            rgba.extend_from_slice(&pixel);
        }
        Ok(Self {
            size: [rect.w as usize, rect.h as usize],
            hotspot: [rect.x as usize, rect.y as usize],
            rgba,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_metadata_never_changes_desktop_pixels_or_revision() {
        use crate::consts::enc;
        use crate::decode::{decode_rect_body, Framebuffer, RectKind};
        let mut fb = Framebuffer::new(100, 100, String::new());
        let pixels = fb.pixels.clone();
        let rect = Rect {
            x: 1,
            y: 0,
            w: 2,
            h: 1,
        };
        assert_eq!(
            decode_rect_body(
                &mut fb,
                rect,
                enc::VMW_DEFINE_CURSOR,
                &[1, 0, 10, 20, 30, 255, 1, 2, 3, 0],
                None
            )
            .unwrap(),
            RectKind::Cursor
        );
        assert!(fb.cursor.shape.is_some());
        let shape_revision = fb.cursor.shape_revision;
        decode_rect_body(&mut fb, rect, enc::VMW_CURSOR_STATE, &[0, 0], None).unwrap();
        decode_rect_body(
            &mut fb,
            Rect {
                x: 30,
                y: 20,
                w: 0,
                h: 0,
            },
            enc::VMW_CURSOR_POSITION,
            &[],
            None,
        )
        .unwrap();
        assert!(!fb.cursor.visible);
        assert_eq!(fb.cursor.position, Some((30, 20)));
        assert_eq!(fb.cursor.shape_revision, shape_revision);
        assert_eq!(fb.revision, 0);
        assert_eq!(fb.pixels, pixels);
    }
    #[test]
    fn alpha_and_masked_cursors_preserve_color_transparency_and_hotspot() {
        let rect = Rect {
            x: 1,
            y: 0,
            w: 2,
            h: 1,
        };
        let alpha = CursorShape::decode(rect, &[1, 0, 10, 20, 30, 40, 1, 2, 3, 0]).unwrap();
        assert_eq!(alpha.hotspot, [1, 0]);
        assert_eq!(alpha.rgba, [30, 20, 10, 40, 3, 2, 1, 0]);
        let masked = CursorShape::decode(
            rect,
            &[
                0, 0, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 0, 10, 20, 30, 0,
            ],
        )
        .unwrap();
        assert_eq!(masked.rgba, [0, 0, 0, 0, 30, 20, 10, 255]);
        assert!(CursorShape::decode(rect, &[1, 0]).is_err());
        assert!(CursorShape::payload_len(Rect { w: 513, ..rect }, 1).is_err());
        assert!(CursorShape::payload_len(Rect { x: -1, ..rect }, 1).is_err());
        assert!(CursorShape::payload_len(rect, 2).is_err());
        for invalid in [
            Rect { x: -1, ..rect },
            Rect { y: -1, ..rect },
            Rect { w: -1, ..rect },
            Rect { h: -1, ..rect },
            Rect { w: 513, ..rect },
            Rect { h: 513, ..rect },
            Rect { x: 2, ..rect },
            Rect { y: 1, ..rect },
            Rect { w: 0, ..rect },
            Rect {
                x: 0,
                y: 1,
                w: 0,
                h: 0,
            },
        ] {
            assert!(
                CursorShape::payload_len(invalid, 1).is_err(),
                "invalid cursor accepted: {invalid:?}"
            );
        }
        assert_eq!(
            CursorShape::payload_len(
                Rect {
                    x: 0,
                    y: 0,
                    w: 512,
                    h: 512
                },
                0
            )
            .unwrap(),
            512 * 512 * 8
        );
        assert_eq!(
            CursorShape::decode(
                Rect {
                    x: 0,
                    y: 0,
                    w: 0,
                    h: 0
                },
                &[1, 0]
            )
            .unwrap()
            .rgba,
            []
        );
        let ink = CursorShape::decode(
            Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            },
            &[0, 0, 255, 255, 255, 255, 0, 0, 1, 0],
        )
        .unwrap();
        assert_eq!(ink.rgba, [0, 0, 0, 255]);
    }
}
