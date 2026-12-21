//! A pooled connection, driven by the task that uses it.
//!
//! Each pooled connection owns its driver connection behind an async mutex.
//! A caller locks it and runs the engine and the driver on its own task, so a
//! statement crosses no thread to reach the connection. The mutex serializes
//! access to the driver connection — drivers are not required to be `Sync` on
//! `exec` — and serves callers in the order they asked.
//!
//! An operation, once started, runs to completion: if the caller drops its
//! future part-way, the rest of the operation moves to a spawned task. A
//! connection is never left in the middle of a statement, nor of a
//! transaction the engine opened for one. A [`Transaction`](super::Transaction)
//! dropped without commit or rollback queues its rollback with
//! [`PooledConnection::defer`]: the connection's next operation runs it before
//! its own, so nothing reaches the connection ahead of it.
//!
//! A panic while an operation runs (an engine assertion, a driver bug) does
//! not unwind into the caller: it is caught where the operation is polled, the
//! connection is marked bad, and the caller gets
//! [`connection_lost`](toasty_core::Error::connection_lost).

use std::{
    any::Any,
    borrow::Cow,
    collections::VecDeque,
    future::Future,
    panic::{self, AssertUnwindSafe},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context, Poll, ready},
};

use toasty_core::driver::operation::{Operation, RawSql, Transaction};
use toasty_core::driver::{Connection, ExecResponse, Rows};
#[cfg(feature = "migration")]
use toasty_core::schema::db::{AppliedMigration, Migration};
use toasty_core::stmt::Value;
use tokio::sync::{Mutex, MutexGuard};
use tracing::{Instrument, instrument::WithSubscriber};

use super::pool::SweepWaker;
use crate::engine::Engine;

/// A driver connection held by the pool, with the state the pool needs to
/// decide whether it can be reused.
pub(crate) struct PooledConnection {
    slot: Arc<Slot>,
}

struct Slot {
    held: Mutex<Held>,
    engine: Engine,

    /// Operations queued by [`PooledConnection::defer`], oldest first, with
    /// the span each was queued in.
    deferred: std::sync::Mutex<VecDeque<(Operation, tracing::Span)>>,

    /// How many operations [`PooledConnection::defer`] has queued so far.
    /// Incremented after the push, while `deferred` is still locked.
    deferred_queued: AtomicU64,

    /// How many [`Transaction`](super::Transaction) handles on this
    /// connection are alive (see [`PooledConnection::own_transaction`]).
    transactions: AtomicUsize,

    /// Set once the connection went bad; the pool's `recycle` evicts it.
    invalid: AtomicBool,

    /// Set before `invalid` when the connection went bad because it was left
    /// inside a transaction that no live [`Transaction`](super::Transaction)
    /// owns, so that later operations can say so.
    unowned_transaction: AtomicBool,

    /// Woken when the connection goes bad, so the pool's health-check sweep
    /// can escalate immediately rather than waiting for its next periodic
    /// tick.
    sweep_waker: Arc<SweepWaker>,
}

/// What the slot's mutex guards.
struct Held {
    connection: Box<dyn Connection>,

    /// How many deferred operations have run on the connection.
    deferred_run: u64,
}

impl PooledConnection {
    pub(crate) fn new(
        connection: Box<dyn Connection>,
        engine: Engine,
        sweep_waker: Arc<SweepWaker>,
    ) -> Self {
        Self {
            slot: Arc::new(Slot {
                held: Mutex::new(Held {
                    connection,
                    deferred_run: 0,
                }),
                engine,
                deferred: std::sync::Mutex::new(VecDeque::new()),
                deferred_queued: AtomicU64::new(0),
                transactions: AtomicUsize::new(0),
                invalid: AtomicBool::new(false),
                unowned_transaction: AtomicBool::new(false),
                sweep_waker,
            }),
        }
    }

    /// Returns true once the connection went bad: the driver reported it
    /// invalid after an operation, or an operation panicked. Used by the
    /// pool's `recycle` to detect dead slots.
    pub(crate) fn is_invalid(&self) -> bool {
        self.slot.invalid.load(Ordering::Acquire)
    }

