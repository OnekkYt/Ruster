//! Images of `ui_windows.rs`: GDI+ decodes a file once into a 32-bit bitmap with premultiplied alpha (a DIB section), which
//! AlphaBlend then draws. AlphaBlend scales without smoothing (nearest pixel), so another size than the picture's own is
//! made by GDI+ first and kept: the last COPIES sizes of each picture.
//! Image object (rt_alloc, drop fn `ui_image_drop`): width, height, BITMAP and its pixels BITS, COPIES times (width, height,
//! bitmap or 0), and which of them goes NEXT. It knows no window.
use super::*;
use super::widgets::{clamp, is, ret_when};

const GDIPLUS: &str = "gdiplus.dll";
const IMG_W: i32 = 16;
const IMG_H: i32 = 24;
const BITMAP: i32 = 32;
const BITS: i32 = 40;
const NEXT: i32 = 48;
const SCALED: i32 = 56;
const COPY_SIZE: i32 = 24;
const COPIES: i32 = 4;
const IMG_SIZE: i64 = (SCALED + COPIES * COPY_SIZE) as i64;
/// The largest side of a scaled bitmap that is kept, in pixels (64 MB); GDI+ draws what is larger each time.
const MAX_SCALED: i64 = 4096;
const PIXEL_FORMAT_32BPP_PARGB: i64 = 0xe_200b;
// The buffer of rt_ui_load_image: structs checked against the C declarations in the tests
const INFO: i32 = 0; // BITMAPINFOHEADER: biSize 0, biWidth, biHeight, biPlanes and biBitCount
const INFO_SIZE: i64 = 40;
const INFO_BITS: i32 = 40; // where CreateDIBSection puts the address of the pixels
const LOCK: i32 = 48; // BitmapData: Width, Height, Stride, PixelFormat, Scan0
const LOCK_STRIDE: i32 = LOCK + 8;
const LOCK_FORMAT: i32 = LOCK + 12;
const LOCK_SCAN0: i32 = LOCK + 16;
const AREA: i32 = 80; // GpRect: X, Y, Width, Height
const HANDLE: i32 = 96; // the GDI+ bitmap
const BUF_SIZE: i64 = 104;

/// Calls GDI+ -> 1 when it succeeded.
fn gdip(f: &mut FnBuilder, sym: &'static str, args: Vec<V>) -> V {
    let r = f.vreg();
    f.push(CallImport(Some(r), GDIPLUS, sym, args));
    let r = dword(f, r); // GpStatus, 0 is Ok
    is(f, Cond::E, r, 0)
}

fn plus(f: &mut FnBuilder, base: V, off: i32) -> V {
    let off = k(f, off as i64);
    bin(f, BinOp::Add, base, off)
}

/// ui_dib(w, h, info) -> a new w x h bitmap, top row first, all 0 (transparent); 0 if there is no memory for it. `info` is
/// a buffer of INFO_BITS + 8 zero bytes, which gets the address of the pixels at INFO_BITS.
fn ui_dib() -> Func {
    let mut f = FnBuilder::new("ui_dib", 3);
    let (w, h, info) = (f.param(0), f.param(1), f.param(2));
    let (size, zero, format, dib) = (k(&mut f, INFO_SIZE), k(&mut f, 0), k(&mut f, 1 | 32 << 16), f.vreg()); // 1 plane, 32 bits
    let up = bin(&mut f, BinOp::Sub, zero, h);
    for (off, v) in [(0, size), (4, w), (8, up), (12, format)] { f.push(Store32(info, INFO + off, v)); }
    let bits = plus(&mut f, info, INFO_BITS);
    f.push(CallImport(Some(dib), GDI32, "CreateDIBSection", vec![zero, info, zero, bits, zero, zero])); // DIB_RGB_COLORS
    f.push(Ret(Some(dib)));
    f.finish()
}

