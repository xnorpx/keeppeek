use crate::params::{IntoParams, Params};
use crate::{Column, Error, Result, Row, Value};

mod sealed {
    pub trait Sealed {}
}

use sealed::Sealed;

/// Single SQL statement and its bound parameters for batch execution.
#[derive(Debug, Clone)]
pub struct BatchStatement {
    pub(crate) sql: String,
    pub(crate) params: Params,
}

impl BatchStatement {
    /// Creates a batch statement from SQL text and bind parameters.
    ///
    /// # Errors
    ///
    /// Returns an error when parameter conversion fails.
    pub fn new(sql: impl Into<String>, params: impl IntoParams) -> Result<Self> {
        Ok(Self {
            sql: sql.into(),
            params: params.into_params()?,
        })
    }

    pub(crate) fn validate_params(&self) -> Result<()> {
        let has_infinity = match &self.params {
            Params::None => false,
            Params::Positional(values) => values.iter().any(is_infinite),
            Params::Named(values) => values.iter().any(|(_, value)| is_infinite(value)),
        };
        if has_infinity {
            return Err(Error::ToSqlConversionFailure(Box::new(
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "only finite floating-point values can be bound",
                ),
            )));
        }
        Ok(())
    }

    pub(crate) fn controls_transaction(&self) -> bool {
        matches!(
            first_sql_keyword(&self.sql).as_deref(),
            Some("BEGIN" | "COMMIT" | "END" | "ROLLBACK" | "SAVEPOINT" | "RELEASE")
        )
    }
}

const fn is_infinite(value: &Value) -> bool {
    matches!(value, Value::Real(number) if number.is_infinite())
}

fn first_sql_keyword(sql: &str) -> Option<String> {
    let bytes = sql.as_bytes();
    let mut offset = 0;
    loop {
        if bytes.get(offset..offset + 3) == Some(&[0xef, 0xbb, 0xbf]) {
            offset += 3;
            continue;
        }
        while bytes
            .get(offset)
            .is_some_and(|byte| byte.is_ascii_whitespace() || *byte == b';')
        {
            offset += 1;
        }
        if bytes.get(offset..offset + 2) == Some(b"--") {
            offset += 2;
            while bytes.get(offset).is_some_and(|byte| *byte != b'\n') {
                offset += 1;
            }
            continue;
        }
        if bytes.get(offset..offset + 2) == Some(b"/*") {
            offset += 2;
            while bytes.get(offset..offset + 2) != Some(b"*/") {
                bytes.get(offset)?;
                offset += 1;
            }
            offset += 2;
            continue;
        }
        break;
    }
    let start = offset;
    while bytes
        .get(offset)
        .is_some_and(|byte| byte.is_ascii_alphabetic())
    {
        offset += 1;
    }
    (offset > start).then(|| sql[start..offset].to_ascii_uppercase())
}

/// Converts a SQL string, `(sql, params)` tuple, or [`BatchStatement`] into a batch item.
pub trait IntoBatchStatement: Sealed {
    #[doc(hidden)]
    fn into_batch_statement(self) -> Result<BatchStatement>;
}

impl Sealed for BatchStatement {}
impl IntoBatchStatement for BatchStatement {
    fn into_batch_statement(self) -> Result<BatchStatement> {
        Ok(self)
    }
}

impl Sealed for &str {}
impl IntoBatchStatement for &str {
    fn into_batch_statement(self) -> Result<BatchStatement> {
        BatchStatement::new(self, ())
    }
}

impl Sealed for String {}
impl IntoBatchStatement for String {
    fn into_batch_statement(self) -> Result<BatchStatement> {
        BatchStatement::new(self, ())
    }
}

impl<S: Into<String>, P: IntoParams> Sealed for (S, P) {}
impl<S: Into<String>, P: IntoParams> IntoBatchStatement for (S, P) {
    fn into_batch_statement(self) -> Result<BatchStatement> {
        BatchStatement::new(self.0, self.1)
    }
}

/// Result produced by one statement in a batch.
#[derive(Debug)]
pub struct BatchResult {
    columns: Vec<Column>,
    rows: Vec<Row>,
    rows_affected: u64,
    last_insert_rowid: Option<i64>,
}

impl BatchResult {
    pub(crate) const fn new(
        columns: Vec<Column>,
        rows: Vec<Row>,
        rows_affected: u64,
        last_insert_rowid: Option<i64>,
    ) -> Self {
        Self {
            columns,
            rows,
            rows_affected,
            last_insert_rowid,
        }
    }

    /// Returns the result set columns.
    #[must_use]
    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    /// Returns the buffered result rows.
    #[must_use]
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// Returns the number of rows modified by the statement.
    #[must_use]
    pub const fn rows_affected(&self) -> u64 {
        self.rows_affected
    }

    /// Returns the inserted rowid when this statement inserted into a rowid table.
    #[must_use]
    pub const fn last_insert_rowid(&self) -> Option<i64> {
        self.last_insert_rowid
    }
}
