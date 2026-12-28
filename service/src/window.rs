//! The app's one window. It shows the page that `app.rs` chose, with Windows' own
//! buttons and text, in the light or dark colors the user picked in Windows.
use crate::{
    account::{MAX_PASSWORD, Wide},
    app::{Action, App, Desk, News, Picture, Post, Row, View},
};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{
            Dwm::DwmSetWindowAttribute,
            Gdi::*,
            // Not all of it, because it has an `Ok` of its own.
            GdiPlus::{
                CombineModeReplace, DashCapRound, FillModeAlternate, GdipAddPathArc,
                GdipAddPathBezier, GdipAddPathLine, GdipCreateFromHDC, GdipCreatePath,
                GdipCreatePen1, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen, GdipDrawPath,
                GdipScaleWorldTransform, GdipSetClipRect, GdipSetPenLineCap197819,
                GdipSetPenLineJoin, GdipSetSmoothingMode, GdipStartPathFigure,
                GdipTranslateWorldTransform, GdiplusShutdown, GdiplusStartup, GdiplusStartupInput,
                LineCapRound, LineJoinRound, MatrixOrderPrepend, SmoothingModeAntiAlias, UnitWorld,
            },
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
        },
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            Controls::{
                DRAWITEMSTRUCT, EM_SETCUEBANNER, EM_SETLIMITTEXT, ODS_FOCUS, ODS_SELECTED,
                SetWindowTheme,
            },
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem, GetDpiForWindow},
            Input::KeyboardAndMouse::SetFocus,
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

pub const NAME: PCWSTR = w!("Fingerprint Sign-in for Boot Camp");
/// Setup and Uninstall look for this name, and ask to close the app first. It counts for
/// everyone who is signed in.
pub const MUTEX: PCWSTR = w!("Global\\T1Login.App");
pub const CLASS: PCWSTR = w!("T1LoginApp");
const NEWS: u32 = WM_APP + 1;
const TIMER: usize = 1;

// Sizes for a screen at 100%.
const WIDTH: i32 = 440;
const HEIGHT: i32 = 490;
const MARGIN: i32 = 32;
const PICTURE: i32 = 112;
const PICTURE_TOP: i32 = 32;
const HEADING_TOP: i32 = 164;
const TEXT_TOP: i32 = 206;
/// Without the picture, all else begins this much higher.
const UP: i32 = HEADING_TOP - PICTURE_TOP;
const BUTTON: i32 = 34;
/// Two lines of text.
const ROW: i32 = 48;
/// The list has room for this many without scrolling.
const ROWS: i32 = 5;

// The numbers of the controls. The default button is IDOK, so Enter presses it.
const HEADING: i32 = 10;
const TEXT: i32 = 11;
const INPUT: i32 = 12;
const LIST: i32 = 13;
const BUTTONS: [i32; 4] = [IDOK, 21, 22, 23];

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

struct Colors {
    back: COLORREF,
    text: COLORREF,
    soft: COLORREF,
    /// The part of the mark that is not filled yet.
    empty: u32,
    full: u32,
    dark: bool,
}
impl Colors {
    fn now() -> Self {
        let mut contrast = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        let (mut light, mut size) = (1u32, 4u32);
        // SAFETY: a structure with its size, and a four-byte output for a DWORD.
        let (high, text, back) = unsafe {
            SystemParametersInfoW(
                SPI_GETHIGHCONTRAST,
                contrast.cbSize,
                (&raw mut contrast).cast(),
                0,
            );
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                null_mut(),
                (&raw mut light).cast(),
                &mut size,
            );
            (
                contrast.dwFlags & HCF_HIGHCONTRASTON != 0,
                GetSysColor(COLOR_WINDOWTEXT),
                GetSysColor(COLOR_WINDOW),
            )
        };
        if high {
            // The same color for a drawing, which wants red first.
            let drawn = 0xff00_0000 | text.swap_bytes() >> 8;
            return Self {
                back,
                text,
                soft: text,
                empty: drawn & 0x40ff_ffff,
                full: drawn,
                dark: false,
            };
        }
        if light == 0 {
            Self {
                back: 0x0020_2020,
                text: 0x00ff_ffff,
                soft: 0x00cf_cfcf,
                empty: 0xff48_4848,
                full: 0xff4c_a6ff,
                dark: true,
            }
        } else {
            Self {
                back: 0x00fb_fbfb,
                text: 0x001b_1b1b,
                soft: 0x0050_5050,
                empty: 0xffd8_dce2,
                full: 0xff1a_6fe0,
                dark: false,
            }
        }
    }
}

