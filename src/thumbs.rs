//! 圖片的縮圖與預覽圖：伺服器讀取原始圖片，縮小後重新壓縮成 JPEG。
//!
//! - 小圖（Small）給檔案列表用，大圖（Large）給點開時的預覽用。原圖只能用下載取得
//! - 回傳的一律是伺服器產生的 JPEG，不會把上傳的內容原封不動顯示在網頁上（見 web/download.rs 的說明）
//! - 依照相片的 EXIF 方向轉正；透明的部分填成白色
//! - JPEG 在解碼時就直接縮小，不用先解出整張大圖（見 decode_jpeg_scaled）
//! - 產生過的存在硬碟的 `.manorcloud/thumbs/`，以「路徑、大小、修改時間、尺寸」為鍵。
//!   檔案改變或改名後鍵就不同，舊的放著由垃圾回收在一段時間沒有用到之後刪除
//! - 解碼很耗記憶體與 CPU：限制原始檔案大小、解碼後的大小，同時最多產生兩張

use std::fs::File;
use std::io::{self, BufReader, Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use image::{
    DynamicImage, GrayImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbImage,
    codecs::jpeg::JpegEncoder, metadata::Orientation,
};
use jpeg_decoder::{CodingProcess, PixelFormat};

use crate::{
    storage,
    tree::{self, RelPath},
};

/// 同時最多產生幾張（其他的排隊）。樹莓派等級的機器記憶體不多
pub const MAX_CONCURRENT: usize = 2;

/// 比這個大的檔案不產生縮圖
const MAX_SOURCE_BYTES: u64 = 200 * 1024 * 1024;

/// 解碼後的圖最多幾個 bytes。約等於 7,000 萬像素的 RGBA 圖片
const MAX_DECODE_BYTES: u64 = 300 * 1024 * 1024;

/// 用到快取時，修改時間超過這麼久才更新（垃圾回收依修改時間判斷是否還有在用）
const TOUCH_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// 支援的格式
const FORMATS: [ImageFormat; 5] = [
    ImageFormat::Jpeg,
    ImageFormat::Png,
    ImageFormat::Gif,
    ImageFormat::WebP,
    ImageFormat::Bmp,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    /// 檔案列表
    Small,
    /// 預覽
    Large,
}

impl Size {
    pub fn parse(text: &str) -> Option<Size> {
        match text {
            "small" => Some(Size::Small),
            "large" => Some(Size::Large),
            _ => None,
        }
    }

    /// 長邊最多幾個像素
    fn pixels(self) -> u32 {
        match self {
            Size::Small => 320,
            Size::Large => 2048,
        }
    }

    fn quality(self) -> u8 {
        match self {
            Size::Small => 75,
            Size::Large => 85,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Size::Small => "small",
            Size::Large => "large",
        }
    }
}

/// 快取：`{硬碟}/.manorcloud/thumbs`
pub fn cache_dir(root: &Path) -> PathBuf {
    storage::system_dir(root).join("thumbs")
}

/// 找到的原始圖片：快取的位置，以及已經開啟的檔案（產生時用）
pub struct Source {
    file: File,
    size: u64,
    cached: PathBuf,
}

/// 開啟原始圖片並算出快取的位置。快取已經有了就直接回傳內容
pub fn cached(root: &Path, rel: &RelPath, size: Size) -> io::Result<Result<Vec<u8>, Source>> {
    let (file, meta) = tree::open_file(root, rel)?;
    if meta.len() > MAX_SOURCE_BYTES {
        return Err(unsupported());
    }
    let key = cache_key(&tree::resolve(root, rel, true)?, &meta, size);
    let cached = cache_dir(root).join(&key[..2]).join(format!("{key}.jpg"));
    match std::fs::read(&cached) {
        Ok(bytes) => {
            touch(&cached);
            Ok(Ok(bytes))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Err(Source {
            file,
            size: meta.len(),
            cached,
        })),
        Err(e) => Err(e),
    }
}

/// 產生縮圖並存進快取。存不進去（例如硬碟滿了）不影響回傳
pub fn generate(root: &Path, source: Source, size: Size) -> io::Result<Vec<u8>> {
    let bytes = render(source.file, source.size, size)?;
    if let Err(e) = save(root, &source.cached, &bytes) {
        eprintln!("thumbnail: cannot save {}: {e}", source.cached.display());
    }
    Ok(bytes)
}

/// 不是支援的圖片，或太大
fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "no preview for this file")
}

