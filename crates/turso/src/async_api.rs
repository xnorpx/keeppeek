// ponytail: Thin async fn shims preserve turso 0.8.4 caller compatibility via pollster::block_on;
// delete this file and remove pollster once callers migrate to direct synchronous calls.

use std::fmt;

use crate::batch::{BatchResult, IntoBatchStatement};
use crate::params::IntoParams;
use crate::transaction::{Transaction, TransactionBehavior};
use crate::{Builder, Connection, Database, Result, Row, Rows, Statement};

impl Builder {
    /// Opens the configured local database.
    ///
    /// # Errors
    ///
    /// Returns an error when opening the storage file or initializing the database fails.
    pub async fn build(self) -> Result<Database> {
        self.build_sync()
    }
}

impl Connection {
    /// Queries the database with SQL and bind parameters.
    ///
    /// # Errors
    ///
    /// Returns an error when statement preparation or parameter binding fails.
    pub async fn query(&self, sql: impl AsRef<str>, params: impl IntoParams) -> Result<Rows> {
        self.query_sync(sql, params)
    }

    /// Executes a SQL statement with bind parameters and returns modified row count.
    ///
    /// # Errors
    ///
    /// Returns an error when preparation, binding, or execution fails.
    pub async fn execute(&self, sql: impl AsRef<str>, params: impl IntoParams) -> Result<u64> {
        self.execute_sync(sql, params)
    }

    /// Executes one or more semicolon-separated SQL statements.
    ///
    /// # Errors
    ///
    /// Returns an error when any statement fails or the connection is busy.
    pub async fn execute_batch(&self, sql: impl AsRef<str>) -> Result<()> {
        self.execute_batch_sync(sql)
    }

    /// Executes parameterized statements in order without wrapping them in a transaction.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BatchStatementFailed`](crate::Error::BatchStatementFailed) on the first
    /// failing statement.
    pub async fn batch<I>(&self, stmts: I) -> Result<Vec<BatchResult>>
    where
        I: IntoIterator,
        I::Item: IntoBatchStatement,
    {
        self.batch_sync(stmts)
    }

    /// Executes parameterized statements atomically inside a transaction.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BatchStatementFailed`](crate::Error::BatchStatementFailed) or
    /// [`Error::BatchRollbackFailed`](crate::Error::BatchRollbackFailed) on failure.
    pub async fn transactional_batch<I>(
        &self,
        stmts: I,
        behavior: TransactionBehavior,
    ) -> Result<Vec<BatchResult>>
    where
        I: IntoIterator,
        I::Item: IntoBatchStatement,
    {
        self.transactional_batch_sync(stmts, behavior)
    }

    /// Prepares a SQL statement for execution.
    ///
    /// # Errors
    ///
    /// Returns an error when SQL parsing or compilation fails.
    pub async fn prepare(&self, sql: impl AsRef<str>) -> Result<Statement> {
        self.prepare_sync(sql)
    }

    /// Prepares a SQL statement and reuses the compiled program from the connection cache.
    ///
    /// # Errors
    ///
    /// Returns an error when SQL parsing or compilation fails.
    pub async fn prepare_cached(&self, sql: impl AsRef<str>) -> Result<Statement> {
        self.prepare_cached_sync(sql)
    }

    /// Queries a SQLite pragma and invokes `f` for each returned row.
    ///
    /// # Errors
    ///
    /// Returns an error when execution or `f` fails.
    pub async fn pragma_query<F>(&self, pragma_name: &str, f: F) -> Result<()>
    where
        F: FnMut(&Row) -> Result<()>,
    {
        self.pragma_query_sync(pragma_name, f)
    }

    /// Sets a SQLite pragma value and collects any returned rows.
    ///
    /// # Errors
    ///
    /// Returns an error when executing the pragma fails.
    pub async fn pragma_update<V: fmt::Display>(
        &self,
        pragma_name: &str,
        pragma_value: V,
    ) -> Result<Vec<Row>> {
        self.pragma_update_sync(pragma_name, pragma_value)
    }

