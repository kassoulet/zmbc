//! GET /api/catalog — paginated public catalog list.
//!
//! Returns catalog entries from the `catalog_public` view with pagination.
//! Query params:
//! - `limit` (default 50, max 200)
//! - `offset` (default 0)
//! - `q` — search query (title, description, tags, groups, platforms, object_key)
//! - `tag` — exact tag match
//! - `platform` — exact platform match
//! - `status` — comma-separated statuses (default: done,validated,thumbnailed,processing)
//! - `featured` — "true" to filter featured only
//! - `visibility` — comma-separated visibilities (default: public,unlisted)

use serde::{Deserialize, Serialize};
use serde_json::json;
use worker::{D1Type, Request, Response, Result, RouteContext};

use crate::json_response;

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;

#[derive(Debug, Deserialize)]
struct CatalogQuery {
    #[serde(default = "default_limit")]
    limit: u32,
    #[serde(default)]
    offset: u32,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    featured: Option<String>,
    #[serde(default)]
    visibility: Option<String>,
}

fn default_limit() -> u32 {
    DEFAULT_LIMIT
}

#[derive(Debug, Serialize)]
struct CatalogResponse {
    entries: Vec<CatalogEntry>,
    total: u64,
    limit: u32,
    offset: u32,
    catalog_version: u64,
}

#[derive(Debug, Serialize)]
struct CatalogEntry {
    object_key: String,
    status: String,
    size: u64,
    etag: Option<String>,
    last_modified: Option<String>,
    first_seen: Option<String>,
    removed_at: Option<String>,
    frame_count: Option<u32>,
    gop_count: Option<u32>,
    moderated: bool,
    catalog_version: u64,
    id: Option<String>,
    title: String,
    description: Option<String>,
    tags: Option<Vec<String>>,
    group_name: Option<String>,
    groups: Option<Vec<String>>,
    pouet_id: Option<u64>,
    platform: Option<String>,
    platforms: Option<Vec<String>>,
    type_: Option<String>,
    release_date: Option<String>,
    release_party: Option<String>,
    compo: Option<String>,
    ranked: Option<u32>,
    rank_status: Option<String>,
    popularity: Option<f64>,
    featured: bool,
    visibility: String,
    uploader: Option<String>,
    thumbnail_gop: Option<u32>,
    thumbnail_keyframe: Option<u32>,
    thumbnail: Option<String>,
}

fn parse_json_array(s: &str) -> Option<Vec<String>> {
    if s.is_empty() {
        return None;
    }
    serde_json::from_str(s).ok()
}

fn parse_optional_u64(s: &str) -> Option<u64> {
    s.parse().ok()
}

fn parse_optional_u32(s: &str) -> Option<u32> {
    s.parse().ok()
}

fn parse_optional_f64(s: &str) -> Option<f64> {
    s.parse().ok()
}

async fn check_catalog_rate_limit(identifier: &str, env: &worker::Env) -> Result<bool> {
    let db = env.d1("ZMBC_D1")?;
    let now = (worker::js_sys::Date::now() / 1000.0) as i64;
    let minute_start = now - (now % 60);

    let action = format!("catalog:{}", identifier);

    let result = db
        .prepare(
            "INSERT INTO rate_limits (user_id, action, window_start, count)
             VALUES (?1, ?2, ?3, 1)
             ON CONFLICT(user_id, action, window_start) DO UPDATE SET count = count + 1
             RETURNING count",
        )
        .bind_refs(&[
            worker::D1Type::Text(identifier),
            worker::D1Type::Text(&action),
            worker::D1Type::Integer(minute_start as i32),
        ])?
        .first::<serde_json::Value>(None)
        .await?;

    if let Some(row) = result {
        let count = row.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
        // 60 requests per minute per IP
        return Ok(count <= 60);
    }
    Ok(true)
}

