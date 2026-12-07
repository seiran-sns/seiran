use std::io::Cursor;

use image::{
    codecs::{
        gif::GifDecoder,
        png::PngDecoder,
        webp::{WebPDecoder, WebPEncoder},
    },
    imageops::FilterType,
    metadata::Orientation,
    AnimationDecoder, DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader,
};
use sha2::{Digest, Sha256};

use super::exif::strip_exif_except_orientation;

/// リサイズ・WebPエンコード（またはアニメーションのパススルー）を経た画像。
pub struct ProcessedImage {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub size: i64,
    pub sha256: String,
    pub blurhash: String,
    pub mime_type: String,
}

/// Exif情報をOrientationタグのみに絞り込んだ、画素は無劣化のままの画像。
/// width/heightはOrientation適用後の論理（表示）サイズ。
pub struct ExifSanitizedImage {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub size: i64,
    pub sha256: String,
    pub blurhash: String,
    pub mime_type: String,
}

/// `prepare_image` の戻り値。呼び出し元はこれを使って重複排除チェック・保存を行う。
pub enum ImagePipeline {
    /// アニメーション画像（GIF/APNG/WebPアニメ）。元バイト列をそのまま保存する。
    AnimatedPassthrough(ProcessedImage),
    /// 静止画。`original` はExif整理済み無劣化画像（img-parts対応外フォーマットでは
    /// `None`）、`resized` はOrientation適用・リサイズ・WebPエンコード済みの画像。
    Static {
        original: Option<ExifSanitizedImage>,
        resized: ProcessedImage,
    },
}

/// 投稿画像1枚のバイト数の上限。`app.bsky.embed.images` の画像 blob の `maxSize` に合わせてある
/// （超えるレコードは bsky.app のフロントエンドがフィードから落とす）。
pub const POST_IMAGE_MAX_BYTES: usize = 2_000_000;

/// 上限を満たす lossy WebP を探すとき、同じ寸法で品質を二分探索する最大エンコード回数。
const LOSSY_SEARCH_ROUNDS: u32 = 5;

pub enum MediaKind {
    Avatar,
    Banner,
    Emoji,
    Post,
}

#[derive(Debug, thiserror::Error)]
pub enum ImageProcessingError {
    #[error("画像デコード/エンコードエラー: {0}")]
    Image(#[from] image::ImageError),
    #[error("blurhash 計算エラー: {0}")]
    Blurhash(String),
}

/// 画像アップロードのパイプライン。
///
/// アニメーション画像は元バイト列をそのまま保存する（従来通り）。
/// 静止画は「Exif整理済み無劣化オリジナル」と「Orientation適用・リサイズ・WebP化」の
/// 2候補を用意し、どちらを採用するかは呼び出し元がDB重複チェック・バイトサイズ比較で決める
/// （ユーザーの画像を不要に劣化させないため、圧縮効果が薄ければ無劣化画像を採用できるようにする）。
pub fn prepare_image(data: &[u8], kind: MediaKind) -> Result<ImagePipeline, ImageProcessingError> {
    prepare_image_with_limit(data, kind, POST_IMAGE_MAX_BYTES)
}

fn prepare_image_with_limit(
    data: &[u8],
    kind: MediaKind,
    post_max_bytes: usize,
) -> Result<ImagePipeline, ImageProcessingError> {
    let original_format = image::guess_format(data).ok();

    // アニメーション画像（GIF/WebP/APNG）はリサイズ・静止画再エンコードを行わず元のバイト列を
    // そのまま保存する。`image` 0.25 はアニメーションWebP/GIFの「書き出し」に対応していないため、
    // ここで再エンコードすると全フレームが失われ静止画になってしまう。
    if let Some(mime) = animated_mime_type(data, original_format) {
        return Ok(ImagePipeline::AnimatedPassthrough(process_animated(
            data, mime,
        )?));
    }

    let reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(image::ImageError::IoError)?;
    let format = reader.format();
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);