type Point = [f32; 2];
/// One line of the mark: start, first curve, the radius of the half circle around the
/// middle, second curve, end.
struct Ridge(Point, Point, f32, Point, Point);
/// The fingerprint mark of `assets\icon.svg`, on a square of 256 by 256.
#[rustfmt::skip]
const RIDGES: [Ridge; 4] = [
    Ridge([60.1, 151.8], [55.8, 136.7], 72.24, [200.2, 126.4], [197.9, 134.6]),
    Ridge([79.9, 184.5], [73.8, 156.3], 54.18, [182.2, 153.2], [176.5, 179.4]),
    Ridge([97.0, 203.4], [91.9, 167.7], 36.12, [164.1, 164.6], [159.2, 198.3]),
    Ridge([111.4, 163.9], [109.9, 143.9], 18.06, [146.1, 171.8], [143.3, 210.3]),
];
const MIDDLE: f32 = 128.0;
const CENTER: f32 = 114.0;
/// Top and bottom of the mark, lines included.
const TOP: f32 = 36.0;
const BOTTOM: f32 = 217.0;

/// GDI+ draws smooth lines. Every call takes only handles made here.
struct Drawing(usize);
impl Drawing {
    fn start() -> Self {
        let mut token = 0;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        // SAFETY: documented start of the library, ended once in `drop`.
        unsafe { GdiplusStartup(&mut token, &input, null_mut()) };
        Self(token)
    }
    fn mark(&self, dc: HDC, x: i32, y: i32, size: i32, colors: &Colors, percent: u8) {
        // SAFETY: handles made and deleted here. A failed call returns an error and
        // draws nothing.
        unsafe {
            let (mut to, mut path) = (null_mut(), null_mut());
            GdipCreateFromHDC(dc, &mut to);
            GdipSetSmoothingMode(to, SmoothingModeAntiAlias);
            GdipTranslateWorldTransform(to, x as f32, y as f32, MatrixOrderPrepend);
            // The mark alone is smaller than the icon around it.
            let zoom = size as f32 / (BOTTOM - TOP);
            GdipScaleWorldTransform(to, zoom, zoom, MatrixOrderPrepend);
            GdipTranslateWorldTransform(
                to,
                (BOTTOM - TOP) / 2.0 - MIDDLE,
                -TOP,
                MatrixOrderPrepend,
            );
            GdipCreatePath(FillModeAlternate, &mut path);
            // A curve with one control point, as in the picture's source.
            let curve = |a: Point, c: Point, b: Point| {
                let near = |p: Point, i: usize| p[i] + (c[i] - p[i]) * 2.0 / 3.0;
                GdipAddPathBezier(
                    path,
                    a[0],
                    a[1],
                    near(a, 0),
                    near(a, 1),
                    near(b, 0),
                    near(b, 1),
                    b[0],
                    b[1],
                );
            };
            for Ridge(start, first, r, second, end) in RIDGES {
                GdipStartPathFigure(path);
                curve(start, first, [MIDDLE - r, CENTER]);
                GdipAddPathArc(path, MIDDLE - r, CENTER - r, r * 2.0, r * 2.0, 180.0, 180.0);
                curve([MIDDLE + r, CENTER], second, end);
            }
            GdipStartPathFigure(path);
            GdipAddPathLine(path, MIDDLE, CENTER, MIDDLE, 157.0);
            curve([MIDDLE, 157.0], [MIDDLE, 189.7], [116.8, 210.3]);
            let edge = BOTTOM - (BOTTOM - TOP) * f32::from(percent) / 100.0;
            for (color, top) in [(colors.empty, TOP), (colors.full, edge)] {
                let mut pen = null_mut();
                GdipCreatePen1(color, 11.0, UnitWorld, &mut pen);
                GdipSetPenLineCap197819(pen, LineCapRound, LineCapRound, DashCapRound);
                GdipSetPenLineJoin(pen, LineJoinRound);
                GdipSetClipRect(to, 0.0, top, 256.0, BOTTOM - top, CombineModeReplace);
                if top < BOTTOM {
                    GdipDrawPath(to, pen, path);
                }
                GdipDeletePen(pen);
            }
            GdipDeletePath(path);
            GdipDeleteGraphics(to);
        }
    }
}
impl Drop for Drawing {
    fn drop(&mut self) {
        // SAFETY: started once by this value.
        unsafe { GdiplusShutdown(self.0) };
    }
}

