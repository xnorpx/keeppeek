use super::{Bookmark, Counts, EventKey, Query, ReviewFilter, State, to_u64};

pub(in crate::storage::catalog) async fn snapshot<Output>(
    connection: &turso::Connection,
    operation: impl std::future::Future<Output = anyhow::Result<Output>>,
) -> anyhow::Result<Output> {
    connection.execute_batch("BEGIN").await?;
    match operation.await {
        Ok(result) => {
            connection.execute_batch("COMMIT").await?;
            Ok(result)
        }
        Err(error) => {
            connection.execute_batch("ROLLBACK").await?;
            Err(error)
        }
    }
}

fn review_expression(field: &str, actor_parameter: usize) -> String {
    assert!(
        matches!(field, "reviewed" | "dismissed"),
        "unsupported workflow review field"
    );
    format!(
        "COALESCE((SELECT {field} FROM event_reviews AS review
        WHERE review.source_id = e.camera_id AND review.event_id = e.id
            AND review.principal_id = ?{actor_parameter}), 0)"
    )
}

fn bookmark_expression(actor_parameter: Option<usize>) -> String {
    let creator = actor_parameter.map_or_else(String::new, |parameter| {
        format!(" AND bookmark.created_by = ?{parameter}")
    });
    format!("EXISTS(SELECT 1 FROM event_bookmarks AS bookmark
        WHERE bookmark.source_id = e.camera_id AND bookmark.event_id = e.id AND bookmark.active = 1{creator})")
}

pub(in crate::storage::catalog) fn append_filter(
    query: Option<&Query>,
    sql: &mut String,
    params: &mut Vec<turso::Value>,
) -> anyhow::Result<()> {
    let Some(query) = query else {
        return Ok(());
    };
    super::validate_id(&query.actor_id)?;
    if query.review != ReviewFilter::Any || query.bookmarked_by_me {
        params.push(turso::Value::Text(query.actor_id.clone()));
    }
    let reviewed = review_expression("reviewed", params.len());
    let dismissed = review_expression("dismissed", params.len());
    match query.review {
        ReviewFilter::Any => {}
        ReviewFilter::Unreviewed => {
            sql.push_str(&format!(" AND {reviewed} = 0 AND {dismissed} = 0"));
        }
        ReviewFilter::Reviewed => sql.push_str(&format!(" AND {reviewed} = 1")),
        ReviewFilter::Dismissed => sql.push_str(&format!(" AND {dismissed} = 1")),
    }
    if let Some(bookmarked) = query.bookmarked {
        sql.push_str(&format!(
            " AND {} = {}",
            bookmark_expression(None),
            u8::from(bookmarked)
        ));
    }
    if query.bookmarked_by_me {
        sql.push_str(&format!(" AND {}", bookmark_expression(Some(params.len()))));
    }
    Ok(())
}

pub(in crate::storage::catalog) async fn counts(
    connection: &turso::Connection,
    query: Option<&Query>,
    from_sql: &str,
    parameters: &[turso::Value],
) -> anyhow::Result<Option<Counts>> {
    let Some(query) = query else {
        return Ok(None);
    };
    let mut params = parameters.to_vec();
    params.push(turso::Value::Text(query.actor_id.clone()));
    let actor_parameter = params.len();
    let joined_from = counts_from_clause(from_sql, actor_parameter);
    let sql = format!(
        "SELECT COUNT(*),
            COALESCE(SUM(COALESCE(review.reviewed, 0) = 0 AND COALESCE(review.dismissed, 0) = 0), 0),
            COALESCE(SUM(review.reviewed), 0), COALESCE(SUM(review.dismissed), 0),
            COALESCE(SUM(bookmark.active), 0),
            COALESCE(SUM(bookmark.active = 1 AND bookmark.created_by = ?{actor_parameter}), 0)
        {joined_from}"
    );
    let mut rows = connection
        .query(sql, turso::params_from_iter(params))
        .await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("workflow counts are missing"))?;
    Ok(Some(Counts {
        total: to_u64(row.get(0)?, "workflow total count")?,
        unreviewed: to_u64(row.get(1)?, "unreviewed count")?,
        reviewed: to_u64(row.get(2)?, "reviewed count")?,
        dismissed: to_u64(row.get(3)?, "dismissed count")?,
        bookmarked: to_u64(row.get(4)?, "bookmarked count")?,
        bookmarked_by_me: to_u64(row.get(5)?, "owned bookmark count")?,
    }))
}

pub(in crate::storage::catalog) fn counts_from_clause(
    from_sql: &str,
    actor_parameter: usize,
) -> String {
    // ponytail: Flatten CTE into direct 1:1 LEFT JOINs so Turso drives from recording_events indexes instead of materializing matches.
    let (prefix, rest) = from_sql.split_once("WHERE ").unwrap_or((from_sql, "1 = 1"));
    format!(
        "{prefix}
        LEFT JOIN event_reviews AS review ON review.source_id = e.camera_id
            AND review.event_id = e.id AND review.principal_id = ?{actor_parameter}
        LEFT JOIN event_bookmarks AS bookmark ON bookmark.source_id = e.camera_id
            AND bookmark.event_id = e.id
        WHERE {rest}"
    )
}

