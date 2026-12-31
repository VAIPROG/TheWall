//! GET /api/v3/templates/{id}/png
//! GET /api/v3/templates/{id}/preview?size=64|128|256&layer=0
//!
//! Public-ish endpoints (auth required, visibility restricted) that render a
//! single layer from a stored the-wall-dev/2 document as a real image. Used by
//! third-party consumers such as Charity, which cannot embed data: URLs and has
//! no native `scale` field — the served PNG is pre-scaled to the layer's
//! requested on-canvas size.

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use image::{GenericImageView, ImageReader, RgbaImage};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Cursor;
use uuid::Uuid;

use crate::AppState;

use super::access::TemplateAccess;

use super::export::load_visible;

#[derive(Debug, Deserialize)]
pub struct PngQuery {
    pub layer: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct PreviewQuery {
    pub size: Option<u32>,
    pub layer: Option<usize>,
}

fn validate_size(size: Option<u32>) -> Result<u32, ()> {
    match size.unwrap_or(128) {
        s @ (64 | 128 | 256) => Ok(s),
        _ => Err(()),
    }
}

/// Decode a data:image/...;base64 URL into raw bytes.
fn decode_data_url(url: &str) -> Option<Vec<u8>> {
    let rest = url.strip_prefix("data:image/")?;
    let b64 = rest.split_once(',')?.1;
    if b64.len() > MAX_SOURCE_BYTES.div_ceil(3) * 4 {
        return None;
    }
    BASE64
        .decode(b64)
        .ok()
        .filter(|v| v.len() <= MAX_SOURCE_BYTES)
}

/// Load the first usable image source for a layer. Accepts both data URLs and
/// remote HTTP(S) URLs. For remote URLs we fetch with a short timeout.
async fn load_source_bytes(source: &str) -> Result<Vec<u8>, String> {
    if source.starts_with("data:image/") {
        return decode_data_url(source).ok_or_else(|| "failed to decode data URL".to_string());
    }

    if source.starts_with("http://") || source.starts_with("https://") {
        // SSRF guard: `source` comes from a user-supplied template document, so
        // resolve the host and refuse to fetch anything that resolves to a
        // non-public (loopback/private/link-local/unspecified) address.
        guard_public_url(source).await?;
        static CLIENT: std::sync::LazyLock<Result<reqwest::Client, reqwest::Error>> =
            std::sync::LazyLock::new(|| {
                reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(10))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
            });
        let mut response = CLIENT
            .as_ref()
            .map_err(|_| "image client unavailable")?
            .get(source)
            .send()
            .await
            .map_err(|_| "image download failed")?;
        if !response.status().is_success() {
            return Err(format!("image server returned {}", response.status()));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| "image read failed")? {
            if bytes.len() + chunk.len() > MAX_SOURCE_BYTES {
                return Err("image exceeds download budget".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(bytes);
    }

    Err("unsupported image source scheme".into())
}

/// Reject URLs whose host resolves to a non-public IP, to prevent server-side
/// request forgery via user-controlled template image sources.
async fn guard_public_url(source: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(source).map_err(|e| format!("bad url: {e}"))?;
    let host = url
        .host_str()
        .ok_or_else(|| "url has no host".to_string())?;
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("resolve host: {e}"))?;
    let mut resolved = false;
    for addr in addrs {
        resolved = true;
        if is_forbidden_ip(&addr.ip()) {
            return Err("image source resolves to a non-public address".to_string());
        }
    }
    if !resolved {
        return Err("image source host did not resolve".to_string());
    }
    Ok(())
}

fn is_forbidden_ip(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.octets()[0] == 0
                // Carrier-grade NAT 100.64.0.0/10
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 0x40)
        }
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // link-local fe80::/10
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                // unique local fc00::/7
                || (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

/// Authorize before reading any image. Move only the requested layer out of
/// the document so other layers can be freed before downloads or rendering.
async fn load_layer(
    state: &AppState,
    access: &TemplateAccess,
    id: Uuid,
    index: usize,
) -> Result<(Value, Vec<u8>), StatusCode> {
    let mut layer = {
        let (_, _, _, _, mut doc, _) = load_visible(state, &access.context, id)
            .await
            .map_err(|(status, _)| status)?;
        doc.as_mut()
            .and_then(|doc| doc.get_mut("templates"))
            .and_then(|layers| layers.get_mut(index))
            .map(Value::take)
            .ok_or(StatusCode::NOT_FOUND)?
    };
    let sources = layer
        .get_mut("imageSources")
        .map(Value::take)
        .ok_or(StatusCode::NOT_FOUND)?;
    let raw = load_first_image(&sources)
        .await
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok((layer, raw))
}

// Like the extension, try sources in document order. Bound remote attempts
// independently of inline fallbacks so a dead mirror cannot hide a data URL.
async fn load_first_image(sources: &Value) -> Option<Vec<u8>> {
    let mut remote_left = 3;
    for source in sources.as_array()?.iter().filter_map(Value::as_str) {
        if !source.starts_with("data:image/") {
            if remote_left == 0 || !source.starts_with("http") {
                continue;
            }
            remote_left -= 1;
        }
        if let Ok(bytes) = load_source_bytes(source).await {
            if image::guess_format(&bytes).is_ok() {
                return Some(bytes);
            }
        }
    }
    None
}

fn scale_value(layer: &Value) -> f64 {
    layer.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0)
}

// ---------------------------------------------------------------------------
// Sprite-sheet animation
//
// Slicing + timing math is ported verbatim from the frontend authority
// (src/formats/shared/sprite-sheet.ts). Do not "improve" the arithmetic here
// without also updating that module and its parity test.
// ---------------------------------------------------------------------------

/// Hard caps so a hostile document can't spin up a giant encode job.
const MAX_SOURCE_BYTES: usize = 32 * 1024 * 1024;
const MAX_ANIM_FRAMES: usize = 256;
const MAX_FRAME_SIDE: u32 = 512;

/// Physical sheet layout for one animated layer.
struct AnimSheet {
    frame_width: u32,
    frame_height: u32,
    frame_count: usize,
    layout: String, // "line" | "grid"
    order: String,  // "row" | "column" | "serpentine"
}

/// Per-frame override: custom timing, skip flag, and optional replacement image.
struct FrameOverride {
    duration_ms: Option<u32>,
    skip: bool,
    image_sources: Vec<String>,
}

/// Parse `layer.animation.sheet` into an `AnimSheet`, or `None` when the layer
/// is static (no animation block, or a malformed one).
fn parse_anim_sheet(layer: &Value) -> Option<AnimSheet> {
    let sheet = layer.get("animation")?.get("sheet")?;
    let frame_width = u32::try_from(sheet.get("frameWidth")?.as_u64()?).ok()?;
    let frame_height = u32::try_from(sheet.get("frameHeight")?.as_u64()?).ok()?;
    let frame_count = sheet.get("frameCount")?.as_u64()? as usize;
    if frame_width == 0 || frame_height == 0 || frame_count == 0 {
        return None;
    }
    Some(AnimSheet {
        frame_width,
        frame_height,
        frame_count,
        layout: sheet
            .get("layout")
            .and_then(|v| v.as_str())
            .unwrap_or("grid")
            .to_string(),
        order: sheet
            .get("order")
            .and_then(|v| v.as_str())
            .unwrap_or("row")
            .to_string(),
    })
}

/// Default per-frame duration (ms) for the layer, floored at 1.
fn default_frame_ms(layer: &Value) -> u32 {
    layer
        .get("animation")
        .and_then(|a| a.get("timing"))
        .and_then(|t| t.get("defaultFrameMs"))
        .and_then(|v| v.as_f64())
        .map(|d| d.max(1.0) as u32)
        .unwrap_or(1000)
}

/// Whether the timeline loops (defaults to true — the common case).
fn is_looping(layer: &Value) -> bool {
    layer
        .get("animation")
        .and_then(|a| a.get("timing"))
        .and_then(|t| t.get("looping"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// Collect per-frame overrides keyed by frame index.
fn parse_overrides(layer: &Value) -> HashMap<usize, FrameOverride> {
    let mut map = HashMap::new();
    let frames = layer
        .get("animation")
        .and_then(|a| a.get("timing"))
        .and_then(|t| t.get("frames"))
        .and_then(|v| v.as_array());
    if let Some(frames) = frames {
        for f in frames {
            let Some(index) = f.get("index").and_then(|v| v.as_u64()) else {
                continue;
            };
            let image_sources = f
                .get("imageSources")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| s.as_str().map(|s| s.to_string()))
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            map.insert(
                index as usize,
                FrameOverride {
                    duration_ms: f
                        .get("durationMs")
                        .and_then(|v| v.as_f64())
                        .map(|d| d.max(1.0) as u32),
                    skip: f.get("skip").and_then(|v| v.as_bool()).unwrap_or(false),
                    image_sources,
                },
            );
        }
    }
    map
}

/// Play-order timeline with skips removed and per-frame durations resolved.
/// Ported from `normalizeTiming` — returns `(frame_index, delay_ms)` pairs.
fn normalize_timing(
    sheet: &AnimSheet,
    default_ms: u32,
    overrides: &HashMap<usize, FrameOverride>,
) -> Vec<(usize, u32)> {
    let mut out = Vec::new();
    for i in 0..sheet.frame_count {
        let o = overrides.get(&i);
        if o.map(|o| o.skip).unwrap_or(false) {
            continue;
        }
        let d = o.and_then(|o| o.duration_ms).unwrap_or(default_ms);
        if d == 0 {
            continue;
        }
        out.push((i, d));
        if out.len() == MAX_ANIM_FRAMES {
            break;
        }
    }
    out
}

/// Sheet sub-rect of frame `index`, honouring layout + traversal order.
/// Ported verbatim from `frameRect` in sprite-sheet.ts.
fn frame_rect(index: usize, sheet: &AnimSheet, image_w: u32, image_h: u32) -> (u32, u32, u32, u32) {
    let fw = sheet.frame_width;
    let fh = sheet.frame_height;
    if sheet.layout == "line" {
        return (index as u32 * fw, 0, fw, fh);
    }
    let cols = ((image_w as f64 / fw as f64).round() as i64).max(1) as usize;
    let rows = ((image_h as f64 / fh as f64).round() as i64).max(1) as usize;
    let (gx, gy) = match sheet.order.as_str() {
        "column" => (index / rows, index % rows),
        "serpentine" => {
            let gy = index / cols;
            let in_row = index % cols;
            let gx = if gy % 2 == 0 {
                in_row
            } else {
                cols.saturating_sub(1).saturating_sub(in_row)
            };
            (gx, gy)
        }
        _ => (index % cols, index / cols), // row-major
    };
    (gx as u32 * fw, gy as u32 * fh, fw, fh)
}

/// Extract frame `index` from the decoded sheet as a standalone RGBA image.
/// Clamps to sheet bounds so an out-of-range grid cell yields transparency
/// rather than an error.
fn slice_frame(sheet_rgba: &RgbaImage, sheet: &AnimSheet, index: usize) -> RgbaImage {
    let (sx, sy, sw, sh) = frame_rect(index, sheet, sheet_rgba.width(), sheet_rgba.height());

    let (iw, ih) = (sheet_rgba.width(), sheet_rgba.height());
    if sx < iw && sy < ih {
        let cw = sw.min(iw - sx);
        let ch = sh.min(ih - sy);
        let crop = image::imageops::crop_imm(sheet_rgba, sx, sy, cw, ch).to_image();
        if (cw, ch) == (sw, sh) {
            return crop;
        }
        let mut frame = RgbaImage::new(sw, sh);
        image::imageops::replace(&mut frame, &crop, 0, 0);
        return frame;
    }
    RgbaImage::new(sw, sh)
}

/// Fit an RGBA frame into a `side`×`side` box (nearest-neighbour, aspect kept).
/// `None` leaves the frame at native size.
fn fit_frame(frame: RgbaImage, side: Option<u32>) -> RgbaImage {
    let target = match side {
        Some(s) => s.min(MAX_FRAME_SIDE),
        None => return clamp_side(frame),
    };
    let (w, h) = (frame.width(), frame.height());
    if w == 0 || h == 0 {
        return frame;
    }
    let factor = (target as f64 / w.max(h) as f64).min(16.0);
    let nw = ((w as f64 * factor).round() as u32).max(1);
    let nh = ((h as f64 * factor).round() as u32).max(1);
    image::imageops::resize(&frame, nw, nh, image::imageops::FilterType::Nearest)
}

/// Cap a frame's longest side at `MAX_FRAME_SIDE` so native-size renders of a
/// huge sheet stay bounded.
fn clamp_side(frame: RgbaImage) -> RgbaImage {
    let (w, h) = (frame.width(), frame.height());
    if w.max(h) <= MAX_FRAME_SIDE || w == 0 || h == 0 {
        return frame;
    }
    let factor = MAX_FRAME_SIDE as f64 / w.max(h) as f64;
    let nw = ((w as f64 * factor).round() as u32).max(1);
    let nh = ((h as f64 * factor).round() as u32).max(1);
    image::imageops::resize(&frame, nw, nh, image::imageops::FilterType::Nearest)
}

/// Encode a list of `(frame, delay_ms)` into an animated GIF. `looping` sets an
/// infinite NETSCAPE loop; otherwise the GIF plays once.
fn encode_gif(
    frames: impl IntoIterator<Item = (RgbaImage, u32)>,
    looping: bool,
) -> Result<Vec<u8>, String> {
    use image::codecs::gif::{GifEncoder, Repeat};
    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut out);
        if looping {
            encoder
                .set_repeat(Repeat::Infinite)
                .map_err(|e| format!("gif repeat: {e}"))?;
        }
        for (buf, delay_ms) in frames {
            let delay = image::Delay::from_numer_denom_ms(delay_ms.max(10), 1);
            let frame = image::Frame::from_parts(buf, 0, 0, delay);
            encoder
                .encode_frame(frame)
                .map_err(|e| format!("gif encode frame: {e}"))?;
        }
    }
    Ok(out)
}

// Keep CPU-heavy work off Tokio's async workers. The permit belongs to the
// blocking job, so cancelling an HTTP request cannot release it prematurely.
static RENDER_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

async fn render_job(job: impl FnOnce() -> Result<Response, String> + Send + 'static) -> Response {
    let Ok(permit) = RENDER_SLOTS.acquire().await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        job()
    })
    .await
    {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => {
            tracing::warn!("template render failed: {error}");
            StatusCode::UNPROCESSABLE_ENTITY.into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn decode_image(raw: &[u8]) -> Result<image::DynamicImage, String> {
    ImageReader::new(Cursor::new(raw))
        .with_guessed_format()
        .map_err(|e| format!("guess format: {e}"))?
        .decode()
        .map_err(|e| format!("decode: {e}"))
}

// Keep the intermediate frame in memory. Encoding and decoding a PNG here
// used to dominate thumbnail generation on detailed sprite sheets.
fn still_image(
    raw: &[u8],
    sheet: Option<&AnimSheet>,
    scale: f64,
) -> Result<image::DynamicImage, String> {
    let mut img = decode_image(raw)?;
    if let Some(sheet) = sheet {
        check_pixels(sheet.frame_width, sheet.frame_height)?;
        img = image::DynamicImage::ImageRgba8(slice_frame(&img.into_rgba8(), sheet, 0));
    }
    if (scale - 1.0).abs() > 1e-6 {
        let factor = scale.clamp(0.1, 16.0);
        let w = (img.width() as f64 * factor).round() as u32;
        let h = (img.height() as f64 * factor).round() as u32;
        if w > 0 && h > 0 && (w != img.width() || h != img.height()) {
            check_pixels(w, h)?;
            img = img.resize_exact(w, h, image::imageops::FilterType::Nearest);
        }
    }
    Ok(img)
}

fn check_pixels(w: u32, h: u32) -> Result<(), String> {
    // Allow a full 6000×4200 board while bounding scaled output allocations.
    if u64::from(w) * u64::from(h) > 32 * 1024 * 1024 {
        return Err("image exceeds render budget".into());
    }
    Ok(())
}

fn gif_response(bytes: Vec<u8>) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/gif")
        .header(header::CACHE_CONTROL, "private, no-cache")
        .header(
            header::CONTENT_DISPOSITION,
            "inline; filename=\"template.gif\"",
        )
        .body(Body::from(bytes))
        .unwrap()
}

fn encode_png(img: image::DynamicImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|e| format!("png encode: {e}"))?;
    Ok(out)
}