struct Look {
    colors: Colors,
    brush: HBRUSH,
    heading: HFONT,
    body: HFONT,
    icon: HICON,
}
impl Look {
    fn new(dpi: i32) -> Self {
        let colors = Colors::now();
        let font = |points: i32, weight: u32, name: PCWSTR| {
            // SAFETY: a terminated font name. Windows picks another font if needed.
            unsafe {
                CreateFontW(
                    -points * dpi / 72,
                    0,
                    0,
                    0,
                    weight as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET.into(),
                    OUT_DEFAULT_PRECIS.into(),
                    CLIP_DEFAULT_PRECIS.into(),
                    CLEARTYPE_QUALITY.into(),
                    u32::from(DEFAULT_PITCH),
                    name,
                )
            }
        };
        Self {
            // SAFETY: one brush, deleted in `drop`.
            brush: unsafe { CreateSolidBrush(colors.back) },
            heading: font(16, FW_SEMIBOLD, w!("Segoe UI Semibold")),
            body: font(10, FW_NORMAL, w!("Segoe UI")),
            icon: icon(PICTURE * dpi / 96),
            colors,
        }
    }
    /// The size of a text that wraps at this width.
    fn size(&self, font: HFONT, text: &str, width: i32) -> (i32, i32) {
        let mut area = RECT {
            right: width,
            ..Default::default()
        };
        // SAFETY: only measures, with the font put back before the context is released.
        unsafe {
            let dc = GetDC(null_mut());
            let before = SelectObject(dc, font);
            let how = DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX;
            DrawTextW(dc, wide(text).as_ptr(), -1, &mut area, how);
            SelectObject(dc, before);
            ReleaseDC(null_mut(), dc);
        }
        (area.right, area.bottom)
    }
}
impl Drop for Look {
    fn drop(&mut self) {
        // SAFETY: made by `new`, no longer in use by a control.
        unsafe {
            DeleteObject(self.brush);
            DeleteObject(self.heading);
            DeleteObject(self.body);
            DestroyIcon(self.icon);
        }
    }
}
fn module() -> *mut core::ffi::c_void {
    // SAFETY: this program's own module.
    unsafe { GetModuleHandleW(null()) }
}
/// The program's icon, number 1 in its resources.
fn icon(size: i32) -> HICON {
    // SAFETY: a numbered resource of this program.
    unsafe {
        LoadImageW(
            module(),
            std::ptr::without_provenance(1),
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        )
    }
}

/// Where the buttons are: left, top and width.
fn places(count: usize) -> Vec<(i32, i32, i32)> {
    let left = MARGIN + 38;
    let last = HEIGHT - 28 - BUTTON;
    let first = last - BUTTON - 10;
    let one = |top| vec![(left, top, 300)];
    let two = |top| vec![(left, top, 145), (left + 155, top, 145)];
    match count {
        0 => Vec::new(),
        1 => one(last),
        2 => [one(first), one(last)].concat(),
        3 => [one(first), two(last)].concat(),
        _ => [two(first), two(last)].concat(),
    }
}
/// What is above the buttons ends here. The second value is where the text ends.
fn ends(view: &View) -> (i32, i32) {
    let end = places(view.buttons.len().max(1))[0].1 - 12;
    let text = if view.input {
        end - 44
    } else if view.list.is_empty() {
        end
    } else {
        end - ROWS * ROW - 14
    };
    (end, text)
}

