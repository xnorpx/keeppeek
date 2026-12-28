use std::collections::HashMap;
use std::fmt;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use turso_core::types::AsValueRef;

use crate::batch::{BatchResult, BatchStatement, IntoBatchStatement};
use crate::params::{IntoParams, Params};
use crate::transaction::{DropBehavior, TransactionBehavior};
use crate::{Column, Error, Result, Row, Rows};

const EXCLUSIVE_OPERATION: usize = usize::MAX;
// ponytail: Bound the per-connection prepared statement cache by entry count and clear on
// overflow; switch to LRU only if workloads cycle more than 512 distinct cached SQL strings.
const CACHED_STATEMENT_COUNT_MAX: usize = 512;

pub struct ConnectionOperationGate {
    state: AtomicUsize,
}

pub struct ConnectionOperationGuard {
    gate: Arc<ConnectionOperationGate>,
    exclusive: bool,
}

impl ConnectionOperationGate {
    const fn new() -> Self {
        Self {
            state: AtomicUsize::new(0),
        }
    }

    fn acquire_shared(self: &Arc<Self>) -> Result<ConnectionOperationGuard> {
        let mut state = self.state.load(Ordering::Acquire);
        loop {
            if state == EXCLUSIVE_OPERATION {
                return Err(Error::Misuse(
                    "connection is busy executing a batch".to_owned(),
                ));
            }
            match self.state.compare_exchange_weak(
                state,
                state + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(ConnectionOperationGuard {
                        gate: Arc::clone(self),
                        exclusive: false,
                    });
                }
                Err(current) => state = current,
            }
        }
    }

    fn acquire_exclusive(self: &Arc<Self>) -> Result<ConnectionOperationGuard> {
        self.state
            .compare_exchange(0, EXCLUSIVE_OPERATION, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Error::Misuse("connection is busy with another operation".to_owned()))?;
        Ok(ConnectionOperationGuard {
            gate: Arc::clone(self),
            exclusive: true,
        })
    }
}

impl Drop for ConnectionOperationGuard {
    fn drop(&mut self) {
        if self.exclusive {
            let previous = self.gate.state.swap(0, Ordering::Release);
            debug_assert_eq!(previous, EXCLUSIVE_OPERATION);
        } else {
            let previous = self.gate.state.fetch_sub(1, Ordering::Release);
            debug_assert!(previous > 0 && previous != EXCLUSIVE_OPERATION);
        }
    }
}

struct ConcurrentGuard {
    in_use: AtomicU32,
}

struct ConcurrentGuardToken<'a> {
    guard: &'a ConcurrentGuard,
}

impl ConcurrentGuard {
    const fn new() -> Self {
        Self {
            in_use: AtomicU32::new(0),
        }
    }

    fn try_use(&self) -> Result<ConcurrentGuardToken<'_>> {
        if self
            .in_use
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(Error::Misuse("concurrent use forbidden".to_owned()));
        }
        Ok(ConcurrentGuardToken { guard: self })
    }
}

impl Drop for ConcurrentGuardToken<'_> {
    fn drop(&mut self) {
        let previous = self.guard.in_use.swap(0, Ordering::SeqCst);
        debug_assert_eq!(previous, 1);
    }
}

pub struct AtomicDropBehavior {
    inner: AtomicU8,
}

impl AtomicDropBehavior {
    const fn new(behavior: DropBehavior) -> Self {
        Self {
            inner: AtomicU8::new(behavior.as_u8()),
        }
    }

    fn swap(&self, behavior: DropBehavior, ordering: Ordering) -> DropBehavior {
        DropBehavior::from_u8(self.inner.swap(behavior.as_u8(), ordering))
    }

    pub(crate) fn store(&self, behavior: DropBehavior, ordering: Ordering) {
        self.inner.store(behavior.as_u8(), ordering);
    }
}

struct CachedStatement {
    program: Arc<turso_core::PreparedProgram>,
    query_mode: turso_core::QueryMode,
}