fn png_response(bytes: Vec<u8>) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/png")
        .header(header::CACHE_CONTROL, "private, no-cache")
        .header(
            header::CONTENT_DISPOSITION,
            "inline; filename=\"template.png\"",
        )
        .body(Body::from(bytes))
        .unwrap()
}

// Compose the two nearest-neighbour lookups (wall scale, then thumbnail).
// Match image::resize's pixel-centre convention without allocating the wall.
fn preview_pixels(img: &image::DynamicImage, scale: f64, side: u32) -> RgbaImage {
    fn sample(pos: u32, from: u32, to: u32) -> u32 {
        (((pos as f32 + 0.5) * (from as f32 / to as f32)) as u32).min(from - 1)
    }
    let (w, h) = img.dimensions();
    let factor = scale.clamp(0.1, 16.0);
    let (mut sw, mut sh) = (
        (w as f64 * factor).round() as u32,
        (h as f64 * factor).round() as u32,
    );
    if sw == 0 || sh == 0 {
        (sw, sh) = (w, h);
    }
    let axis = |n, scaled| {
        (0..side)
            .map(|p| sample(sample(p, scaled, side), n, scaled))
            .collect::<Vec<_>>()
    };
    let xs = axis(w, sw);
    let ys = axis(h, sh);
    RgbaImage::from_fn(side, side, |x, y| {
        img.get_pixel(xs[x as usize], ys[y as usize])
    })
}

