use super::{
    Allocation, Growth, MAX_BINDINGS, Object, Reply, Usage, admission_cached, bump_revision_cached,
    ownership, to_i64, to_u64,
};

pub(super) async fn grow(
    connection: &turso::Connection,
    stmt_cache: &mut super::super::StatementCache,
    growth: &Growth,
) -> anyhow::Result<Reply> {
    super::moves::ensure_writable_cached(connection, stmt_cache, &growth.operation).await?;
    super::images::retirement::ensure_writable_cached(connection, stmt_cache, &growth.operation)
        .await?;
    super::export_cleanup::ensure_active_operation_cached(
        connection,
        stmt_cache,
        &growth.operation,
    )
    .await?;
    let row = stmt_cache
        .query_optional_row(
            connection,
            "SELECT kind, object_id, volume_id, generation, relative_key, bytes, state FROM storage_volume_allocations WHERE operation = ?1",
            [growth.operation.as_str()],
        )
        .await?
        .ok_or_else(|| anyhow::anyhow!("allocation does not exist"))?;
    anyhow::ensure!(
        row.get::<String>(6)? == "reserved",
        "allocation is no longer pending"
    );
    let current = to_u64(row.get::<i64>(5)?, "allocation bytes")?;
    if growth.bytes <= current {
        return Ok(Reply::Reserved {
            operation: growth.operation.clone(),
            bytes: current,
        });
    }
    let capacity = &growth.capacity;
    super::ensure_fresh_observation_cached(
        connection,
        stmt_cache,
        capacity,
        "storage allocation growth",
    )
    .await?;
    let allocation = Allocation {
        operation: growth.operation.clone(),
        object: Object {
            kind: ownership::parse_kind(&row.get::<String>(0)?)?,
            id: row.get::<String>(1)?,
        },
        volume: row.get::<String>(2)?,
        generation: to_u64(row.get::<i64>(3)?, "volume generation")?,
        relative_key: row.get::<String>(4)?,
        bytes: growth.bytes - current,
        capacity: capacity.clone(),
    };
    admission_cached(connection, stmt_cache, &allocation, false).await?;
    stmt_cache
        .execute(
            connection,
            "UPDATE storage_volume_allocations SET bytes = ?2 WHERE operation = ?1 AND state = 'reserved'",
            turso::params![growth.operation.clone(), to_i64(growth.bytes, "allocation bytes")?],
        )
        .await?;
    bump_revision_cached(connection, stmt_cache).await?;
    Ok(Reply::Reserved {
        operation: growth.operation.clone(),
        bytes: growth.bytes,
    })
}

pub(super) async fn usage(
    connection: &turso::Connection,
    stmt_cache: &mut super::super::StatementCache,
) -> anyhow::Result<Reply> {
    let mut rows = stmt_cache
        .query(
            connection,
            "SELECT id, allocated_bytes, reserved_bytes, filesystem, draining, operator_draining FROM storage_volume_bindings ORDER BY id LIMIT ?1",
            [MAX_BINDINGS + 1],
        )
        .await?;
    let mut usage = Vec::new();
    while let Some(row) = rows.next().await? {
        anyhow::ensure!(
            usage.len() < usize::try_from(MAX_BINDINGS)?,
            "volume binding limit exceeded"
        );
        usage.push(Usage {
            volume: row.get::<String>(0)?,
            filesystem: row.get::<String>(3)?,
            allocated_bytes: to_u64(row.get::<i64>(1)?, "allocated bytes")?,
            reserved_bytes: to_u64(row.get::<i64>(2)?, "reserved bytes")?,
            configured_draining: row.get::<i64>(4)? != 0,
            operator_draining: row.get::<i64>(5)? != 0,
        });
    }
    Ok(Reply::Usage(usage))
}