/// Active connection to a [`Database`](crate::Database).
pub struct Connection {
    inner: Arc<turso_core::Connection>,
    concurrent_guard: Arc<ConcurrentGuard>,
    cached_statements: Arc<Mutex<HashMap<String, Arc<CachedStatement>>>>,
    pub(crate) transaction_behavior: TransactionBehavior,
    pub(crate) dangling_tx: Arc<AtomicDropBehavior>,
    operation_gate: Arc<ConnectionOperationGate>,
}

impl Clone for Connection {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            concurrent_guard: Arc::clone(&self.concurrent_guard),
            cached_statements: Arc::clone(&self.cached_statements),
            transaction_behavior: self.transaction_behavior,
            dangling_tx: Arc::clone(&self.dangling_tx),
            operation_gate: Arc::clone(&self.operation_gate),
        }
    }
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection").finish()
    }
}

impl Connection {
    pub(crate) fn create(conn: Arc<turso_core::Connection>) -> Self {
        Self {
            inner: conn,
            concurrent_guard: Arc::new(ConcurrentGuard::new()),
            cached_statements: Arc::new(Mutex::new(HashMap::new())),
            transaction_behavior: TransactionBehavior::Deferred,
            dangling_tx: Arc::new(AtomicDropBehavior::new(DropBehavior::Ignore)),
            operation_gate: Arc::new(ConnectionOperationGate::new()),
        }
    }

    /// Returns the rowid of the most recent successful `INSERT`.
    #[must_use]
    pub fn last_insert_rowid(&self) -> i64 {
        self.inner.last_insert_rowid()
    }

    /// Flushes dirty pager buffers to the WAL.
    ///
    /// # Errors
    ///
    /// Returns an error when flushing or waiting on I/O fails.
    pub fn cacheflush(&self) -> Result<()> {
        let completions = self.inner.cacheflush()?;
        let pager = self.inner.get_pager();
        for completion in completions {
            pager.io.wait_for_completion(completion)?;
        }
        Ok(())
    }

    /// Returns `true` when the connection is in autocommit mode.
    ///
    /// # Errors
    ///
    /// Kept fallible for compatibility with the upstream `turso` API.
    pub fn is_autocommit(&self) -> Result<bool> {
        Ok(self.inner.get_auto_commit())
    }

    /// Sets the maximum total wait duration for lock contention retries.
    ///
    /// # Errors
    ///
    /// Kept fallible for compatibility with the upstream `turso` API.
    pub fn busy_timeout(&self, duration: Duration) -> Result<()> {
        self.inner.set_busy_timeout(duration);
        Ok(())
    }

    pub(crate) fn acquire_shared_operation(&self) -> Result<ConnectionOperationGuard> {
        self.operation_gate.acquire_shared()
    }

    pub(crate) fn maybe_handle_dangling_tx_sync(&self) -> Result<()> {
        self.handle_dangling_tx_inner_sync(true)
    }

    fn maybe_handle_dangling_tx_unlocked_sync(&self) -> Result<()> {
        self.handle_dangling_tx_inner_sync(false)
    }

    fn handle_dangling_tx_inner_sync(&self, use_operation_guard: bool) -> Result<()> {
        let pending = self
            .dangling_tx
            .swap(DropBehavior::Ignore, Ordering::SeqCst);
        let sql = match pending {
            DropBehavior::Rollback => "ROLLBACK",
            DropBehavior::Commit => "COMMIT",
            DropBehavior::Ignore => return Ok(()),
            DropBehavior::Panic => panic!("Transaction dropped unexpectedly."),
        };
        if self.inner.get_auto_commit() {
            return Ok(());
        }
        let result = (|| {
            let stmt = self.prepare_raw_sync(sql)?;
            if use_operation_guard {
                let operation_guard = self.acquire_shared_operation()?;
                stmt.execute_with_guard_sync((), Some(operation_guard))
            } else {
                stmt.execute_without_operation_guard_sync(())
            }
        })();
        if result.is_err() && !self.inner.get_auto_commit() {
            self.dangling_tx.store(pending, Ordering::SeqCst);
        }
        result.map(|_| ())
    }

    pub(crate) fn query_sync(&self, sql: impl AsRef<str>, params: impl IntoParams) -> Result<Rows> {
        self.maybe_handle_dangling_tx_sync()?;
        let stmt = self.prepare_sync(sql)?;
        stmt.query_sync(params)
    }