    /// Execute a statement (compile + run on the connection) inside `span`.
    pub(crate) async fn exec_statement(
        &self,
        stmt: toasty_core::stmt::Statement,
        in_transaction: bool,
        span: tracing::Span,
    ) -> crate::Result<ExecResponse> {
        let slot = self.slot.clone();
        self.run(
            async move {
                let mut connection = slot.lock().await?;
                exec_statement(&slot.engine, &mut **connection, stmt, in_transaction).await
            }
            .instrument(span),
        )
        .await
    }

    pub(crate) async fn exec_operation(&self, operation: Operation) -> crate::Result<ExecResponse> {
        let slot = self.slot.clone();
        self.run(
            async move {
                let mut connection = slot.lock().await?;
                connection.exec(&slot.engine.schema, operation).await
            }
            .in_current_span(),
        )
        .await
    }

    /// Execute user-authored SQL through the engine's SQL capability guard,
    /// inside `span`.
    ///
    /// Raw SQL does not control transactions: a `BEGIN` sent through here
    /// leaves the connection in a transaction no [`Transaction`](super::Transaction)
    /// owns, and the slot is discarded (see [`Connection::in_transaction`]).
    pub(crate) async fn exec_raw_sql(
        &self,
        raw: RawSql,
        span: tracing::Span,
    ) -> crate::Result<ExecResponse> {
        let slot = self.slot.clone();
        self.run(
            async move {
                let mut connection = slot.lock().await?;
                slot.engine.exec_raw_sql(&mut **connection, raw).await
            }
            .instrument(span),
        )
        .await
    }

    pub(crate) async fn push_schema(&self) -> crate::Result<()> {
        let slot = self.slot.clone();
        self.run(
            async move {
                let mut connection = slot.lock().await?;
                connection.push_schema(&slot.engine.schema).await
            }
            .in_current_span(),
        )
        .await
    }

    #[cfg(feature = "migration")]
    pub(crate) async fn applied_migrations(&self) -> crate::Result<Vec<AppliedMigration>> {
        let slot = self.slot.clone();
        self.run(
            async move {
                let mut connection = slot.lock().await?;
                connection.applied_migrations().await
            }
            .in_current_span(),
        )
        .await
    }

    #[cfg(feature = "migration")]
    pub(crate) async fn apply_migration(
        &self,
        id: u64,
        name: String,
        migration: Migration,
    ) -> crate::Result<()> {
        let slot = self.slot.clone();
        self.run(
            async move {
                let mut connection = slot.lock().await?;
                connection.apply_migration(id, &name, &migration).await
            }
            .in_current_span(),
        )
        .await
    }

    /// Active liveness probe issued by the pool's background sweep and by
    /// the per-acquire pre-ping. Takes the connection's lock like any other
    /// operation, so the ping is serialized against an in-flight `exec` on
    /// the same connection.
    pub(crate) async fn ping(&self) -> crate::Result<()> {
        let slot = self.slot.clone();
        self.run(
            async move {
                let mut connection = slot.lock().await?;
                connection.ping().await
            }
            .in_current_span(),
        )
        .await
    }

    /// Queue `operation` without waiting for it, for a caller that cannot
    /// await (a `Drop`). It runs after every operation started before this
    /// call and before any operation started after it; its result is
    /// discarded.
    ///
    /// A spawned task also takes the connection's lock right away, so the
    /// operation runs now even if no one uses the connection again soon:
    /// a dropped transaction should not keep its locks until the
    /// connection's next use. With no runtime to spawn it on, the operation
    /// stays queued and the connection is marked bad instead: the pool would
    /// otherwise take it back with the operation's transaction still open.
    pub(crate) fn defer(&self, operation: Operation) {
        {
            let mut deferred = self.slot.deferred.lock().unwrap();
            deferred.push_back((operation, tracing::Span::current()));
            self.slot.deferred_queued.fetch_add(1, Ordering::Release);
        }

        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let slot = self.slot.clone();
            let drain = Box::pin(async move {
                // A connection that went bad runs nothing more; it is
                // evicted, and closing it ends its transaction.
                let _ = slot.lock().await;
            });
            runtime.spawn(
                InvalidateUnlessDone::new(drain, self.slot.clone()).with_current_subscriber(),
            );
        } else {
            // Nothing will run the queued operation until the connection is
            // next used, and the pool takes it back before that. Closing it
            // ends the transaction.
            self.slot.invalidate();
        }
    }

    /// Registers a [`Transaction`](super::Transaction) handle on this
    /// connection, for as long as the returned guard lives. The transaction
    /// takes it before it sends its `BEGIN`, so a transaction the driver
    /// reports open is owned whenever a handle exists for it.
    ///
    /// After an operation, a driver that reports itself inside a transaction
    /// while no handle is alive, and no deferred rollback is left to end it,
    /// is in a transaction nobody owns: the slot is marked bad.
    pub(crate) fn own_transaction(&self) -> TransactionOwner {
        self.slot.transactions.fetch_add(1, Ordering::AcqRel);
        TransactionOwner {
            slot: self.slot.clone(),
        }
    }

    /// Runs `operation` on the caller's task, to completion even if the
    /// caller stops waiting for it.
    fn run<F, T>(&self, operation: F) -> RunToCompletion<F, T>
    where
        F: Future<Output = crate::Result<T>> + Send + 'static,
        T: Send + 'static,
    {
        RunToCompletion {
            operation: Some(Box::pin(operation)),
            slot: self.slot.clone(),
        }
    }
}