fn get_client_ip(req: &Request) -> String {
    // Try to get real IP from headers (Cloudflare sets CF-Connecting-IP)
    if let Ok(Some(ip)) = req.headers().get("CF-Connecting-IP") {
        return ip;
    }
    if let Ok(Some(ip)) = req.headers().get("X-Forwarded-For") {
        // Take first IP from comma-separated list
        return ip.split(',').next().unwrap_or("unknown").trim().to_string();
    }
    "unknown".to_string()
}

pub async fn get_catalog(req: Request, ctx: RouteContext<()>) -> Result<Response> {
    let client_ip = get_client_ip(&req);
    if !check_catalog_rate_limit(&client_ip, &ctx.env)
        .await
        .unwrap_or(false)
    {
        return json_response(
            429,
            json!({ "error": "rate limit exceeded", "retry_after": 60 }),
        );
    }

    let query_string: String = match req.query() {
        Ok(q) => q,
        Err(_) => return json_response(400, json!({ "error": "invalid query string" })),
    };

    let params: CatalogQuery = match serde_qs::from_str(&query_string) {
        Ok(p) => p,
        Err(_) => return json_response(400, json!({ "error": "invalid query parameters" })),
    };

    let limit = params.limit.clamp(1, MAX_LIMIT);
    let offset = params.offset;

    let db = match ctx.env.d1("ZMBC_D1") {
        Ok(db) => db,
        Err(_) => return json_response(500, json!({ "error": "database unavailable" })),
    };

    // Build WHERE clause - collect all bind strings first
    let mut where_parts: Vec<String> = Vec::new();
    let mut bind_strings: Vec<String> = Vec::new();

    if let Some(q) = &params.q {
        let escaped = q
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let like = format!("%{}%", escaped);
        where_parts.push(
            "(title LIKE ? ESCAPE '\\' OR description LIKE ? ESCAPE '\\' \
             OR tags LIKE ? ESCAPE '\\' OR groups LIKE ? ESCAPE '\\' \
             OR platforms LIKE ? ESCAPE '\\' OR object_key LIKE ? ESCAPE '\\')"
                .to_string(),
        );
        for _ in 0..6 {
            bind_strings.push(like.clone());
        }
    }

    if let Some(tag) = &params.tag {
        where_parts.push("(json_valid(tags) AND EXISTS (SELECT 1 FROM json_each(tags) WHERE json_each.value = ?))".to_string());
        bind_strings.push(tag.clone());
    }

    if let Some(platform) = &params.platform {
        where_parts.push("((json_valid(platforms) AND EXISTS (SELECT 1 FROM json_each(platforms) WHERE json_each.value = ?)) OR platform = ?)".to_string());
        bind_strings.push(platform.clone());
        bind_strings.push(platform.clone());
    }

    let statuses: Vec<String> = params
        .status
        .as_deref()
        .unwrap_or("done,validated,thumbnailed,processing")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if !statuses.is_empty() {
        let placeholders = statuses.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        where_parts.push(format!("status IN ({})", placeholders));
        for s in statuses {
            bind_strings.push(s);
        }
    } else {
        where_parts.push("status IN ('done','validated','thumbnailed','processing')".to_string());
    }

    if params.featured.as_deref() == Some("true") {
        where_parts.push("featured = 1".to_string());
    }

    let visibilities: Vec<String> = params
        .visibility
        .as_deref()
        .unwrap_or("public,unlisted")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if !visibilities.is_empty() {
        let placeholders = visibilities
            .iter()
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(",");
        where_parts.push(format!(
            "(visibility IS NULL OR visibility IN ({}))",
            placeholders
        ));
        for v in visibilities {
            bind_strings.push(v);
        }
    }

    let where_clause = if where_parts.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", where_parts.join(" AND "))
    };

    // Convert bind strings to D1Type
    let bind_values: Vec<D1Type> = bind_strings
        .iter()
        .map(|s| D1Type::Text(s.as_str()))
        .collect();

    // Get total count
    let count_sql = format!(
        "SELECT COUNT(*) as total FROM catalog_public{}",
        where_clause
    );
    let count_stmt = db.prepare(&count_sql);
    let count_stmt = count_stmt.bind_refs(&bind_values).unwrap();
    let count_row = match count_stmt.first::<serde_json::Value>(None).await {
        Ok(Some(row)) => row.get("total").and_then(|v| v.as_u64()).unwrap_or(0),
        Ok(None) => 0,
        Err(_) => return json_response(500, json!({ "error": "catalog count failed" })),
    };

    // Get paginated entries
    let entries_sql = format!(
        "SELECT * FROM catalog_public{} ORDER BY last_modified DESC LIMIT ? OFFSET ?",
        where_clause
    );
    let mut bind_values_with_limit = bind_values;
    bind_values_with_limit.push(D1Type::Integer(limit as i32));
    bind_values_with_limit.push(D1Type::Integer(offset as i32));

    let entries_stmt = db.prepare(&entries_sql);
    let entries_stmt = entries_stmt.bind_refs(&bind_values_with_limit).unwrap();

    let entries_rows = match entries_stmt.all().await {
        Ok(rows) => rows.results::<serde_json::Value>().unwrap_or_default(),
        Err(_) => return json_response(500, json!({ "error": "catalog query failed" })),
    };

    let mut entries = Vec::new();
    for row in entries_rows {
        let entry = CatalogEntry {
            object_key: row
                .get("object_key")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            status: row
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string(),
            size: row.get("size").and_then(|v| v.as_u64()).unwrap_or(0),
            etag: row
                .get("etag")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            last_modified: row
                .get("last_modified")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            first_seen: row
                .get("first_seen")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            removed_at: row
                .get("removed_at")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            frame_count: row
                .get("frame_count")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32),
            gop_count: row
                .get("gop_count")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32),
            moderated: row
                .get("moderated")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            catalog_version: row
                .get("catalog_version")
                .and_then(|v| v.as_u64())
                .unwrap_or(1),
            id: row
                .get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            title: row
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            description: row
                .get("description")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            tags: row
                .get("tags")
                .and_then(|v| v.as_str())
                .and_then(parse_json_array),
            group_name: row
                .get("group_name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            groups: row
                .get("groups")
                .and_then(|v| v.as_str())
                .and_then(parse_json_array),
            pouet_id: row
                .get("pouet_id")
                .and_then(|v| v.as_str())
                .and_then(parse_optional_u64),
            platform: row
                .get("platform")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            platforms: row
                .get("platforms")
                .and_then(|v| v.as_str())
                .and_then(parse_json_array),
            type_: row
                .get("type")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            release_date: row
                .get("release_date")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            release_party: row
                .get("release_party")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            compo: row
                .get("compo")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            ranked: row
                .get("ranked")
                .and_then(|v| v.as_str())
                .and_then(parse_optional_u32),
            rank_status: row
                .get("rank_status")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            popularity: row
                .get("popularity")
                .and_then(|v| v.as_str())
                .and_then(parse_optional_f64),
            featured: row
                .get("featured")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            visibility: row
                .get("visibility")
                .and_then(|v| v.as_str())
                .unwrap_or("public")
                .to_string(),
            uploader: row
                .get("uploader")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            thumbnail_gop: row
                .get("thumbnail_gop")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32),
            thumbnail_keyframe: row
                .get("thumbnail_keyframe")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32),
            thumbnail: row
                .get("thumbnail")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        };
        entries.push(entry);
    }

    // Get global catalog version (max from catalog_meta)
    let version_sql = "SELECT MAX(catalog_version) as catalog_version FROM catalog_meta";
    let version_row = match db
        .prepare(version_sql)
        .first::<serde_json::Value>(None)
        .await
    {
        Ok(Some(row)) => row
            .get("catalog_version")
            .and_then(|v| v.as_u64())
            .unwrap_or(1),
        Ok(None) => 1,
        Err(_) => 1,
    };

    let response = CatalogResponse {
        entries,
        total: count_row,
        limit,
        offset,
        catalog_version: version_row,
    };

    json_response(
        200,
        serde_json::to_value(&response).unwrap_or(json!({ "entries": [] })),
    )
}