fn encode_webp(img: image::DynamicImage, scale: f64, side: u32) -> Result<Vec<u8>, String> {
    let rgba = preview_pixels(&img, scale, side);
    let encoder = webp::Encoder::from_rgba(&rgba, rgba.width(), rgba.height());
    Ok(encoder.encode(80.0).to_vec())
}

fn webp_response(bytes: Vec<u8>) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "image/webp")
        .header(header::CACHE_CONTROL, "private, no-cache")
        .body(Body::from(bytes))
        .unwrap()
}

/// GET /api/v3/templates/{id}/png
///
/// Render the requested layer as a PNG. If the layer has a `scale` value, the
/// output dimensions are multiplied by that factor (Charity has no native
/// scale, so the resize must happen server-side). Defaults to layer 0.
pub async fn get_png(
    access: TemplateAccess,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(q): Query<PngQuery>,
) -> Response {
    let idx = q.layer.unwrap_or(0);

    let (layer, raw) = match load_layer(&state, &access, id, idx).await {
        Ok(result) => result,
        Err(status) => return status.into_response(),
    };
    let layer = &layer;
    let sheet = parse_anim_sheet(layer);
    let scale = scale_value(layer);
    render_job(move || {
        let img = still_image(&raw, sheet.as_ref(), scale)?;
        encode_png(img).map(png_response)
    })
    .await
}