    pub(crate) fn execute_sync(
        &self,
        sql: impl AsRef<str>,
        params: impl IntoParams,
    ) -> Result<u64> {
        self.maybe_handle_dangling_tx_sync()?;
        let stmt = self.prepare_sync(sql)?;
        stmt.execute_sync(params)
    }

    pub(crate) fn execute_batch_sync(&self, sql: impl AsRef<str>) -> Result<()> {
        let _operation = self.operation_gate.acquire_exclusive()?;
        self.maybe_handle_dangling_tx_unlocked_sync()?;
        let mut remaining = sql.as_ref();
        while let Some((stmt, offset)) = self.inner.consume_stmt(remaining)? {
            let wrapped = self.wrap_statement(stmt);
            let _ = wrapped.execute_without_operation_guard_sync(())?;
            remaining = &remaining[offset..];
        }
        Ok(())
    }

    pub(crate) fn batch_sync<I>(&self, stmts: I) -> Result<Vec<BatchResult>>
    where
        I: IntoIterator,
        I::Item: IntoBatchStatement,
    {
        self.run_batch_sync(stmts, None)
    }

    pub(crate) fn transactional_batch_sync<I>(
        &self,
        stmts: I,
        behavior: TransactionBehavior,
    ) -> Result<Vec<BatchResult>>
    where
        I: IntoIterator,
        I::Item: IntoBatchStatement,
    {
        self.run_batch_sync(stmts, Some(behavior))
    }

    fn run_batch_sync<I>(
        &self,
        stmts: I,
        wrap: Option<TransactionBehavior>,
    ) -> Result<Vec<BatchResult>>
    where
        I: IntoIterator,
        I::Item: IntoBatchStatement,
    {
        let stmts = collect_batch_statements(stmts)?;
        if stmts.is_empty() {
            return Ok(Vec::new());
        }
        let _operation = self.operation_gate.acquire_exclusive()?;
        self.maybe_handle_dangling_tx_unlocked_sync()?;
        let wrap = if self.is_autocommit()? { wrap } else { None };
        if wrap.is_some() {
            validate_no_tx_control(&stmts)?;
        }
        if let Some(behavior) = wrap {
            self.execute_without_operation_guard_sync(behavior.begin_sql(), ())?;
        }
        let statement_count = stmts.len();
        let mut results = Vec::with_capacity(statement_count);
        for (index, stmt) in stmts.into_iter().enumerate() {
            match self.execute_batch_statement_sync(stmt) {
                Ok(result) => results.push(result),
                Err(error) => {
                    let mut partial: Vec<Option<BatchResult>> =
                        results.into_iter().map(Some).collect();
                    partial.resize_with(statement_count, || None);
                    let batch_err = Error::BatchStatementFailed {
                        index,
                        error: Box::new(error),
                        results: partial,
                    };
                    return if wrap.is_some() {
                        self.rollback_batch_sync(batch_err)
                    } else {
                        Err(batch_err)
                    };
                }
            }
        }
        if wrap.is_some()
            && let Err(error) = self.execute_without_operation_guard_sync("COMMIT", ())
        {
            return self.rollback_batch_sync(error);
        }
        Ok(results)
    }

    fn execute_batch_statement_sync(&self, stmt: BatchStatement) -> Result<BatchResult> {
        let rowid_before = self.last_insert_rowid();
        let prepared = self.prepare_raw_sync(&stmt.sql)?;
        let mut rows = prepared.query_without_operation_guard_sync(stmt.params)?;
        let columns = rows.columns();
        let mut buffered = Vec::new();
        while let Some(row) = rows.next_sync()? {
            buffered.push(row);
        }
        let rowid_after = self.last_insert_rowid();
        let last_insert_rowid = (rowid_after != rowid_before).then_some(rowid_after);
        let rows_affected = if columns.is_empty() {
            prepared.n_change()
        } else {
            0
        };
        Ok(BatchResult::new(
            columns,
            buffered,
            rows_affected,
            last_insert_rowid,
        ))
    }

