//! The row of keys as a picture, drawn with Windows' own fonts.
use super::keys::{Key, Light};
use std::ptr::null_mut;
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi::*};

/// Windows 10 has the same signs under an older name.
const ICONS: [&str; 2] = ["Segoe Fluent Icons", "Segoe MDL2 Assets"];
const KEY: u32 = 0x003a_3636;
const PRESSED: u32 = 0x00a0_a0a0;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    dc: HDC,
    bitmap: HBITMAP,
    /// Owned by `bitmap`.
    points: *mut u32,
    text: HFONT,
    icons: HFONT,
}
impl Canvas {
    pub fn new(width: u32, height: u32) -> Option<Self> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // The first row on top.
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut points = null_mut();
        // SAFETY: one memory bitmap of exactly this size. `this` owns all four from here on.
        let mut this = unsafe {
            let dc = CreateCompatibleDC(null_mut());
            Self {
                width,
                height,
                dc,
                bitmap: CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut points, null_mut(), 0),
                points: points.cast(),
                text: null_mut(),
                icons: null_mut(),
            }
        };
        if this.dc.is_null() || this.bitmap.is_null() || this.points.is_null() {
            return None;
        }
        this.text = font("Segoe UI Semibold", height * 27 / 60);
        // SAFETY: our own memory picture and bitmap.
        unsafe {
            SelectObject(this.dc, this.bitmap);
            SetBkMode(this.dc, TRANSPARENT as i32);
        }
        this.icons = ICONS
            .into_iter()
            .find_map(|name| this.exact(name, height * 28 / 60))?;
        Some(this)
    }
    /// A font of exactly this name. Windows would take another one without a word.
    fn exact(&self, name: &str, size: u32) -> Option<HFONT> {
        let made = font(name, size);
        let mut face = [0u16; 64];
        // SAFETY: the font is selected only to ask for its name, and then no longer in use.
        unsafe {
            let before = SelectObject(self.dc, made);
            let n = GetTextFaceW(self.dc, face.len() as i32, face.as_mut_ptr());
            SelectObject(self.dc, before);
            let found = &face[..n.clamp(1, 64) as usize - 1];
            if String::from_utf16_lossy(found) == name {
                return Some(made);
            }
            DeleteObject(made);
        }
        None
    }
    /// One value 0x00RRGGBB for each point, row by row.
    pub fn points(&self) -> &[u32] {
        // SAFETY: the bitmap has width x height points and lives as long as self.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts(self.points, (self.width * self.height) as usize)
        }
    }
    pub fn draw(&mut self, keys: &[Key], held: Option<usize>, light: Light) {
        let part = |x: u32, y: u32, w: u32, h: u32| RECT {
            left: x as i32,
            top: y as i32,
            right: (x + w) as i32,
            bottom: (y + h) as i32,
        };
        let all = part(0, 0, self.width, self.height);
        // SAFETY: drawing into our own memory picture with our own fonts.
        unsafe { FillRect(self.dc, &all, GetStockObject(BLACK_BRUSH)) };
        if light == Light::Off {
            return;
        }
        let round = (self.height / 4) as i32;
        for (n, key) in keys.iter().enumerate() {
            let mut place = part(key.area.x, key.area.y, key.area.w, key.area.h);
            let mut text = wide(key.text);
            let count = text.len() as i32 - 1;
            // SAFETY: as above. The brush is deleted once it is no longer selected.
            unsafe {
                let fill = CreateSolidBrush(if held == Some(n) { PRESSED } else { KEY });
                let brush = SelectObject(self.dc, fill);
                let pen = SelectObject(self.dc, GetStockObject(NULL_PEN));
                let (right, bottom) = (place.right + 1, place.bottom + 1);
                RoundRect(self.dc, place.left, place.top, right, bottom, round, round);
                SelectObject(self.dc, pen);
                SelectObject(self.dc, brush);
                DeleteObject(fill);
                let old = SelectObject(self.dc, if key.icon { self.icons } else { self.text });
                SetTextColor(self.dc, 0x00ff_ffff);
                let how = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_NOCLIP;
                DrawTextW(self.dc, text.as_mut_ptr(), count, &mut place, how);
                SelectObject(self.dc, old);
            }
        }
        if light == Light::Dim {
            // SAFETY: as in `points`. Windows is done with the picture after the flush.
            let points = unsafe {
                GdiFlush();
                std::slice::from_raw_parts_mut(self.points, (self.width * self.height) as usize)
            };
            for point in points {
                *point = dimmed(*point);
            }
        }
    }
}
/// A third of the light.
fn dimmed(point: u32) -> u32 {
    let [b, g, r, _] = point.to_le_bytes();
    u32::from_le_bytes([b / 3, g / 3, r / 3, 0])
}
fn font(name: &str, size: u32) -> HFONT {
    // SAFETY: plain numbers and a terminated name.
    unsafe {
        CreateFontW(
            -(size as i32),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            ANTIALIASED_QUALITY as u32,
            0,
            wide(name).as_ptr(),
        )
    }
}
impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: made in `new`, or null, which Windows ignores. Not used afterwards.
        unsafe {
            DeleteDC(self.dc);
            DeleteObject(self.bitmap);
            DeleteObject(self.text);
            DeleteObject(self.icons);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bar::keys::Brain;
    use std::time::Instant;
    #[test]
    fn every_key_can_be_seen_and_a_dark_bar_is_black() {
        let keys = Brain::new(Instant::now()).keys();
        // Windows without its icon font cannot run this program anyway.
        let mut canvas = Canvas::new(2170, 60).unwrap();
        let bright = |canvas: &Canvas, key: &Key| {
            let a = key.area;
            let points = canvas.points();
            let rows = a.y..a.y + a.h;
            rows.flat_map(|y| (a.x..a.x + a.w).map(move |x| (y * 2170 + x) as usize))
                .filter(|at| points[*at] & 0xff > 0xb0)
                .count()
        };
        canvas.draw(&keys, None, Light::Full);
        let full = canvas.points().to_vec();
        for key in &keys {
            let n = bright(&canvas, key);
            assert!((40..3000).contains(&n), "{:x?}: {n}", key.act);
        }
        // The gap after esc.
        assert_eq!(full[30 * 2170 + 155], 0);
        canvas.draw(&keys, Some(2), Light::Full);
        assert_ne!(canvas.points(), full);
        canvas.draw(&keys, None, Light::Dim);
        let dim = canvas.points();
        assert!(dim.iter().zip(&full).all(|(d, f)| *d == dimmed(*f)));
        canvas.draw(&keys, Some(2), Light::Off);
        assert!(canvas.points().iter().all(|p| *p == 0));
    }
}
