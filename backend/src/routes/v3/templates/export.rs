//! Export handlers for V3 templates.
//!
//! GET /api/v3/templates/{id}/wall-dev  — return the stored document JSON as-is.
//! GET /api/v3/templates/{id}/charity   — derive a Charity config from the document.
//!
//! Both use the same visibility and password checks as `read::get`.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AppState;

// ---------------------------------------------------------------------------
// Shared visibility helper
// ---------------------------------------------------------------------------

/// Load a template row restricted to the caller's access context.
/// Returns `(owner_id, scope, clan_id, author, document, version)` or a 404 error.
pub async fn load_visible(
    state: &AppState,
    access: &super::access::AccessContext,
    template_id: Uuid,
) -> Result<
    (
        Uuid,
        String,
        Option<Uuid>,
        Option<String>,
        Option<Value>,
        i32,
    ),
    (StatusCode, String),
> {
    let (row, _) = super::access::load_by_id(
        state,
        access,
        template_id,
        "user_id, scope, clan_id, author, document, version",
    )
    .await?;
    Ok(row)
}

// ---------------------------------------------------------------------------
// GET /api/v3/templates/{id}/wall-dev
// ---------------------------------------------------------------------------

/// Return the stored `document` JSONB as-is (the-wall-dev/2 format).
/// Returns 409 CONFLICT if the document column is NULL (un-backfilled legacy row).
pub async fn wall_dev(
    access: super::access::TemplateAccess,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let (_owner_id, _scope, _clan_id, _author, document, version) =
        load_visible(&state, &access.context, id).await?;

    let doc = document.ok_or_else(|| {
        (
            StatusCode::CONFLICT,
            "template not yet migrated to v2 format".to_string(),
        )
    })?;

    // ETag: "<id>-v<version>"
    let etag_value = format!("\"{}-v{}\"", id, version);

    let (resp_headers, unchanged) = super::access::conditional_headers(&headers, &etag_value);
    if unchanged {
        return Ok((StatusCode::NOT_MODIFIED, resp_headers).into_response());
    }

    Ok((StatusCode::OK, resp_headers, Json(doc)).into_response())
}

// ---------------------------------------------------------------------------
// GET /api/v3/templates/{id}/charity
// ---------------------------------------------------------------------------

/// Derive a Charity config from the stored the-wall-dev/2 document.
///
/// Projection rules (mirrors `src/formats/charity/encode.ts`):
///   Each `document.templates[]` layer → a CharityEntry:
///     { name, sources: layer.imageSources + backend /png URL, x, y }
///   If `layer.animation` is present:
///     frameWidth/frameHeight from animation.sheet
///     frameCount from animation.sheet.frameCount
///     secondsPerFrame = animation.timing.defaultFrameMs / 1000
///     startTimestamp = animation.timing.startTime / 1000
///     looping = animation.timing.looping
///
/// The backend /png URL is always injected as the first source because Charity
/// cannot consume data: URLs and has no native scale field; the /png endpoint
/// bakes the layer's scale into the rendered image.
///
/// Wrapped as:
///   { faction: "the-wall-dev export", contact: <author or "anonymous">,
///     templates: [...], whitelist: [] }
pub async fn charity(
    access: super::access::TemplateAccess,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Response, (StatusCode, String)> {
    let (_owner_id, _scope, _clan_id, author, document, _version) =
        load_visible(&state, &access.context, id).await?;

    let hide_author = super::acl::author_hidden(&document);
    let doc = document.ok_or_else(|| {
        (
            StatusCode::CONFLICT,
            "template not yet migrated to v2 format".to_string(),
        )
    })?;

    let layers = doc
        .get("templates")
        .and_then(|v| v.as_array())
        .ok_or_else(|| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "document.templates[] is missing or not an array".to_string(),
            )
        })?;

    let base_url = super::render::public_base_url(&state.config);
    let entries: Vec<Value> = layers
        .iter()
        .enumerate()
        .map(|(idx, layer)| layer_to_charity_entry(layer, id, idx, &base_url))
        .collect();

    let contact = author
        .filter(|a| !hide_author && !a.trim().is_empty())
        .unwrap_or_else(|| "anonymous".to_string());

    let config = json!({
        "faction": "the-wall-dev export",
        "contact": contact,
        "templates": entries,
        "whitelist": []
    });

    Ok((
        [(
            "cache-control",
            HeaderValue::from_static("private, no-store"),
        )],
        Json(config),
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// Projection helper
// ---------------------------------------------------------------------------

fn layer_to_charity_entry(
    layer: &Value,
    template_id: Uuid,
    layer_idx: usize,
    base_url: &str,
) -> Value {
    let name = layer
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("Untitled");
    let x = layer.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let y = layer.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);

    let mut sources = layer
        .get("imageSources")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    // Prepend the backend-rendered PNG URL so Charity always has a real image URL.
    let png_url = format!(
        "{}/api/v3/templates/{}/png?layer={}",
        base_url, template_id, layer_idx
    );
    sources.insert(0, Value::String(png_url));

    let mut entry = json!({
        "name": name,
        "sources": sources,
        "x": x,
        "y": y,
    });

    // Animation fields — only included when an animation block is present.
    if let Some(anim) = layer.get("animation") {
        let sheet = anim.get("sheet");
        let timing = anim.get("timing");

        let frame_width = sheet.and_then(|s| s.get("frameWidth")).cloned();
        let frame_height = sheet.and_then(|s| s.get("frameHeight")).cloned();
        let frame_count = sheet.and_then(|s| s.get("frameCount")).cloned();

        let seconds_per_frame = timing
            .and_then(|t| t.get("defaultFrameMs"))
            .and_then(|v| v.as_f64())
            .map(|ms| ms / 1000.0);

        let start_timestamp = timing
            .and_then(|t| t.get("startTime"))
            .and_then(|v| v.as_f64())
            .map(|ms| ms / 1000.0);

        let looping = timing.and_then(|t| t.get("looping")).cloned();

        let obj = entry.as_object_mut().expect("entry is always an object");
        if let Some(v) = frame_width {
            obj.insert("frameWidth".to_string(), v);
        }
        if let Some(v) = frame_height {
            obj.insert("frameHeight".to_string(), v);
        }
        if let Some(v) = frame_count {
            obj.insert("frameCount".to_string(), v);
        }
        if let Some(v) = seconds_per_frame {
            obj.insert("secondsPerFrame".to_string(), json!(v));
        }
        if let Some(v) = start_timestamp {
            obj.insert("startTimestamp".to_string(), json!(v));
        }
        if let Some(v) = looping {
            obj.insert("looping".to_string(), v);
        }
    }

    entry
}
