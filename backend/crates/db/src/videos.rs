//! Video query module.

use uuid::Uuid;

use crate::pool::Pool;
use domain::{DurationFilter, SearchSort, UploadDateFilter, Video, VideoCreate, VideoStatus, VideoVisibility};

use sqlx::FromRow;

#[derive(Debug, Clone, FromRow)]
pub struct VideoRow {
    pub id: Uuid,
    pub channel_id: Uuid,
    pub title: String,
    pub description: Option<String>,
    pub thumbnail_url: Option<String>,
    pub object_key: String,
    pub tags: Vec<String>,
    pub status: String,
    pub visibility: String,
    pub duration_secs: Option<i32>,
    pub file_size: Option<i64>,
    pub view_count: i64,
    pub like_count: i64,
    pub dislike_count: i64,
    pub published_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Scheduled publish time (NULL = not scheduled).
    pub publish_at: Option<chrono::DateTime<chrono::Utc>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Multi-quality transcode variants (worker-written), e.g.
    /// `[{"quality":"1080p",...,"objectKey":"videos/<id>_1080p.mp4"}]`.
    pub streams: Option<serde_json::Value>,
    pub is_short: bool,
    /// 18+ content flag (owner-set).
    pub age_restricted: bool,
}

fn status_to_enum(s: &str) -> VideoStatus {
    match s {
        "processing" => VideoStatus::Processing,
        "ready" => VideoStatus::Ready,
        "failed" => VideoStatus::Failed,
        _ => VideoStatus::Pending,
    }
}

fn enum_to_str(s: VideoStatus) -> &'static str {
    match s {
        VideoStatus::Pending => "pending",
        VideoStatus::Processing => "processing",
        VideoStatus::Ready => "ready",
        VideoStatus::Failed => "failed",
    }
}

fn visibility_to_enum(s: &str) -> VideoVisibility {
    VideoVisibility::parse(s).unwrap_or(VideoVisibility::Public)
}

impl From<VideoRow> for Video {
    fn from(r: VideoRow) -> Self {
        Video {
            id: r.id,
            channel_id: r.channel_id,
            title: r.title,
            description: r.description,
            thumbnail_url: r.thumbnail_url,
            object_key: r.object_key,
            tags: r.tags,
            status: status_to_enum(&r.status),
            visibility: visibility_to_enum(&r.visibility),
            duration_secs: r.duration_secs,
            file_size: r.file_size,
            view_count: r.view_count,
            like_count: r.like_count,
            dislike_count: r.dislike_count,
            published_at: r.published_at,
            publish_at: r.publish_at,
            created_at: r.created_at,
            is_short: r.is_short,
            age_restricted: r.age_restricted,
        }
    }
}

/// Create a processing video row (upload completed, awaiting transcode).
pub async fn create(pool: &Pool, req: &VideoCreate) -> Result<VideoRow, sqlx::Error> {
    let visibility = req.visibility.as_str();
    sqlx::query_as(
        r#"
          INSERT INTO videos (channel_id, title, description, object_key, tags, status, visibility, publish_at, is_short)
          VALUES ($1, $2, $3, $4, $5, 'processing', $6, $7, $8)
          RETURNING *
          "#,
     )
     .bind(req.channel_id)
     .bind(req.title.as_str())
     .bind(req.description.as_deref())
     .bind(req.object_key.as_str())
     .bind(&req.tags)
     .bind(visibility)
     .bind(req.publish_at)
     .bind(req.is_short)
    .fetch_one(pool)
    .await
}

/// Owner edit: persist any provided fields (title / description / tags /
/// visibility). Returns the updated row.
pub async fn update(
    pool: &Pool,
    id: Uuid,
    title: Option<&str>,
    description: Option<&str>,
    tags: Option<&[String]>,
    visibility: Option<&str>,
    publish_at: Option<Option<chrono::DateTime<chrono::Utc>>>,
    age_restricted: Option<bool>,
) -> Result<Option<VideoRow>, sqlx::Error> {
    // publish_at: None = leave unchanged, Some(None) = clear the schedule,
    // Some(Some(t)) = set a new schedule.
    let new_schedule = publish_at.as_ref().and_then(|v| *v);
    sqlx::query_as(
        r#"
        UPDATE videos SET
            title = COALESCE($2, title),
            description = CASE WHEN $3::TEXT IS NULL THEN description ELSE $3 END,
            tags = COALESCE($4, tags),
            visibility = COALESCE($5, visibility),
            publish_at = CASE WHEN $6::bool THEN $7::timestamptz ELSE publish_at END,
            age_restricted = COALESCE($8, age_restricted)
        WHERE id = $1
        RETURNING *
        "#,
    )
    .bind(id)
    .bind(title)
    .bind(description)
    .bind(tags)
    .bind(visibility)
    .bind(publish_at.is_some())
    .bind(new_schedule)
    .bind(age_restricted)
    .fetch_optional(pool)
    .await
}

