//! Transaction wrappers and behavior options.

use std::ops::Deref;
use std::sync::atomic::Ordering;

use crate::{Connection, Result};

/// Options for `BEGIN` transaction locking behavior.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransactionBehavior {
    /// Starts the transaction on the first database access.
    Deferred,
    /// Acquires a write lock when the transaction begins.
    Immediate,
    /// Prevents concurrent readers while the transaction runs.
    Exclusive,
    /// Allows concurrent MVCC write transactions with commit-time conflict checks.
    Concurrent,
}

impl TransactionBehavior {
    pub(crate) const fn begin_sql(self) -> &'static str {
        match self {
            Self::Deferred => "BEGIN DEFERRED",
            Self::Immediate => "BEGIN IMMEDIATE",
            Self::Exclusive => "BEGIN EXCLUSIVE",
            Self::Concurrent => "BEGIN CONCURRENT",
        }
    }
}

/// Action scheduled when a [`Transaction`] drops before finishing.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DropBehavior {
    /// Rolls back uncommitted changes on the next connection use.
    Rollback,
    /// Commits changes on the next connection use.
    Commit,
    /// Leaves the transaction open when dropped.
    Ignore,
    /// Panics on the next connection use when dropped unfinished.
    Panic,
}

impl DropBehavior {
    pub(crate) const fn as_u8(self) -> u8 {
        match self {
            Self::Rollback => 0,
            Self::Commit => 1,
            Self::Ignore => 2,
            Self::Panic => 3,
        }
    }

    pub(crate) const fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Rollback,
            1 => Self::Commit,
            2 => Self::Ignore,
            3 => Self::Panic,
            _ => panic!("invalid DropBehavior discriminant"),
        }
    }
}

/// Active SQL transaction on a [`Connection`].
#[derive(Debug)]
pub struct Transaction<'conn> {
    conn: &'conn Connection,
    drop_behavior: DropBehavior,
    in_progress: bool,
}

impl<'conn> Transaction<'conn> {
    pub(crate) fn new_unchecked_sync(
        conn: &'conn Connection,
        behavior: TransactionBehavior,
    ) -> Result<Self> {
        conn.execute_sync(behavior.begin_sql(), ())?;
        Ok(Self {
            conn,
            drop_behavior: DropBehavior::Rollback,
            in_progress: true,
        })
    }

    /// Returns the action scheduled when this transaction drops unfinished.
    #[inline]
    #[must_use]
    pub const fn drop_behavior(&self) -> DropBehavior {
        self.drop_behavior
    }

    /// Sets the action scheduled when this transaction drops unfinished.
    #[inline]
    pub const fn set_drop_behavior(&mut self, drop_behavior: DropBehavior) {
        self.drop_behavior = drop_behavior;
    }

    pub(crate) fn commit_sync(mut self) -> Result<()> {
        self.commit_inner_sync()
    }

    fn commit_inner_sync(&mut self) -> Result<()> {
        self.conn.execute_sync("COMMIT", ())?;
        self.in_progress = false;
        Ok(())
    }

    pub(crate) fn rollback_sync(mut self) -> Result<()> {
        self.rollback_inner_sync()
    }

    fn rollback_inner_sync(&mut self) -> Result<()> {
        self.conn.execute_sync("ROLLBACK", ())?;
        self.in_progress = false;
        Ok(())
    }

    pub(crate) fn finish_sync(mut self) -> Result<()> {
        if self.conn.is_autocommit()? {
            self.in_progress = false;
            return Ok(());
        }
        match self.drop_behavior {
            DropBehavior::Commit => {
                if self.commit_inner_sync().is_err() {
                    self.rollback_inner_sync()
                } else {
                    Ok(())
                }
            }
            DropBehavior::Rollback => self.rollback_inner_sync(),
            DropBehavior::Ignore => {
                self.in_progress = false;
                Ok(())
            }
            DropBehavior::Panic => panic!("Transaction dropped unexpectedly."),
        }
    }
}

impl Deref for Transaction<'_> {
    type Target = Connection;

    #[inline]
    fn deref(&self) -> &Connection {
        self.conn
    }
}

impl Drop for Transaction<'_> {
    #[inline]
    fn drop(&mut self) {
        let action = if self.in_progress {
            self.drop_behavior
        } else {
            DropBehavior::Ignore
        };
        self.conn.dangling_tx.store(action, Ordering::SeqCst);
    }
}

impl Connection {
    /// Sets the default [`TransactionBehavior`] for future transactions.
    pub const fn set_transaction_behavior(&mut self, behavior: TransactionBehavior) {
        self.transaction_behavior = behavior;
    }

    pub(crate) fn transaction_sync(&self) -> Result<Transaction<'_>> {
        self.transaction_with_behavior_sync(self.transaction_behavior)
    }

    pub(crate) fn transaction_with_behavior_sync(
        &self,
        behavior: TransactionBehavior,
    ) -> Result<Transaction<'_>> {
        self.maybe_handle_dangling_tx_sync()?;
        Transaction::new_unchecked_sync(self, behavior)
    }

    pub(crate) fn unchecked_transaction_sync(&self) -> Result<Transaction<'_>> {
        self.maybe_handle_dangling_tx_sync()?;
        Transaction::new_unchecked_sync(self, self.transaction_behavior)
    }
}