    fn rollback_batch_sync<T>(&self, error: Error) -> Result<T> {
        match self.execute_without_operation_guard_sync("ROLLBACK", ()) {
            Ok(_) => Err(error),
            Err(rollback_error) => Err(Error::BatchRollbackFailed {
                error: Box::new(error),
                rollback_error: Box::new(rollback_error),
            }),
        }
    }

    fn execute_without_operation_guard_sync(
        &self,
        sql: impl AsRef<str>,
        params: impl IntoParams,
    ) -> Result<u64> {
        let stmt = self.prepare_raw_sync(sql)?;
        stmt.execute_without_operation_guard_sync(params)
    }

    fn prepare_raw_sync(&self, sql: impl AsRef<str>) -> Result<Statement> {
        let stmt = self.inner.prepare(sql)?;
        Ok(self.wrap_statement(stmt))
    }

    pub(crate) fn prepare_sync(&self, sql: impl AsRef<str>) -> Result<Statement> {
        self.maybe_handle_dangling_tx_sync()?;
        self.prepare_raw_sync(sql)
    }

    pub(crate) fn prepare_cached_sync(&self, sql: impl AsRef<str>) -> Result<Statement> {
        self.maybe_handle_dangling_tx_sync()?;
        let sql_str = sql.as_ref();
        if let Some(cached) = self.cached_statements.lock().unwrap().get(sql_str).cloned()
            && cached.program.is_compatible_with(&self.inner)
        {
            let program = turso_core::Program::from_prepared(
                Arc::clone(&cached.program),
                Arc::clone(&self.inner),
            );
            let stmt =
                turso_core::Statement::new(program, self.inner.get_pager(), cached.query_mode, 0);
            return Ok(self.wrap_statement(stmt));
        }

        let stmt = self.inner.prepare(sql_str)?;
        let cached = Arc::new(CachedStatement {
            program: Arc::clone(stmt.get_program().prepared()),
            query_mode: stmt.get_query_mode(),
        });
        let mut cache = self.cached_statements.lock().unwrap();
        if cache.len() >= CACHED_STATEMENT_COUNT_MAX {
            cache.clear();
        }
        cache.insert(sql_str.to_owned(), cached);
        drop(cache);
        Ok(self.wrap_statement(stmt))
    }

    pub(crate) fn pragma_query_sync<F>(&self, pragma_name: &str, mut f: F) -> Result<()>
    where
        F: FnMut(&Row) -> Result<()>,
    {
        self.maybe_handle_dangling_tx_sync()?;
        let sql = format!("PRAGMA {pragma_name}");
        let stmt = self.prepare_sync(&sql)?;
        let mut rows = stmt.query_sync(())?;
        while let Some(row) = rows.next_sync()? {
            f(&row)?;
        }
        Ok(())
    }

    pub(crate) fn pragma_update_sync<V: fmt::Display>(
        &self,
        pragma_name: &str,
        pragma_value: V,
    ) -> Result<Vec<Row>> {
        self.maybe_handle_dangling_tx_sync()?;
        let sql = format!("PRAGMA {pragma_name} = {pragma_value}");
        let stmt = self.prepare_sync(&sql)?;
        let mut rows = stmt.query_sync(())?;
        let mut collected = Vec::new();
        while let Some(row) = rows.next_sync()? {
            collected.push(row);
        }
        Ok(collected)
    }

    fn wrap_statement(&self, stmt: turso_core::Statement) -> Statement {
        Statement {
            conn: self.clone(),
            inner: Arc::new(Mutex::new(stmt)),
        }
    }
}

fn collect_batch_statements<I>(stmts: I) -> Result<Vec<BatchStatement>>
where
    I: IntoIterator,
    I::Item: IntoBatchStatement,
{
    let collected = stmts
        .into_iter()
        .enumerate()
        .map(|(index, stmt)| {
            stmt.into_batch_statement()
                .map_err(|error| Error::BatchStatementFailed {
                    index,
                    error: Box::new(error),
                    results: Vec::new(),
                })
        })
        .collect::<Result<Vec<_>>>()?;
    for (index, stmt) in collected.iter().enumerate() {
        stmt.validate_params()
            .map_err(|error| Error::BatchStatementFailed {
                index,
                error: Box::new(error),
                results: Vec::new(),
            })?;
    }
    Ok(collected)
}