/// rt_ui_load_image(path, loc) -> image!. The file is read and closed here: disposing of the GDI+ bitmap unlocks it.
fn rt_ui_load_image(threaded: bool) -> Func {
    let mut f = FnBuilder::new("rt_ui_load_image", 2);
    let (path, loc) = (f.param(0), f.param(1));
    main_thread_only(&mut f, threaded, loc);
    let (zero, token, there) = (k(&mut f, 0), data(&mut f, "ui_gdip_token"), call(&mut f, "rt_fs_exists", vec![path]));
    let missing = is(&mut f, Cond::E, there, 0);
    let fail = |f: &mut FnBuilder, c: V, text: &str| when(f, c, |f| {
        let text = data(f, text);
        let msg = call(f, "rt_str_concat", vec![path, text]);
        let r = crate::fs::err_result(f, msg);
        ret_when(f, r, Some(r));
    });
    fail(&mut f, missing, "fs_msg_noent");
    let started = load(&mut f, token, 0);
    let first = is(&mut f, Cond::E, started, 0);
    when(&mut f, first, |f| { // for the rest of the program
        let input = data(f, "ui_gdip_input");
        gdip(f, "GdiplusStartup", vec![token, input, zero]);
    });
    let size = k(&mut f, BUF_SIZE);
    let (buf, name) = (call(&mut f, "rt_mem_alloc", vec![size]), call(&mut f, "ui_wstr", vec![path, zero]));
    let [at_lock, at_area, at_w, at_h, at_handle] = [LOCK, AREA, AREA + 8, AREA + 12, HANDLE].map(|off| plus(&mut f, buf, off));
    let (ok, dib, w, h) = (f.vreg(), f.vreg(), f.vreg(), f.vreg());
    for v in [dib, w, h] { f.push(Copy(v, zero)); }
    let opened = gdip(&mut f, "GdipCreateBitmapFromFile", vec![name, at_handle]);
    f.push(Copy(ok, opened));
    f.push(Call(None, "rt_mem_free".into(), vec![name]));
    when(&mut f, opened, |f| {
        let bmp = load(f, buf, HANDLE);
        gdip(f, "GdipGetImageWidth", vec![bmp, at_w]);
        gdip(f, "GdipGetImageHeight", vec![bmp, at_h]);
        f.push(Load32(w, buf, AREA + 8));
        f.push(Load32(h, buf, AREA + 12));
        f.push(Call(Some(dib), "ui_dib".into(), vec![w, h, buf]));
        f.push(Copy(ok, dib));
        when(f, dib, |f| { // the picture is decoded here, straight into the bitmap
            let (four, format, mode) = (k(f, 4), k(f, PIXEL_FORMAT_32BPP_PARGB), k(f, 5)); // ImageLockModeRead | UserInputBuf
            let (stride, bits) = (bin(f, BinOp::Mul, w, four), load(f, buf, INFO_BITS));
            for (off, v) in [(LOCK, w), (LOCK + 4, h), (LOCK_STRIDE, stride), (LOCK_FORMAT, format)] { f.push(Store32(buf, off, v)); }
            f.push(Store(buf, LOCK_SCAN0, bits));
            let read = gdip(f, "GdipBitmapLockBits", vec![bmp, at_area, mode, format, at_lock]);
            f.push(Copy(ok, read));
            when(f, read, |f| { gdip(f, "GdipBitmapUnlockBits", vec![bmp, at_lock]); });
        });
        gdip(f, "GdipDisposeImage", vec![bmp]);
    });
    let bits = load(&mut f, buf, INFO_BITS);
    f.push(Call(None, "rt_mem_free".into(), vec![buf]));
    let bad = is(&mut f, Cond::E, ok, 0);
    when(&mut f, bad, |f| f.push(CallImport(None, GDI32, "DeleteObject", vec![dib]))); // nothing for 0
    fail(&mut f, bad, "ui_msg_no_picture");
    let (size, drop) = (k(&mut f, IMG_SIZE), f.vreg());
    f.push(AddrFunc(drop, "ui_image_drop".into()));
    let img = call(&mut f, "rt_alloc", vec![size, drop]); // zeroed
    for (off, v) in [(IMG_W, w), (IMG_H, h), (BITMAP, dib), (BITS, bits)] { f.push(Store(img, off, v)); }
    let r = crate::fs::result(&mut f, 0, img);
    f.push(Ret(Some(r)));
    f.finish()
}