pub(in crate::storage::catalog) async fn hydrate(
    connection: &turso::Connection,
    query: Option<&Query>,
    hits: &mut [crate::storage::search::EventSearchHit],
) -> anyhow::Result<()> {
    let Some(query) = query else {
        return Ok(());
    };
    let keys = hits
        .iter()
        .map(|hit| EventKey {
            source_id: hit.source_id.clone(),
            event_id: hit.event_id.clone(),
        })
        .collect::<Vec<_>>();
    let states = read_states(connection, &query.actor_id, &keys).await?;
    for (hit, state) in hits.iter_mut().zip(states) {
        hit.workflow = Some(state);
    }
    Ok(())
}

const WORKFLOW_BATCH_BUCKETS: [usize; 7] = [1, 4, 8, 18, 32, 64, 128];
const MEDIA_CANDIDATES_PER_EVENT_MAX: usize = 4;
const MEDIA_CHECK_WORKERS_MAX: usize = 4;

fn batch_bucket(count: usize) -> usize {
    assert!(
        count > 0 && count <= super::MAX_BATCH,
        "workflow batch size {count} exceeds bounds"
    );
    WORKFLOW_BATCH_BUCKETS
        .iter()
        .copied()
        .find(|&bucket| bucket >= count)
        .expect("workflow batch bucket covers MAX_BATCH")
}

pub(super) async fn read_states(
    connection: &turso::Connection,
    actor: &str,
    keys: &[EventKey],
) -> anyhow::Result<Vec<State>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    assert!(
        keys.len() <= super::MAX_BATCH,
        "workflow state read exceeds its batch bound"
    );
    // ponytail: Pad to fixed buckets so Turso's per-connection statement cache stays bounded at 7 entries.
    let bucket = batch_bucket(keys.len());
    let mut params = Vec::with_capacity(1 + bucket * 2);
    params.push(turso::Value::Text(actor.to_owned()));
    let mut targets = String::with_capacity(bucket * 16);
    for index in 0..bucket {
        if index > 0 {
            targets.push(',');
        }
        let source_param = params.len() + 1;
        let event_param = params.len() + 2;
        targets.push_str(&format!("({index}, ?{source_param}, ?{event_param})"));
        if let Some(key) = keys.get(index) {
            params.push(turso::Value::Text(key.source_id.clone()));
            params.push(turso::Value::Text(key.event_id.clone()));
        } else {
            params.push(turso::Value::Text(String::new()));
            params.push(turso::Value::Text(String::new()));
        }
    }
    let sql = format!(
        "WITH requested(position, source_id, event_id) AS (VALUES {targets}) {}",
        hydration_select()
    );
    let mut statement = connection.prepare_cached(&sql).await?;
    let mut rows = statement.query(turso::params_from_iter(params)).await?;
    let mut states = Vec::with_capacity(keys.len());
    let mut present_event_ids = Vec::new();
    while let Some(row) = rows.next().await? {
        let index = usize::try_from(row.get::<i64>(0)?)?;
        if index >= keys.len() {
            continue;
        }
        assert_eq!(
            index,
            states.len(),
            "workflow states must retain request order"
        );
        let key = keys
            .get(index)
            .ok_or_else(|| anyhow::anyhow!("workflow row is outside its batch"))?;
        let state = hydrated_state(&row, key.clone())?;
        if state.event_present {
            present_event_ids.push(key.event_id.clone());
        }
        states.push(state);
    }
    drop(rows);
    drop(statement);
    assert_eq!(
        states.len(),
        keys.len(),
        "workflow batch must return one state per requested event"
    );
    populate_media_availability(connection, &present_event_ids, &mut states).await?;
    Ok(states)
}

