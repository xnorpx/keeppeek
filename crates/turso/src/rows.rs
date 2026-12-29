use crate::connection::ConnectionOperationGuard;
use crate::{Error, Result, Statement, Value};

/// Result column metadata.
#[derive(Debug, Clone)]
pub struct Column {
    name: String,
    decl_type: Option<String>,
}

impl Column {
    pub(crate) const fn new(name: String, decl_type: Option<String>) -> Self {
        Self { name, decl_type }
    }

    /// Returns the column name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the declared column type, if known.
    #[must_use]
    pub fn decl_type(&self) -> Option<&str> {
        self.decl_type.as_deref()
    }
}

/// Streaming cursor over rows returned by a prepared [`Statement`].
pub struct Rows {
    inner: Statement,
    _operation_guard: Option<ConnectionOperationGuard>,
}

impl Rows {
    pub(crate) const fn new(
        inner: Statement,
        operation_guard: Option<ConnectionOperationGuard>,
    ) -> Self {
        Self {
            inner,
            _operation_guard: operation_guard,
        }
    }

    /// Returns the number of columns in the result set.
    #[must_use]
    pub fn column_count(&self) -> usize {
        self.inner.column_count()
    }

    /// Returns the name of the column at `idx`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Misuse`] when `idx` is out of bounds.
    pub fn column_name(&self, idx: usize) -> Result<String> {
        self.inner.column_name(idx)
    }

    /// Returns the names of all columns in the result set.
    #[must_use]
    pub fn column_names(&self) -> Vec<String> {
        self.inner.column_names()
    }

    /// Returns the index of the column matching `name` ASCII case-insensitively.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Misuse`] when no column matches `name`.
    pub fn column_index(&self, name: &str) -> Result<usize> {
        self.inner.column_index(name)
    }

    /// Returns metadata for every column in the result set.
    #[must_use]
    pub fn columns(&self) -> Vec<Column> {
        self.inner.columns()
    }

    pub(crate) fn next_sync(&mut self) -> Result<Option<Row>> {
        let columns = self.inner.column_count();
        let result = self.inner.step_sync(Some(columns));
        if !matches!(result, Ok(Some(_))) {
            self._operation_guard.take();
        }
        result
    }
}

/// Single materialized query result row.
#[derive(Debug, PartialEq, Eq)]
pub struct Row {
    pub(crate) values: Vec<turso_core::Value>,
}

impl Row {
    /// Returns the column at `idx` as a [`Value`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Misuse`] when `idx` is out of bounds.
    pub fn get_value(&self, idx: usize) -> Result<Value> {
        let val = self.values.get(idx).ok_or_else(|| {
            Error::Misuse(format!(
                "column index {idx} out of bounds (row has {} columns)",
                self.values.len()
            ))
        })?;
        Ok(val.clone().into())
    }

    /// Converts the column at `idx` into `T`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Misuse`] when `idx` is out of bounds, or
    /// [`Error::ConversionFailure`] when conversion fails.
    pub fn get<T>(&self, idx: usize) -> Result<T>
    where
        T: turso_core::types::FromValue,
    {
        let val = self.values.get(idx).ok_or_else(|| {
            Error::Misuse(format!(
                "column index {idx} out of bounds (row has {} columns)",
                self.values.len()
            ))
        })?;
        T::from_sql(val.clone()).map_err(|err| Error::ConversionFailure(err.to_string()))
    }

    /// Returns the number of columns in this row.
    #[must_use]
    pub const fn column_count(&self) -> usize {
        self.values.len()
    }
}