fn validate_no_tx_control(stmts: &[BatchStatement]) -> Result<()> {
    if let Some((index, _)) = stmts
        .iter()
        .enumerate()
        .find(|(_, stmt)| stmt.controls_transaction())
    {
        return Err(Error::BatchStatementFailed {
            index,
            error: Box::new(Error::Misuse(
                "transactional batch statements must not control transactions".to_owned(),
            )),
            results: Vec::new(),
        });
    }
    Ok(())
}

/// Prepared SQL statement bound to a [`Connection`].
#[derive(Clone)]
pub struct Statement {
    conn: Connection,
    inner: Arc<Mutex<turso_core::Statement>>,
}

impl Statement {
    pub(crate) fn query_sync(&self, params: impl IntoParams) -> Result<Rows> {
        self.conn.maybe_handle_dangling_tx_sync()?;
        let operation_guard = self.conn.acquire_shared_operation()?;
        self.query_with_guard_sync(params, Some(operation_guard))
    }

    fn query_without_operation_guard_sync(&self, params: impl IntoParams) -> Result<Rows> {
        self.query_with_guard_sync(params, None)
    }

    fn query_with_guard_sync(
        &self,
        params: impl IntoParams,
        operation_guard: Option<ConnectionOperationGuard>,
    ) -> Result<Rows> {
        self.reset()?;
        bind_params(&mut self.inner.lock().unwrap(), params)?;
        Ok(Rows::new(self.clone(), operation_guard))
    }

    pub(crate) fn execute_sync(&self, params: impl IntoParams) -> Result<u64> {
        self.conn.maybe_handle_dangling_tx_sync()?;
        let operation_guard = self.conn.acquire_shared_operation()?;
        self.execute_with_guard_sync(params, Some(operation_guard))
    }

    fn execute_without_operation_guard_sync(&self, params: impl IntoParams) -> Result<u64> {
        self.execute_with_guard_sync(params, None)
    }

    fn execute_with_guard_sync(
        &self,
        params: impl IntoParams,
        _operation_guard: Option<ConnectionOperationGuard>,
    ) -> Result<u64> {
        self.reset()?;
        bind_params(&mut self.inner.lock().unwrap(), params)?;
        let _ = self.step_sync(None)?;
        Ok(self.n_change())
    }

    pub(crate) fn query_row_sync(&self, params: impl IntoParams) -> Result<Row> {
        let mut rows = self.query_sync(params)?;
        let first_row = rows.next_sync()?.ok_or(Error::QueryReturnedNoRows)?;
        while rows.next_sync()?.is_some() {}
        Ok(first_row)
    }

    pub(crate) fn step_sync(&self, columns: Option<usize>) -> Result<Option<Row>> {
        let _guard = self.conn.concurrent_guard.try_use()?;
        let mut stmt = self.inner.lock().unwrap();
        loop {
            match stmt.step()? {
                turso_core::StepResult::Row => {
                    let Some(columns) = columns else {
                        return Err(Error::Misuse("unexpected row during execution".to_owned()));
                    };
                    return read_row(&stmt, columns).map(Some);
                }
                turso_core::StepResult::Done => return Ok(None),
                turso_core::StepResult::Busy => {
                    return Err(Error::Busy("database is locked".to_owned()));
                }
                turso_core::StepResult::Interrupt => {
                    return Err(Error::Interrupt("interrupted".to_owned()));
                }
                turso_core::StepResult::IO | turso_core::StepResult::Yield => {
                    stmt._io().step()?;
                }
                turso_core::StepResult::Sleep { duration } => {
                    if !duration.is_zero() {
                        std::thread::sleep(duration);
                    }
                    stmt._io().step()?;
                }
            }
        }
    }

    /// Returns the number of columns in the result set.
    #[must_use]
    pub fn column_count(&self) -> usize {
        self.inner.lock().unwrap().num_columns()
    }

    /// Returns the name of the column at `idx`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Misuse`] when `idx` is out of bounds.
    pub fn column_name(&self, idx: usize) -> Result<String> {
        let stmt = self.inner.lock().unwrap();
        let count = stmt.num_columns();
        if idx >= count {
            return Err(Error::Misuse(format!(
                "column index {idx} out of bounds (statement has {count} columns)"
            )));
        }
        Ok(stmt.get_column_name(idx).into_owned())
    }