async fn populate_media_availability(
    connection: &turso::Connection,
    present_event_ids: &[String],
    states: &mut [State],
) -> anyhow::Result<()> {
    if present_event_ids.is_empty() {
        return Ok(());
    }
    let bucket = batch_bucket(present_event_ids.len());
    let sql = media_paths_batch_sql(bucket);
    let mut params = Vec::with_capacity(bucket);
    for index in 0..bucket {
        let event_id = present_event_ids
            .get(index)
            .unwrap_or(&present_event_ids[0]);
        params.push(turso::Value::Text(event_id.clone()));
    }
    let mut statement = connection.prepare_cached(&sql).await?;
    let mut rows = statement.query(turso::params_from_iter(params)).await?;
    let mut candidates = std::collections::HashMap::<String, Vec<String>>::new();
    while let Some(row) = rows.next().await? {
        let event_id = row.get::<String>(0)?;
        let paths = candidates.entry(event_id).or_default();
        if paths.len() >= MEDIA_CANDIDATES_PER_EVENT_MAX {
            continue;
        }
        let path = row.get::<String>(1)?;
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    drop(rows);
    drop(statement);
    let available_events = resolve_available_events(candidates);
    for state in states {
        if state.event_present && available_events.contains(&state.key.event_id) {
            state.media_available = true;
        }
    }
    Ok(())
}

fn resolve_available_events(
    candidates: std::collections::HashMap<String, Vec<String>>,
) -> std::collections::HashSet<String> {
    let mut available_events = std::collections::HashSet::new();
    if candidates.is_empty() {
        return available_events;
    }
    let mut path_exists = std::collections::HashMap::<String, bool>::new();
    for round in 0..MEDIA_CANDIDATES_PER_EVENT_MAX {
        let mut to_check = Vec::<String>::new();
        for (event_id, paths) in &candidates {
            if available_events.contains(event_id) {
                continue;
            }
            let Some(path) = paths.get(round) else {
                continue;
            };
            if let Some(&exists) = path_exists.get(path) {
                if exists {
                    available_events.insert(event_id.clone());
                }
            } else if !to_check.iter().any(|queued| queued == path) {
                to_check.push(path.clone());
            }
        }
        if to_check.is_empty() {
            continue;
        }
        for (path, exists) in check_paths_exist(to_check) {
            path_exists.insert(path, exists);
        }
        for (event_id, paths) in &candidates {
            if available_events.contains(event_id) {
                continue;
            }
            if let Some(path) = paths.get(round)
                && path_exists.get(path).copied().unwrap_or(false)
            {
                available_events.insert(event_id.clone());
            }
        }
        if available_events.len() == candidates.len() {
            break;
        }
    }
    available_events
}

fn check_paths_exist(paths: Vec<String>) -> Vec<(String, bool)> {
    if paths.len() < MEDIA_CHECK_WORKERS_MAX {
        return paths
            .into_iter()
            .map(|path| {
                let exists = std::path::Path::new(&path).is_file();
                (path, exists)
            })
            .collect();
    }
    let workers = paths.len().min(MEDIA_CHECK_WORKERS_MAX);
    let chunk_size = paths.len().div_ceil(workers);
    let mut results = Vec::with_capacity(paths.len());
    std::thread::scope(|scope| {
        let handles = paths
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(|| {
                    chunk
                        .iter()
                        .map(|path| (path.clone(), std::path::Path::new(path).is_file()))
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();
        for handle in handles {
            results.extend(
                handle
                    .join()
                    .expect("media availability check worker panicked"),
            );
        }
    });
    results
}

pub(in crate::storage::catalog) fn media_paths_batch_sql(count: usize) -> String {
    let placeholders = (1..=count)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(",");
    // ponytail: CROSS JOIN fixes loop order (link PK by event_id -> recording PK by id) so Turso never scans recording_files.
    format!(
        "SELECT link.event_id, recording.path
         FROM recording_event_keyframes AS link
         CROSS JOIN recording_files AS recording ON recording.id = link.recording_id
         WHERE link.event_id IN ({placeholders})
           AND recording.cleanup_pending = 0
         ORDER BY link.event_id, link.stream_id, recording.id"
    )
}

pub(in crate::storage::catalog) const fn hydration_select() -> &'static str {
    "SELECT requested.position, COALESCE(review.reviewed, 0), COALESCE(review.dismissed, 0),
        COALESCE(review.revision, 0), review.reviewed_at_ms, review.dismissed_at_ms, review.updated_at_ms,
        bookmark.active, bookmark.note, bookmark.revision, bookmark.created_by, bookmark.created_at_ms,
        bookmark.updated_by, bookmark.updated_at_ms, COALESCE(event.start_time_ms, bookmark.event_start_ms),
        bookmark.event_kind, event.id IS NOT NULL
        FROM requested
        LEFT JOIN recording_events AS event ON event.id = requested.event_id AND event.camera_id = requested.source_id
        LEFT JOIN event_reviews AS review ON review.source_id = requested.source_id
            AND review.event_id = requested.event_id AND review.principal_id = ?1
        LEFT JOIN event_bookmarks AS bookmark ON bookmark.source_id = requested.source_id
            AND bookmark.event_id = requested.event_id
        ORDER BY requested.position"
}

fn hydrated_state(row: &turso::Row, key: EventKey) -> anyhow::Result<State> {
    let bookmark = row
        .get::<Option<i64>>(9)?
        .map(|revision| {
            anyhow::Ok(Bookmark {
                active: row.get::<i64>(7)? != 0,
                note: row.get(8)?,
                revision: to_u64(revision, "bookmark revision")?,
                created_by: row.get(10)?,
                created_at_ms: row.get(11)?,
                updated_by: row.get(12)?,
                updated_at_ms: row.get(13)?,
                event_start_ms: row.get(14)?,
                event_kind: row.get(15)?,
                audit: Vec::new(),
            })
        })
        .transpose()?;
    let event_present = row.get::<i64>(16)? != 0;
    Ok(State {
        key,
        reviewed: row.get::<i64>(1)? != 0,
        dismissed: row.get::<i64>(2)? != 0,
        review_revision: to_u64(row.get(3)?, "review revision")?,
        reviewed_at_ms: row.get(4)?,
        dismissed_at_ms: row.get(5)?,
        updated_at_ms: row.get(6)?,
        bookmark,
        event_present,
        media_available: false,
    })
}