fn cache_key(path: &Path, meta: &std::fs::Metadata, size: Size) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(
        format!(
            "{}:{}:{}:{}:{}",
            path.display(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
            size.label()
        )
        .as_bytes(),
    );
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

fn render(file: File, file_size: u64, size: Size) -> io::Result<Vec<u8>> {
    let reader = ImageReader::new(BufReader::new(file))
        .with_guessed_format()
        .map_err(|_| unsupported())?;
    if !reader.format().is_some_and(|f| FORMATS.contains(&f)) {
        return Err(unsupported());
    }
    let max = size.pixels();
    let (mut image, orientation) = decode(reader, MAX_DECODE_BYTES.max(file_size), max)?;
    if image.width() > max || image.height() > max {
        image = image.thumbnail(max, max);
    }
    // 縮小之後才轉正：直拿手機拍的照片通常是橫著存、靠 EXIF 轉正，轉正要複製整張圖
    image.apply_orientation(orientation);
    let rgb = on_white(image);
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, size.quality())
        .encode_image(&rgb)
        .map_err(|e| io::Error::other(e.to_string()))?;
    Ok(out)
}

/// 解碼原始圖片，回傳還沒轉正的圖與 EXIF 方向。`limit`：解碼後的圖最多幾個 bytes
fn decode(
    mut reader: ImageReader<BufReader<File>>,
    limit: u64,
    max: u32,
) -> io::Result<(DynamicImage, Orientation)> {
    if reader.format() == Some(ImageFormat::Jpeg) {
        let mut source = reader.into_inner();
        if let Some(decoded) = decode_jpeg_scaled(&mut source, limit, max) {
            return Ok(decoded);
        }
        source.rewind()?;
        reader = ImageReader::with_format(source, ImageFormat::Jpeg);
    }
    let bad = |e: image::ImageError| match e {
        image::ImageError::IoError(e) => e,
        _ => unsupported(),
    };
    let mut limits = Limits::default();
    limits.max_alloc = Some(limit);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(bad)?;
    // max_alloc 管不到解碼後的圖本身：ImageReader::decode 會另外檢查，into_decoder 不會。
    // 不自己檢查的話，檔頭謊報成超大尺寸的圖片會讓配置記憶體失敗，整個程式直接結束
    if decoder.total_bytes() > limit {
        return Err(unsupported());
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let image = DynamicImage::from_decoder(decoder).map_err(bad)?;
    Ok((image, orientation))
}

/// JPEG 在解碼時就能直接縮成 1/2、1/4 或 1/8（DCT scaling），不用先解出整張大圖再縮小，
/// 快一倍左右，記憶體也少很多。
///
/// 選的是長邊至少有目標 15/16 的最小倍率。縮圖可能比目標小一點，看不出差別，
/// 但常常可以完全省掉縮小這一步：例如 1200 萬畫素（4032×3024）的照片做預覽圖時，直接解成 2016×1512。
///
/// 只處理一般的彩色與灰階 JPEG。其他的（CMYK、16 位元、無失真壓縮）以及這裡解不開的回傳 None，
/// 交回 image 完整解碼，結果和以前一樣
fn decode_jpeg_scaled(
    source: &mut BufReader<File>,
    limit: u64,
    max: u32,
) -> Option<(DynamicImage, Orientation)> {
    let mut decoder = jpeg_decoder::Decoder::new(source);
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    let channels: u64 = match info.pixel_format {
        PixelFormat::L8 => 1,
        PixelFormat::RGB24 => 3,
        PixelFormat::L16 | PixelFormat::CMYK32 => return None,
    };
    // 原始尺寸的上限和完整解碼時一樣。超過的也交回去，由 decode 拒絕
    if info.coding_process == CodingProcess::Lossless
        || u64::from(info.width) * u64::from(info.height) * channels > limit
    {
        return None;
    }
    let want = u16::try_from(max - max / 16).ok()?;
    let (width, height) = decoder.scale(want, want).ok()?;
    let pixels = decoder.decode().ok()?;
    let (width, height) = (u32::from(width), u32::from(height));
    let image = if channels == 1 {
        DynamicImage::ImageLuma8(GrayImage::from_raw(width, height, pixels)?)
    } else {
        DynamicImage::ImageRgb8(RgbImage::from_raw(width, height, pixels)?)
    };
    let orientation = decoder
        .exif_data()
        .and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms);
    Some((image, orientation))
}