/// GET /api/v3/templates/{id}/preview?size=64|128|256&layer=0
///
/// Return a square WebP thumbnail of the requested layer. Defaults to layer 0
/// and size 128. The preview is rendered at the layer's scale so the thumbnail
/// reflects the actual on-canvas appearance.
pub async fn get_preview(
    access: TemplateAccess,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(q): Query<PreviewQuery>,
) -> Response {
    let size = match validate_size(q.size) {
        Ok(s) => s,
        Err(_) => return (StatusCode::BAD_REQUEST, "size must be 64, 128, or 256").into_response(),
    };
    let idx = q.layer.unwrap_or(0);

    let (layer, raw) = match load_layer(&state, &access, id, idx).await {
        Ok(result) => result,
        Err(status) => return status.into_response(),
    };
    let layer = &layer;
    let sheet = parse_anim_sheet(layer);
    let scale = scale_value(layer);
    render_job(move || {
        let img = still_image(&raw, sheet.as_ref(), 1.0)?;
        encode_webp(img, scale, size).map(webp_response)
    })
    .await
}

#[derive(Debug, Deserialize)]
pub struct AnimatedQuery {
    pub layer: Option<usize>,
    /// Fit each frame into `size`×`size` (nearest-neighbour). Native when absent.
    pub size: Option<u32>,
}