/// Keeps a connection's transaction count up while a
/// [`Transaction`](super::Transaction) handle is alive.
pub(crate) struct TransactionOwner {
    slot: Arc<Slot>,
}

impl Drop for TransactionOwner {
    fn drop(&mut self) {
        self.slot.transactions.fetch_sub(1, Ordering::AcqRel);
    }
}

impl std::fmt::Debug for PooledConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PooledConnection")
            .field("invalid", &self.is_invalid())
            .finish()
    }
}

impl Slot {
    /// Waits for the connection, then runs the operations
    /// [`PooledConnection::defer`] queued before this call and that have not
    /// run yet. Operations queued while this call waits are left for a later
    /// lock, as they come after the operation this call is for.
    ///
    /// Fails with `connection_lost` once the connection went bad, whether
    /// before this call or while it ran the deferred operations: nothing more
    /// runs on it.
    async fn lock(&self) -> crate::Result<Locked<'_>> {
        let queued = self.deferred_queued.load(Ordering::Acquire);
        let held = self.held.lock().await;

        // An operation that held the connection before may have panicked, or
        // been dropped where it stood, anywhere: even inside a transaction it
        // opened. A statement run now could land in that transaction and be
        // lost with it when the connection closes.
        if self.invalid.load(Ordering::Acquire) {
            return Err(self.went_bad());
        }

        let mut locked = Locked { slot: self, held };

        while locked.held.deferred_run < queued {
            let (operation, span) = self
                .deferred
                .lock()
                .unwrap()
                .pop_front()
                .expect("a counted deferred operation is queued");
            locked.held.deferred_run += 1;
            let is_savepoint_rollback = matches!(
                operation,
                Operation::Transaction(Transaction::RollbackToSavepoint(_))
            );
            let result = locked
                .held
                .connection
                .exec(&self.engine.schema, operation)
                .instrument(span)
                .await;
            if let Err(err) = result {
                // A rollback that fails because no transaction is active (the
                // stray one after a cancelled `COMMIT`) is harmless. One that
                // fails while the driver is still in the transaction, or
                // cannot tell, leaves the connection where the next caller
                // would join it.
                //
                // A failed `ROLLBACK TO SAVEPOINT` is left alone: the
                // transaction around the savepoint is still owned, by its live
                // handle or by the rollback it has queued, and the savepoint
                // may never have existed (a cancelled `RELEASE`, a failed
                // `SAVEPOINT`). If that transaction is left behind,
                // `Locked::drop` finds it.
                if locked.held.connection.in_transaction() == Some(false) || is_savepoint_rollback {
                    tracing::debug!(error = %err, "deferred operation failed");
                } else {
                    tracing::debug!(
                        error = %err,
                        "deferred rollback failed inside a transaction; discarding connection"
                    );
                    self.invalidate_unowned_transaction();
                    return Err(self.went_bad());
                }
            }
            if !locked.held.connection.is_valid() {
                // `locked` marks the slot as it drops.
                return Err(self.went_bad());
            }
        }