    /// Returns the names of all columns in the result set.
    #[must_use]
    pub fn column_names(&self) -> Vec<String> {
        let stmt = self.inner.lock().unwrap();
        let count = stmt.num_columns();
        (0..count)
            .map(|idx| stmt.get_column_name(idx).into_owned())
            .collect()
    }

    /// Returns the index of the column matching `name` ASCII case-insensitively.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Misuse`] when no column matches `name`.
    pub fn column_index(&self, name: &str) -> Result<usize> {
        let stmt = self.inner.lock().unwrap();
        let count = stmt.num_columns();
        for idx in 0..count {
            if stmt.get_column_name(idx).eq_ignore_ascii_case(name) {
                return Ok(idx);
            }
        }
        Err(Error::Misuse(format!(
            "column '{name}' not found in result set"
        )))
    }

    /// Returns metadata for every column in the result set.
    #[must_use]
    pub fn columns(&self) -> Vec<Column> {
        let stmt = self.inner.lock().unwrap();
        let count = stmt.num_columns();
        let mut cols = Vec::with_capacity(count);
        for idx in 0..count {
            cols.push(Column::new(
                stmt.get_column_name(idx).into_owned(),
                stmt.get_column_decltype(idx),
            ));
        }
        cols
    }

    /// Resets statement state and clears all bound parameters.
    ///
    /// # Errors
    ///
    /// Returns an error when `turso_core` fails to reset the statement.
    pub fn reset(&self) -> Result<()> {
        let mut stmt = self.inner.lock().unwrap();
        stmt.reset()?;
        stmt.clear_bindings();
        Ok(())
    }

    /// Returns the number of rows modified by the most recent execution.
    #[must_use]
    pub fn n_change(&self) -> u64 {
        u64::try_from(self.inner.lock().unwrap().n_change()).unwrap_or(0)
    }
}

fn bind_params(stmt: &mut turso_core::Statement, params: impl IntoParams) -> Result<()> {
    match params.into_params()? {
        Params::None => Ok(()),
        Params::Positional(values) => {
            for (idx, value) in values.into_iter().enumerate() {
                bind_positional(stmt, idx + 1, value.into())?;
            }
            Ok(())
        }
        Params::Named(values) => {
            for (name, value) in values {
                let position = named_position(stmt, &name)?;
                bind_positional(stmt, position, value.into())?;
            }
            Ok(())
        }
    }
}

fn bind_positional(
    stmt: &mut turso_core::Statement,
    index: usize,
    value: turso_core::Value,
) -> Result<()> {
    let Some(index) = NonZeroUsize::new(index) else {
        return Err(Error::Misuse("bind index must be non-zero".to_owned()));
    };
    if !stmt.parameters().has_slot(index) {
        return Err(Error::Misuse(format!(
            "bind index {index} is out of bounds"
        )));
    }
    stmt.bind_at(index, value)?;
    Ok(())
}

fn named_position(stmt: &turso_core::Statement, name: &str) -> Result<usize> {
    if let Some(index) = stmt.parameter_index(name) {
        return Ok(index.get());
    }
    if let Some(raw) = name.strip_prefix('?')
        && let Ok(parsed) = raw.parse::<usize>()
        && let Some(index) = NonZeroUsize::new(parsed)
        && stmt.parameters().is_indexed(index)
    {
        return Ok(index.get());
    }
    Err(Error::Error(format!("named parameter {name} not found")))
}

fn read_row(stmt: &turso_core::Statement, columns: usize) -> Result<Row> {
    let Some(row) = stmt.row() else {
        return Err(Error::Misuse("statement holds no row".to_owned()));
    };
    if columns > row.len() {
        return Err(Error::Misuse(
            "attempt to access row value out of bounds".to_owned(),
        ));
    }
    let mut values = Vec::with_capacity(columns);
    for idx in 0..columns {
        let owned = row
            .get_value(idx)
            .as_value_ref()
            .to_owned()
            .map_err(turso_core::LimboError::from)?;
        values.push(owned);
    }
    Ok(Row { values })
}