fn ui_image_drop() -> Func {
    let mut f = FnBuilder::new("ui_image_drop", 1);
    let img = f.param(0);
    for off in [BITMAP].into_iter().chain((0..COPIES).map(|i| SCALED + i * COPY_SIZE + 16)) {
        let bmp = load(&mut f, img, off);
        f.push(CallImport(None, GDI32, "DeleteObject", vec![bmp]));
    }
    f.push(Ret(None));
    f.finish()
}

fn rt_ui_image_size(name: &str, off: i32) -> Func {
    let mut f = FnBuilder::new(name, 2);
    let img = f.param(0);
    let v = load(&mut f, img, off);
    f.push(Ret(Some(v)));
    f.finish()
}

/// ui_gdip_draw(g, img, x, y, w, h, mode): all of the picture in that rectangle of the GDI+ graphics g, which it deletes.
/// `mode`: an InterpolationMode. Without the wrap mode the edges would mix with the nothing around the picture.
fn ui_gdip_draw() -> Func {
    let mut f = FnBuilder::new("ui_gdip_draw", 7);
    let (g, img, x, y, w, h, mode) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4), f.param(5), f.param(6));
    let (iw, ih, bits) = (load(&mut f, img, IMG_W), load(&mut f, img, IMG_H), load(&mut f, img, BITS));
    let (zero, four, format, size) = (k(&mut f, 0), k(&mut f, 4), k(&mut f, PIXEL_FORMAT_32BPP_PARGB), k(&mut f, 16));
    let (out, stride) = (call(&mut f, "rt_mem_alloc", vec![size]), bin(&mut f, BinOp::Mul, iw, four));
    let out2 = plus(&mut f, out, 8);
    gdip(&mut f, "GdipCreateBitmapFromScan0", vec![iw, ih, stride, format, bits, out]); // uses the pixels where they are
    gdip(&mut f, "GdipCreateImageAttributes", vec![out2]);
    let (src, attributes) = (load(&mut f, out, 0), load(&mut f, out, 8));
    f.push(Call(None, "rt_mem_free".into(), vec![out]));
    let (flip, half, pixel) = (k(&mut f, 3), k(&mut f, 4), k(&mut f, 2)); // WrapModeTileFlipXY, PixelOffsetModeHalf, UnitPixel
    gdip(&mut f, "GdipSetImageAttributesWrapMode", vec![attributes, flip, zero, zero]);
    gdip(&mut f, "GdipSetInterpolationMode", vec![g, mode]);
    gdip(&mut f, "GdipSetPixelOffsetMode", vec![g, half]);
    gdip(&mut f, "GdipDrawImageRectRectI", vec![g, src, x, y, w, h, zero, zero, iw, ih, pixel, attributes, zero, zero]);
    gdip(&mut f, "GdipDisposeImageAttributes", vec![attributes]);
    gdip(&mut f, "GdipDisposeImage", vec![src]);
    gdip(&mut f, "GdipDeleteGraphics", vec![g]);
    f.push(Ret(None));
    f.finish()
}