struct Window {
    hwnd: HWND,
    app: RefCell<App>,
    inbox: mpsc::Receiver<News>,
    shown: RefCell<Option<View>>,
    /// Is the picture there? A list or a long text needs its place.
    pictured: Cell<bool>,
    look: RefCell<Look>,
    dpi: Cell<i32>,
    drawing: Drawing,
}
impl Window {
    fn part(&self, id: i32) -> HWND {
        // SAFETY: a child of this window.
        unsafe { GetDlgItem(self.hwnd, id) }
    }
    fn scaled(&self, size: i32) -> i32 {
        size * self.dpi.get() / 96
    }
    /// The controls exist once, and change with each page.
    fn create(&self) {
        let make = |class: PCWSTR, id: i32, style: u32| {
            // Windows draws this edge of a list in the colors of the others.
            let edge = if id == LIST { WS_EX_CLIENTEDGE } else { 0 };
            // SAFETY: a child of this window, with a class that Windows provides.
            unsafe {
                CreateWindowExW(
                    edge,
                    class,
                    w!(""),
                    WS_CHILD | style,
                    0,
                    0,
                    0,
                    0,
                    self.hwnd,
                    std::ptr::without_provenance_mut(id as usize),
                    module(),
                    null(),
                )
            }
        };
        const CENTERED: u32 = 1; // SS_CENTER
        const PLAIN: u32 = 0x80; // SS_NOPREFIX
        make(w!("STATIC"), HEADING, WS_VISIBLE | CENTERED | PLAIN);
        make(w!("STATIC"), TEXT, WS_VISIBLE | CENTERED | PLAIN);
        let field = (ES_PASSWORD | ES_AUTOHSCROLL) as u32;
        let input = make(w!("EDIT"), INPUT, WS_TABSTOP | WS_BORDER | field);
        // SAFETY: a new edit field and terminated text.
        unsafe {
            SendMessageW(input, EM_SETLIMITTEXT, MAX_PASSWORD, 0);
            let hint = w!("Windows password");
            SendMessageW(input, EM_SETCUEBANNER, 1, hint as isize);
        }
        let list = (LBS_OWNERDRAWFIXED | LBS_HASSTRINGS | LBS_NOINTEGRALHEIGHT) as u32;
        make(w!("LISTBOX"), LIST, WS_TABSTOP | WS_VSCROLL | list);
        for id in BUTTONS {
            // The arrow keys go from one button to the next, and to nothing else.
            let group = if id == IDOK { WS_GROUP } else { 0 };
            make(w!("BUTTON"), id, WS_TABSTOP | group);
        }
    }
    /// Fonts and colors, at the start and when the user changes them.
    fn dress(&self) {
        let old = self.look.replace(Look::new(self.dpi.get()));
        let look = self.look.borrow();
        let theme = if look.colors.dark {
            w!("DarkMode_Explorer")
        } else {
            null()
        };
        let dark = i32::from(look.colors.dark);
        const TITLE_BAR: u32 = 20; // DWMWA_USE_IMMERSIVE_DARK_MODE
        // SAFETY: this window and its own children.
        unsafe {
            DwmSetWindowAttribute(self.hwnd, TITLE_BAR, (&raw const dark).cast(), 4);
            for id in [HEADING, TEXT, INPUT, LIST].into_iter().chain(BUTTONS) {
                let font = if id == HEADING {
                    look.heading
                } else {
                    look.body
                };
                SendMessageW(self.part(id), WM_SETFONT, font as usize, 1);
                SetWindowTheme(self.part(id), theme, null());
            }
            let row = self.scaled(ROW) as isize;
            SendMessageW(self.part(LIST), LB_SETITEMHEIGHT, 0, row);
            InvalidateRect(self.hwnd, null(), 1);
        }
        drop(old);
    }
    fn place(&self, id: i32, x: i32, y: i32, width: i32, height: i32, visible: bool) {
        let show = if visible {
            SWP_SHOWWINDOW
        } else {
            SWP_HIDEWINDOW
        };
        // SAFETY: moves a child of this window.
        unsafe {
            SetWindowPos(
                self.part(id),
                null_mut(),
                self.scaled(x),
                self.scaled(y),
                self.scaled(width),
                self.scaled(height),
                SWP_NOZORDER | SWP_NOACTIVATE | show,
            );
        }
    }
    fn arrange(&self, view: &View) {
        let wide = WIDTH - 2 * MARGIN;
        let (end, text) = ends(view);
        let look = self.look.borrow();
        let (_, needed) = look.size(look.body, &view.text, self.scaled(wide));
        let pictured = view.list.is_empty() && needed <= self.scaled(text - TEXT_TOP);
        let up = if pictured { 0 } else { UP };
        self.place(HEADING, MARGIN, HEADING_TOP - up, wide, 32, true);
        self.place(
            TEXT,
            MARGIN,
            TEXT_TOP - up,
            wide,
            text - TEXT_TOP + up,
            true,
        );
        self.place(INPUT, MARGIN + 38, end - 34, 300, 28, view.input);
        let rows = ROWS * ROW + 4;
        self.place(LIST, MARGIN, end - rows, wide, rows, !view.list.is_empty());
        let places = places(view.buttons.len());
        for (i, id) in BUTTONS.into_iter().enumerate() {
            let (x, y, width) = places.get(i).copied().unwrap_or_default();
            self.place(id, x, y, width, BUTTON, i < places.len());
        }
        if self.pictured.replace(pictured) != pictured {
            // SAFETY: draws this window again.
            unsafe { InvalidateRect(self.hwnd, null(), 1) };
        }
    }
    fn fill(&self, rows: &[Row]) {
        let list = self.part(LIST);
        // SAFETY: a list box, and terminated texts that it copies.
        unsafe {
            SendMessageW(list, LB_RESETCONTENT, 0, 0);
            for row in rows {
                // A screen reader reads this. What is on the screen comes from `draw`.
                let words = wide(&format!("{} {}", row.name, row.about));
                SendMessageW(list, LB_ADDSTRING, 0, words.as_ptr() as isize);
            }
            SendMessageW(list, LB_SETCURSEL, 0, 0);
        }
    }
    /// Show what the app wants to show, if it changed.
    fn refresh(&self) {
        let view = self.app.borrow().view();
        let old = self.shown.replace(Some(view.clone()));
        if old.as_ref() == Some(&view) {
            return;
        }
        let set = |id: i32, text: &str| {
            // SAFETY: a child of this window and terminated text.
            unsafe { SetWindowTextW(self.part(id), wide(text).as_ptr()) };
        };
        let same = |part: fn(&View) -> &String| old.as_ref().map(part) == Some(part(&view));
        if !same(|v| &v.heading) {
            set(HEADING, &view.heading);
        }
        if !same(|v| &v.text) {
            set(TEXT, &view.text);
        }
        let parts = |v: &View| (v.input, v.list.clone(), v.buttons.clone());
        let changed = old.as_ref().map(parts) != Some(parts(&view));
        if changed {
            self.fill(&view.list);
            for (id, (label, _)) in BUTTONS.into_iter().zip(&view.buttons) {
                set(id, label);
            }
        }
        if changed || !same(|v| &v.text) {
            self.arrange(&view);
        }
        if changed {
            let focus = if view.input {
                INPUT
            } else if view.list.is_empty() {
                BUTTONS[0]
            } else {
                LIST
            };
            // SAFETY: children of this window. Windows moved the mark of the default button
            // along with the Tab key.
            unsafe {
                for id in BUTTONS {
                    let kind = if id == IDOK {
                        BS_DEFPUSHBUTTON
                    } else {
                        BS_PUSHBUTTON
                    };
                    SendMessageW(self.part(id), BM_SETSTYLE, kind as usize, 1);
                }
                SetFocus(self.part(focus));
            }
        }
        // SAFETY: only the picture is drawn again.
        unsafe { InvalidateRect(self.hwnd, &self.picture(), 0) };
    }
    fn picture(&self) -> RECT {
        let left = (WIDTH - PICTURE) / 2;
        RECT {
            left: self.scaled(left),
            top: self.scaled(PICTURE_TOP),
            right: self.scaled(left + PICTURE),
            bottom: self.scaled(PICTURE_TOP + PICTURE),
        }
    }
    /// One line of the list: the name, and softer below it what to know about it.
    fn draw(&self, item: &DRAWITEMSTRUCT) {
        let look = self.look.borrow();
        let shown = self.shown.borrow();
        let row = shown
            .as_ref()
            .and_then(|v| v.list.get(item.itemID as usize));
        let (dc, all) = (item.hDC, item.rcItem);
        let line = |text: &str, color: COLORREF, top: i32, bottom: i32| {
            let mut area = RECT {
                left: all.left + self.scaled(12),
                top,
                right: all.right - self.scaled(12),
                bottom,
            };
            let how = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX;
            // SAFETY: the drawing context of this message, and terminated text.
            unsafe {
                SetTextColor(dc, color);
                DrawTextW(dc, wide(text).as_ptr(), -1, &mut area, how);
            }
        };
        // SAFETY: see above. The brush is one of this window, or belongs to Windows.
        unsafe {
            let (text, soft) = if item.itemState & ODS_SELECTED != 0 {
                FillRect(dc, &all, GetSysColorBrush(COLOR_HIGHLIGHT));
                let text = GetSysColor(COLOR_HIGHLIGHTTEXT);
                (text, text)
            } else {
                FillRect(dc, &all, look.brush);
                (look.colors.text, look.colors.soft)
            };
            SetBkMode(dc, TRANSPARENT as i32);
            if let Some(row) = row {
                let edge = self.scaled(4);
                let middle = i32::midpoint(all.top, all.bottom);
                if row.about.is_empty() {
                    line(&row.name, text, all.top, all.bottom);
                } else {
                    line(&row.name, text, all.top + edge, middle);
                    line(&row.about, soft, middle, all.bottom - edge);
                }
            }
            if item.itemState & ODS_FOCUS != 0 {
                DrawFocusRect(dc, &all);
            }
        }
    }
    fn paint(&self) {
        let look = self.look.borrow();
        let area = self.picture();
        let size = area.right - area.left;
        let mut paint = PAINTSTRUCT::default();
        // SAFETY: a paint cycle for this window. The picture is drawn in memory
        // first, so it does not flicker while it fills up.
        unsafe {
            let dc = BeginPaint(self.hwnd, &mut paint);
            FillRect(dc, &paint.rcPaint, look.brush);
            if !self.pictured.get() {
                EndPaint(self.hwnd, &paint);
                return;
            }
            let memory = CreateCompatibleDC(dc);
            let sheet = CreateCompatibleBitmap(dc, size, size);
            let before = SelectObject(memory, sheet);
            let whole = RECT {
                left: 0,
                top: 0,
                right: size,
                bottom: size,
            };
            FillRect(memory, &whole, look.brush);
            match self.shown.borrow().as_ref().map(|v| v.picture) {
                Some(Picture::Level(percent)) => {
                    self.drawing.mark(memory, 0, 0, size, &look.colors, percent);
                }
                _ => {
                    DrawIconEx(
                        memory,
                        0,
                        0,
                        look.icon,
                        size,
                        size,
                        0,
                        null_mut(),
                        DI_NORMAL,
                    );
                }
            }
            BitBlt(dc, area.left, area.top, size, size, memory, 0, 0, SRCCOPY);
            SelectObject(memory, before);
            DeleteObject(sheet);
            DeleteDC(memory);
            EndPaint(self.hwnd, &paint);
        }
    }
    /// Take the password out of its field, and leave nothing there.
    fn typed(&self) -> Wide {
        let mut text = Wide::new(vec![0u16; MAX_PASSWORD + 1].into_iter());
        let field = self.part(INPUT);
        // SAFETY: a buffer with its size. The second text overwrites the field's own
        // memory with something of the same length.
        let size = unsafe {
            let size = GetWindowTextW(
                field,
                text.units_mut().as_mut_ptr(),
                text.units().len() as i32,
            ) as usize;
            let blank: Vec<u16> = [32].repeat(size).into_iter().chain([0]).collect();
            SetWindowTextW(field, blank.as_ptr());
            SetWindowTextW(field, w!(""));
            size
        };
        Wide::new(text.units()[..size].iter().copied())
    }
    fn press(&self, action: Action) {
        // Always, or the next page for a password would still hold this one.
        let typed = self.typed();
        // SAFETY: a list box. If nothing is chosen, the answer is a line that does not exist.
        let row = unsafe { SendMessageW(self.part(LIST), LB_GETCURSEL, 0, 0) } as usize;
        let stays = self.app.borrow_mut().press(action, Some(typed), row);
        self.settle(stays);
    }
    fn settle(&self, stays: bool) {
        if stays {
            self.refresh();
        } else {
            // SAFETY: this window, from its own thread.
            unsafe { DestroyWindow(self.hwnd) };
        }
    }
    /// False: Windows does what it always does.
    fn message(&self, message: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match message {
            WM_COMMAND => {
                let id = (wp & 0xffff) as i32;
                // From a button, or a key.
                let pressed = (wp >> 16) as u32 == BN_CLICKED;
                let action = {
                    let shown = self.shown.borrow();
                    let view = shown.as_ref()?;
                    if id == IDCANCEL {
                        view.escape()
                    } else {
                        let at = BUTTONS.into_iter().position(|b| b == id)?;
                        view.buttons.get(at).map(|(_, action)| *action)
                    }
                };
                if pressed && let Some(action) = action {
                    self.press(action);
                }
                Some(0)
            }
            WM_DRAWITEM => {
                // SAFETY: Windows passes this for the only list there is.
                self.draw(unsafe { &*(lp as *const DRAWITEMSTRUCT) });
                Some(1)
            }
            DM_GETDEFID => Some(IDOK as isize | (DC_HASDEFID as isize) << 16),
            NEWS => {
                let mut stays = true;
                while stays && let Ok(news) = self.inbox.try_recv() {
                    stays = self.app.borrow_mut().hear(news);
                }
                self.settle(stays);
                Some(0)
            }
            WM_TIMER => {
                self.app.borrow_mut().tick();
                Some(0)
            }
            WM_PAINT => {
                self.paint();
                Some(0)
            }
            WM_ERASEBKGND => Some(1),
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORBTN | WM_CTLCOLORLISTBOX => {
                let look = self.look.borrow();
                let heading = self.part(HEADING) as isize;
                // SAFETY: the drawing context Windows passes with this message.
                unsafe {
                    let dc = wp as HDC;
                    let soft = message == WM_CTLCOLORSTATIC && lp != heading;
                    SetTextColor(
                        dc,
                        if soft {
                            look.colors.soft
                        } else {
                            look.colors.text
                        },
                    );
                    SetBkColor(dc, look.colors.back);
                }
                Some(look.brush as isize)
            }
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                self.dress();
                Some(0)
            }
            WM_DPICHANGED => {
                self.dpi.set((wp & 0xffff) as i32);
                self.dress();
                // SAFETY: Windows passes the new place of the window.
                unsafe {
                    let to = &*(lp as *const RECT);
                    SetWindowPos(
                        self.hwnd,
                        null_mut(),
                        to.left,
                        to.top,
                        to.right - to.left,
                        to.bottom - to.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                if let Some(view) = self.shown.borrow().as_ref() {
                    self.arrange(view);
                }
                Some(0)
            }
            WM_CLOSE => {
                self.press(Action::Close);
                Some(0)
            }
            WM_ENDSESSION if wp != 0 => {
                // Windows ends the program right after this, or after five seconds.
                let end = Instant::now() + Duration::from_millis(4500);
                while self.app.borrow().hurry() && Instant::now() < end {
                    if let Ok(news) = self.inbox.recv_timeout(Duration::from_millis(50)) {
                        let _ = self.app.borrow_mut().hear(news);
                    }
                }
                Some(0)
            }
            _ => None,
        }
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: the pointer was set by `run`, whose window outlives all messages but the
    // first few, for which it is still null.
    unsafe {
        let window = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Window;
        if message == WM_DESTROY {
            PostQuitMessage(0);
        } else if !window.is_null()
            && let Some(result) = (*window).message(message, wp, lp)
        {
            return result;
        }
        DefWindowProcW(hwnd, message, wp, lp)
    }
}

/// Show the window until the user closes it.
pub fn run(desk: Arc<dyn Desk>) -> Result<(), &'static str> {
    const STYLE: u32 = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
    const FAILED: &str = "The window could not be opened.";
    let (tx, inbox) = mpsc::channel();
    // SAFETY: a window class and a window of this thread. All pointers outlive the
    // calls, and `window` outlives the message loop.
    unsafe {
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: module(),
            hIcon: icon(GetSystemMetrics(SM_CXICON)),
            hIconSm: icon(GetSystemMetrics(SM_CXSMICON)),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            return Err(FAILED);
        }
        let hwnd = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            CLASS,
            NAME,
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            WIDTH,
            HEIGHT,
            null_mut(),
            null_mut(),
            module(),
            null(),
        );
        if hwnd.is_null() {
            return Err(FAILED);
        }
        let dpi = match GetDpiForWindow(hwnd) {
            0 => GetDpiForSystem(),
            dpi => dpi,
        } as i32;
        let to = hwnd as usize;
        let post: Post = Arc::new(move |news| {
            if tx.send(news).is_ok() {
                PostMessageW(to as HWND, NEWS, 0, 0);
            }
        });
        let window = Box::new(Window {
            hwnd,
            app: RefCell::new(App::new(desk, post)),
            inbox,
            shown: RefCell::new(None),
            pictured: Cell::new(true),
            look: RefCell::new(Look::new(dpi)),
            dpi: Cell::new(dpi),
            drawing: Drawing::start(),
        });
        window.create();
        window.dress();
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &raw const *window as isize);

        // In the middle of the screen the window opened on.
        let mut screen = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
            &mut screen,
        );
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: window.scaled(WIDTH),
            bottom: window.scaled(HEIGHT),
        };
        AdjustWindowRectExForDpi(&mut frame, STYLE, 0, WS_EX_CONTROLPARENT, dpi as u32);
        let (width, height) = (frame.right - frame.left, frame.bottom - frame.top);
        let work = screen.rcWork;
        SetWindowPos(
            hwnd,
            null_mut(),
            work.left + (work.right - work.left - width) / 2,
            work.top + (work.bottom - work.top - height) / 2,
            width,
            height,
            SWP_NOZORDER,
        );
        window.refresh();
        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);
        SetTimer(hwnd, TIMER, 1000, None);

        let mut message = MSG::default();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            // Tab, Enter and the arrow keys, as in any Windows dialog.
            if IsDialogMessageW(hwnd, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        // Give a last thread the chance to finish its message.
        thread::sleep(Duration::from_millis(20));
        drop(window);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::tests::views, enroll::outcome};

    #[test]
    fn nothing_is_cut_off_at_any_scale() {
        let mut reasons: Vec<String> = [0x40, 0x42, 0x52]
            .into_iter()
            .flat_map(|kind| (0..=255).map(move |step| kind << 24 | 0xe0_0000 | step << 8))
            .filter_map(|status| outcome(status, false).err())
            .collect();
        reasons.sort_by_key(|why| why.len());
        let longest = reasons.pop().unwrap();
        assert!(longest.len() > 200);
        let refused = crate::account::why_not(1326, true);
        for why in ["simulated reason", &longest, refused] {
            for view in views(why) {
                let (end, text) = ends(&view);
                let heading = &view.heading;
                assert!(
                    places(view.buttons.len())
                        .iter()
                        .all(|(_, top, _)| *top > end)
                );
                for dpi in [96, 120, 144, 168, 192, 288] {
                    let look = Look::new(dpi);
                    let scaled = |size: i32| size * dpi / 96;
                    let wide = scaled(WIDTH - 2 * MARGIN);
                    let one = look.size(look.heading, heading, wide);
                    assert!(one.0 <= wide && one.1 <= scaled(32), "{heading} at {dpi}");
                    let all = look.size(look.body, &view.text, wide);
                    let room = scaled(text - TEXT_TOP + UP);
                    assert!(all.0 <= wide && all.1 <= room, "{} at {dpi}", view.text);
                    for ((label, _), (_, _, width)) in
                        view.buttons.iter().zip(places(view.buttons.len()))
                    {
                        let size = look.size(look.body, label, wide);
                        assert!(size.0 + scaled(20) <= scaled(width), "{label} at {dpi}");
                    }
                    let line = look.size(look.body, "Anna", wide).1;
                    assert!(2 * line <= scaled(ROW) - 2 * scaled(4), "rows at {dpi}");
                }
            }
        }
    }
}