/// 去掉透明度：透明的部分填成白色
fn on_white(image: DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.into_rgb8();
    }
    let rgba = image.into_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let blend =
            |c: u8| ((u16::from(c) * u16::from(a) + 255 * (255 - u16::from(a))) / 255) as u8;
        image::Rgb([blend(r), blend(g), blend(b)])
    })
}

/// 先寫到 tmp/ 再改名，其他請求不會讀到寫到一半的檔案
fn save(root: &Path, dest: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp_dir = storage::tmp_dir(root);
    std::fs::create_dir_all(&tmp_dir)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = tmp_dir.join(format!("thumb-{}", storage::generate_storage_key()));
    let result = (|| {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        std::fs::rename(&tmp, dest)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// 更新修改時間，讓垃圾回收知道它還在使用
fn touch(path: &Path) {
    let now = SystemTime::now();
    let old = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .is_ok_and(|m| now.duration_since(m).is_ok_and(|age| age > TOUCH_AFTER));
    if old && let Ok(file) = File::options().write(true).open(path) {
        let _ = file.set_modified(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(path: &Path, w: u32, h: u32) {
        let image = image::RgbaImage::from_fn(w, h, |x, _| {
            if x < w / 2 {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        });
        image.save_with_format(path, ImageFormat::Png).unwrap();
    }

    /// 左半邊紅色、右半邊藍色
    fn halves(w: u32, h: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_fn(w, h, |x, _| {
            if x < w / 2 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 0, 255])
            }
        }))
    }

    /// 存成 JPEG。`orientation`：寫進 EXIF 的方向
    fn jpeg(path: &Path, image: &DynamicImage, orientation: Option<u8>) {
        let mut out = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut out, 90);
        if let Some(value) = orientation {
            // 只有 Orientation 一個欄位的 EXIF（little endian）
            let mut exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
            exif.extend_from_slice(&[value, 0, 0, 0, 0, 0, 0, 0]);
            image::ImageEncoder::set_exif_metadata(&mut encoder, exif).unwrap();
        }
        encoder.encode_image(image).unwrap();
        std::fs::write(path, out).unwrap();
    }

    fn get(root: &Path, rel: &str, size: Size) -> io::Result<(Vec<u8>, bool)> {
        let rel = RelPath::parse(rel).unwrap();
        match cached(root, &rel, size)? {
            Ok(bytes) => Ok((bytes, true)),
            Err(source) => Ok((generate(root, source, size)?, false)),
        }
    }

    fn thumbnail(root: &Path, rel: &str, size: Size) -> RgbImage {
        let (bytes, _) = get(root, rel, size).unwrap();
        image::load_from_memory(&bytes).unwrap().to_rgb8()
    }

    fn is_red(pixel: &image::Rgb<u8>) -> bool {
        let [r, g, b] = pixel.0;
        r > 200 && g < 60 && b < 60
    }

    #[test]
    fn jpegs_are_shrunk_while_decoding_and_turned_upright() {
        let dir = tempfile::tempdir().unwrap();
        // 2400 的 1/8 是 300，有 320 的 15/16：直接以 1/8 解碼，不再縮小。完整解碼再縮小會是 320
        jpeg(&dir.path().join("a.jpg"), &halves(2400, 1200), None);
        let thumb = thumbnail(dir.path(), "a.jpg", Size::Small);
        assert_eq!((thumb.width(), thumb.height()), (300, 150));
        assert!(is_red(thumb.get_pixel(50, 75)));
        assert!(!is_red(thumb.get_pixel(250, 75)));

        // EXIF 方向 6：順時針轉 90 度，左半邊轉到上半邊
        jpeg(&dir.path().join("b.jpg"), &halves(2400, 1200), Some(6));
        let thumb = thumbnail(dir.path(), "b.jpg", Size::Small);
        assert_eq!((thumb.width(), thumb.height()), (150, 300));
        assert!(is_red(thumb.get_pixel(75, 50)));
        assert!(!is_red(thumb.get_pixel(75, 250)));

        // 1/8 是 350，比 320 大：解碼後再縮小
        jpeg(&dir.path().join("c.jpg"), &halves(2800, 1400), None);
        let thumb = thumbnail(dir.path(), "c.jpg", Size::Small);
        assert_eq!((thumb.width(), thumb.height()), (320, 160));

        // 灰階
        let gray = DynamicImage::ImageLuma8(GrayImage::from_pixel(2400, 1200, image::Luma([90])));
        jpeg(&dir.path().join("d.jpg"), &gray, None);
        let thumb = thumbnail(dir.path(), "d.jpg", Size::Small);
        assert_eq!((thumb.width(), thumb.height()), (300, 150));
        let [r, g, b] = thumb.get_pixel(150, 75).0;
        assert!(r == g && g == b && r.abs_diff(90) < 8, "{r} {g} {b}");
    }

    #[test]
    fn jpegs_the_fast_way_cannot_read_are_decoded_again_from_the_start() {
        // jpeg-decoder 解不開截斷的檔案；交回 image 從頭解，它會顯示讀得到的部分
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        jpeg(&path, &halves(2400, 1200), None);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() * 6 / 10]).unwrap();
        let thumb = thumbnail(dir.path(), "a.jpg", Size::Small);
        assert_eq!((thumb.width(), thumb.height()), (320, 160));
        assert!(is_red(thumb.get_pixel(50, 10)));
    }

    #[test]
    fn pictures_claiming_a_huge_size_are_refused() {
        // 以前會照檔頭寫的 60000×60000 配置 10GB 以上的記憶體，配置失敗時整個程式直接結束
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.jpg");
        jpeg(&a, &halves(64, 32), None);
        let mut bytes = std::fs::read(&a).unwrap();
        let sof = bytes.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
        bytes[sof + 5..sof + 9].copy_from_slice(&[0xea, 0x60, 0xea, 0x60]);
        std::fs::write(&a, bytes).unwrap();

        let b = dir.path().join("b.png");
        png(&b, 64, 32);
        let mut bytes = std::fs::read(&b).unwrap();
        let ihdr = bytes.windows(4).position(|w| w == b"IHDR").unwrap();
        bytes[ihdr + 4..ihdr + 12].copy_from_slice(&[0, 0, 0xea, 0x60, 0, 0, 0xea, 0x60]);
        // CRC 涵蓋類型與 13 bytes 的內容
        let mut crc = flate2::Crc::new();
        crc.update(&bytes[ihdr..ihdr + 17]);
        bytes[ihdr + 17..ihdr + 21].copy_from_slice(&crc.sum().to_be_bytes());
        std::fs::write(&b, bytes).unwrap();

        for name in ["a.jpg", "b.png"] {
            let e = get(dir.path(), name, Size::Small).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::Unsupported, "{name}");
        }
    }

    #[test]
    fn images_are_shrunk_cached_and_flattened() {
        let dir = tempfile::tempdir().unwrap();
        png(&dir.path().join("a.png"), 1000, 500);

        let (bytes, hit) = get(dir.path(), "a.png", Size::Small).unwrap();
        assert!(!hit);
        let thumb = image::load_from_memory(&bytes).unwrap().to_rgb8();
        assert_eq!((thumb.width(), thumb.height()), (320, 160));
        // 透明的右半邊是白色
        let right = thumb.get_pixel(300, 80).0;
        assert!(right.iter().all(|&c| c > 240), "{right:?}");

        let (again, hit) = get(dir.path(), "a.png", Size::Small).unwrap();
        assert!(hit);
        assert_eq!(again, bytes);

        // 小圖不放大
        png(&dir.path().join("b.png"), 40, 20);
        let (bytes, _) = get(dir.path(), "b.png", Size::Large).unwrap();
        assert_eq!(image::load_from_memory(&bytes).unwrap().width(), 40);
    }

    #[test]
    fn other_files_have_no_preview() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.jpg"), b"not really a picture").unwrap();
        std::fs::write(
            dir.path().join("b.svg"),
            b"<svg xmlns='http://www.w3.org/2000/svg'/>",
        )
        .unwrap();
        for name in ["a.jpg", "b.svg"] {
            let e = get(dir.path(), name, Size::Small).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::Unsupported, "{name}");
        }
        assert_eq!(
            get(dir.path(), "nope.png", Size::Small).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
}