    /// Starts a transaction with the connection's default behavior.
    ///
    /// # Errors
    ///
    /// Returns an error when starting the transaction fails.
    pub async fn transaction(&mut self) -> Result<Transaction<'_>> {
        self.transaction_sync()
    }

    /// Starts a transaction with `behavior`.
    ///
    /// # Errors
    ///
    /// Returns an error when starting the transaction fails.
    pub async fn transaction_with_behavior(
        &mut self,
        behavior: TransactionBehavior,
    ) -> Result<Transaction<'_>> {
        self.transaction_with_behavior_sync(behavior)
    }

    /// Starts a transaction without requiring `&mut self`.
    ///
    /// # Errors
    ///
    /// Returns an error when a transaction is already active or starting fails.
    pub async fn unchecked_transaction(&self) -> Result<Transaction<'_>> {
        self.unchecked_transaction_sync()
    }
}

impl Statement {
    /// Executes this statement and returns a streaming row cursor.
    ///
    /// # Errors
    ///
    /// Returns an error when resetting, binding, or acquiring the connection fails.
    pub async fn query(&mut self, params: impl IntoParams) -> Result<Rows> {
        self.query_sync(params)
    }

    /// Executes this statement to completion and returns the modified row count.
    ///
    /// # Errors
    ///
    /// Returns an error when resetting, binding, or stepping fails.
    pub async fn execute(&mut self, params: impl IntoParams) -> Result<u64> {
        self.execute_sync(params)
    }

    /// Executes this statement and returns the first row, draining remaining rows.
    ///
    /// # Errors
    ///
    /// Returns [`Error::QueryReturnedNoRows`](crate::Error::QueryReturnedNoRows) when no rows match.
    pub async fn query_row(&mut self, params: impl IntoParams) -> Result<Row> {
        self.query_row_sync(params)
    }
}

impl Rows {
    /// Advances the cursor and returns the next row, if present.
    ///
    /// # Errors
    ///
    /// Returns an error when stepping the statement fails.
    pub async fn next(&mut self) -> Result<Option<Row>> {
        self.next_sync()
    }
}

impl Transaction<'_> {
    /// Starts a new transaction with `behavior`.
    ///
    /// # Errors
    ///
    /// Returns an error when starting the transaction fails.
    pub async fn new(
        conn: &mut Connection,
        behavior: TransactionBehavior,
    ) -> Result<Transaction<'_>> {
        Transaction::new_unchecked_sync(conn, behavior)
    }

    /// Starts a new transaction without requiring `&mut Connection`.
    ///
    /// # Errors
    ///
    /// Returns an error when a transaction is already active or starting fails.
    pub async fn new_unchecked(
        conn: &Connection,
        behavior: TransactionBehavior,
    ) -> Result<Transaction<'_>> {
        Transaction::new_unchecked_sync(conn, behavior)
    }

    /// Prepares a SQL statement on the underlying connection.
    ///
    /// # Errors
    ///
    /// Returns an error when SQL preparation fails.
    pub async fn prepare(&self, sql: &str) -> Result<Statement> {
        self.prepare_sync(sql)
    }

    /// Commits and consumes this transaction.
    ///
    /// # Errors
    ///
    /// Returns an error when `COMMIT` fails.
    pub async fn commit(self) -> Result<()> {
        self.commit_sync()
    }

    /// Rolls back and consumes this transaction.
    ///
    /// # Errors
    ///
    /// Returns an error when `ROLLBACK` fails.
    pub async fn rollback(self) -> Result<()> {
        self.rollback_sync()
    }

    /// Finishes and consumes this transaction according to its [`DropBehavior`](crate::transaction::DropBehavior).
    ///
    /// # Errors
    ///
    /// Returns an error when committing or rolling back fails.
    pub async fn finish(self) -> Result<()> {
        self.finish_sync()
    }
}
