use std::io::Cursor;

use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderValue, Response, StatusCode},
};
use image::{imageops::FilterType, DynamicImage, ImageFormat};

use super::media_proxy::fetch_validated;
use crate::error::ApiError;
use crate::AppState;

/// `GET /api/site-icon/:sha256/:size`
///
/// サイトアイコン（`site_settings.site_icon_sha256`）を favicon/PWAアイコン用の
/// 指定サイズPNGにリサイズして返す。URLがsha256を含むcontent-addressableな形式のため
/// `Cache-Control: immutable` を付与できる。
///
/// アニメーション画像（GIF/APNG/WebPアニメ）は管理者が意図した演出とみなし、
/// リサイズせず元バイト列のまま返す（`image` crateはアニメーションPNG/WebPの
/// 書き出しに対応していないため、リサイズ自体もできない）。
pub async fn site_icon(
    State(state): State<AppState>,
    Path((sha256, size)): Path<(String, String)>,
) -> Result<Response<Body>, ApiError> {
    let size: u32 = size
        .trim_end_matches(".png")
        .parse()
        .ok()
        .filter(|&n| n > 0 && n <= 1024)
        .ok_or(ApiError::BadRequest("INVALID_SITE_ICON_SIZE".to_string()))?;

    let resolved = state
        .media_files
        .resolve_public_by_sha256(&sha256)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .ok_or(ApiError::NotFound("SITE_ICON_NOT_FOUND"))?;

    let (bytes, content_type) = fetch_validated(&resolved.url, &["image/"]).await?;

    let body = if resolved.is_animated_image {
        bytes.to_vec()
    } else {
        let img = image::load_from_memory(&bytes).map_err(|e| ApiError::Internal(e.to_string()))?;
        encode_png(&img, size).map_err(|e| ApiError::Internal(e.to_string()))?
    };
    let content_type = if resolved.is_animated_image {
        content_type
    } else {
        "image/png".to_string()
    };

    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&content_type)
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    Ok(response)
}

fn encode_png(img: &DynamicImage, size: u32) -> Result<Vec<u8>, image::ImageError> {
    let resized = img.resize_exact(size, size, FilterType::Lanczos3);
    let mut bytes = Cursor::new(Vec::new());
    resized.write_to(&mut bytes, ImageFormat::Png)?;
    Ok(bytes.into_inner())
}

/// apple-touch-icon の一辺。iPhone/iPad の標準サイズ。
const APPLE_TOUCH_ICON_SIZE: u32 = 180;

/// `GET /api/apple-touch-icon.png`
///
/// iOS/iPadOS の「ホーム画面に追加」用アイコン。iOS はマニフェストの `icons` を当てにできず
/// `<link rel="apple-touch-icon">` を使うが、透過部分を黒で塗りつぶすため、
/// `site_color` と白を等分に混ぜた不透明な背景に重ねて返す。
/// URL がサイトアイコンの sha256 を含まないのでキャッシュは短くする（設定変更に追従するため）。
pub async fn apple_touch_icon(State(state): State<AppState>) -> Result<Response<Body>, ApiError> {
    let settings = state.site_settings.get_all().await.unwrap_or_default();
    let sha256 = settings
        .get("site_icon_sha256")
        .cloned()
        .unwrap_or_default();
    if sha256.is_empty() {
        return Err(ApiError::NotFound("SITE_ICON_NOT_FOUND"));
    }
    let background = blend_with_white(settings.get("site_color").map(String::as_str).unwrap_or(""));

    let resolved = state
        .media_files
        .resolve_public_by_sha256(&sha256)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .ok_or(ApiError::NotFound("SITE_ICON_NOT_FOUND"))?;
    let (bytes, _) = fetch_validated(&resolved.url, &["image/"]).await?;
    let img = image::load_from_memory(&bytes).map_err(|e| ApiError::Internal(e.to_string()))?;
    let body = encode_on_background(&img, APPLE_TOUCH_ICON_SIZE, background)
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    let mut response = Response::new(Body::from(body));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    Ok(response)
}

/// `#rrggbb` を白と等分に混ぜた色。解釈できなければ白。
fn blend_with_white(color: &str) -> [u8; 3] {
    let hex = color.trim().trim_start_matches('#');
    if hex.len() != 6 || !hex.is_ascii() {
        return [255, 255, 255];
    }
    let channel = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    match (channel(0), channel(2), channel(4)) {
        (Some(r), Some(g), Some(b)) => [r, g, b].map(|c| ((u16::from(c) + 255) / 2) as u8),
        _ => [255, 255, 255],
    }
}

fn encode_on_background(
    img: &DynamicImage,
    size: u32,
    background: [u8; 3],
) -> Result<Vec<u8>, image::ImageError> {
    let icon = img
        .resize_exact(size, size, FilterType::Lanczos3)
        .to_rgba8();
    let mut canvas = image::RgbaImage::from_pixel(
        size,
        size,
        image::Rgba([background[0], background[1], background[2], 255]),
    );
    image::imageops::overlay(&mut canvas, &icon, 0, 0);
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(canvas).write_to(&mut bytes, ImageFormat::Png)?;
    Ok(bytes.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blends_site_color_with_white() {
        assert_eq!(blend_with_white("#2563eb"), [146, 177, 245]);
        assert_eq!(blend_with_white("#000000"), [127, 127, 127]);
    }

    #[test]
    fn falls_back_to_white_for_unparsable_color() {
        assert_eq!(blend_with_white(""), [255, 255, 255]);
        assert_eq!(blend_with_white("red"), [255, 255, 255]);
        assert_eq!(blend_with_white("#12345"), [255, 255, 255]);
    }
}