    let original = format
        .and_then(|format| strip_exif_except_orientation(data, format, orientation))
        .map(|bytes| build_exif_sanitized(bytes, orientation))
        .transpose()?;

    let mut src = DynamicImage::from_decoder(decoder)?;
    src.apply_orientation(orientation);
    let is_post = matches!(kind, MediaKind::Post);
    let img = resize(&src, kind);
    let mut resized = encode_webp(&img)?;

    // 投稿画像は、無劣化の候補（Exif整理済みオリジナルとロスレスWebP）がどちらも上限を超えるときだけ
    // lossy WebP にする。どちらかが収まれば画素を劣化させない。
    let original_fits = original
        .as_ref()
        .is_some_and(|o| o.data.len() <= post_max_bytes);
    if is_post && resized.data.len() > post_max_bytes && !original_fits {
        resized = encode_webp_lossy_within(&img, post_max_bytes)?;
    }

    Ok(ImagePipeline::Static { original, resized })
}

/// Exif整理済みの無劣化バイト列から、表示に必要なメタデータ（sha256/blurhash/論理サイズ）を
/// 計算する。`bytes` 自体（保存対象）は再エンコードしない。
fn build_exif_sanitized(
    bytes: Vec<u8>,
    orientation: Orientation,
) -> Result<ExifSanitizedImage, ImageProcessingError> {
    let mut decoded = image::load_from_memory(&bytes)?;
    decoded.apply_orientation(orientation);
    let (width, height) = (decoded.width(), decoded.height());

    let sha256 = hex::encode(Sha256::digest(&bytes));
    let blurhash = compute_blurhash(&decoded, width, height);

    let mime_type = match image::guess_format(&bytes).ok() {
        Some(ImageFormat::Png) => "image/png",
        _ => "image/jpeg",
    }
    .to_owned();

    Ok(ExifSanitizedImage {
        size: bytes.len() as i64,
        data: bytes,
        width,
        height,
        sha256,
        blurhash,
        mime_type,
    })
}

/// Orientation適用済みの画像を、MediaKindごとの最大サイズにリサイズしWebPロスレスエンコードする。
fn encode_webp(img: &DynamicImage) -> Result<ProcessedImage, ImageProcessingError> {
    let (width, height) = (img.width(), img.height());

    let rgba = img.to_rgba8();
    let mut webp_bytes = Vec::new();
    WebPEncoder::new_lossless(&mut webp_bytes).write_image(
        rgba.as_raw(),
        width,
        height,
        image::ExtendedColorType::Rgba8,
    )?;

    let sha256 = hex::encode(Sha256::digest(&webp_bytes));
    let blurhash = compute_blurhash(img, width, height);

    Ok(ProcessedImage {
        size: webp_bytes.len() as i64,
        data: webp_bytes,
        width,
        height,
        sha256,
        blurhash,
        mime_type: "image/webp".to_owned(),
    })
}

/// `max_bytes` 以内に収まる lossy WebP を作る。
///
/// 現在の寸法で品質（1〜100）を最大 `LOSSY_SEARCH_ROUNDS` 回の二分探索にかけ、収まる最大の品質を採用する。
/// 1つも収まらなければ縦横を半分にして探索をやり直す（寸法が1pxになれば必ず収まる）。
fn encode_webp_lossy_within(
    img: &DynamicImage,
    max_bytes: usize,
) -> Result<ProcessedImage, ImageProcessingError> {
    let mut current = img.clone();
    loop {
        let rgba = current.to_rgba8();
        let (width, height) = (current.width(), current.height());
        let encoder = webp::Encoder::from_rgba(rgba.as_raw(), width, height);

        let (mut low, mut high) = (1u32, 100u32);
        let mut best: Option<Vec<u8>> = None;
        for _ in 0..LOSSY_SEARCH_ROUNDS {
            if low > high {
                break;
            }
            let quality = (low + high) / 2;
            let encoded = encoder.encode(quality as f32);
            if encoded.len() <= max_bytes {
                best = Some(encoded.to_vec());
                low = quality + 1;
            } else {
                high = quality - 1;
            }
        }

        if let Some(webp_bytes) = best {
            let sha256 = hex::encode(Sha256::digest(&webp_bytes));
            let blurhash = compute_blurhash(&current, width, height);
            return Ok(ProcessedImage {
                size: webp_bytes.len() as i64,
                data: webp_bytes,
                width,
                height,
                sha256,
                blurhash,
                mime_type: "image/webp".to_owned(),
            });
        }

        current = current.resize_exact(
            (width / 2).max(1),
            (height / 2).max(1),
            FilterType::Lanczos3,
        );
    }
}