        Ok(locked)
    }

    /// Whether the connection is inside a transaction that no live
    /// [`Transaction`](super::Transaction) handle owns and that no queued
    /// deferred operation is left to end. Only a driver that reports its
    /// transaction state can be found in one.
    fn in_unowned_transaction(&self, held: &Held) -> bool {
        self.transactions.load(Ordering::Acquire) == 0
            && held.deferred_run == self.deferred_queued.load(Ordering::Acquire)
            && held.connection.in_transaction() == Some(true)
    }

    /// Marks the connection bad. The first time, also wakes the pool's
    /// sweep: a real connection-lost error usually means more than one
    /// connection in the pool is affected (database restart, network
    /// event), and catching the rest eagerly turns a multi-second recovery
    /// window into one round-trip per idle slot.
    fn invalidate(&self) {
        if !self.invalid.swap(true, Ordering::AcqRel) {
            self.sweep_waker.wake();
        }
    }

    /// Marks the connection bad because it is left inside a transaction that
    /// nobody owns, and records that for the error later operations get.
    fn invalidate_unowned_transaction(&self) {
        self.unowned_transaction.store(true, Ordering::Release);
        self.invalidate();
    }

    /// The error for an operation on a connection that went bad before it.
    fn went_bad(&self) -> crate::Error {
        let reason = if self.unowned_transaction.load(Ordering::Acquire) {
            "the connection was left inside a transaction that no Transaction owns \
             (a rollback failed, or transaction control was sent as raw SQL)"
        } else {
            "the connection went bad while an earlier operation used it"
        };
        toasty_core::Error::connection_lost(std::io::Error::other(reason))
    }
}

/// The locked driver connection.
///
/// Dropping it checks whether the connection is still valid, before the
/// operation's result reaches the caller: a caller woken by the result that
/// then returns the connection to the pool sees it marked in
/// `Manager::recycle`, and the slot is evicted.
struct Locked<'a> {
    slot: &'a Slot,
    held: MutexGuard<'a, Held>,
}

impl std::ops::Deref for Locked<'_> {
    type Target = Box<dyn Connection>;

    fn deref(&self) -> &Self::Target {
        &self.held.connection
    }
}

impl std::ops::DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.held.connection
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // A panic may have left the connection anywhere, even mid-statement.
        if std::thread::panicking() {
            tracing::debug!("operation panicked; discarding connection");
            self.slot.invalidate();
        } else if !self.held.connection.is_valid() {
            tracing::debug!("connection reported invalid; discarding it");
            self.slot.invalidate();
        } else if self.slot.in_unowned_transaction(&self.held) {
            // A dropped transaction's rollback failed, or a plan's own
            // `COMMIT` did: the next caller would read the transaction's
            // uncommitted rows and write into it.
            tracing::debug!("connection left inside a transaction nobody owns; discarding it");
            self.slot.invalidate_unowned_transaction();
        }
    }
}

/// A connection operation that runs on the caller's task while the caller
/// polls it. Dropped before it finishes, it hands the rest of the operation
/// to a spawned task, under the dropping caller's subscriber, and discards
/// its output. A panic while polling it is caught and returned as
/// `connection_lost`.
struct RunToCompletion<F, T>
where
    F: Future<Output = crate::Result<T>> + Send + 'static,
    T: Send + 'static,
{
    operation: Option<Pin<Box<F>>>,
    slot: Arc<Slot>,
}

impl<F, T> Future for RunToCompletion<F, T>
where
    F: Future<Output = crate::Result<T>> + Send + 'static,
    T: Send + 'static,
{
    type Output = crate::Result<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<crate::Result<T>> {
        let this = &mut *self;
        let operation = this
            .operation
            .as_mut()
            .expect("operation polled after completion");
        let polled = panic::catch_unwind(AssertUnwindSafe(|| operation.as_mut().poll(cx)));

        match polled {
            Ok(poll) => {
                let output = ready!(poll);
                this.operation = None;
                Poll::Ready(output)
            }
            Err(payload) => {
                // The operation panicked mid-poll, wherever it stood: the
                // connection can no longer be trusted and the operation
                // cannot be resumed. Mark the connection bad before dropping
                // the operation, which releases the connection's lock, so
                // the next caller to get it sees that.
                this.slot.invalidate();
                this.operation = None;
                Poll::Ready(Err(toasty_core::Error::connection_lost(
                    std::io::Error::other(format!(
                        "the operation panicked: {}",
                        truncate_message(panic_message(&*payload))
                    )),
                )))
            }
        }
    }
}