/// Delete a video row. Returns the deleted row (for the API response).
pub async fn delete(pool: &Pool, id: Uuid) -> Result<Option<VideoRow>, sqlx::Error> {
    sqlx::query_as(r#"DELETE FROM videos WHERE id = $1 RETURNING *"#)
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn find_by_id(pool: &Pool, id: Uuid) -> Result<Option<VideoRow>, sqlx::Error> {
    sqlx::query_as(r#"SELECT * FROM videos WHERE id = $1"#)
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Fetch multiple videos by id (for batch-joining, e.g. the home feed).
pub async fn find_by_id_all(
    pool: &Pool,
    ids: &[Uuid],
) -> Result<Vec<VideoRow>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = (1..=ids.len())
        .map(|i| format!("${i}"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        r#"SELECT * FROM videos WHERE id = ANY(ARRAY[{}])"#,
        placeholders
    );
    // Audited: only `$n` placeholders are interpolated; ids are bound.
    let mut q = sqlx::query_as(sqlx::AssertSqlSafe(sql));
    for id in ids {
        q = q.bind(*id);
    }
    q.fetch_all(pool).await
}

/// A video row still in `processing` (worker startup-recovery input).
#[derive(Debug, Clone, FromRow)]
pub struct ProcessingVideo {
    pub id: Uuid,
    pub object_key: String,
}

/// All videos still in `processing`.
///
/// Worker startup recovery uses this: a job is consumed (BRPOP) from the
/// Redis list the moment a worker picks it up, so if that worker instance
/// dies mid-pipeline the message is gone and the row would stay
/// `processing` forever. Re-enqueueing these rows on startup fixes that.
pub async fn find_processing(pool: &Pool) -> Result<Vec<ProcessingVideo>, sqlx::Error> {
    sqlx::query_as(
        r#"SELECT id, object_key FROM videos WHERE status = 'processing'"#,
    )
    .fetch_all(pool)
    .await
}

/// Worker finalization: set status, duration, size, thumbnail, publish time,
/// the multi-quality `streams` array, and (optionally) the canonical
/// `object_key` (the worker points it at the top-quality transcode output).
pub async fn finalize(
    pool: &Pool,
    id: Uuid,
    status: VideoStatus,
    duration_secs: Option<i32>,
    file_size: Option<i64>,
    thumbnail_url: Option<&str>,
    streams: Option<&serde_json::Value>,
    object_key: Option<&str>,
) -> Result<Option<VideoRow>, sqlx::Error> {
    let status_str = enum_to_str(status);
    sqlx::query_as(
        r#"
        UPDATE videos SET
            status = $2,
            duration_secs = $3,
            file_size = $4,
            thumbnail_url = COALESCE($5, thumbnail_url),
            streams = COALESCE($6, streams),
            object_key = COALESCE($7, object_key),
             published_at = CASE WHEN $2 = 'ready' AND published_at IS NULL
                 THEN CASE WHEN publish_at IS NOT NULL AND publish_at > now() THEN NULL
                           ELSE COALESCE(publish_at, now()) END
                 ELSE published_at END
        WHERE id = $1
        RETURNING *
        "#,
    )
    .bind(id)
    .bind(status_str)
    .bind(duration_secs)
    .bind(file_size)
    .bind(thumbnail_url)
    .bind(streams)
    .bind(object_key)
    .fetch_optional(pool)
    .await
}

/// Increment view count (atomic).
pub async fn increment_views(pool: &Pool, id: Uuid) -> Result<Option<VideoRow>, sqlx::Error> {
    sqlx::query_as(
        r#"
        UPDATE videos SET view_count = view_count + 1 WHERE id = $1
        RETURNING *
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// Ordering for public video listings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VideoSort {
    /// Newest first (default).
    #[default]
    Newest,
    /// Trending: most views/likes, newest as tiebreak.
    Trending,
}

impl VideoSort {
    /// Parse a query-string value ("newest" | "trending"); unknown -> default.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "trending" => Self::Trending,
            _ => Self::Newest,
        }
    }
}

/// Public listing: ready videos, paginated, ordered by `sort`.
pub async fn list_public(
    pool: &Pool,
    limit: i64,
    offset: i64,
    sort: VideoSort,
) -> Result<Vec<VideoRow>, sqlx::Error> {
    let order_by = match sort {
        VideoSort::Newest => {
            "published_at DESC NULLS LAST, created_at DESC"
        }
        VideoSort::Trending => {
            "view_count DESC, like_count DESC, published_at DESC NULLS LAST, created_at DESC"
        }
    };
    let sql = format!(
        r#"SELECT * FROM videos
         WHERE status = 'ready' AND visibility = 'public'
           AND published_at IS NOT NULL AND published_at <= now()
        ORDER BY {order_by}
        LIMIT $1 OFFSET $2"#
    );
    // Audited: `order_by` is one of two fixed literals; limit/offset are bound.
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
}
/// One row of the Shorts feed: a ready public short + its channel name/avatar.
#[derive(Debug, FromRow, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortFeedRow {
    pub id: Uuid,
    pub title: String,
    pub thumbnail_url: Option<String>,
    pub duration_secs: Option<i32>,
    pub view_count: i64,
    pub like_count: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub channel_id: Uuid,
    pub channel_name: String,
    pub channel_avatar_url: Option<String>,
}

/// Shorts feed: ready, public, is_short videos, newest first, with channel
/// info. `hide_age_restricted` drops 18+ videos for viewers who have not
/// verified their age (a shorts feed cannot show an unplayable card); the
/// channel owner of a video is never gated on their own content.
pub async fn list_shorts(
    pool: &Pool,
    limit: i64,
    hide_age_restricted: bool,
    owner_user_id: Option<Uuid>,
) -> Result<Vec<ShortFeedRow>, sqlx::Error> {
    sqlx::query_as(
        r#"
        SELECT v.id, v.title, v.thumbnail_url, v.duration_secs, v.view_count, v.like_count, v.created_at,
               c.id AS channel_id, c.name AS channel_name, u.avatar_url AS channel_avatar_url
        FROM videos v
        JOIN channels c ON c.id = v.channel_id
        JOIN users u ON u.id = c.user_id
        WHERE v.is_short = true AND v.status = 'ready' AND v.visibility = 'public'
          AND v.published_at IS NOT NULL AND v.published_at <= now()
          AND ($2::bool = false OR NOT v.age_restricted OR c.user_id = $3::uuid)
        ORDER BY v.published_at DESC NULLS LAST, v.created_at DESC
        LIMIT $1
        "#,
    )
    .bind(limit)
    .bind(hide_age_restricted)
    .bind(owner_user_id)
    .fetch_all(pool)
    .await
}


/// Ready-video count + total views for one channel (channel About tab).
pub async fn count_and_views_for_channel(
    pool: &Pool,
    channel_id: Uuid,
) -> Result<(i64, i64), sqlx::Error> {
    let (n, views) = sqlx::query_as("
        SELECT COUNT(*), COALESCE(SUM(view_count), 0)::BIGINT
        FROM videos WHERE channel_id = $1 AND status = 'ready' AND visibility = 'public'
          AND published_at IS NOT NULL AND published_at <= now()")
        .bind(channel_id)
        .fetch_one(pool)
        .await?;
    Ok((n, views))
}

/// Ready videos for one channel.
pub async fn list_for_channel(
    pool: &Pool,
    channel_id: Uuid,
    limit: i64,
    offset: i64,
) -> Result<Vec<VideoRow>, sqlx::Error> {
    sqlx::query_as(
        r#"
        SELECT * FROM videos
         WHERE channel_id = $1 AND status = 'ready' AND visibility = 'public'
           AND published_at IS NOT NULL AND published_at <= now()
        ORDER BY published_at DESC NULLS LAST, created_at DESC
        LIMIT $2 OFFSET $3
        "#,
    )
    .bind(channel_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
}

/// All videos for one channel (every status) — used by the owner's
/// channel-management (studio) view. Newest first.
pub async fn list_for_channel_all(
    pool: &Pool,
    channel_id: Uuid,
    limit: i64,
    offset: i64,
) -> Result<Vec<VideoRow>, sqlx::Error> {
    sqlx::query_as(
        r#"
        SELECT * FROM videos
        WHERE channel_id = $1
        ORDER BY published_at DESC NULLS LAST, created_at DESC
        LIMIT $2 OFFSET $3
        "#
    )
    .bind(channel_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
}

/// Full-text search over title/description (ready videos only).
pub async fn search(
    pool: &Pool,
    query: &str,
    limit: i64,
    sort: SearchSort,
    duration: DurationFilter,
    upload_date: UploadDateFilter,
) -> Result<Vec<VideoRow>, sqlx::Error> {
    let mut where_clauses: Vec<String> = vec![
        "status = 'ready'".into(),
        "visibility = 'public'".into(),
        "published_at IS NOT NULL AND published_at <= now()".into(),
        "search_vector @@ plainto_tsquery('english', $1)".into(),
    ];
    match duration {
        DurationFilter::Short => where_clauses.push("duration_secs < 240".into()),
        DurationFilter::Medium => {
            where_clauses.push("duration_secs >= 240 AND duration_secs <= 1200".into())
        }
        DurationFilter::Long => where_clauses.push("duration_secs > 1200".into()),
        DurationFilter::Any => {}
    }
    let interval = match upload_date {
        UploadDateFilter::Hour => Some("1 hour"),
        UploadDateFilter::Day => Some("1 day"),
        UploadDateFilter::Week => Some("7 days"),
        UploadDateFilter::Month => Some("30 days"),
        UploadDateFilter::Year => Some("365 days"),
        UploadDateFilter::Any => None,
    };
    if let Some(iv) = interval {
        where_clauses.push(format!("published_at >= now() - interval '{iv}'"));
    }
    let order = match sort {
        SearchSort::Relevance => "ts_rank(search_vector, plainto_tsquery('english', $1)) DESC",
        SearchSort::Date => "published_at DESC",
        SearchSort::Views => "view_count DESC, published_at DESC",
    };
    let sql = format!(
        "SELECT * FROM videos WHERE {} ORDER BY {} LIMIT $2",
        where_clauses.join(" AND "),
        order
    );
    // Audited: WHERE/ORDER fragments and the interval are fixed literals chosen by enum;
    // the user query and limit are bound ($1/$2).
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(query)
        .bind(limit)
        .fetch_all(pool)
        .await
}

/// Used by the personalized home feed for the no-history / anonymous case and
/// as the candidate pool when scoring.
pub async fn trending_recent(
    pool: &Pool,
    limit: i64,
) -> Result<Vec<VideoRow>, sqlx::Error> {
    sqlx::query_as(
        r#"
        SELECT * FROM videos
        WHERE status = 'ready' AND visibility = 'public'
           AND published_at IS NOT NULL AND published_at <= now()
          AND published_at >= now() - interval '7 days'
        ORDER BY view_count DESC, created_at DESC
        LIMIT $1
        "#,
    )
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Related videos: same channel OR sharing at least one tag, live only,
/// excluding the given video, ordered by views.
pub async fn find_related(
    pool: &Pool,
    exclude_id: Uuid,
    limit: i64,
) -> Result<Vec<VideoRow>, sqlx::Error> {
    sqlx::query_as(
        r#"
        SELECT * FROM videos
        WHERE id != $1
          AND status = 'ready'
           AND visibility = 'public'
           AND published_at IS NOT NULL AND published_at <= now()
          AND (
              channel_id = (SELECT channel_id FROM videos WHERE id = $1)
              OR tags && (SELECT tags FROM videos WHERE id = $1)
          )
        ORDER BY view_count DESC, published_at DESC NULLS LAST, created_at DESC
        LIMIT $2
        "#,
    )
    .bind(exclude_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Release every scheduled video whose time has arrived (worker schedule
/// tick): published_at becomes the scheduled time. Returns rows released.
pub async fn release_due(pool: &Pool) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE videos SET published_at = publish_at
        WHERE status = 'ready'
          AND publish_at IS NOT NULL
          AND publish_at <= now()
          AND published_at IS NULL
        "#,
    )
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

/// Publish a ready video right now (cancel its schedule).
pub async fn publish_now(pool: &Pool, id: Uuid) -> Result<Option<VideoRow>, sqlx::Error> {
    sqlx::query_as(
        r#"
        UPDATE videos SET
            publish_at = NULL,
            published_at = COALESCE(published_at, now())
        WHERE id = $1 AND status = 'ready' AND published_at IS NULL
        RETURNING *
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}