/// `blurhash::encode` は内部で `bytes_per_row = width * 4`（RGBA前提）としてインデックス計算するため、
/// RGB（3byte/px）バッファを渡すと境界外アクセスでpanicする。RGBAで渡す必要がある。
/// catch_unwindは想定外の入力（極端に小さい画像等）に対する保険として残す。
fn compute_blurhash(img: &DynamicImage, width: u32, height: u32) -> String {
    let rgba_raw = img.to_rgba8().as_raw().to_vec();
    std::panic::catch_unwind(move || blurhash::encode(4, 3, width, height, &rgba_raw))
        .unwrap_or_else(|_| Ok(String::new()))
        .unwrap_or_default()
}

/// `data` がアニメーション画像（複数フレーム）なら、保存すべき MIME タイプを返す。
/// 静止画（アニメーションGIF/WebP/APNGでも単一フレームのもの）は `None`。
fn animated_mime_type(data: &[u8], format: Option<ImageFormat>) -> Option<&'static str> {
    match format {
        Some(ImageFormat::Gif) => {
            let is_animated = GifDecoder::new(Cursor::new(data))
                .ok()
                .map(|d| d.into_frames().take(2).count() >= 2)
                .unwrap_or(false);
            is_animated.then_some("image/gif")
        }
        Some(ImageFormat::WebP) => {
            let is_animated = WebPDecoder::new(Cursor::new(data))
                .ok()
                .map(|d| d.has_animation())
                .unwrap_or(false);
            is_animated.then_some("image/webp")
        }
        Some(ImageFormat::Png) => {
            let is_animated = PngDecoder::new(Cursor::new(data))
                .ok()
                .map(|d| d.is_apng().unwrap_or(false))
                .unwrap_or(false);
            is_animated.then_some("image/png")
        }
        _ => None,
    }
}

/// アニメーション画像を元のバイト列のまま `ProcessedImage` にする。
/// width/height/blurhashは先頭フレームのみをデコードして算出する（一覧・プレースホルダ表示用）。
fn process_animated(
    data: &[u8],
    mime: &'static str,
) -> Result<ProcessedImage, ImageProcessingError> {
    let sha256 = hex::encode(Sha256::digest(data));

    let first_frame = image::load_from_memory(data)?;
    let (width, height) = (first_frame.width(), first_frame.height());
    let blurhash = compute_blurhash(&first_frame, width, height);

    Ok(ProcessedImage {
        size: data.len() as i64,
        data: data.to_vec(),
        width,
        height,
        sha256,
        blurhash,
        mime_type: mime.to_owned(),
    })
}

fn resize(img: &DynamicImage, kind: MediaKind) -> DynamicImage {
    match kind {
        // センタークロップで正方形
        MediaKind::Avatar => img.resize_to_fill(600, 600, FilterType::Lanczos3),
        // 収まる最大サイズに縮小
        MediaKind::Banner => fit_inside(img, 2048, 768),
        // 絵文字用の小サイズ
        MediaKind::Emoji => fit_inside(img, 384, 64),
        // 長辺 2048 以内に収める
        MediaKind::Post => {
            if img.width().max(img.height()) <= 2048 {
                img.clone()
            } else {
                fit_inside(img, 2048, 2048)
            }
        }
    }
}