/// ui_image_sized(img, w, h) -> the bitmap of that size in pixels, both at most MAX_SCALED (0: no memory).
/// shortcut: a picture drawn in more than COPIES sizes in each paint is scaled again each time; keep more if that is too slow.
fn ui_image_sized() -> Func {
    let mut f = FnBuilder::new("ui_image_sized", 3);
    let (img, w, h, zero) = (f.param(0), f.param(1), f.param(2), k(&mut f, 0));
    for off in [IMG_W].into_iter().chain((0..COPIES).map(|i| SCALED + i * COPY_SIZE)) {
        let (iw, ih, bmp) = (load(&mut f, img, off), load(&mut f, img, off + 8), load(&mut f, img, off + 16));
        let (same_w, same_h) = (cmp(&mut f, Cond::E, w, iw), cmp(&mut f, Cond::E, h, ih));
        let same = bin(&mut f, BinOp::And, same_w, same_h);
        ret_when(&mut f, same, Some(bmp));
    }
    let (next, one, last, step) = (load(&mut f, img, NEXT), k(&mut f, 1), k(&mut f, COPIES as i64 - 1), k(&mut f, COPY_SIZE as i64));
    let after = bin(&mut f, BinOp::Add, next, one);
    let after = bin(&mut f, BinOp::And, after, last);
    f.push(Store(img, NEXT, after));
    let off = bin(&mut f, BinOp::Mul, next, step);
    let copy = bin(&mut f, BinOp::Add, img, off);
    let (old, size) = (load(&mut f, copy, SCALED + 16), k(&mut f, INFO_BITS as i64 + 8));
    f.push(CallImport(None, GDI32, "DeleteObject", vec![old]));
    let info = call(&mut f, "rt_mem_alloc", vec![size]);
    let new = call(&mut f, "ui_dib", vec![w, h, info]);
    when(&mut f, new, |f| {
        let (four, format, bits) = (k(f, 4), k(f, PIXEL_FORMAT_32BPP_PARGB), load(f, info, INFO_BITS));
        let stride = bin(f, BinOp::Mul, w, four);
        gdip(f, "GdipCreateBitmapFromScan0", vec![w, h, stride, format, bits, info]); // info is done with: room for the results
        let target = load(f, info, 0);
        gdip(f, "GdipGetImageGraphicsContext", vec![target, info]);
        let (g, best) = (load(f, info, 0), k(f, 7)); // InterpolationModeHighQualityBicubic
        f.push(Call(None, "ui_gdip_draw".into(), vec![g, img, zero, zero, w, h, best]));
        gdip(f, "GdipDisposeImage", vec![target]);
    });
    f.push(Call(None, "rt_mem_free".into(), vec![info]));
    for (off, v) in [(0, w), (8, h), (16, new)] { f.push(Store(copy, SCALED + off, v)); }
    f.push(Ret(Some(new)));
    f.finish()
}

/// rt_ui_image(cv, img, x, y, loc): 1 pixel is 1 unit, so it is scaled where the screen is.
fn rt_ui_image() -> Func {
    let mut f = FnBuilder::new("rt_ui_image", 5);
    let (cv, img, x, y, loc) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4));
    let (w, h) = (load(&mut f, img, IMG_W), load(&mut f, img, IMG_H));
    f.push(Call(None, "rt_ui_image_scaled".into(), vec![cv, img, x, y, w, h, loc]));
    f.push(Ret(None));
    f.finish()
}

/// rt_ui_image_scaled(cv, img, x, y, w, h, loc). The size in pixels is rounded up and does not depend on the place: a moving
/// picture keeps its scaled bitmap, and neighbours still leave no gap.
fn rt_ui_image_scaled() -> Func {
    let mut f = FnBuilder::new("rt_ui_image_scaled", 7);
    let (cv, img, x, y, w, h, loc) = (f.param(0), f.param(1), f.param(2), f.param(3), f.param(4), f.param(5), f.param(6));
    let dc = call(&mut f, "ui_canvas_dc", vec![cv, loc]);
    for v in [w, h] {
        let none = is(&mut f, Cond::L, v, 1);
        ret_when(&mut f, none, None);
    }
    let (at, dpi, c96, c95) = (to_px(&mut f, cv, &[x, y]), call(&mut f, "ui_canvas_dpi", vec![cv]), k(&mut f, 96), k(&mut f, 95));
    let [w, h] = [w, h].map(|v| {
        let v = clamp(&mut f, v, 1, 1 << 24); // stays an int
        let p = bin(&mut f, BinOp::Mul, v, dpi);
        let (p, px) = (bin(&mut f, BinOp::Add, p, c95), f.vreg());
        f.push(Div(px, p, c96));
        px
    });
    let (wide, high, zero, bmp) = (is(&mut f, Cond::G, w, MAX_SCALED), is(&mut f, Cond::G, h, MAX_SCALED), k(&mut f, 0), f.vreg());
    let (iw, ih) = (load(&mut f, img, IMG_W), load(&mut f, img, IMG_H));
    let (other_w, other_h) = (cmp(&mut f, Cond::Ne, w, iw), cmp(&mut f, Cond::Ne, h, ih));
    let (large, other) = (bin(&mut f, BinOp::Or, wide, high), bin(&mut f, BinOp::Or, other_w, other_h));
    let direct = bin(&mut f, BinOp::And, large, other);
    let kept = is(&mut f, Cond::E, direct, 0);
    f.push(Copy(bmp, zero));
    when(&mut f, kept, |f| f.push(Call(Some(bmp), "ui_image_sized".into(), vec![img, w, h])));
    when(&mut f, bmp, |f| {
        let mem = gdi(f, "CreateCompatibleDC", vec![dc]);
        let (own, blend) = (gdi(f, "SelectObject", vec![mem, bmp]), k(f, 0x01ff_0000)); // AC_SRC_OVER, alpha 255, AC_SRC_ALPHA
        f.push(CallImport(None, "msimg32.dll", "AlphaBlend", vec![dc, at[0], at[1], w, h, mem, zero, zero, w, h, blend]));
        f.push(CallImport(None, GDI32, "SelectObject", vec![mem, own]));
        f.push(CallImport(None, GDI32, "DeleteDC", vec![mem]));
    });
    ret_when(&mut f, bmp, None);
    let (eight, bilinear) = (k(&mut f, 8), k(&mut f, 3)); // the fast smooth InterpolationMode: this happens in each paint
    let out = call(&mut f, "rt_mem_alloc", vec![eight]);
    gdip(&mut f, "GdipCreateFromHDC", vec![dc, out]);
    let g = load(&mut f, out, 0);
    f.push(Call(None, "rt_mem_free".into(), vec![out]));
    f.push(Call(None, "ui_gdip_draw".into(), vec![g, img, at[0], at[1], w, h, bilinear]));
    f.push(Ret(None));
    f.finish()
}