/// The message of a panic payload, as `panic!` and `assert!` build them.
fn panic_message(payload: &(dyn Any + Send)) -> &str {
    if let Some(message) = payload.downcast_ref::<&'static str>() {
        message
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message
    } else {
        "no message"
    }
}

/// The longest panic message an error carries. A panic message can quote the
/// values a statement bound.
const MAX_PANIC_MESSAGE: usize = 1024;

/// Cuts `message` to its first [`MAX_PANIC_MESSAGE`] bytes, on a character
/// boundary, and the length of the whole.
fn truncate_message(message: &str) -> Cow<'_, str> {
    if message.len() <= MAX_PANIC_MESSAGE {
        return Cow::Borrowed(message);
    }

    let mut end = MAX_PANIC_MESSAGE;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    Cow::Owned(format!(
        "{}... ({} bytes in all)",
        &message[..end],
        message.len()
    ))
}

impl<F, T> Drop for RunToCompletion<F, T>
where
    F: Future<Output = crate::Result<T>> + Send + 'static,
    T: Send + 'static,
{
    fn drop(&mut self) {
        let Some(operation) = self.operation.take() else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(
                    InvalidateUnlessDone::new(operation, self.slot.clone())
                        .with_current_subscriber(),
                );
            }
            Err(_) => {
                // No runtime to finish on: the operation is dropped wherever
                // it stood, so the connection can no longer be trusted.
                self.slot.invalidate();
            }
        }
    }
}

/// A spawned connection task (the rest of a dropped operation, or a
/// deferred-operation drain). If it is dropped before it finishes — its
/// runtime shut down, or it panicked — the connection may be anywhere, so
/// the slot is marked bad.
struct InvalidateUnlessDone<F: Future> {
    future: Pin<Box<F>>,
    done: bool,
    slot: Arc<Slot>,
}

impl<F: Future> InvalidateUnlessDone<F> {
    fn new(future: Pin<Box<F>>, slot: Arc<Slot>) -> Self {
        Self {
            future,
            done: false,
            slot,
        }
    }
}

impl<F: Future> Future for InvalidateUnlessDone<F> {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        ready!(self.future.as_mut().poll(cx));
        self.done = true;
        Poll::Ready(())
    }
}

impl<F: Future> Drop for InvalidateUnlessDone<F> {
    fn drop(&mut self) {
        if !self.done {
            self.slot.invalidate();
        }
    }
}

async fn exec_statement(
    engine: &Engine,
    connection: &mut dyn Connection,
    stmt: toasty_core::stmt::Statement,
    in_transaction: bool,
) -> crate::Result<ExecResponse> {
    let single = stmt.is_single();
    let mut response = engine.exec(connection, stmt, in_transaction).await?;
    response.values.buffer().await?;

    if single {
        let Rows::Value(Value::List(mut items)) = response.values else {
            unreachable!()
        };
        assert!(
            items.len() <= 1,
            "expected at most 1 row for single statement, got {}",
            items.len()
        );
        response.values = Rows::Value(items.pop().unwrap_or(Value::Null));
    }

    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_panic_message_is_kept_whole() {
        assert_eq!(truncate_message("op = Insert"), "op = Insert");
    }

    #[test]
    fn a_long_panic_message_is_cut_and_says_so() {
        let message = format!("op = {}", "x".repeat(100_000));
        let total = message.len();
        let cut = truncate_message(&message);

        assert!(cut.starts_with("op = xxx"));
        assert!(cut.ends_with(&format!("... ({total} bytes in all)")));
        assert!(cut.len() < 2 * MAX_PANIC_MESSAGE, "{}", cut.len());
    }

    #[test]
    fn a_panic_message_is_cut_on_a_character_boundary() {
        // A three-byte character straddles the limit.
        let message = format!("{}{}", "a".repeat(MAX_PANIC_MESSAGE - 1), "€".repeat(10));
        let cut = truncate_message(&message);

        assert!(cut.starts_with(&"a".repeat(MAX_PANIC_MESSAGE - 1)));
        assert!(cut.contains("bytes in all"));
        assert!(!cut.contains('€'));
    }
}