fn fit_inside(img: &DynamicImage, max_w: u32, max_h: u32) -> DynamicImage {
    if img.width() <= max_w && img.height() <= max_h {
        return img.clone();
    }
    img.resize(max_w, max_h, FilterType::Lanczos3)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{codecs::gif::GifEncoder, Frame, ImageBuffer, Rgba};

    fn solid_frame(w: u32, h: u32, color: [u8; 4]) -> Frame {
        let buf = ImageBuffer::from_pixel(w, h, Rgba(color));
        Frame::new(buf)
    }

    fn encode_gif(frames: Vec<Frame>) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = GifEncoder::new(&mut bytes);
        encoder.encode_frames(frames).unwrap();
        drop(encoder);
        bytes
    }

    #[test]
    fn compute_blurhash_returns_non_empty_hash() {
        // blurhash::encode は内部でRGBA前提（bytes_per_row = width * 4）のインデックス計算をするため、
        // RGB（3byte/px）バッファを渡すと境界外アクセスでpanicし、catch_unwindで握りつぶされて
        // 空文字列になる。
        let img =
            DynamicImage::ImageRgba8(ImageBuffer::from_pixel(8, 6, Rgba([200, 100, 50, 255])));
        let hash = compute_blurhash(&img, 8, 6);
        assert!(!hash.is_empty(), "blurhashが空文字列（RGBA前提バグの回帰）");
    }

    #[test]
    fn prepare_image_preserves_animated_gif_bytes_unchanged() {
        let frames = vec![
            solid_frame(4, 4, [255, 0, 0, 255]),
            solid_frame(4, 4, [0, 255, 0, 255]),
        ];
        let gif_bytes = encode_gif(frames);

        let result = prepare_image(&gif_bytes, MediaKind::Emoji).unwrap();

        match result {
            ImagePipeline::AnimatedPassthrough(p) => {
                assert_eq!(p.mime_type, "image/gif");
                assert_eq!(
                    p.data, gif_bytes,
                    "アニメーションGIFは元のバイト列のまま保存すべき"
                );
            }
            ImagePipeline::Static { .. } => {
                panic!("アニメーションGIFはAnimatedPassthroughになるべき")
            }
        }
    }

    #[test]
    fn prepare_image_reencodes_single_frame_gif_as_webp() {
        let gif_bytes = encode_gif(vec![solid_frame(4, 4, [255, 0, 0, 255])]);

        let result = prepare_image(&gif_bytes, MediaKind::Emoji).unwrap();

        match result {
            ImagePipeline::Static { original, resized } => {
                assert!(
                    original.is_none(),
                    "GIFはimg-parts非対応なのでoriginalはNone"
                );
                assert_eq!(
                    resized.mime_type, "image/webp",
                    "単一フレームGIFは従来通りWebPへ変換される"
                );
                assert_ne!(resized.data, gif_bytes);
            }
            ImagePipeline::AnimatedPassthrough(_) => panic!("単一フレームGIFはStaticになるべき"),
        }
    }

    fn jpeg_with_orientation(w: u32, h: u32, orientation: Orientation) -> Vec<u8> {
        use img_parts::{jpeg::Jpeg, Bytes, ImageEXIF};

        let img = image::RgbImage::from_fn(w, h, |x, _y| image::Rgb([(x * 10) as u8, 100, 200]));
        let mut plain = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut plain), ImageFormat::Jpeg)
            .unwrap();

        let mut jpeg = Jpeg::from_bytes(Bytes::copy_from_slice(&plain)).unwrap();
        jpeg.set_exif(Some(Bytes::from(
            super::super::exif::build_orientation_only_exif(orientation),
        )));
        jpeg.encoder().bytes().to_vec()
    }

    #[test]
    fn prepare_image_applies_orientation_and_strips_other_exif() {
        // 横長(6x4)の画像にOrientation=Rotate90(6)を付与 → 表示上は縦長(4x6)になるべき
        let data = jpeg_with_orientation(6, 4, Orientation::Rotate90);

        let result = prepare_image(&data, MediaKind::Post).unwrap();

        match result {
            ImagePipeline::Static { original, resized } => {
                let original = original.expect("JPEGはimg-parts対応");
                assert_eq!(original.width, 4, "Orientation適用後の論理幅");
                assert_eq!(original.height, 6, "Orientation適用後の論理高さ");
                assert_eq!(resized.width, 4);
                assert_eq!(resized.height, 6);

                // 画素は無劣化（物理ピクセルは元のまま6x4）
                let decoded = image::load_from_memory(&original.data).unwrap();
                assert_eq!((decoded.width(), decoded.height()), (6, 4));
            }
            ImagePipeline::AnimatedPassthrough(_) => panic!("静止画のはず"),
        }
    }

    /// 圧縮が効きにくい擬似乱数ノイズのPNG。
    fn noise_png(width: u32, height: u32) -> Vec<u8> {
        let mut state = 0x2545F491u32;
        let mut raw = Vec::with_capacity((width * height * 3) as usize);
        for _ in 0..width * height * 3 {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            raw.push((state >> 24) as u8);
        }
        let img = image::RgbImage::from_raw(width, height, raw).unwrap();
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .unwrap();
        out
    }

    fn resized_of(pipeline: ImagePipeline) -> ProcessedImage {
        match pipeline {
            ImagePipeline::Static { resized, .. } => resized,
            ImagePipeline::AnimatedPassthrough(_) => panic!("静止画のはず"),
        }
    }

    #[test]
    fn post_image_over_limit_becomes_lossy_webp_within_limit() {
        let data = noise_png(256, 256);
        let limit = 40_000;
        let lossless =
            resized_of(prepare_image_with_limit(&data, MediaKind::Post, usize::MAX).unwrap());
        assert!(lossless.data.len() > limit, "前提: ロスレスは上限超え");

        let resized = resized_of(prepare_image_with_limit(&data, MediaKind::Post, limit).unwrap());
        assert!(resized.data.len() <= limit);
        assert_eq!(resized.size as usize, resized.data.len());
        let decoded = image::load_from_memory(&resized.data).unwrap();
        assert_eq!(
            (decoded.width(), decoded.height()),
            (resized.width, resized.height)
        );
    }

    #[test]
    fn post_image_shrinks_dimensions_when_no_quality_fits() {
        let data = noise_png(256, 256);
        let limit = 3_000;
        let resized = resized_of(prepare_image_with_limit(&data, MediaKind::Post, limit).unwrap());
        assert!(resized.data.len() <= limit);
        assert!(resized.width < 256 && resized.height < 256);
    }

    #[test]
    fn post_image_within_limit_stays_lossless() {
        let data = noise_png(16, 16);
        let resized =
            resized_of(prepare_image_with_limit(&data, MediaKind::Post, 1_000_000).unwrap());
        let lossless =
            resized_of(prepare_image_with_limit(&data, MediaKind::Post, usize::MAX).unwrap());
        assert_eq!(resized.sha256, lossless.sha256);
    }

    #[test]
    fn post_image_keeps_lossless_when_original_fits_the_limit() {
        // ロスレスWebPは上限超えだが、オリジナル(Exif整理済み)が上限内なら lossy にしない。
        let data = {
            let decoded = image::load_from_memory(&noise_png(128, 128)).unwrap();
            let mut out = Vec::new();
            decoded
                .write_to(&mut Cursor::new(&mut out), ImageFormat::Jpeg)
                .unwrap();
            out
        };
        let ImagePipeline::Static { original, resized } =
            prepare_image_with_limit(&data, MediaKind::Post, usize::MAX).unwrap()
        else {
            panic!("静止画のはず")
        };
        let original_len = original.expect("JPEGはimg-parts対応").data.len();
        assert!(
            resized.data.len() > original_len,
            "前提: ロスレスWebPの方が大きい"
        );
        let limited =
            resized_of(prepare_image_with_limit(&data, MediaKind::Post, original_len).unwrap());
        assert_eq!(limited.sha256, resized.sha256);
    }
}