/// GET /api/v3/templates/{id}/animated?layer=0&size=128
///
/// Render an animated GIF of the requested layer's sprite-sheet animation,
/// honouring layout, traversal order, per-frame durations, skips, and per-frame
/// image overrides. Static layers (no animation block) fall back to a single
/// still PNG so the endpoint is always safe to point an `<img>` at.
pub async fn get_animated(
    access: TemplateAccess,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(q): Query<AnimatedQuery>,
) -> Response {
    let idx = q.layer.unwrap_or(0);

    let (layer, raw) = match load_layer(&state, &access, id, idx).await {
        Ok(result) => result,
        Err(status) => return status.into_response(),
    };
    let layer = &layer;
    let Some(sheet) = parse_anim_sheet(layer) else {
        let scale = scale_value(layer);
        return render_job(move || encode_png(still_image(&raw, None, scale)?).map(png_response))
            .await;
    };
    if check_pixels(sheet.frame_width, sheet.frame_height).is_err() {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let overrides = parse_overrides(layer);
    let timeline = normalize_timing(&sheet, default_frame_ms(layer), &overrides);
    if timeline.is_empty() {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    // Only fetch overrides for frames that will actually be rendered.
    let mut replacements = HashMap::new();
    let mut remaining = MAX_SOURCE_BYTES;
    for &(idx, _) in &timeline {
        if let Some(src) = overrides.get(&idx).and_then(|o| o.image_sources.first()) {
            if let Ok(bytes) = load_source_bytes(src).await {
                if bytes.len() > remaining {
                    return StatusCode::UNPROCESSABLE_ENTITY.into_response();
                }
                remaining -= bytes.len();
                replacements.insert(idx, bytes);
            }
        }
    }
    let looping = is_looping(layer);
    render_job(move || {
        let pixels = decode_image(&raw)?.into_rgba8();
        // The GIF encoder consumes each frame before the next is allocated.
        let frames = timeline.into_iter().map(|(idx, delay)| {
            let frame = replacements
                .remove(&idx)
                .and_then(|bytes| decode_image(&bytes).ok())
                .map(|img| {
                    img.resize_exact(
                        sheet.frame_width,
                        sheet.frame_height,
                        image::imageops::FilterType::Nearest,
                    )
                    .into_rgba8()
                })
                .unwrap_or_else(|| slice_frame(&pixels, &sheet, idx));
            (fit_frame(frame, q.size), delay)
        });
        encode_gif(frames, looping).map(gif_response)
    })
    .await
}

pub fn public_base_url(config: &crate::config::AppConfig) -> String {
    config
        .public_base_url
        .as_deref()
        .unwrap_or("https://the-wall.vai-rice.space")
        .trim_end_matches('/')
        .to_string()
}

// ---------------------------------------------------------------------------
// Tests — pin parity with the frontend sprite-sheet math
// (src/formats/shared/sprite-sheet.ts).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet(layout: &str, order: &str) -> AnimSheet {
        AnimSheet {
            frame_width: 10,
            frame_height: 8,
            frame_count: 6,
            layout: layout.to_string(),
            order: order.to_string(),
        }
    }

    #[test]
    fn frame_rect_line() {
        // line layout ignores rows; frames run along X.
        assert_eq!(frame_rect(0, &sheet("line", "row"), 60, 8), (0, 0, 10, 8));
        assert_eq!(frame_rect(2, &sheet("line", "row"), 60, 8), (20, 0, 10, 8));
    }

    #[test]
    fn frame_rect_grid_row_major() {
        // 30x16 sheet => cols 3, rows 2.
        let s = sheet("grid", "row");
        assert_eq!(frame_rect(0, &s, 30, 16), (0, 0, 10, 8));
        assert_eq!(frame_rect(4, &s, 30, 16), (10, 8, 10, 8)); // gx=1, gy=1
    }

    #[test]
    fn frame_rect_grid_column_major() {
        let s = sheet("grid", "column");
        // cols 3, rows 2. index 4 => gx=4/2=2, gy=4%2=0.
        assert_eq!(frame_rect(4, &s, 30, 16), (20, 0, 10, 8));
    }

    #[test]
    fn frame_rect_serpentine() {
        let s = sheet("grid", "serpentine");
        // cols 3. index 3 => gy=1 (odd), inRow=0, gx=cols-1-0=2.
        assert_eq!(frame_rect(3, &s, 30, 16), (20, 8, 10, 8));
        // index 4 => gy=1, inRow=1, gx=3-1-1=1.
        assert_eq!(frame_rect(4, &s, 30, 16), (10, 8, 10, 8));
    }

    #[test]
    fn normalize_timing_skips_and_overrides() {
        let s = AnimSheet {
            frame_width: 10,
            frame_height: 8,
            frame_count: 4,
            layout: "grid".into(),
            order: "row".into(),
        };
        let mut overrides = HashMap::new();
        overrides.insert(
            1,
            FrameOverride {
                duration_ms: None,
                skip: true,
                image_sources: vec![],
            },
        );
        overrides.insert(
            2,
            FrameOverride {
                duration_ms: Some(250),
                skip: false,
                image_sources: vec![],
            },
        );
        let timeline = normalize_timing(&s, 100, &overrides);
        assert_eq!(timeline, vec![(0, 100), (2, 250), (3, 100)]);
    }
    #[test]
    fn preview_matches_two_nearest_resizes() {
        use image::imageops::FilterType::Nearest;
        let img = image::DynamicImage::ImageRgba8(RgbaImage::from_fn(37, 29, |x, y| {
            image::Rgba([x as u8, y as u8, 33, ((x + y) * 3) as u8])
        }));
        for scale in [0.1_f64, 0.5, 1.0, 1.7, 4.0, 16.0] {
            let w = (37.0 * scale).round() as u32;
            let h = (29.0 * scale).round() as u32;
            let wall = img.resize_exact(w, h, Nearest);
            for side in [64, 128, 256] {
                let expected = wall.resize_exact(side, side, Nearest).into_rgba8();
                let actual = preview_pixels(&img, scale, side);
                assert!(expected == actual, "scale={scale}, side={side}");
            }
        }
    }

    #[test]
    fn still_decodes_only_frame_zero_and_preserves_alpha() {
        let pixels = RgbaImage::from_fn(20, 8, |x, _| image::Rgba([x as u8, 0, 0, 128]));
        let raw = encode_png(image::DynamicImage::ImageRgba8(pixels)).unwrap();
        let img = still_image(&raw, Some(&sheet("line", "row")), 2.0).unwrap();
        assert_eq!(img.dimensions(), (20, 16));
        assert_eq!(img.get_pixel(19, 15).0, [9, 0, 0, 128]);
        assert!(still_image(b"invalid", None, 1.0).is_err());
        assert!(check_pixels(6000, 4200).is_ok());
        assert!(check_pixels(u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn timing_limits_output_before_allocating_excess_frames() {
        let mut layout = sheet("line", "row");
        layout.frame_count = usize::MAX;
        let timeline = normalize_timing(&layout, 40, &HashMap::new());
        assert_eq!(timeline.len(), MAX_ANIM_FRAMES);
    }
    #[tokio::test]
    async fn falls_back_to_an_inline_image_when_first_source_is_unusable() {
        let png = encode_png(image::DynamicImage::new_rgba8(2, 2)).unwrap();
        let valid = format!("data:image/png;base64,{}", BASE64.encode(&png));
        let sources = serde_json::json!([null, "", "data:image/png;base64,AAAA", valid]);
        assert_eq!(load_first_image(&sources).await, Some(png));
        assert!(load_first_image(&serde_json::json!([])).await.is_none());
    }

    #[test]
    fn render_responses_are_never_shared_across_accounts() {
        for response in [
            png_response(vec![]),
            webp_response(vec![]),
            gif_response(vec![]),
        ] {
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                "private, no-cache"
            );
        }
    }
}