pub(super) fn add_images(m: &mut Module, threaded: bool) {
    m.funcs.extend([ui_dib(), rt_ui_load_image(threaded), ui_image_drop(), rt_ui_image_size("rt_ui_image_width", IMG_W),
        rt_ui_image_size("rt_ui_image_height", IMG_H), ui_gdip_draw(), ui_image_sized(), rt_ui_image(), rt_ui_image_scaled()]);
    m.rodata.push(("ui_msg_no_picture".into(), crate::fs::str_object(": not a picture")));
    m.rodata.push(("ui_gdip_input".into(), [1i64, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect())); // GdiplusStartupInput: version 1
    m.data.push(("ui_gdip_token".into(), 8));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    // wingdi.h and the GDI+ headers, for x64
    #[repr(C)]
    struct BITMAPINFOHEADER { size: u32, width: i32, height: i32, planes: u16, bit_count: u16, compression: u32, size_image: u32,
        x_ppm: i32, y_ppm: i32, clr_used: u32, clr_important: u32 }
    #[repr(C)]
    struct BitmapData { width: u32, height: u32, stride: i32, pixel_format: i32, scan0: usize, reserved: usize }
    #[repr(C)]
    struct GpRect { x: i32, y: i32, width: i32, height: i32 }
    #[repr(C)]
    struct GdiplusStartupInput { version: u32, debug_event: usize, no_background_thread: i32, no_external_codecs: i32 }

    #[test]
    fn struct_layouts() {
        assert_eq!((IMG_H - IMG_W, BITMAP - IMG_W), (8, 16)); // like a copy
        const { assert!(COPIES.count_ones() == 1) }; // NEXT wraps around with And
        type I = BITMAPINFOHEADER;
        assert_eq!((size_of::<I>(), INFO_BITS as usize), (INFO_SIZE as usize, size_of::<I>()));
        assert_eq!([offset_of!(I, width), offset_of!(I, height), offset_of!(I, planes), offset_of!(I, bit_count)], [4, 8, 12, 14]);
        type D = BitmapData;
        let offs = [offset_of!(D, stride), offset_of!(D, pixel_format), offset_of!(D, scan0)].map(|o| o as i32 + LOCK);
        assert_eq!((size_of::<D>() as i32, offs), (AREA - LOCK, [LOCK_STRIDE, LOCK_FORMAT, LOCK_SCAN0]));
        assert_eq!((size_of::<GpRect>() as i32, offset_of!(GpRect, width), offset_of!(GpRect, height)), (HANDLE - AREA, 8, 12));
        type S = GdiplusStartupInput;
        assert_eq!((size_of::<S>(), offset_of!(S, version), offset_of!(S, debug_event)), (24, 0, 8));
    }
}
